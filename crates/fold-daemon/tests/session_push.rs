use crate::common::gated;
use crate::common::roles::give_role;
use fold_core::roles::Role;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use fold_core::events::types;
use fold_core::push::Notice;
use fold_core::{
    Actor, Address, AgentActor, AgentName, EventActor, FoldError, HumanName, MessageBody, NewEvent,
    ProposalId, Tag, TaskDescription, TaskTitle, WorkerName, codes,
};
use fold_daemon::push::{
    self, CONNECT_TIMEOUT, Connect, MAX_TARGETS, PushTargets, PushTask, PushToken, QUEUE_LEN,
};
use fold_daemon::services::agents::{AgentError, AgentService, SessionContext};
use fold_daemon::services::events::{BusMessage, EventBuffer, EventBus};
use fold_daemon::services::messages::{MessageService, RecipientView, SendMessage};
use fold_daemon::services::tasks::{CreateTask, TaskService};
use fold_store::testing::TestProject;
use fold_store::{StoreError, projects};
use serde_json::json;
use tempfile::TempDir;
use tokio::io::AsyncReadExt;
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::mpsc;
use tracing_subscriber::fmt::MakeWriter;

const WAIT: Duration = Duration::from_secs(10);
const TOKEN: &str = "0123456789abcdef0123456789abcdef";

/// A stand-in for a Claude Code session's inbox: it accepts each connection, reads to end of file and never writes back. A connection that sends nothing, as the check of a kept socket, delivers nothing.
#[cfg(test)]
struct Inbox {
    path: PathBuf,
    received: mpsc::UnboundedReceiver<String>,
}

#[cfg(test)]
impl Inbox {
    fn bind(path: PathBuf) -> Self {
        let listener = UnixListener::bind(&path).unwrap();
        let (sender, received) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let sender = sender.clone();
                tokio::spawn(async move {
                    let mut bytes = Vec::new();
                    stream.read_to_end(&mut bytes).await.unwrap();
                    if !bytes.is_empty() {
                        let _ = sender.send(String::from_utf8(bytes).unwrap());
                    }
                });
            }
        });
        Self { path, received }
    }

    async fn next(&mut self) -> String {
        tokio::time::timeout(WAIT, self.received.recv())
            .await
            .expect("a post within the wait")
            .unwrap()
    }
}

/// The bytes the session's inbox expects for one notice.
#[cfg(test)]
fn wire(token: &str, text: &str) -> String {
    let content = serde_json::to_string(&format!(
        "<cross-session-message from-name=\"fold\">\n{text}\n</cross-session-message>"
    ))
    .unwrap();
    format!(
        "{{\"type\":\"auth\",\"token\":\"{token}\"}}\n{{\"type\":\"user\",\"priority\":\"next\",\"message\":{{\"role\":\"user\",\"content\":{content}}}}}\n"
    )
}

#[cfg(test)]
fn inbox_text(message: u32) -> String {
    format!("fold: message m-{message} arrived. Call get_inbox.")
}

/// The notice about message `message` that carries `messages`, each its number, sender and body.
#[cfg(test)]
fn carried(message: u32, messages: &[(u32, &str, &str)]) -> String {
    let mut text = format!("fold: message m-{message} arrived.");
    for (number, from, body) in messages {
        text.push_str(&format!(" [m-{number} from {from}] \"{body}\""));
    }
    text
}

#[cfg(test)]
fn name(text: &str) -> AgentName {
    AgentName::parse(text).unwrap()
}

#[cfg(test)]
fn actor(worker: &str) -> Actor {
    let worker = WorkerName::parse(worker).unwrap();
    Actor::Agent(AgentActor {
        agent: worker.agent(),
        worker,
        tags: Vec::new(),
    })
}

#[cfg(test)]
fn refusal(error: AgentError) -> FoldError {
    match error {
        AgentError::Fold(error) => error,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

#[cfg(test)]
async fn register(agents: &AgentService, agent: &str, tags: &[&str]) -> SessionContext {
    let mut ctx = agents.start_session(1).await.unwrap();
    let tags: Vec<Tag> = tags.iter().map(|tag| Tag::parse(tag).unwrap()).collect();
    agents
        .register_agent(&mut ctx, &name(agent), &tags)
        .await
        .unwrap();
    ctx
}

/// Polls an in-memory fact that a background task changes, within the wait.
#[cfg(test)]
async fn until(mut done: impl FnMut() -> bool) {
    tokio::time::timeout(WAIT, async {
        while !done() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the condition within the wait");
}

#[cfg(test)]
struct Fixture {
    project: TestProject,
    dir: TempDir,
    bus: EventBus,
    targets: PushTargets,
    agents: AgentService,
    tasks: TaskService,
    messages: MessageService,
    /// The daemon's folder of kept targets, outside the project folder.
    state: TempDir,
    /// Each connect the push makes, with its outcome.
    connects: tokio::sync::Mutex<mpsc::UnboundedReceiver<(PathBuf, Option<std::io::ErrorKind>)>>,
    _push: PushTask,
}

/// Connects for real and reports each outcome, so a test knows when a post was attempted.
#[cfg(test)]
fn recording(outcomes: mpsc::UnboundedSender<(PathBuf, Option<std::io::ErrorKind>)>) -> Connect {
    Arc::new(move |path: PathBuf| {
        let outcomes = outcomes.clone();
        Box::pin(async move {
            let result = UnixStream::connect(&path).await;
            let _ = outcomes.send((path, result.as_ref().err().map(std::io::Error::kind)));
            result
        })
    })
}

#[cfg(test)]
impl Fixture {
    /// Agents `frontend`, `backend`, `docs` and `lead` (the review lead), and the human `ana`.
    async fn new() -> Self {
        Self::build(false).await
    }

    /// [`Fixture::new`] with the targets kept in a folder of the daemon's own, as the daemon keeps a project's.
    async fn keeping_files() -> Self {
        Self::build(true).await
    }

    async fn build(keep_files: bool) -> Self {
        let project = TestProject::new().await;
        let bus = EventBus::new();
        let clock = Arc::new(project.clock().clone());
        let (outcomes, connects) = mpsc::unbounded_channel();
        let targets = PushTargets::with_connector(recording(outcomes));
        let state = TempDir::new().unwrap();
        if keep_files {
            targets.keep_files_in(state.path().join("push").join("demo"));
        }
        let agents = AgentService::new(project.store().clone(), bus.clone(), clock.clone())
            .with_push_targets(targets.clone());
        let tasks = TaskService::new(project.store().clone(), bus.clone(), clock.clone(), 5);
        let messages = MessageService::new(
            project.store().clone(),
            project.registry().clone(),
            bus.clone(),
            clock,
        );
        for agent in ["frontend", "backend", "docs", "lead"] {
            register(&agents, agent, &[]).await;
        }
        give_role(project.store(), "lead", Role::ReviewLead, None).await;
        let now = project.now();
        let ana = HumanName::parse("ana").unwrap();
        project
            .registry()
            .write(async |tx| projects::insert_human(tx, &ana, now).await)
            .await
            .unwrap();
        let push = push::run(
            project.store().clone(),
            Arc::new(project.clock().clone()),
            &bus,
            targets.clone(),
        );
        Self {
            project,
            dir: TempDir::new().unwrap(),
            state,
            bus,
            targets,
            agents,
            tasks,
            messages,
            connects: tokio::sync::Mutex::new(connects),
            _push: push,
        }
    }

    /// Waits for the next connect to `path` and returns its error kind, if any.
    async fn attempt(&self, path: &Path) -> Option<std::io::ErrorKind> {
        let mut connects = self.connects.lock().await;
        tokio::time::timeout(WAIT, async {
            loop {
                let (to, outcome) = connects.recv().await.unwrap();
                if to == path {
                    return outcome;
                }
            }
        })
        .await
        .expect("a connect within the wait")
    }

    fn path(&self, file: &str) -> PathBuf {
        self.dir.path().join(file)
    }

    async fn inbox(&self, agent: &str, file: &str) -> Inbox {
        let inbox = Inbox::bind(self.path(file));
        self.agents
            .register_push_target(&name(agent), inbox.path.clone(), TOKEN)
            .await
            .unwrap();
        inbox
    }

    async fn send(&self, from: &str, to: &[&str], body: &str) {
        self.messages
            .send(
                &actor(from),
                SendMessage {
                    to: Address::parse_all(to).unwrap(),
                    body: MessageBody::parse(body).unwrap(),
                    task: None,
                    proposal: None,
                    reply_to: None,
                },
            )
            .await
            .unwrap();
    }

    /// Commits an event the way a command does, then publishes it.
    async fn commit(&self, event: NewEvent) {
        let now = self.project.now();
        let mut buffer = EventBuffer::new();
        self.project
            .store()
            .write(async |tx| {
                buffer.append(tx, &event, now).await?;
                Ok::<_, StoreError>(())
            })
            .await
            .unwrap();
        self.bus.publish(buffer);
    }
}

#[tokio::test]
async fn a_committed_message_posts_the_auth_line_then_the_notice() {
    let fixture = Fixture::new().await;
    let mut backend = fixture.inbox("backend", "backend.sock").await;

    fixture
        .send("frontend", &["backend"], "the API is ready")
        .await;

    assert_eq!(
        backend.next().await,
        wire(TOKEN, &carried(1, &[(1, "frontend", "the API is ready")]))
    );
}

#[tokio::test]
async fn a_private_review_wakes_only_for_its_inbox_and_no_pointer_acknowledges_a_message() {
    use crate::common::roles::give_review_claim;
    use fold_core::config::Runtime;
    const ASTRA: &str = "openai-codex/gpt-6.3-astra";
    use fold_store::{agents, messages};

    let mut fx = crate::proposal_tools_support::Fixture::new().await;
    fx.proposal(&actor("frontend"), 1, "pub fn y() {}\n").await;
    fx.proposal(&actor("backend"), 2, "pub fn z() {}\n").await;
    let review = name("review");
    let assigned = "P-1".parse().unwrap();
    let other = "P-2".parse().unwrap();
    let store = &fx.handle.store;
    give_role(store, "review", Role::Reviewer, None).await;
    give_review_claim(store, "review", assigned, fx.handle.clock.now()).await;
    store
        .write(async |tx| {
            let row = agents::find_worker_process(tx.conn(), &review)
                .await?
                .unwrap();
            agents::bind_proposal(tx, row.id, assigned).await?;
            agents::routes::plan(tx, row.id, Runtime::Omp, Some(ASTRA)).await
        })
        .await
        .unwrap();

    let (hidden, visible) = {
        let bus = EventBus::new();
        let targets = PushTargets::new();
        let _push = push::run(
            store.clone(),
            fx.handle.clock.clone(),
            &bus,
            targets.clone(),
        );
        let service = MessageService::new(
            store.clone(),
            fx.state.registry.clone(),
            bus,
            fx.handle.clock.clone(),
        );
        let (sender, mut posted) = mpsc::unbounded_channel();
        targets.register_stdin(
            &review,
            Arc::new(
                move |text: &str, receipt: Option<fold_daemon::push::Receipt>| {
                    // The turn stands for one whose answer is still to come.
                    if let Some(receipt) = receipt {
                        receipt.forget();
                    }
                    sender.send(text.to_owned()).is_ok()
                },
            ),
        );
        let message = |proposal, body: &str| SendMessage {
            to: Address::parse_all(&["review"]).unwrap(),
            body: MessageBody::parse(body).unwrap(),
            task: None,
            proposal: Some(proposal),
            reply_to: None,
        };
        let hidden = service
            .send(&actor("backend"), message(other, "unrelated code"))
            .await
            .unwrap()
            .id;
        let visible = service
            .send(&actor("frontend"), message(assigned, "check export"))
            .await
            .unwrap()
            .id;
        let first = tokio::time::timeout(WAIT, posted.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(first, "fold: A message is waiting. Call get_inbox.");
        // A later generic wake is a barrier for the ordered queue. Neither
        // message's body nor any unrelated event excerpt may reach stdin.
        targets.deliver(
            &[Notice {
                agent: review.clone(),
                text: "unrelated payload".to_owned(),
                next_tool: "get_proposal",
                needs_no_action: false,
            }],
            3,
        );
        let next = tokio::time::timeout(WAIT, posted.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(
            next.contains("get_proposal") && !next.contains("unrelated"),
            "{next}"
        );
        (hidden, visible)
    };

    fx.restart().await;
    let store = &fx.handle.store;
    let owed = messages::owed_to_stopped(store.read(), Some(&review))
        .await
        .unwrap();
    assert_eq!(
        owed.iter().map(|item| item.message).collect::<Vec<_>>(),
        [visible]
    );
    let service = fx.handle.messages(&fx.state.registry);
    let unread = service.inbox(&actor("review")).await.unwrap();
    assert_eq!(
        unread.iter().map(|row| row.id).collect::<Vec<_>>(),
        [visible]
    );
    let acknowledged = service
        .acknowledge(&actor("review"), visible, true)
        .await
        .unwrap();
    assert_eq!(acknowledged, [visible]);
    let thread = service.thread(hidden).await.unwrap();
    let recipient = &thread[0].recipients[0];
    assert_eq!(recipient.pushed_at, None);
    assert_eq!(recipient.delivered_at, None);
    assert_eq!(recipient.acknowledged_at, None);
}

#[tokio::test]
async fn a_message_that_a_private_review_hid_is_owed_once_the_review_ends() {
    use crate::common::roles::give_review_claim;
    use fold_core::config::Runtime;
    use fold_store::agents::{self, ProcessEnd};
    use fold_store::{messages, reviews};

    let fx = crate::proposal_tools_support::Fixture::new().await;
    fx.proposal(&actor("frontend"), 1, "pub fn y() {}\n").await;
    fx.proposal(&actor("backend"), 2, "pub fn z() {}\n").await;
    let review = name("review");
    let assigned = "P-1".parse().unwrap();
    let store = &fx.handle.store;
    let now = fx.handle.clock.now();
    give_role(store, "review", Role::Reviewer, None).await;
    give_review_claim(store, "review", assigned, now).await;
    store
        .write(async |tx| {
            let row = agents::find_worker_process(tx.conn(), &review)
                .await?
                .unwrap();
            agents::bind_proposal(tx, row.id, assigned).await?;
            agents::routes::plan(tx, row.id, Runtime::Omp, Some("openai-codex/gpt-6.3-astra"))
                .await?;
            agents::record_exit(tx, row.id, ProcessEnd::Stopped, Some(0), now).await
        })
        .await
        .unwrap();
    let service = MessageService::new(
        store.clone(),
        fx.state.registry.clone(),
        EventBus::new(),
        fx.handle.clock.clone(),
    );
    let hidden = service
        .send(
            &actor("backend"),
            SendMessage {
                to: Address::parse_all(&["review"]).unwrap(),
                body: MessageBody::parse("unrelated code").unwrap(),
                task: None,
                proposal: Some("P-2".parse().unwrap()),
                reply_to: None,
            },
        )
        .await
        .unwrap()
        .id;
    let owed = async || {
        messages::owed_to_stopped(store.read(), Some(&review))
            .await
            .unwrap()
            .iter()
            .map(|item| item.message)
            .collect::<Vec<_>>()
    };
    assert_eq!(owed().await, []);

    // An integration releases the claim; the message no turn of the reviewer can show then goes on to a lead.
    store
        .write(async |tx| reviews::release_review_claim(tx, assigned, "integrated", now).await)
        .await
        .unwrap();
    assert_eq!(owed().await, [hidden]);
}

#[tokio::test]
async fn a_message_to_every_agent_is_carried_to_each_recipient() {
    let fixture = Fixture::new().await;
    let mut backend = fixture.inbox("backend", "backend.sock").await;
    let mut docs = fixture.inbox("docs", "docs.sock").await;

    fixture.send("lead", &["all"], "freeze main").await;

    let text = carried(1, &[(1, "lead", "freeze main")]);
    assert_eq!(backend.next().await, wire(TOKEN, &text));
    assert_eq!(docs.next().await, wire(TOKEN, &text));
    let times = delivered(
        &fixture,
        fold_core::MessageId::from_number(1).unwrap(),
        |times| times.iter().filter(|(_, at)| at.is_some()).count() == 2,
    )
    .await;
    let reached: Vec<&str> = times
        .iter()
        .filter(|(_, at)| at.is_some())
        .map(|(name, _)| name.as_str())
        .collect();
    assert_eq!(reached, ["backend", "docs"], "{times:?}");
}

#[tokio::test]
async fn an_event_for_another_agent_posts_nothing() {
    let fixture = Fixture::new().await;
    let mut docs = fixture.inbox("docs", "docs.sock").await;

    fixture.send("frontend", &["backend"], "for backend").await;
    fixture.send("frontend", &["docs"], "for docs").await;

    assert_eq!(
        docs.next().await,
        wire(TOKEN, &carried(2, &[(2, "frontend", "for docs")]))
    );
}

#[tokio::test]
async fn the_actors_own_event_posts_nothing() {
    let fixture = Fixture::new().await;
    let mut frontend = fixture.inbox("frontend", "frontend.sock").await;

    fixture
        .send("frontend", &["frontend"], "note to self")
        .await;
    fixture.send("backend", &["frontend"], "from backend").await;

    assert_eq!(
        frontend.next().await,
        wire(TOKEN, &carried(2, &[(2, "backend", "from backend")])),
        "the own message posts no notice and is never carried back"
    );
}

#[tokio::test]
async fn the_proposal_and_task_rules_read_their_context() {
    let fixture = Fixture::new().await;
    let mut lead = fixture.inbox("lead", "lead.sock").await;
    let mut backend = fixture.inbox("backend", "backend.sock").await;
    let p3 = ProposalId::from_number(3).unwrap();

    fixture
        .commit(
            NewEvent::new(
                types::PROPOSAL_OPENED,
                EventActor::parse("frontend").unwrap(),
            )
            .unwrap()
            .proposal(p3),
        )
        .await;
    assert_eq!(
        lead.next().await,
        wire(TOKEN, "fold: P-3 opened. Call start_worker.")
    );

    fixture
        .commit(
            NewEvent::new(
                types::REVIEW_SUBMITTED,
                EventActor::parse("human:ana").unwrap(),
            )
            .unwrap()
            .proposal(p3)
            .data(json!({"verdict": "approve"}))
            .unwrap(),
        )
        .await;
    // Nobody holds the review claim, so the human approval reaches nobody; the sentinel below arrives first.

    crate::common::roles::lead_work_areas(fixture.project.store()).await;
    let task = fixture
        .tasks
        .create_task(
            &actor("backend"),
            CreateTask {
                title: TaskTitle::parse("api").unwrap(),
                description: TaskDescription::new("work"),
                labels: crate::common::roles::work_labels_of("backend"),
            },
        )
        .await
        .unwrap()
        .id;
    fixture
        .tasks
        .claim_task(&actor("backend"), task)
        .await
        .unwrap();
    fixture
        .commit(
            NewEvent::new(types::TASK_STATUS_CHANGED, EventActor::fold())
                .unwrap()
                .task(task)
                .data(json!({"from": "backlog", "to": "todo"}))
                .unwrap(),
        )
        .await;
    // `backend` leads the area of the task, so the new task reached it before its claim.
    assert_eq!(
        backend.next().await,
        wire(
            TOKEN,
            &format!("fold: {task} is ready in your area. Call start_worker.")
        )
    );
    assert_eq!(
        backend.next().await,
        wire(
            TOKEN,
            &format!("fold: {task} is ready. Call create_workspace.")
        )
    );

    fixture
        .commit(
            NewEvent::new(
                types::INTEGRATION_CONFLICTED,
                EventActor::parse("lead").unwrap(),
            )
            .unwrap()
            .proposal(p3),
        )
        .await;
    fixture.send("frontend", &["lead"], "sentinel").await;
    assert_eq!(
        lead.next().await,
        wire(TOKEN, &carried(1, &[(1, "frontend", "sentinel")]))
    );
}

#[tokio::test]
async fn a_refused_connection_drops_the_socket_and_the_notice_silently() {
    let fixture = Fixture::new().await;
    let closed = fixture.path("closed.sock");
    drop(std::os::unix::net::UnixListener::bind(&closed).unwrap());
    let missing = fixture.path("missing.sock");
    for socket in [&closed, &missing] {
        fixture
            .agents
            .register_push_target(&name("backend"), socket.clone(), TOKEN)
            .await
            .unwrap();
    }
    let mut live = fixture.inbox("backend", "live.sock").await;

    fixture.send("frontend", &["backend"], "first").await;

    assert_eq!(
        live.next().await,
        wire(TOKEN, &carried(1, &[(1, "frontend", "first")]))
    );
    let targets = fixture.targets.clone();
    until(|| targets.sockets(&name("backend")) == vec![live.path.clone()]).await;
}

/// The outcome of the first connect to each of `paths` that the push makes from now on.
#[cfg(test)]
async fn first_connects(fixture: &Fixture, paths: &[&Path]) -> Vec<Option<std::io::ErrorKind>> {
    let mut connects = fixture.connects.lock().await;
    let mut outcomes: Vec<Option<Option<std::io::ErrorKind>>> = vec![None; paths.len()];
    tokio::time::timeout(WAIT, async {
        while outcomes.iter().any(Option::is_none) {
            let (to, outcome) = connects.recv().await.unwrap();
            if let Some(index) = paths.iter().position(|path| *path == to)
                && outcomes[index].is_none()
            {
                outcomes[index] = Some(outcome);
            }
        }
    })
    .await
    .expect("a connect to each socket within the wait");
    outcomes.into_iter().flatten().collect()
}

#[tokio::test]
async fn a_notice_another_socket_carried_still_drops_an_ended_sessions_socket() {
    let fixture = Fixture::keeping_files().await;
    let backend = name("backend");
    let mut live = fixture.inbox("backend", "live.sock").await;
    let mut docs = fixture.inbox("docs", "docs.sock").await;
    fixture
        .send("frontend", &["backend", "docs"], "first")
        .await;
    let first = wire(TOKEN, &carried(1, &[(1, "frontend", "first")]));
    assert_eq!(live.next().await, first);
    assert_eq!(docs.next().await, first);
    let m1 = fold_core::MessageId::from_number(1).unwrap();
    delivered(&fixture, m1, |times| {
        times.iter().all(|(_, at)| at.is_some())
    })
    .await;
    while fixture.connects.lock().await.try_recv().is_ok() {}

    // These sockets come after m-1 got through, so a notice about m-1 has nothing left to carry for any of them.
    let blocked = Inbox::bind(fixture.path("blocked.sock"));
    set_mode(&blocked.path, 0o000);
    fixture
        .agents
        .register_push_target(&name("docs"), blocked.path.clone(), TOKEN)
        .await
        .unwrap();
    let closed = fixture.path("closed.sock");
    drop(std::os::unix::net::UnixListener::bind(&closed).unwrap());
    let missing = fixture.path("missing.sock");
    for socket in [&missing, &closed] {
        fixture
            .agents
            .register_push_target(&backend, socket.clone(), TOKEN)
            .await
            .unwrap();
    }
    let file = kept_file(&fixture, "backend");
    assert!(
        std::fs::read_to_string(&file)
            .unwrap()
            .contains("closed.sock")
    );

    fixture
        .commit(
            NewEvent::new(types::MESSAGE_SENT, EventActor::parse("frontend").unwrap())
                .unwrap()
                .message(m1)
                .data(json!({"message": "m-1", "thread": "m-1", "recipients": ["backend", "docs"]}))
                .unwrap(),
        )
        .await;

    assert_eq!(
        first_connects(
            &fixture,
            &[&live.path, &docs.path, &blocked.path, &closed, &missing]
        )
        .await,
        [
            None,
            None,
            Some(std::io::ErrorKind::PermissionDenied),
            Some(std::io::ErrorKind::ConnectionRefused),
            Some(std::io::ErrorKind::NotFound),
        ],
        "every socket of a skipped notice is checked"
    );
    let targets = fixture.targets.clone();
    until(|| targets.sockets(&backend) == vec![live.path.clone()]).await;
    until(|| !file.exists()).await;
    assert_eq!(
        fixture.targets.sockets(&name("docs")),
        [docs.path.clone(), blocked.path.clone()],
        "a check that fails for another reason keeps the socket"
    );
    assert_eq!(fixture.agents.push_reach(&backend), push::PushReach::Socket);

    fixture
        .send("frontend", &["backend", "docs"], "second")
        .await;
    let second = wire(TOKEN, &carried(2, &[(2, "frontend", "second")]));
    assert_eq!(
        live.next().await,
        second,
        "the check of a live socket posts no line"
    );
    assert_eq!(docs.next().await, second);
}

#[tokio::test]
async fn a_failed_post_keeps_the_socket_and_the_next_notice_is_attempted() {
    let fixture = Fixture::new().await;
    let mut backend = fixture.inbox("backend", "backend.sock").await;
    let mut watcher = fixture.inbox("docs", "docs.sock").await;
    set_mode(&backend.path, 0o000);

    fixture
        .send("frontend", &["backend", "docs"], "first")
        .await;
    assert_eq!(
        fixture.attempt(&backend.path).await,
        Some(std::io::ErrorKind::PermissionDenied)
    );
    assert_eq!(
        watcher.next().await,
        wire(TOKEN, &carried(1, &[(1, "frontend", "first")]))
    );
    assert_eq!(
        fixture.targets.sockets(&name("backend")),
        vec![backend.path.clone()]
    );
    set_mode(&backend.path, 0o600);
    let mut bus = fixture.bus.subscribe();

    fixture.send("frontend", &["backend"], "second").await;

    assert_eq!(
        backend.next().await,
        wire(
            TOKEN,
            &carried(2, &[(1, "frontend", "first"), (2, "frontend", "second")])
        ),
        "a message whose notice failed stays undelivered and comes with the next one"
    );
    let times = pushed(
        &fixture,
        fold_core::MessageId::from_number(1).unwrap(),
        |times| times.iter().all(|(_, at)| at.is_some()),
    )
    .await;
    assert_eq!(
        times
            .iter()
            .map(|(name, _)| name.as_str())
            .collect::<Vec<_>>(),
        ["backend", "docs"],
        "the notice that carried m-1 records its push time too"
    );
    let mut told = Vec::new();
    while told.len() < 2 {
        let message = tokio::time::timeout(WAIT, bus.recv())
            .await
            .expect("a message.pushed within the wait")
            .unwrap();
        if let BusMessage::Live(event) = message
            && event.event_type == types::MESSAGE_PUSHED
            && event.data["agent"] == json!("backend")
        {
            told.push((event.data["message"].clone(), event.data["thread"].clone()));
        }
    }
    told.sort_by_key(|(message, _)| message.to_string());
    assert_eq!(
        told,
        [(json!("m-1"), json!("m-1")), (json!("m-2"), json!("m-2"))],
        "one message.pushed for each carried message, so each thread's delivery line refreshes"
    );
}

#[cfg(test)]
fn set_mode(path: &Path, mode: u32) {
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

#[tokio::test]
async fn a_fifth_socket_drops_the_oldest_and_a_repeated_path_keeps_one() {
    let fixture = Fixture::new().await;
    let paths: Vec<PathBuf> = (0..=MAX_TARGETS)
        .map(|n| fixture.path(&format!("{n}.sock")))
        .collect();
    for path in &paths {
        fixture
            .agents
            .register_push_target(&name("backend"), path.clone(), TOKEN)
            .await
            .unwrap();
    }
    assert_eq!(
        fixture.targets.sockets(&name("backend")),
        paths[1..].to_vec()
    );

    fixture
        .agents
        .register_push_target(&name("backend"), paths[2].clone(), TOKEN)
        .await
        .unwrap();
    assert_eq!(
        fixture.targets.sockets(&name("backend")),
        vec![
            paths[1].clone(),
            paths[3].clone(),
            paths[4].clone(),
            paths[2].clone()
        ]
    );
}

#[tokio::test]
async fn the_same_path_twice_keeps_one_target_with_the_newer_token() {
    let fixture = Fixture::new().await;
    let mut backend = fixture.inbox("backend", "backend.sock").await;
    let newer = "fedcba9876543210fedcba9876543210";
    fixture
        .agents
        .register_push_target(&name("backend"), backend.path.clone(), newer)
        .await
        .unwrap();
    assert_eq!(
        fixture.targets.sockets(&name("backend")),
        vec![backend.path.clone()]
    );

    fixture.send("frontend", &["backend"], "once").await;

    assert_eq!(
        backend.next().await,
        wire(newer, &carried(1, &[(1, "frontend", "once")]))
    );
    delivered(
        &fixture,
        fold_core::MessageId::from_number(1).unwrap(),
        |times| times.iter().all(|(_, at)| at.is_some()),
    )
    .await;
    fixture.send("frontend", &["backend"], "twice").await;
    assert_eq!(
        backend.next().await,
        wire(newer, &carried(2, &[(2, "frontend", "twice")])),
        "a carried message is not carried again"
    );
}

#[tokio::test]
async fn ending_the_agents_last_session_clears_its_targets() {
    let fixture = Fixture::new().await;
    let second = register(&fixture.agents, "backend", &[]).await;
    let first_path = fixture.path("one.sock");
    fixture
        .agents
        .register_push_target(&name("backend"), first_path.clone(), TOKEN)
        .await
        .unwrap();
    fixture
        .agents
        .register_push_target(&name("docs"), fixture.path("docs.sock"), TOKEN)
        .await
        .unwrap();
    let sessions = fold_store::agents::open_bound_sessions(fixture.project.store().read())
        .await
        .unwrap();
    let first = sessions
        .iter()
        .find(|session| session.agent.as_str() == "backend" && session.id != second.session_id)
        .unwrap()
        .id;

    fixture
        .agents
        .end_session(&SessionContext {
            session_id: first,
            agent: Some(name("backend")),
            peer: Default::default(),
        })
        .await
        .unwrap();
    assert_eq!(fixture.targets.sockets(&name("backend")), vec![first_path]);

    fixture.agents.end_session(&second).await.unwrap();
    assert!(fixture.targets.sockets(&name("backend")).is_empty());
    assert_eq!(fixture.targets.sockets(&name("docs")).len(), 1);

    fixture.agents.clear_push_targets(&name("docs"));
    assert!(fixture.targets.is_empty());
}

#[tokio::test]
async fn ending_an_older_session_keeps_a_newer_sessions_target() {
    let fixture = Fixture::new().await;
    let older = fixture.path("older.sock");
    fixture
        .agents
        .register_push_target(&name("backend"), older.clone(), TOKEN)
        .await
        .unwrap();
    let session = fold_store::agents::open_bound_sessions(fixture.project.store().read())
        .await
        .unwrap()
        .into_iter()
        .find(|session| session.agent.as_str() == "backend")
        .unwrap()
        .id;
    fixture
        .project
        .clock()
        .advance(Duration::from_secs(1))
        .unwrap();
    let newer = fixture.path("newer.sock");
    fixture
        .agents
        .register_push_target(&name("backend"), newer.clone(), TOKEN)
        .await
        .unwrap();
    fixture
        .agents
        .register_push_target(&name("backend"), older, TOKEN)
        .await
        .unwrap();

    fixture
        .agents
        .end_session(&SessionContext {
            session_id: session,
            agent: Some(name("backend")),
            peer: Default::default(),
        })
        .await
        .unwrap();

    assert_eq!(fixture.targets.sockets(&name("backend")), vec![newer]);
}

#[tokio::test]
async fn registering_the_same_path_again_keeps_its_waiting_notices() {
    let dir = TempDir::new().unwrap();
    let (started, mut connects) = mpsc::unbounded_channel();
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let targets = PushTargets::with_connector(gated(started, Arc::clone(&gate)));
    let mut backend = Inbox::bind(dir.path().join("backend.sock"));
    let now = fold_core::Timestamp::from_millis(0).unwrap();
    targets.register(
        &name("backend"),
        backend.path.clone(),
        PushToken::parse(TOKEN).unwrap(),
        now,
    );
    targets.deliver(&[notice("backend", 1)], 1);
    tokio::time::timeout(WAIT, connects.recv())
        .await
        .unwrap()
        .unwrap();
    targets.deliver(&[notice("backend", 2), notice("backend", 3)], 2);

    let newer = "fedcba9876543210fedcba9876543210";
    targets.register(
        &name("backend"),
        backend.path.clone(),
        PushToken::parse(newer).unwrap(),
        now,
    );
    gate.add_permits(1000);

    let mut received = Vec::new();
    for _ in 0..3 {
        received.push(backend.next().await);
    }
    received.sort();
    let mut expected = vec![
        wire(TOKEN, &inbox_text(1)),
        wire(newer, &inbox_text(2)),
        wire(newer, &inbox_text(3)),
    ];
    expected.sort();
    assert_eq!(received, expected);
    assert_eq!(
        targets.sockets(&name("backend")),
        vec![backend.path.clone()]
    );
}

#[tokio::test]
async fn the_daemon_stopping_clears_every_target() {
    let fixture = Fixture::new().await;
    for agent in ["backend", "docs"] {
        fixture
            .agents
            .register_push_target(&name(agent), fixture.path(&format!("{agent}.sock")), TOKEN)
            .await
            .unwrap();
    }

    fixture.agents.close_sessions_at_shutdown().await.unwrap();

    assert!(fixture.targets.is_empty());
}

#[tokio::test]
async fn an_invalid_target_or_an_unknown_agent_is_refused() {
    let fixture = Fixture::new().await;
    let socket = fixture.path("backend.sock");
    let cases = [
        ("backend", PathBuf::from("relative.sock"), TOKEN.to_owned()),
        ("backend", socket.clone(), String::new()),
        ("backend", socket.clone(), "a".repeat(513)),
    ];
    for (agent, path, token) in cases {
        let error = fixture
            .agents
            .register_push_target(&name(agent), path, &token)
            .await
            .unwrap_err();
        assert_eq!(refusal(error).code(), codes::INVALID_PUSH_TARGET);
    }
    fixture
        .agents
        .register_push_target(&name("backend"), socket.clone(), &"a".repeat(512))
        .await
        .unwrap();

    let error = fixture
        .agents
        .register_push_target(&name("nobody"), socket, TOKEN)
        .await
        .unwrap_err();
    assert_eq!(refusal(error).code(), codes::AGENT_NOT_REGISTERED);
    assert!(fixture.targets.sockets(&name("nobody")).is_empty());
}

/// A connector that never opens the `hung` path and reports when each connect starts.
#[cfg(test)]
fn hanging(started: mpsc::UnboundedSender<(PathBuf, tokio::time::Instant)>) -> Connect {
    Arc::new(move |path: PathBuf| {
        let started = started.clone();
        Box::pin(async move {
            let _ = started.send((path.clone(), tokio::time::Instant::now()));
            if path.ends_with("hung.sock") {
                std::future::pending::<()>().await;
            }
            UnixStream::connect(path).await
        })
    })
}

#[cfg(test)]
fn notice(agent: &str, message: u32) -> Notice {
    Notice {
        agent: name(agent),
        text: inbox_text(message),
        next_tool: "get_inbox",
        needs_no_action: false,
    }
}

#[tokio::test(start_paused = true)]
async fn a_hung_socket_does_not_delay_another_target() {
    let dir = TempDir::new().unwrap();
    let (started, mut connects) = mpsc::unbounded_channel();
    let targets = PushTargets::with_connector(hanging(started));
    let token = PushToken::parse(TOKEN).unwrap();
    let now = fold_core::Timestamp::from_millis(0).unwrap();
    targets.register(
        &name("backend"),
        dir.path().join("hung.sock"),
        token.clone(),
        now,
    );
    let mut docs = Inbox::bind(dir.path().join("docs.sock"));
    targets.register(&name("docs"), docs.path.clone(), token, now);
    let start = tokio::time::Instant::now();

    targets.deliver(&[notice("backend", 1), notice("docs", 1)], 1);

    assert_eq!(docs.next().await, wire(TOKEN, &inbox_text(1)));
    assert!(start.elapsed() < CONNECT_TIMEOUT);

    targets.deliver(&[notice("backend", 2)], 2);
    let mut hung = Vec::new();
    while hung.len() < 2 {
        let (path, at) = connects.recv().await.unwrap();
        if path.ends_with("hung.sock") {
            hung.push(at);
        }
    }
    let waited = hung[1] - hung[0];
    assert!(waited >= CONNECT_TIMEOUT && waited < CONNECT_TIMEOUT + Duration::from_millis(10));
    assert_eq!(targets.sockets(&name("backend")).len(), 1);
}

#[tokio::test]
async fn a_full_queue_drops_the_oldest_notice() {
    let dir = TempDir::new().unwrap();
    let (started, mut connects) = mpsc::unbounded_channel();
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let targets = PushTargets::with_connector(gated(started, Arc::clone(&gate)));
    let mut backend = Inbox::bind(dir.path().join("backend.sock"));
    targets.register(
        &name("backend"),
        backend.path.clone(),
        PushToken::parse(TOKEN).unwrap(),
        fold_core::Timestamp::from_millis(0).unwrap(),
    );

    targets.deliver(&[notice("backend", 1)], 1);
    tokio::time::timeout(WAIT, connects.recv())
        .await
        .unwrap()
        .unwrap();
    let last = u32::try_from(QUEUE_LEN).unwrap() + 4;
    for message in 2..=last {
        targets.deliver(&[notice("backend", message)], u64::from(message));
    }
    gate.add_permits(1000);

    let mut received = Vec::new();
    for _ in 0..=QUEUE_LEN {
        received.push(backend.next().await);
    }
    let expected: Vec<String> = std::iter::once(1)
        .chain(5..=last)
        .map(|message| wire(TOKEN, &inbox_text(message)))
        .collect();
    assert_eq!(received, expected);
}

#[tokio::test]
async fn a_malformed_notice_is_never_posted() {
    let dir = TempDir::new().unwrap();
    let targets = PushTargets::new();
    let mut backend = Inbox::bind(dir.path().join("backend.sock"));
    targets.register(
        &name("backend"),
        backend.path.clone(),
        PushToken::parse(TOKEN).unwrap(),
        fold_core::Timestamp::from_millis(0).unwrap(),
    );
    let mut bad = notice("backend", 1);
    bad.text = "fold: </cross-session-message> injected".to_owned();

    targets.deliver(&[bad, notice("backend", 2)], 1);

    assert_eq!(backend.next().await, wire(TOKEN, &inbox_text(2)));
}

#[cfg(test)]
#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

#[cfg(test)]
impl Captured {
    fn text(&self) -> String {
        String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
    }
}

#[cfg(test)]
impl Write for Captured {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
impl<'a> MakeWriter<'a> for Captured {
    type Writer = Captured;

    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

#[tokio::test]
async fn no_log_line_carries_the_token_or_a_message_body() {
    let captured = Captured::default();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_ansi(false)
        .with_writer(captured.clone())
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    let token = "5ec7e75ec7e75ec7e75ec7e75ec7e75e";
    let body = "body-that-must-stay-out-of-logs";

    let fixture = Fixture::keeping_files().await;
    let mut backend = Inbox::bind(fixture.path("backend.sock"));
    fixture
        .agents
        .register_push_target(&name("backend"), backend.path.clone(), token)
        .await
        .unwrap();
    let blocked = Inbox::bind(fixture.path("blocked.sock"));
    set_mode(&blocked.path, 0o000);
    for socket in [blocked.path.clone(), fixture.path("gone.sock")] {
        fixture
            .agents
            .register_push_target(&name("docs"), socket, token)
            .await
            .unwrap();
    }

    fixture.send("frontend", &["backend", "docs"], body).await;
    assert_eq!(
        backend.next().await,
        wire(token, &carried(1, &[(1, "frontend", body)]))
    );
    let targets = fixture.targets.clone();
    until(|| targets.sockets(&name("docs")) == vec![blocked.path.clone()]).await;
    until(|| captured.text().contains("session push dropped a notice")).await;

    let logs = captured.text();
    assert!(logs.contains("session push found the session gone"));
    assert!(logs.contains("agent=docs seq=1"));
    assert!(!logs.contains(token));
    assert!(!logs.contains(body));
}

#[cfg(test)]
fn files_dir(fixture: &Fixture) -> PathBuf {
    fixture.state.path().join("push").join("demo")
}

#[cfg(test)]
fn kept_file(fixture: &Fixture, agent: &str) -> PathBuf {
    files_dir(fixture).join(format!("{agent}.json"))
}

#[cfg(test)]
fn mode_of(path: &Path) -> u32 {
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[tokio::test]
async fn a_session_that_started_before_its_agent_existed_gets_notices_once_the_adapter_registers_it()
 {
    let fixture = Fixture::keeping_files().await;
    let newcomer = name("newcomer");
    let mut inbox = Inbox::bind(fixture.path("newcomer.sock"));
    let context = fixture
        .agents
        .session_start(
            "demo",
            &newcomer,
            &fixture.tasks,
            Some((inbox.path.clone(), TOKEN)),
        )
        .await
        .unwrap()
        .context;
    assert!(
        context.contains("not registered in this project yet"),
        "{context}"
    );
    assert!(fixture.targets.sockets(&newcomer).is_empty());
    assert_eq!(
        fixture.agents.push_reach(&newcomer),
        push::PushReach::Unreachable
    );
    // The inbox of an agent the project does not know waits in memory only.
    let file = kept_file(&fixture, "newcomer");
    assert!(!file.exists());
    assert!(!fixture.project.paths().fold_dir().join("push").exists());

    // The adapter connects a moment after the session started, as a handshake does.
    let mut ctx = fixture.agents.start_session(7).await.unwrap();
    fixture
        .project
        .clock()
        .advance(Duration::from_secs(3))
        .unwrap();
    fixture
        .agents
        .register_agent(&mut ctx, &newcomer, &[])
        .await
        .unwrap();
    assert_eq!(fixture.targets.sockets(&newcomer), [inbox.path.clone()]);
    assert_eq!(
        fixture.agents.push_reach(&newcomer),
        push::PushReach::Socket
    );
    assert_eq!(mode_of(&file), 0o600);
    assert_eq!(mode_of(&files_dir(&fixture)), 0o700);
    fixture.send("backend", &["newcomer"], "welcome").await;
    assert_eq!(
        inbox.next().await,
        wire(TOKEN, &carried(1, &[(1, "backend", "welcome")]))
    );

    // The target counts from the session's start, so the end of that session drops it and its file.
    fixture.agents.end_session(&ctx).await.unwrap();
    assert!(fixture.targets.sockets(&newcomer).is_empty());
    assert!(!file.exists());
    let mut again = fixture.agents.start_session(8).await.unwrap();
    fixture
        .agents
        .register_agent(&mut again, &newcomer, &[])
        .await
        .unwrap();
    assert!(fixture.targets.sockets(&newcomer).is_empty());
}

#[tokio::test]
async fn a_restart_restores_the_kept_inbox_and_a_gone_socket_drops_its_file() {
    let fixture = Fixture::keeping_files().await;
    let backend = name("backend");
    let mut inbox = fixture.inbox("backend", "backend.sock").await;
    let file = kept_file(&fixture, "backend");
    assert!(!std::fs::read_to_string(&file).unwrap().is_empty());
    assert!(!fixture.project.paths().fold_dir().join("push").exists());

    // A restarted daemon has no target in memory until the project's open restores the kept ones.
    fixture.agents.close_orphan_sessions().await.unwrap();
    assert!(fixture.targets.sockets(&backend).is_empty());
    assert!(file.exists(), "a daemon stop leaves the kept file");
    assert_eq!(fixture.agents.restore_push_targets().await.unwrap(), 1);
    assert_eq!(fixture.agents.restore_push_targets().await.unwrap(), 0);
    fixture
        .send("frontend", &["backend"], "after the restart")
        .await;
    assert_eq!(
        inbox.next().await,
        wire(TOKEN, &carried(1, &[(1, "frontend", "after the restart")]))
    );
    assert_eq!(fixture.attempt(&inbox.path).await, None);

    // The session ends: its socket goes, and the first post that finds it gone drops the target and the file.
    std::fs::remove_file(&inbox.path).unwrap();
    fixture
        .send("frontend", &["backend"], "nobody listens")
        .await;
    assert_eq!(
        fixture.attempt(&inbox.path).await,
        Some(std::io::ErrorKind::NotFound)
    );
    let targets = fixture.targets.clone();
    until(|| targets.sockets(&backend).is_empty()).await;
    until(|| !file.exists()).await;
    assert_eq!(fixture.agents.restore_push_targets().await.unwrap(), 0);
    assert_eq!(
        fixture.agents.push_reach(&backend),
        push::PushReach::Unreachable
    );
}

#[tokio::test]
async fn a_kept_file_whose_socket_is_gone_is_removed_and_a_newer_session_keeps_its_own() {
    let fixture = Fixture::keeping_files().await;
    let docs = name("docs");
    let old = fixture.path("old.sock");
    fixture
        .agents
        .register_push_target(&docs, old.clone(), TOKEN)
        .await
        .unwrap();
    fixture.agents.clear_push_targets(&docs);
    assert!(
        !fixture
            .agents
            .restore_push_target(&docs, fixture.project.now())
            .await
    );
    assert!(!kept_file(&fixture, "docs").exists());

    // A socket file that nobody listens on any more, as a session that stopped without removing it leaves.
    let dead = fixture.path("dead.sock");
    drop(std::os::unix::net::UnixListener::bind(&dead).unwrap());
    fixture
        .agents
        .register_push_target(&docs, dead.clone(), TOKEN)
        .await
        .unwrap();
    fixture.agents.clear_push_targets(&docs);
    assert!(
        !fixture
            .agents
            .restore_push_target(&docs, fixture.project.now())
            .await
    );
    assert!(!kept_file(&fixture, "docs").exists());

    let newer = Inbox::bind(fixture.path("newer.sock"));
    fixture
        .agents
        .register_push_target(&docs, newer.path.clone(), TOKEN)
        .await
        .unwrap();
    fixture.agents.clear_push_targets(&docs);
    assert!(
        fixture
            .agents
            .restore_push_target(&docs, fixture.project.now())
            .await
    );
    assert_eq!(
        fixture.targets.sockets(&docs),
        std::slice::from_ref(&newer.path)
    );
}

#[tokio::test]
async fn the_kept_files_stay_private_and_a_cut_short_write_leaves_nothing() {
    let fixture = Fixture::keeping_files().await;
    let dir = files_dir(&fixture);
    std::fs::create_dir_all(&dir).unwrap();
    set_mode(&dir, 0o755);
    // The temporary names of the shared private write and of an older daemon's write.
    let stale = [
        dir.join(".save-backend.json-1-0.tmp"),
        dir.join(".backend.1.0.tmp"),
    ];
    for file in &stale {
        std::fs::write(file, "{}").unwrap();
    }
    assert_eq!(fixture.agents.restore_push_targets().await.unwrap(), 0);
    assert!(stale.iter().all(|file| !file.exists()));

    let _backend = fixture.inbox("backend", "backend.sock").await;
    assert_eq!(mode_of(&dir), 0o700);
    assert_eq!(mode_of(&kept_file(&fixture, "backend")), 0o600);

    // A symlink in place of an agent's file is never followed.
    let elsewhere = fixture.path("elsewhere.json");
    std::fs::copy(kept_file(&fixture, "backend"), &elsewhere).unwrap();
    std::os::unix::fs::symlink(&elsewhere, kept_file(&fixture, "docs")).unwrap();
    assert!(
        !fixture
            .agents
            .restore_push_target(&name("docs"), fixture.project.now())
            .await
    );
    assert!(fixture.targets.sockets(&name("docs")).is_empty());

    // A symlink in place of the folder is refused, so no token is written through it.
    let other = TempDir::new().unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
    std::os::unix::fs::symlink(other.path(), &dir).unwrap();
    let _lead = fixture.inbox("lead", "lead.sock").await;
    assert_eq!(std::fs::read_dir(other.path()).unwrap().count(), 0);
}

#[tokio::test]
async fn a_worker_cannot_hold_an_inbox_for_another_agent_and_project_files_are_never_read() {
    let fixture = Fixture::keeping_files().await;
    let backend = name("backend");
    let planted = Inbox::bind(fixture.path("planted.sock"));
    let worker = SessionContext {
        session_id: 0,
        agent: None,
        peer: fold_core::policy::SessionPeer::Worker(name("frontend")),
    };
    fixture
        .agents
        .keep_session_inbox(&worker, &backend, planted.path.clone(), TOKEN)
        .unwrap();
    let project_file = fixture.project.paths().fold_dir().join("push");
    std::fs::create_dir_all(&project_file).unwrap();
    std::fs::write(
        project_file.join("backend.json"),
        json!({"socket": planted.path, "token": TOKEN}).to_string(),
    )
    .unwrap();

    let mut ctx = fixture.agents.start_session(9).await.unwrap();
    fixture
        .agents
        .register_agent(&mut ctx, &backend, &[])
        .await
        .unwrap();
    assert_eq!(fixture.agents.restore_push_targets().await.unwrap(), 0);
    assert!(fixture.targets.sockets(&backend).is_empty());
    assert_eq!(
        fixture.agents.push_reach(&backend),
        push::PushReach::Unreachable
    );
}

#[tokio::test]
async fn a_restored_socket_counts_from_the_newest_session_that_registered_it() {
    let fixture = Fixture::keeping_files().await;
    let backend = name("backend");
    let _inbox = fixture.inbox("backend", "backend.sock").await;
    let hooked = fixture.project.now();
    fixture
        .project
        .clock()
        .advance(Duration::from_secs(5))
        .unwrap();
    let later = fixture.project.now();
    assert!(!fixture.agents.restore_push_target(&backend, later).await);
    fixture.targets.clear_registered_by(&backend, hooked).await;
    assert_eq!(fixture.targets.sockets(&backend).len(), 1);
    fixture.targets.clear_registered_by(&backend, later).await;
    assert!(fixture.targets.sockets(&backend).is_empty());
    assert!(!kept_file(&fixture, "backend").exists());
}

#[tokio::test]
async fn the_agents_and_their_messages_show_who_a_notice_can_reach() {
    let fixture = Fixture::keeping_files().await;
    let _backend = fixture.inbox("backend", "backend.sock").await;
    let gone = register(&fixture.agents, "gone", &[]).await;
    fixture.agents.end_session(&gone).await.unwrap();
    let blocked = Inbox::bind(fixture.path("blocked.sock"));
    set_mode(&blocked.path, 0o000);
    fixture
        .agents
        .register_push_target(&name("lead"), blocked.path.clone(), TOKEN)
        .await
        .unwrap();
    let messages = MessageService::new(
        fixture.project.store().clone(),
        fixture.project.registry().clone(),
        fixture.bus.clone(),
        Arc::new(fixture.project.clock().clone()),
    )
    .with_push_targets(fixture.targets.clone());
    let sent = messages
        .send(
            &actor("frontend"),
            SendMessage {
                to: Address::parse_all(&["backend", "docs", "lead", "gone", "human:ana"]).unwrap(),
                body: MessageBody::parse("who hears this").unwrap(),
                task: None,
                proposal: None,
                reply_to: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(
        fixture.attempt(&blocked.path).await,
        Some(std::io::ErrorKind::PermissionDenied)
    );
    let agents = fixture.agents.clone();
    until(|| agents.push_reach(&name("lead")) == push::PushReach::Failing).await;

    let thread = messages.thread_view(sent.id, None).await.unwrap();
    let reach: Vec<(String, Option<bool>)> = thread.messages[0]
        .recipients
        .iter()
        .map(|recipient| (recipient.name.to_string(), recipient.reachable))
        .collect();
    assert_eq!(
        reach,
        [
            ("backend".to_owned(), Some(true)),
            ("docs".to_owned(), Some(false)),
            ("lead".to_owned(), Some(false)),
            ("gone".to_owned(), None),
            ("human:ana".to_owned(), None),
        ]
    );
    let overview = fixture
        .agents
        .overview(&fold_daemon::services::agents::OverviewFilter::default())
        .await
        .unwrap();
    let pushes: Vec<(String, push::PushReach)> = overview
        .into_iter()
        .map(|agent| (agent.name.to_string(), agent.push))
        .collect();
    assert_eq!(
        pushes,
        [
            ("frontend".to_owned(), push::PushReach::Unreachable),
            ("backend".to_owned(), push::PushReach::Socket),
            ("docs".to_owned(), push::PushReach::Unreachable),
            ("lead".to_owned(), push::PushReach::Failing),
            ("gone".to_owned(), push::PushReach::Unreachable),
        ]
    );
}

/// Each recipient's `pushed_at` in the thread of `message`, read until `done` holds them.
#[cfg(test)]
async fn pushed(
    fixture: &Fixture,
    message: fold_core::MessageId,
    done: impl Fn(&[(String, Option<i64>)]) -> bool,
) -> Vec<(String, Option<i64>)> {
    recipient_times(fixture, message, |r| r.pushed_at, done).await
}

/// [`pushed`] for the delivery times.
#[cfg(test)]
async fn delivered(
    fixture: &Fixture,
    message: fold_core::MessageId,
    done: impl Fn(&[(String, Option<i64>)]) -> bool,
) -> Vec<(String, Option<i64>)> {
    recipient_times(fixture, message, |r| r.delivered_at, done).await
}

#[cfg(test)]
async fn recipient_times(
    fixture: &Fixture,
    message: fold_core::MessageId,
    time: impl Fn(&RecipientView) -> Option<fold_core::Timestamp>,
    done: impl Fn(&[(String, Option<i64>)]) -> bool,
) -> Vec<(String, Option<i64>)> {
    tokio::time::timeout(WAIT, async {
        loop {
            let thread = fixture.messages.thread_view(message, None).await.unwrap();
            let times: Vec<(String, Option<i64>)> = thread
                .messages
                .iter()
                .find(|m| m.id == message)
                .unwrap()
                .recipients
                .iter()
                .map(|r| (r.name.to_string(), time(r).map(|at| at.as_millis())))
                .collect();
            if done(&times) {
                return times;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the push times within the wait")
}

#[tokio::test]
async fn a_notice_that_gets_through_records_its_push_time_on_the_agents_rows() {
    let fixture = Fixture::new().await;
    let mut backend = fixture.inbox("backend", "backend.sock").await;
    let blocked = Inbox::bind(fixture.path("blocked.sock"));
    set_mode(&blocked.path, 0o000);
    fixture
        .agents
        .register_push_target(&name("lead"), blocked.path.clone(), TOKEN)
        .await
        .unwrap();
    let posted = Arc::new(Mutex::new(Vec::<String>::new()));
    let sink = Arc::clone(&posted);
    fixture.targets.register_stdin(
        &name("docs"),
        Arc::new(
            move |text: &str, receipt: Option<fold_daemon::push::Receipt>| {
                // The turn stands for one whose answer is still to come.
                if let Some(receipt) = receipt {
                    receipt.forget();
                }
                sink.lock().unwrap().push(text.to_owned());
                true
            },
        ),
    );
    fixture.targets.register_stdin(
        &name("frontend"),
        Arc::new(|_: &str, _: Option<fold_daemon::push::Receipt>| false),
    );
    let mut bus = fixture.bus.subscribe();
    let sent = fixture
        .messages
        .send(
            &Actor::human(HumanName::parse("ana").unwrap()),
            SendMessage {
                to: Address::parse_all(&["backend", "docs", "lead", "frontend"]).unwrap(),
                body: MessageBody::parse("who hears this").unwrap(),
                task: None,
                proposal: None,
                reply_to: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(
        backend.next().await,
        wire(TOKEN, &carried(1, &[(1, "human:ana", "who hears this")]))
    );
    let mut told = Vec::new();
    while told.len() < 2 {
        let message = tokio::time::timeout(WAIT, bus.recv())
            .await
            .expect("a message.pushed within the wait")
            .unwrap();
        let BusMessage::Live(event) = message else {
            continue;
        };
        assert_eq!(event.event_type, types::MESSAGE_PUSHED);
        assert_eq!(event.data["message"], json!(sent.id.to_string()));
        assert_eq!(event.data["thread"], json!(sent.thread.to_string()));
        let agent = event.data["agent"].as_str().unwrap().to_owned();
        let thread = fixture.messages.thread_view(sent.id, None).await.unwrap();
        let row = thread.messages[0]
            .recipients
            .iter()
            .find(|r| r.name.to_string() == agent)
            .unwrap();
        assert!(
            row.pushed_at.is_some(),
            "{agent} is committed before the frame"
        );
        told.push(agent);
    }
    told.sort();
    assert_eq!(
        told,
        ["backend", "docs"],
        "one frame per agent that took the notice"
    );
    let now = fixture.project.now().as_millis();
    let times = pushed(&fixture, sent.id, |times| {
        times.iter().filter(|(_, at)| at.is_some()).count() == 2
    })
    .await;
    assert_eq!(
        times,
        [
            ("backend".to_owned(), Some(now)),
            ("docs".to_owned(), Some(now)),
            ("lead".to_owned(), None),
            ("frontend".to_owned(), None),
        ],
        "a socket post and a worker's stdin record it; a failed post and a gone process do not"
    );
    assert_eq!(posted.lock().unwrap().len(), 1);
    let times = delivered(&fixture, sent.id, |times| {
        times.iter().filter(|(_, at)| at.is_some()).count() == 2
    })
    .await;
    assert_eq!(
        times,
        [
            ("backend".to_owned(), Some(now)),
            ("docs".to_owned(), Some(now)),
            ("lead".to_owned(), None),
            ("frontend".to_owned(), None),
        ],
        "a carried message counts as delivered only where its notice got through"
    );
}

#[cfg(test)]
const RESUMED: &str = "the agents are resumed: the paused workers run again. Call list_workers.";

#[cfg(test)]
fn resumed() -> NewEvent {
    NewEvent::new(
        types::PROJECT_RESUMED,
        EventActor::parse("human:ana").unwrap(),
    )
    .unwrap()
}

#[cfg(test)]
fn digest_of(count: usize) -> String {
    let items = vec![RESUMED; count].join(" | ");
    format!("fold digest, no action needed ({count}): {items}")
}

#[tokio::test]
async fn five_notices_that_need_no_action_give_the_main_agent_one_push_after_the_wait() {
    let fixture = Fixture::new().await;
    register(&fixture.agents, "main", &["main"]).await;
    let mut main = fixture.inbox("main", "main.sock").await;
    for _ in 0..5 {
        fixture.commit(resumed()).await;
        fixture
            .project
            .clock()
            .advance(Duration::from_secs(10))
            .unwrap();
    }
    until(|| fixture.targets.waiting_in_digest(&name("main")) == 5).await;
    assert_eq!(
        fixture.targets.send_due_digests(fixture.project.now()),
        0,
        "the digest waits fifteen minutes from its oldest notice"
    );
    fixture
        .project
        .clock()
        .advance(Duration::from_millis(
            u64::try_from(push::DIGEST_WAIT_MS).unwrap(),
        ))
        .unwrap();
    fixture.targets.send_due_digests(fixture.project.now());
    assert_eq!(main.next().await, wire(TOKEN, &digest_of(5)));
    assert_eq!(fixture.targets.waiting_in_digest(&name("main")), 0);
}

#[tokio::test]
async fn a_notice_that_needs_action_takes_the_digest_so_far_in_the_same_post() {
    let fixture = Fixture::new().await;
    register(&fixture.agents, "main", &["main"]).await;
    let mut main = fixture.inbox("main", "main.sock").await;
    let mut lead = fixture.inbox("lead", "lead.sock").await;
    fixture.commit(resumed()).await;
    fixture.commit(resumed()).await;
    until(|| fixture.targets.waiting_in_digest(&name("main")) == 2).await;
    fixture
        .send("frontend", &["main"], "the API is ready")
        .await;
    let post = main.next().await;
    let message = carried(1, &[(1, "frontend", "the API is ready")]);
    assert_eq!(post, wire(TOKEN, &format!("{message} {}", digest_of(2))));
    assert_eq!(fixture.targets.waiting_in_digest(&name("main")), 0);
    fixture.send("frontend", &["lead"], "a second note").await;
    assert_eq!(
        lead.next().await,
        wire(TOKEN, &carried(2, &[(2, "frontend", "a second note")])),
        "an agent that is not a main agent keeps getting each notice at once, with no digest"
    );
}

#[test]
fn only_notices_that_say_no_action_is_needed_wait_in_the_digest() {
    let event = |kind| fold_core::Event {
        seq: 1,
        event_type: kind,
        actor: EventActor::parse("human:ana").unwrap(),
        task: None,
        proposal: None,
        workspace: None,
        revision: None,
        data: json!({}),
        created_at: fold_core::Timestamp::from_millis(0).unwrap(),
    };
    let notice = |text: &str, next_tool| Notice {
        agent: name("main"),
        text: text.to_owned(),
        next_tool,
        needs_no_action: false,
    };
    let settled = Notice {
        needs_no_action: true,
        ..notice(
            "fold: human:ana marked m-30 answered. Call get_thread.",
            "get_thread",
        )
    };
    assert!(fold_core::push::needs_no_action(
        &event(types::MESSAGE_ASK_CLOSED),
        &settled
    ));
    assert!(fold_core::push::needs_no_action(
        &event(types::PROJECT_RESUMED),
        &notice(RESUMED, "list_workers")
    ));
    assert!(!fold_core::push::needs_no_action(
        &event(types::INTEGRATION_SUCCEEDED),
        &notice("fold: P-3 integrated as r9. Call get_inbox.", "get_inbox")
    ));
    assert!(!fold_core::push::needs_no_action(
        &event(types::REQUEST_APPROVED),
        &notice(
            "fold: RQ-4 approved as T-9. Call get_ready_tasks.",
            "get_ready_tasks"
        )
    ));
    assert!(!fold_core::push::needs_no_action(
        &event(types::MESSAGE_SENT),
        &notice("fold: message m-3 arrived. Call get_inbox.", "get_inbox")
    ));
    assert!(!fold_core::push::needs_no_action(
        &event(types::TASK_STATUS_CHANGED),
        &notice(
            "fold: T-4 is ready and has no area. Call update_task.",
            "update_task"
        )
    ));
}

#[tokio::test]
async fn a_long_digest_names_its_first_notices_and_counts_the_rest() {
    let fixture = Fixture::new().await;
    register(&fixture.agents, "main", &["main"]).await;
    let mut main = fixture.inbox("main", "main.sock").await;
    let count = push::DIGEST_ITEMS + 2;
    for _ in 0..count {
        fixture.commit(resumed()).await;
    }
    until(|| fixture.targets.waiting_in_digest(&name("main")) == count).await;
    fixture.send("frontend", &["main"], "done").await;
    let items = vec![RESUMED; push::DIGEST_ITEMS].join(" | ");
    let message = carried(1, &[(1, "frontend", "done")]);
    assert_eq!(
        main.next().await,
        wire(
            TOKEN,
            &format!("{message} fold digest, no action needed ({count}): {items} | and 2 more")
        )
    );
}
