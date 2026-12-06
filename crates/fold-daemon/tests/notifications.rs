#![cfg(test)]

use crate::common::gated;
use crate::common::intents::Covering as _;
use crate::common::roles::{give_batch, give_main_tag, give_review_claim, give_role};
use crate::reviews_support;
use fold_core::roles::Role;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use crate::reviews_support::{Fixture, LIB, README, agent, by, human, p, t};
use fold_core::object::ObjectKind;
use fold_core::push::Notice;
use fold_core::reviews::Verdict;
use fold_core::tree::{EntryKind, FlatEntry, FlatTree};
use fold_core::{
    Actor, Address, AgentName, MessageBody, RevisionId, TaskDescription, TaskId, TaskTitle,
};
use fold_daemon::push::{self, PushTargets, PushTask, PushToken};
use fold_daemon::services::messages::{MessageService, SendMessage};
use fold_daemon::services::reviews::{IntegrationOutcome, PullIntegration, PullOutcome};
use fold_daemon::services::tasks::CreateTask;
use fold_store::workspaces;
use fold_vcs::objects::ObjectStore;
use fold_vcs::revision_store::write_initial_tree;
use tempfile::TempDir;
use tokio::io::AsyncReadExt;
use tokio::net::UnixListener;
use tokio::sync::mpsc;

const WAIT: Duration = Duration::from_secs(10);
const TOKEN: &str = "0123456789abcdef0123456789abcdef";

/// A stand-in for a Claude Code session's inbox that hands back the notice text of each post.
struct Inbox {
    received: mpsc::UnboundedReceiver<String>,
}

impl Inbox {
    fn bind(path: &Path) -> Self {
        let listener = UnixListener::bind(path).unwrap();
        let (sender, received) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let sender = sender.clone();
                tokio::spawn(async move {
                    let mut bytes = Vec::new();
                    stream.read_to_end(&mut bytes).await.unwrap();
                    let _ = sender.send(notice_text(&String::from_utf8(bytes).unwrap()));
                });
            }
        });
        Self { received }
    }

    async fn next(&mut self) -> String {
        tokio::time::timeout(WAIT, self.received.recv())
            .await
            .expect("a post within the wait")
            .unwrap()
    }
}

/// The notice line of a post, out of its envelope.
fn notice_text(post: &str) -> String {
    let line = post.lines().nth(1).unwrap();
    let value: serde_json::Value = serde_json::from_str(line).unwrap();
    let content = value["message"]["content"].as_str().unwrap();
    content.lines().nth(1).unwrap().to_owned()
}

fn name(text: &str) -> AgentName {
    AgentName::parse(text).unwrap()
}

fn r(number: u32) -> RevisionId {
    RevisionId::from_number(number).unwrap()
}

async fn until(mut done: impl FnMut() -> bool) {
    tokio::time::timeout(WAIT, async {
        while !done() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the condition within the wait");
}

/// The review fixture with the project's push delivery running. `review` is the review lead.
struct Notified {
    fx: Fixture,
    targets: PushTargets,
    sockets: TempDir,
    _push: PushTask,
}

impl Notified {
    async fn new() -> Self {
        Self::on(PushTargets::new()).await
    }

    /// [`Notified::new`] that posts through `targets`, such as targets with a gated connector.
    async fn on(targets: PushTargets) -> Self {
        let fx = Fixture::new().await;
        let push = push::run(
            fx.project.store().clone(),
            Arc::new(fx.project.clock().clone()),
            &fx.bus,
            targets.clone(),
        );
        let notified = Self {
            fx,
            targets,
            sockets: TempDir::new().unwrap(),
            _push: push,
        };
        notified.lead("review").await;
        notified
    }

    /// Makes `agent` a review lead, as if fold had started it as one.
    async fn lead(&self, agent: &str) {
        give_role(self.fx.project.store(), agent, Role::ReviewLead, None).await;
    }

    /// Gives `agent` the review claim of `P-1` as a stored row, whatever its role, so a test can make the review lead hold one.
    async fn give_claim(&self, agent: &str) {
        give_review_claim(self.fx.project.store(), agent, p(1), self.fx.project.now()).await;
    }

    async fn actor(&self, agent: &reviews_support::Agent) -> Actor {
        self.fx.agents.actor(&agent.ctx).await.unwrap()
    }

    fn register(&self, agent: &str, socket: PathBuf) {
        let token = PushToken::parse(TOKEN).unwrap();
        self.targets
            .register(&name(agent), socket, token, self.fx.project.now());
    }

    fn inbox(&self, agent: &str) -> Inbox {
        self.inbox_at(agent, &format!("{agent}.sock"))
    }

    /// A further session inbox of `agent`, at the socket `file`.
    fn inbox_at(&self, agent: &str, file: &str) -> Inbox {
        let path = self.sockets.path().join(file);
        let inbox = Inbox::bind(&path);
        self.register(agent, path);
        inbox
    }

    async fn approve(&self, actor: &Actor) {
        let read = self.fx.reviews.get_proposal(p(1), None).await.unwrap();
        self.fx
            .reviews
            .submit_review(
                actor,
                p(1),
                read.summary.current_version,
                Verdict::Approve,
                "ok",
                Vec::new(),
            )
            .await
            .unwrap();
    }

    async fn integrate(&self, actor: &Actor) -> RevisionId {
        match self
            .fx
            .reviews
            .integrate_proposal(actor, p(1), None)
            .await
            .unwrap()
        {
            IntegrationOutcome::Succeeded { revision } => revision,
            IntegrationOutcome::Conflicted(conflicts) => panic!("conflicted: {conflicts:?}"),
            other => panic!("expected an integration, got {other:?}"),
        }
    }

    /// `T-3` in the area of `worker`'s agent, claimed by `worker` and waiting on `T-1`.
    async fn dependent_task(&self, worker: &Actor) -> TaskId {
        let Actor::Agent(claimant) = worker else {
            panic!("an agent claims the task");
        };
        let task = self
            .fx
            .tasks
            .create_task(
                &agent("backend"),
                CreateTask {
                    title: TaskTitle::parse("follow-up").unwrap(),
                    description: TaskDescription::new("after T-1"),
                    labels: crate::common::roles::work_labels_of(claimant.agent.as_str()),
                },
            )
            .await
            .unwrap()
            .id;
        self.fx.tasks.claim_task(worker, task).await.unwrap();
        self.fx
            .tasks
            .add_dependency(&agent("backend"), task, t(1))
            .await
            .unwrap();
        task
    }

    /// The fold messages with their task, proposal and body.
    async fn fold_messages(&self) -> Vec<(i64, Option<i64>, Option<i64>, String)> {
        sqlx::query_as(
            "SELECT m.number, t.number, p.number, m.body FROM messages m
             LEFT JOIN tasks t ON t.id = m.task_id
             LEFT JOIN proposals p ON p.id = m.proposal_id
             WHERE m.sender_kind = 'fold' ORDER BY m.number",
        )
        .fetch_all(self.fx.project.store().read())
        .await
        .unwrap()
    }

    /// The recipient workers of message `number`, each with how it was addressed.
    async fn recipients(&self, number: i64) -> Vec<(String, String)> {
        sqlx::query_as(
            "SELECT w.name, r.addressed_as FROM message_recipients r
             JOIN messages m ON m.id = r.message_id
             JOIN workers w ON w.id = r.worker_id
             WHERE m.number = ? ORDER BY w.name",
        )
        .bind(number)
        .fetch_all(self.fx.project.store().read())
        .await
        .unwrap()
    }

    async fn send(&self, from: &Actor, to: &[&str]) {
        MessageService::new(
            self.fx.project.store().clone(),
            self.fx.project.registry().clone(),
            self.fx.bus.clone(),
            Arc::new(self.fx.project.clock().clone()),
        )
        .send(
            from,
            SendMessage {
                to: Address::parse_all(to).unwrap(),
                body: MessageBody::parse("sentinel").unwrap(),
                task: None,
                proposal: None,
                reply_to: None,
            },
        )
        .await
        .unwrap();
    }
}

fn pairs(rows: &[(&str, &str)]) -> Vec<(String, String)> {
    rows.iter()
        .map(|(worker, how)| ((*worker).to_owned(), (*how).to_owned()))
        .collect()
}

#[tokio::test]
async fn integration_messages_go_to_author_reviewer_and_owners_of_newly_todo_tasks() {
    let n = Notified::new().await;
    let ready = n.dependent_task(&by(&n.fx.backend.worker)).await;
    n.fx.proposal().await;
    let review = n.actor(&n.fx.review).await;
    // The review lead gives no verdict, so a human approves; `review` holds the claim and integrates.
    n.give_claim("review").await;
    n.approve(&human()).await;
    let mut frontend = n.inbox("frontend");

    assert_eq!(n.integrate(&review).await, r(2));

    let messages = n.fold_messages().await;
    assert_eq!(messages.len(), 1);
    let (number, task, proposal, body) = &messages[0];
    assert_eq!((*task, *proposal), (Some(1), Some(1)));
    assert_eq!(
        body,
        &format!("P-1 for T-1 is integrated into main as r2. Now ready: {ready}.")
    );
    assert_eq!(
        n.recipients(*number).await,
        pairs(&[
            ("backend", "agent"),
            ("frontend", "agent"),
            ("review", "agent")
        ])
    );
    assert_eq!(
        n.fx.count("SELECT COUNT(*) FROM events WHERE type = 'message.sent' AND actor = 'fold'")
            .await,
        1
    );
    // The integration notice carries the message, so the message's own notice is skipped.
    assert_eq!(
        frontend.next().await,
        format!("fold: P-1 integrated as r2. [m-{number} from fold on T-1, P-1] \"{body}\"")
    );
    n.send(&agent("backend"), &["frontend"]).await;
    let sentinel = number + 1;
    assert_eq!(
        frontend.next().await,
        format!("fold: message m-{sentinel} arrived. [m-{sentinel} from backend] \"sentinel\"")
    );
}

#[tokio::test]
async fn a_message_that_an_earlier_notice_carried_sends_no_notice_even_when_newer_messages_wait() {
    let (started, mut connects) = mpsc::unbounded_channel();
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let n = Notified::on(PushTargets::with_connector(gated(
        started,
        Arc::clone(&gate),
    )))
    .await;
    let ready = n.dependent_task(&by(&n.fx.backend.worker)).await;
    n.fx.proposal().await;
    let review = n.actor(&n.fx.review).await;
    n.give_claim("review").await;
    n.approve(&human()).await;
    let mut frontend = n.inbox("frontend");

    assert_eq!(n.integrate(&review).await, r(2));
    // The integration notice holds m-1 and waits in its connect, so m-1's own notice is read only after m-2 is in the inbox.
    tokio::time::timeout(WAIT, connects.recv())
        .await
        .expect("the integration notice's connect within the wait")
        .unwrap();
    n.send(&agent("backend"), &["frontend"]).await;
    gate.add_permits(1000);

    assert_eq!(
        frontend.next().await,
        format!(
            "fold: P-1 integrated as r2. [m-1 from fold on T-1, P-1] \"P-1 for T-1 is integrated into main as r2. Now ready: {ready}.\""
        )
    );
    assert_eq!(
        frontend.next().await,
        "fold: message m-2 arrived. [m-2 from backend] \"sentinel\""
    );
}

#[tokio::test]
async fn two_sessions_of_one_agent_never_both_carry_one_message() {
    let (started, mut connects) = mpsc::unbounded_channel();
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let n = Notified::on(PushTargets::with_connector(gated(
        started,
        Arc::clone(&gate),
    )))
    .await;
    let mut first = n.inbox_at("frontend", "first.sock");
    let mut second = n.inbox_at("frontend", "second.sock");

    n.send(&agent("backend"), &["frontend"]).await;
    tokio::time::timeout(WAIT, connects.recv())
        .await
        .expect("a session's connect within the wait")
        .unwrap();
    // One session's notice holds m-1 in its connect. A second connect would mean the other session read m-1 before the first post was recorded, so the test gives it time to show up.
    let _ = tokio::time::timeout(Duration::from_millis(500), connects.recv()).await;
    gate.add_permits(1000);
    let closing = "fold: P-1 approved by a human. Call integrate_proposal.";
    n.targets.deliver(
        &[Notice {
            agent: name("frontend"),
            text: closing.to_owned(),
            next_tool: "integrate_proposal",
            needs_no_action: false,
        }],
        0,
    );

    let mut carried = Vec::new();
    for inbox in [&mut first, &mut second] {
        loop {
            let text = inbox.next().await;
            if text == closing {
                break;
            }
            carried.push(text);
        }
    }
    assert_eq!(
        carried,
        ["fold: message m-1 arrived. [m-1 from backend] \"sentinel\""]
    );
}

#[tokio::test]
async fn an_agent_with_several_roles_gets_one_message() {
    let n = Notified::new().await;
    n.dependent_task(&by(&n.fx.frontend.worker)).await;
    n.fx.proposal().await;
    give_main_tag(n.fx.project.store(), "backend").await;
    let backend = n.actor(&n.fx.backend).await;
    // Nobody holds the review claim, so the reviewer is the agent whose approval stands.
    n.approve(&backend).await;
    let mut reviewer = n.inbox("backend");
    let mut author = n.inbox("frontend");

    n.integrate(&human()).await;

    let messages = n.fold_messages().await;
    assert_eq!(messages.len(), 1);
    assert_eq!(
        n.recipients(messages[0].0).await,
        pairs(&[("backend", "agent"), ("frontend", "agent")])
    );
    // The released claim is gone, so the push finds the reviewer through the approval; the integrating human's own approval reaches nobody once the proposal is integrated.
    let integrated = format!(
        "fold: P-1 integrated as r2. [m-{} from fold on T-1, P-1] \"{}\"",
        messages[0].0, messages[0].3
    );
    assert_eq!(reviewer.next().await, integrated);
    assert_eq!(author.next().await, integrated);
}

#[tokio::test]
async fn push_goes_to_the_review_lead_on_proposal_opened() {
    let n = Notified::new().await;
    let mut review = n.inbox("review");
    let mut backend = n.inbox("backend");

    n.fx.proposal().await;

    let opened = "fold: P-1 opened for T-1. Call start_worker.";
    assert_eq!(review.next().await, opened);

    n.give_claim("review").await;
    n.fx.write("src/more.rs", "pub fn more() {}\n");
    n.fx.reviews
        .update_proposal_covering(&by(&n.fx.frontend.worker), p(1), None)
        .await
        .unwrap()
        .detail()
        .unwrap();
    // The review lead holds the claim but never checks a version out, so it gives the claim up.
    let version = "fold: P-1 has version 2; release your review claim with release_review, then give it to a reviewer. Call start_worker.";
    assert_eq!(review.next().await, version);
    // `backend` leads no review, so the first notice it gets is the sentinel.
    n.send(&agent("frontend"), &["backend"]).await;
    assert_eq!(
        backend.next().await,
        "fold: message m-1 arrived. [m-1 from frontend] \"sentinel\""
    );
}

const RELEASED: &str = "fold: P-1 for T-1 has no reviewer: its review claim was released with no verdict. Call start_worker.";

/// An open `P-1` whose review claim `backend` holds, with the review lead's inbox past the notice of the opening.
async fn reviewed_by_backend(n: &Notified) -> Inbox {
    let mut review = n.inbox("review");
    n.fx.proposal().await;
    assert_eq!(
        review.next().await,
        "fold: P-1 opened for T-1. Call start_worker."
    );
    n.give_claim("backend").await;
    review
}

/// Sends a sentinel message from `backend` to the review lead and checks that it is the next notice the lead gets, so no notice came before it.
async fn only_the_sentinel_follows(n: &Notified, review: &mut Inbox) {
    n.send(&agent("backend"), &["review"]).await;
    let next = review.next().await;
    assert!(
        next.starts_with("fold: message m-") && next.ends_with(" from backend] \"sentinel\""),
        "{next}"
    );
}

#[tokio::test]
async fn a_review_claim_released_with_no_verdict_pushes_the_review_lead() {
    let n = Notified::new().await;
    let mut review = reviewed_by_backend(&n).await;
    let mut author = n.inbox("frontend");
    let backend = n.actor(&n.fx.backend).await;

    n.fx.reviews
        .release_review(&backend, p(1), None)
        .await
        .unwrap();

    assert_eq!(review.next().await, RELEASED);
    // The author's agent hears nothing of it, so the sentinel is its first notice.
    n.send(&agent("backend"), &["frontend"]).await;
    assert_eq!(
        author.next().await,
        "fold: message m-1 arrived. [m-1 from backend] \"sentinel\""
    );
}

#[tokio::test]
async fn a_proposal_its_reviewer_takes_out_of_its_batch_with_no_verdict_pushes_the_review_lead() {
    let n = Notified::new().await;
    let mut review = n.inbox("review");
    n.fx.proposal().await;
    assert_eq!(
        review.next().await,
        "fold: P-1 opened for T-1. Call start_worker."
    );
    let batch = give_batch(n.fx.project.store(), "backend", &[p(1)], n.fx.project.now()).await;
    let backend = n.actor(&n.fx.backend).await;

    n.fx.reviews
        .remove_from_batch(&backend, batch, p(1))
        .await
        .unwrap();

    assert_eq!(review.next().await, RELEASED);
}

#[tokio::test]
async fn a_review_claim_released_after_a_verdict_pushes_nothing() {
    let n = Notified::new().await;
    let mut review = reviewed_by_backend(&n).await;
    n.approve(&human()).await;
    let backend = n.actor(&n.fx.backend).await;

    n.fx.reviews
        .release_review(&backend, p(1), None)
        .await
        .unwrap();

    only_the_sentinel_follows(&n, &mut review).await;
}

#[tokio::test]
async fn a_review_claim_the_main_agent_releases_pushes_nothing() {
    let n = Notified::new().await;
    let mut review = reviewed_by_backend(&n).await;
    give_main_tag(n.fx.project.store(), "backend").await;
    let backend = n.actor(&n.fx.backend).await;

    n.fx.reviews
        .release_review(&backend, p(1), None)
        .await
        .unwrap();

    only_the_sentinel_follows(&n, &mut review).await;
}

#[tokio::test]
async fn a_review_claim_released_by_the_close_of_its_proposal_pushes_nothing() {
    let n = Notified::new().await;
    let mut review = reviewed_by_backend(&n).await;
    let author = n.actor(&n.fx.frontend).await;

    n.fx.reviews
        .close_proposal(&author, p(1), "not needed")
        .await
        .unwrap();

    assert_eq!(
        n.fx.count(
            "SELECT COUNT(*) FROM events WHERE type = 'claim.released' AND json_extract(data, '$.kind') = 'review'"
        )
        .await,
        1
    );
    only_the_sentinel_follows(&n, &mut review).await;
}

#[tokio::test]
async fn push_failure_is_dropped_and_the_event_stays() {
    let n = Notified::new().await;
    let missing = n.sockets.path().join("missing.sock");
    n.register("review", missing.clone());

    n.fx.proposal().await;

    let targets = n.targets.clone();
    until(|| targets.sockets(&name("review")).is_empty()).await;
    assert_eq!(
        n.fx.count("SELECT COUNT(*) FROM events WHERE type = 'proposal.opened'")
            .await,
        1
    );
    assert_eq!(
        n.fx.text("SELECT state FROM proposals WHERE number = 1")
            .await
            .as_deref(),
        Some("open")
    );
    let mut review = n.inbox("review");
    n.send(&agent("backend"), &["review"]).await;
    assert_eq!(
        review.next().await,
        "fold: message m-1 arrived. [m-1 from backend] \"sentinel\""
    );
}

#[tokio::test]
async fn human_approval_pushes_only_the_review_claim_holder() {
    let n = Notified::new().await;
    n.fx.proposal().await;
    let mut review = n.inbox("review");
    let mut backend = n.inbox("backend");
    let mut author = n.inbox("frontend");
    let approved = "fold: P-1 approved by a human. Call integrate_proposal.";

    // Without a claim holder nobody is told, the review lead and the author's agent included.
    n.approve(&human()).await;
    n.send(&agent("backend"), &["review", "frontend"]).await;
    let arrived = "fold: message m-1 arrived. [m-1 from backend] \"sentinel\"";
    assert_eq!(review.next().await, arrived);
    assert_eq!(author.next().await, arrived);

    n.give_claim("review").await;
    n.approve(&human()).await;
    assert_eq!(review.next().await, approved);
    n.send(&agent("frontend"), &["backend"]).await;
    assert_eq!(
        backend.next().await,
        "fold: message m-2 arrived. [m-2 from frontend] \"sentinel\""
    );
}

#[tokio::test]
async fn pull_integration_sends_no_message_or_push() {
    let n = Notified::new().await;
    let paths = n.fx.project.paths().clone();
    let objects = ObjectStore::open(&paths.fold_dir()).unwrap();
    let mut inboxes: Vec<Inbox> = ["frontend", "backend", "review"]
        .into_iter()
        .map(|agent| n.inbox(agent))
        .collect();
    let mut tree = FlatTree::new();
    for (path, content) in [
        ("src/lib.rs", LIB),
        ("README.md", README),
        ("NOTES.md", &b"notes\n"[..]),
    ] {
        tree.insert(
            path.as_bytes().to_vec(),
            FlatEntry {
                kind: EntryKind::File,
                hash: objects.write(ObjectKind::Blob, content).unwrap(),
            },
        );
    }
    let pull = PullIntegration {
        remote_commit: "4b825dc642cb6eb9a060e54bf8d69288fbee4904".to_owned(),
        remote: "origin".to_owned(),
        branch: "main".to_owned(),
        base_tree: workspaces::get_by_number(n.fx.project.store().read(), r(1))
            .await
            .unwrap()
            .tree_hash,
        remote_tree: write_initial_tree(&objects, tree).unwrap(),
    };

    let outcome = n.fx.reviews.integrate_pull(&human(), pull).await.unwrap();

    assert_eq!(outcome, PullOutcome::Succeeded { revision: r(2) });
    assert_eq!(n.fx.count("SELECT COUNT(*) FROM messages").await, 0);
    // Push keeps event order, so a later message's notice arriving first means the pull sent none.
    n.send(&human(), &["frontend", "backend", "review"]).await;
    for inbox in &mut inboxes {
        assert!(
            inbox
                .next()
                .await
                .starts_with("fold: message m-1 arrived. [m-1 from human:")
        );
    }
}
