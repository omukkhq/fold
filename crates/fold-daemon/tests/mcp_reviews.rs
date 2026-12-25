#![cfg(test)]

use crate::common::intents::whole_change_json;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use crate::common::roles::{give_main_tag, give_review_claim, give_role};
use crate::daemon_support::command_events_after;
use crate::proposal_tools_support::{Fixture, human};
use crate::workers_support::FakeClaude;
use fold_core::roles::Role;
use fold_core::{AgentName, ProjectConfig, TaskDescription, TaskTitle};
use fold_daemon::mcp::{FoldServer, FooterCounts, FooterPart, FooterSource};
use fold_daemon::services::agents::{SessionContext, StartWorker, peers};
use fold_daemon::services::events::EventService;
use fold_daemon::services::messages::MessageService;
use fold_daemon::services::tasks::CreateTask;
use fold_store::events;
use rmcp::model::{CallToolRequestParams, CallToolResult};
use rmcp::service::RunningService;
use rmcp::{RoleClient, ServiceExt};
use serde_json::{Value, json};

/// The fixed count always puts the unread part on the footer line; real counts can add to it.
const FOOTER: &str = "fold: ";

const REVIEW_TOOLS: [&str; 23] = [
    "create_proposal",
    "list_proposals",
    "get_proposal",
    "get_proposal_diff",
    "update_proposal",
    "close_proposal",
    "claim_review",
    "release_review",
    "create_review_checkout",
    "submit_review",
    "get_review_comments",
    "integrate_proposal",
    "require_human_review",
    "clear_human_review",
    "submit_main_change",
    "submit_review_fix",
    "run_checks",
    "get_check_run",
    "cancel_check_run",
    "list_flaky_checks",
    "list_check_runs",
    "clean_check_dir",
    "set_review_scope",
];

#[cfg(test)]
type Client = RunningService<RoleClient, ()>;

/// A footer source that always counts one, so every result must end with the footer line.
#[cfg(test)]
struct One;

impl FooterSource for One {
    fn count<'a>(
        &'a self,
        _session: &'a SessionContext,
    ) -> Pin<Box<dyn Future<Output = FooterCounts> + Send + 'a>> {
        Box::pin(async move { FooterCounts::default().with(FooterPart::Unread, 1) })
    }
}

/// An adapter session built from the project handle as the handshake builds it, served over an in-memory stream and registered as `name`.
#[cfg(test)]
async fn connect(fx: &Fixture, name: &str) -> Client {
    connect_session(fx, name, fx.agents().start_session(7).await.unwrap()).await
}

#[cfg(test)]
async fn connect_session(fx: &Fixture, name: &str, session: SessionContext) -> Client {
    let handle = &fx.handle;
    let server = FoldServer::new(
        fx.agents(),
        EventService::new(handle.store.clone(), handle.bus.clone()),
        fx.workspaces(),
        handle.tasks.clone(),
        MessageService::new(
            handle.store.clone(),
            fx.state.registry.clone(),
            handle.bus.clone(),
            handle.clock.clone(),
        ),
        session,
    )
    .with_reviews(fx.reviews())
    .with_footer_source(Arc::new(One));
    let (client_end, server_end) = tokio::io::duplex(256 * 1024);
    tokio::spawn(async move {
        if let Ok(running) = server.serve(server_end).await {
            let _ = running.waiting().await;
        }
    });
    let client = ().serve(client_end).await.unwrap();
    ok(&client, "register_agent", json!({"name": name})).await;
    client
}

#[cfg(test)]
async fn call_raw(client: &Client, tool: &str, arguments: Value) -> CallToolResult {
    let Value::Object(arguments) = arguments else {
        panic!("arguments must be an object");
    };
    crate::common::intents::call_tool(client, tool, arguments).await
}

#[cfg(test)]
fn body(result: &CallToolResult) -> Value {
    serde_json::from_str(&result.content[0].as_text().unwrap().text).unwrap()
}

#[cfg(test)]
fn assert_footer(result: &CallToolResult, tool: &str) {
    assert_eq!(result.content.len(), 2, "{tool}: {result:?}");
    let line = &result.content[1].as_text().unwrap().text;
    assert!(
        line.starts_with(FOOTER) && line.contains(" unread"),
        "{tool}: {line}"
    );
}

/// The JSON of a successful result, which must end with the footer line.
#[cfg(test)]
async fn ok(client: &Client, tool: &str, arguments: Value) -> Value {
    let result = call_raw(client, tool, arguments).await;
    assert_eq!(result.is_error, Some(false), "{tool} failed: {result:?}");
    assert_footer(&result, tool);
    body(&result)
}

/// The `error` object of a failed result, which also ends with the footer line and names the next step.
#[cfg(test)]
async fn err(client: &Client, tool: &str, arguments: Value) -> Value {
    let result = call_raw(client, tool, arguments).await;
    assert_eq!(result.is_error, Some(true), "{tool} succeeded: {result:?}");
    assert_footer(&result, tool);
    let error = body(&result)["error"].clone();
    assert!(
        error["message"].as_str().is_some_and(|m| !m.is_empty()),
        "{error}"
    );
    assert!(
        error["hint"].as_str().is_some_and(|h| !h.is_empty()),
        "{tool}: {error}"
    );
    error
}

/// `frontend` creates the workspace of T-1 through MCP, changes `src/lib.rs` and opens P-1.
#[cfg(test)]
async fn open_p1(fx: &Fixture, frontend: &Client) -> Value {
    ok(frontend, "create_workspace", json!({"task": "T-1"})).await;
    fx.write(1, "src/lib.rs", "pub fn y() {}\n");
    ok(
        frontend,
        "create_proposal",
        json!({"intent": "Make the change the task asks for.", "task": "T-1", "title": "Rename x", "evidence": "tests pass"}),
    )
    .await
}

/// Makes an existing agent a worker that fold started in `role`.
#[cfg(test)]
async fn grant_role(fx: &Fixture, name: &str, role: Role) {
    give_role(&fx.handle.store, name, role, None).await;
}

/// `review` is a reviewer; its client reads its standing on every call.
#[cfg(test)]
async fn reviewer(fx: &Fixture) -> Client {
    let review = connect(fx, "review").await;
    grant_role(fx, "review", Role::Reviewer).await;
    review
}

/// Gives the reviewer `review` the review claim of `P-1`, as the review lead's `start_worker` gives it.
#[cfg(test)]
async fn give_p1(fx: &Fixture) {
    let p1 = "P-1".parse().unwrap();
    give_review_claim(&fx.handle.store, "review", p1, fx.handle.clock.now()).await;
}

/// `review` is the main agent, which claims a review itself when the user tells it to.
#[cfg(test)]
async fn main_reviewer(fx: &Fixture) -> Client {
    let review = connect(fx, "review").await;
    give_main_tag(&fx.handle.store, "review").await;
    review
}

#[tokio::test]
async fn create_proposal_opens_v1_and_moves_the_task_to_review() {
    let fx = Fixture::new().await;
    let frontend = connect(&fx, "frontend").await;
    let created = open_p1(&fx, &frontend).await;
    assert_eq!(
        created,
        json!({"id": "P-1", "version": "v1", "state": "open", "task": "T-1", "status": "review"})
    );
    let error = err(
        &frontend,
        "create_proposal",
        json!({"intent": "Make the change the task asks for.", "task": "T-2", "title": "Export"}),
    )
    .await;
    assert_eq!(error["code"], "not_claim_holder");
}

#[tokio::test]
async fn list_proposals_shows_turn_claim_and_mark() {
    let fx = Fixture::new().await;
    let frontend = connect(&fx, "frontend").await;
    let review = reviewer(&fx).await;
    open_p1(&fx, &frontend).await;
    give_p1(&fx).await;
    ok(
        &review,
        "require_human_review",
        json!({"task": "T-1", "reason": "touches the public API"}),
    )
    .await;
    let listed = ok(&review, "list_proposals", json!({"state": "open"})).await;
    assert_eq!(
        listed,
        json!({"proposals": [{
            "id": "P-1",
            "title": "Rename x",
            "task": "T-1",
            "author": "frontend",
            "state": "open",
            "version": "v1",
            "turn": "with_reviewer",
            "claim": "review",
            "human_review": {"reviewer": null, "reason": "touches the public API", "set_by": "review"},
            "human_approval": "waiting",
        }]})
    );
    let unclaimed = ok(&review, "list_proposals", json!({"unclaimed": true})).await;
    assert_eq!(unclaimed, json!({"proposals": []}));
    let error = err(&review, "list_proposals", json!({"state": "merged"})).await;
    assert_eq!(error["code"], "invalid_request");
}

#[tokio::test]
async fn get_proposal_shows_versions_gates_and_files() {
    let fx = Fixture::new().await;
    let frontend = connect(&fx, "frontend").await;
    let review = reviewer(&fx).await;
    open_p1(&fx, &frontend).await;
    let view = ok(&review, "get_proposal", json!({"id": "P-1"})).await;
    assert_eq!(view["id"], "P-1");
    assert_eq!(view["state"], "open");
    assert_eq!(view["turn"], "with_reviewer");
    assert_eq!(view["version"], "v1");
    assert_eq!(view["current_version"], "v1");
    assert_eq!(view["base"], "r1");
    assert_eq!(view.get("evidence"), None);
    assert_eq!(view["evidence_chars"], "tests pass".len());
    assert_eq!(view["versions"].as_array().unwrap().len(), 1);
    assert_eq!(
        view["task"],
        json!({"id": "T-1", "title": "report", "status": "review"})
    );
    let full = ok(
        &review,
        "get_proposal",
        json!({"id": "P-1", "detail": "full"}),
    )
    .await;
    assert_eq!(full["evidence"], "tests pass");
    assert_eq!(full.get("evidence_chars"), None);
    assert_eq!(full["task"]["description"], "what to build");
    let error = err(
        &review,
        "get_proposal",
        json!({"id": "P-1", "detail": "all"}),
    )
    .await;
    assert_eq!(error["code"], "invalid_request");
    assert_eq!(view["needs"], json!([]));
    assert_eq!(view["claim"], Value::Null);
    assert_eq!(view["human_review"], Value::Null);
    assert_eq!(view["human_approval"], "not_required");
    assert_eq!(view["conflict"], Value::Null);
    assert_eq!(
        view["files"],
        json!([{"path": "src/lib.rs", "change": "modified", "added": 1, "removed": 1}])
    );
    assert_eq!(
        view["totals"],
        json!({"files": 1, "added": 1, "removed": 1})
    );
    assert_eq!(
        view["gates"],
        json!([
            {"gate": "open", "status": "met"},
            {"gate": "version", "status": "met"},
            {"gate": "caller", "status": "met"},
            {"gate": "approval", "status": "unmet", "code": "not_approved"},
            {"gate": "human_review", "status": "not_required"},
            {"gate": "prerequisites", "status": "met"},
            {"gate": "merge", "status": "checked_at_integration"},
        ])
    );
    let own = ok(&frontend, "get_proposal", json!({"id": "P-1"})).await;
    assert_eq!(
        own["gates"][2],
        json!({"gate": "caller", "status": "unmet", "code": "author_cannot_integrate"})
    );
    ok(
        &review,
        "submit_review",
        json!({"id": "P-1", "version": 1, "verdict": "approve", "body": "good", "comments": [
            {"path": "src/lib.rs", "start_line": 1, "end_line": 1, "side": "new", "body": "nice"},
        ]}),
    )
    .await;
    let approved = ok(&review, "get_proposal", json!({"id": "P-1", "version": 1})).await;
    assert_eq!(
        approved["gates"][3],
        json!({"gate": "approval", "status": "met"})
    );
    assert_eq!(
        approved["reviews"],
        json!([{"version": "v1", "verdict": "approve", "reviewer": "review", "body": "good", "comments": 1}])
    );
    assert_eq!(
        approved["comments"],
        json!({"total": 1, "on_version": 1, "outdated": 0})
    );
    let error = err(&review, "get_proposal", json!({"id": "P-9"})).await;
    assert_eq!(error["code"], "proposal_not_found");
    let error = err(&review, "get_proposal", json!({"id": "nine"})).await;
    assert_eq!(error["code"], "invalid_id");
}

/// Use a supervised process and the same process-tree lookup as an adapter handshake. Keep its temporary program alive until the process exits.
#[cfg(test)]
async fn start_reviewer(fx: &Fixture, proposals: &[&str]) -> (FakeClaude, Client, String, u32) {
    let fake = FakeClaude::new("init");
    fx.handle.workers.set_launcher(fake.launcher.clone());
    let lead = fx.agent("review-lead").await;
    grant_role(fx, "review-lead", Role::ReviewLead).await;
    let worker = fx
        .agents()
        .start_worker(
            &lead,
            StartWorker {
                role: Some(Role::Reviewer),
                name: Some(AgentName::parse("review").unwrap()),
                proposals: proposals.iter().map(|id| id.parse().unwrap()).collect(),
                ..StartWorker::default()
            },
        )
        .await
        .unwrap()
        .worker;
    let pid = u32::try_from(worker.pid.unwrap()).unwrap();
    let mut session = fx.agents().start_session(pid).await.unwrap();
    session.peer = peers::session_peer(
        peers::peer_worker(&fx.state.projects, Some(pid))
            .await
            .unwrap(),
        &fx.handle.slug,
    );
    let client = connect_session(fx, "review", session).await;
    (fake, client, worker.session_id, pid)
}

#[tokio::test]
async fn knowing_the_reviewers_session_and_pid_does_not_make_an_adapter_its_peer() {
    let fx = Fixture::new().await;
    let frontend = connect(&fx, "frontend").await;
    open_p1(&fx, &frontend).await;
    let (_fake, review, session, pid) = start_reviewer(&fx, &["P-1"]).await;
    // Without a kernel peer, the handshake records the PID from the client's hello.
    let outside =
        connect_session(&fx, "review", fx.agents().start_session(pid).await.unwrap()).await;
    for tool in ["get_proposal", "get_proposal_diff"] {
        let pinned = json!({"id": "P-1", "version": 1, "reviewer_session": session});
        let denied = err(&outside, tool, pinned.clone()).await;
        assert_eq!(denied["code"], "worker_peer_refused");
        assert!(!denied.to_string().contains(&session));
        let spoof = err(
            &review,
            tool,
            json!({"id": "P-1", "version": 1, "reviewer_session": "not-my-session"}),
        )
        .await;
        assert_eq!(spoof, denied);
        let missing = err(
            &review,
            tool,
            json!({"id": "P-1", "reviewer_session": session}),
        )
        .await;
        assert_eq!(missing["details"]["field"], "version");
        let mut ordinary = ok(&outside, tool, json!({"id": "P-1"})).await;
        assert!(ordinary.get("reviewer_bound").is_none());
        ordinary["reviewer_bound"] = json!(true);
        let bound = ok(&review, tool, pinned).await;
        assert!(!bound.to_string().contains(&session));
        assert_eq!(bound, ordinary);
    }
    fx.agents().pause_project(&human("tanim")).await.unwrap();
    let denied = err(
        &review,
        "get_proposal",
        json!({"id": "P-1", "version": 1, "reviewer_session": session}),
    )
    .await;
    assert_eq!(denied["code"], "worker_peer_refused");

    // A resumed worker keeps its UUID and claim, not the old adapter's authority.
    fx.agents().resume_project(&human("tanim")).await.unwrap();
    let decision = json!({
        "id": "P-1", "version": 1, "reviewer_session": session,
        "verdict": "approve", "body": "Read the rename.",
    });
    let stale = err(&review, "submit_review", decision.clone()).await;
    assert_eq!(stale["code"], "worker_peer_refused");
    let resumed = fx
        .handle
        .workers
        .pid(&AgentName::parse("review").unwrap())
        .unwrap();
    let mut adapter = fx.agents().start_session(resumed).await.unwrap();
    adapter.peer = peers::session_peer(
        peers::peer_worker(&fx.state.projects, Some(resumed))
            .await
            .unwrap(),
        &fx.handle.slug,
    );
    let current = connect_session(&fx, "review", adapter).await;
    let approved = ok(&current, "submit_review", decision).await;
    assert_eq!(approved["reviewer_bound"], true);
    fx.handle.workers.shutdown().await;
}

#[tokio::test]
async fn pinned_reads_require_the_current_version_and_renew_only_a_live_claim() {
    let fx = Fixture::new().await;
    let frontend = connect(&fx, "frontend").await;
    open_p1(&fx, &frontend).await;
    fx.write(1, "src/lib.rs", "pub fn z() {}\n");
    ok(
        &frontend,
        "update_proposal",
        json!({"intent": whole_change_json(&["src/lib.rs"]), "id": "P-1"}),
    )
    .await;
    let (_fake, review, session, _) = start_reviewer(&fx, &["P-1"]).await;
    for tool in ["get_proposal", "get_proposal_diff"] {
        let old = err(
            &review,
            tool,
            json!({"id": "P-1", "version": "v1", "reviewer_session": session}),
        )
        .await;
        assert_eq!(old["code"], "stale_version");
        let ordinary = ok(&review, tool, json!({"id": "P-1", "version": 1})).await;
        assert_eq!(ordinary["version"], "v1");
        let other = err(
            &review,
            tool,
            json!({"id": "P-2", "version": 1, "reviewer_session": session}),
        )
        .await;
        assert_eq!(other["code"], "review_claim_required");
    }
    let clock = fx.project.clock();
    let renewed = clock.advance(std::time::Duration::from_secs(1)).unwrap();
    let diff = ok(
        &review,
        "get_proposal_diff",
        json!({"id": "P-1", "version": 2, "since": 1, "path": "src/lib.rs", "reviewer_session": session}),
    )
    .await;
    assert_eq!(diff["reviewer_bound"], true);
    assert_eq!(diff["hunks"][0]["lines"][1], "+1 pub fn z() {}\n");
    let args = json!({"id": "P-1", "version": 2, "reviewer_session": session});
    let view = ok(&review, "get_proposal", args.clone()).await;
    assert_eq!(view["claim"]["renewed_at"], renewed.as_millis());
    clock
        .advance(std::time::Duration::from_secs(
            ProjectConfig::default().lease_minutes * 60,
        ))
        .unwrap();
    for tool in ["get_proposal", "get_proposal_diff"] {
        let denied = err(&review, tool, args.clone()).await;
        assert_eq!(denied["code"], "review_claim_required");
    }
    fx.handle.workers.shutdown().await;
}

#[tokio::test]
async fn a_pinned_verdict_decides_only_one_pending_version_once() {
    let fx = Fixture::new().await;
    let frontend = connect(&fx, "frontend").await;
    open_p1(&fx, &frontend).await;
    let (_fake, review, session, pid) = start_reviewer(&fx, &["P-1"]).await;
    let outside =
        connect_session(&fx, "review", fx.agents().start_session(pid).await.unwrap()).await;
    let decision = |version: u32, verdict: &str| {
        json!({
            "id": "P-1", "version": version, "reviewer_session": session,
            "verdict": verdict, "body": "Checked the exported function.",
        })
    };
    let spoof = err(&outside, "submit_review", decision(1, "approve")).await;
    assert_eq!(spoof["code"], "worker_peer_refused");
    assert!(!spoof.to_string().contains(&session));
    for verdict in ["reject", "comment"] {
        let refused = err(&review, "submit_review", decision(1, verdict)).await;
        assert_eq!(refused["code"], "invalid_request");
    }
    let changes = ok(&review, "submit_review", decision(1, "request_changes")).await;
    assert_eq!(changes["reviewer_bound"], true);
    assert_eq!(changes["turn"], "with_author");
    assert!(!changes.to_string().contains(&session));
    let refused = err(&review, "submit_review", decision(1, "approve")).await;
    assert_eq!(refused["code"], "review_claim_required");

    fx.write(1, "src/lib.rs", "pub fn z() {}\n");
    ok(
        &frontend,
        "update_proposal",
        json!({
            "id": "P-1", "intent": whole_change_json(&["src/lib.rs"])
        }),
    )
    .await;
    let old = err(&review, "submit_review", decision(1, "approve")).await;
    assert_eq!(old["code"], "stale_version");
    let (a, b) = tokio::join!(
        call_raw(&review, "submit_review", decision(2, "approve")),
        call_raw(&review, "submit_review", decision(2, "approve")),
    );
    let (accepted, refused) = if a.is_error == Some(false) {
        (a, b)
    } else {
        (b, a)
    };
    assert_eq!(body(&accepted)["reviewer_bound"], true);
    assert_eq!(body(&refused)["error"]["code"], "review_claim_required");
    let view = ok(&frontend, "get_proposal", json!({"id": "P-1"})).await;
    let reviews = view["reviews"].as_array().unwrap();
    assert_eq!(reviews.len(), 2);
    assert_eq!(reviews[0]["verdict"], "request_changes");
    assert_eq!(reviews[1]["version"], "v2");
    assert_eq!(reviews[1]["verdict"], "approve");
    fx.handle.workers.shutdown().await;
}

#[cfg(feature = "failpoints")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn replacing_a_claim_after_validation_refuses_the_pending_write() {
    use crate::workers_failpoints::{arrival, hold};
    use fold_store::reviews;

    let scenario = fail::FailScenario::setup();
    let fx = Fixture::new().await;
    let frontend = connect(&fx, "frontend").await;
    open_p1(&fx, &frontend).await;
    let (_fake, review, session, _) = start_reviewer(&fx, &["P-1"]).await;
    let (arrived, release) = hold("review_before_write");
    let replace = async {
        arrival(arrived).await;
        let proposal = "P-1".parse().unwrap();
        fx.handle
            .store
            .write(async |tx| {
                let claim = reviews::unreleased_review_claim(tx.conn(), proposal)
                    .await?
                    .unwrap();
                reviews::release_review_claim(tx, proposal, "released", claim.acquired_at).await?;
                // Even the same holder and timestamp cannot revive the superseded claim.
                reviews::insert_review_claim(tx, proposal, claim.worker_id, claim.acquired_at).await
            })
            .await
            .unwrap();
        release.send(()).unwrap();
    };
    let decision = err(
        &review,
        "submit_review",
        json!({
            "id": "P-1", "version": 1, "reviewer_session": session,
            "verdict": "approve", "body": "Checked v1.",
        }),
    );
    let (refused, ()) = tokio::join!(decision, replace);
    scenario.teardown();
    assert_eq!(refused["code"], "review_claim_required");
    let view = ok(&frontend, "get_proposal", json!({"id": "P-1"})).await;
    assert_eq!(view["reviews"], json!([]));
    fx.handle.workers.shutdown().await;
}

/// A fix checks the omp reviewer's guard in its own write, as a verdict does: a claim that was replaced after the call's checks refuses the fix, though its holder is the same reviewer.
#[cfg(feature = "failpoints")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn replacing_a_claim_after_validation_refuses_the_pending_fix() {
    use crate::workers_failpoints::{arrival, hold};
    use fold_store::reviews;

    let scenario = fail::FailScenario::setup();
    let fx = Fixture::new().await;
    let frontend = connect(&fx, "frontend").await;
    open_p1(&fx, &frontend).await;
    let (_fake, review, session, _) = start_reviewer(&fx, &["P-1"]).await;
    let checkout = ok(
        &review,
        "create_review_checkout",
        json!({"id": "P-1", "version": 1, "reviewer_session": session}),
    )
    .await;
    assert_eq!(checkout["reviewer_bound"], true);
    let dir = fx
        .project
        .paths()
        .root()
        .join(checkout["path"].as_str().unwrap());
    std::fs::write(dir.join("src/lib.rs"), "pub fn z() {}\n").unwrap();
    let (arrived, release) = hold("review_fix_before_write");
    let replace = async {
        arrival(arrived).await;
        let proposal = "P-1".parse().unwrap();
        fx.handle
            .store
            .write(async |tx| {
                let claim = reviews::unreleased_review_claim(tx.conn(), proposal)
                    .await?
                    .unwrap();
                reviews::release_review_claim(tx, proposal, "released", claim.acquired_at).await?;
                reviews::insert_review_claim(tx, proposal, claim.worker_id, claim.acquired_at).await
            })
            .await
            .unwrap();
        release.send(()).unwrap();
    };
    let fix = err(
        &review,
        "submit_review_fix",
        json!({
            "id": "P-1", "version": 1, "reviewer_session": session,
            "intent": "Make the change the task asks for.",
            "fixes": [{"path": "src/lib.rs", "reason": "The task names z."}],
            "checks": "No command run.",
        }),
    );
    let (refused, ()) = tokio::join!(fix, replace);
    scenario.teardown();
    assert_eq!(refused["code"], "review_claim_required");
    let view = ok(&frontend, "get_proposal", json!({"id": "P-1"})).await;
    assert_eq!(view["versions"].as_array().unwrap().len(), 1, "{view}");
    fx.handle.workers.shutdown().await;
}

#[tokio::test]
async fn private_messages_require_the_same_live_review_as_decisions() {
    let fx = Fixture::new().await;
    let frontend = connect(&fx, "frontend").await;
    open_p1(&fx, &frontend).await;
    let (_fake, review, session, _) = start_reviewer(&fx, &["P-1"]).await;
    let pin = json!({"proposal": "P-1", "version": 1, "reviewer_session": session});
    // This fixture uses a Claude process. Leave the message for the private inbox instead of letting Claude's stdin push read it first.
    fx.handle
        .push
        .clear_stdin(&AgentName::parse("review").unwrap());
    let sent = ok(
        &frontend,
        "send_message",
        json!({
            "to": ["review"], "proposal": "P-1", "body": "Check the rename."
        }),
    )
    .await;
    let inbox = ok(&review, "get_inbox", pin.clone()).await;
    assert_eq!(inbox["reviewer_bound"], true);
    assert!(
        inbox["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|message| message["id"] == sent["id"])
    );
    let mut ack = pin.clone();
    ack["ids"] = json!([sent["id"]]);
    let done = ok(&review, "acknowledge_message", ack.clone()).await;
    assert_eq!(done["reviewer_bound"], true);
    assert_eq!(done["acknowledged"], ack["ids"]);
    let mut send = pin.clone();
    send["to"] = json!(["frontend"]);
    send["body"] = json!("Was the old name public?");
    let answer = ok(&review, "send_message", send.clone()).await;
    assert_eq!(answer["reviewer_bound"], true);
    assert_eq!(answer["awaiting_answer"], false);
    let mut ask = send.clone();
    ask["to"] = json!(["humans"]);
    ask["asks_human"] = json!(true);
    let question = ok(&review, "send_message", ask).await;
    assert_eq!(question["awaiting_answer"], true);
    let inbox = ok(&frontend, "get_inbox", json!({})).await;
    assert!(
        inbox["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|message| message["id"] == answer["id"] && message["proposal"] == "P-1")
    );

    ok(&review, "release_review", json!({"id": "P-1"})).await;
    for (tool, args) in [
        ("send_message", send),
        ("get_inbox", pin),
        ("acknowledge_message", ack),
    ] {
        let denied = err(&review, tool, args).await;
        assert_eq!(denied["code"], "review_claim_required");
    }
    fx.handle.workers.shutdown().await;
}

#[tokio::test]
async fn an_omp_reviewer_never_starts_on_a_claude_code_login_a_hand_edit_selected() {
    use fold_core::ManualClock;

    use crate::accounts::{accounts_with_two, host_accounts};

    let fx = Fixture::new().await;
    let frontend = connect(&fx, "frontend").await;
    open_p1(&fx, &frontend).await;
    let (_accounts, dir) = accounts_with_two(&ManualClock::new());
    let mut fake = FakeClaude::new("init");
    host_accounts(&mut fake, &dir, true);
    fx.handle.workers.set_launcher(fake.launcher.clone());
    // Settings would refuse this selection; a hand edit of the file bypasses it.
    std::fs::write(
        fx.handle.paths.config(),
        "account = \"work-a\"\n[roles.reviewer]\nruntime = \"omp\"\nmodel = \"anthropic/claude-opus-5-5\"\n",
    )
    .unwrap();
    let lead = fx.agent("review-lead").await;
    grant_role(&fx, "review-lead", Role::ReviewLead).await;
    let refused = fx
        .agents()
        .start_worker(
            &lead,
            StartWorker {
                role: Some(Role::Reviewer),
                name: Some(AgentName::parse("review").unwrap()),
                proposals: vec!["P-1".parse().unwrap()],
                ..StartWorker::default()
            },
        )
        .await
        .unwrap_err();
    assert_eq!(refused.log_code(), "account_runtime_mismatch");
    // Only a person chooses the login, so the review lead asks one.
    let fold_daemon::services::agents::AgentError::Fold(refused) = refused else {
        panic!("{refused:?}");
    };
    let hint = refused.hint().unwrap();
    assert!(
        hint.starts_with("ask a human to add an omp login to work-a (`fld account login work-a --provider anthropic --runtime omp` on the host) or select default"),
        "{hint}"
    );
    assert!(fake.runs_of("review").is_empty());
    let mut conn = fx.handle.store.read().acquire().await.unwrap();
    let row =
        fold_store::agents::find_worker_process(&mut conn, &AgentName::parse("review").unwrap())
            .await
            .unwrap();
    assert!(row.is_none());
    fx.handle.workers.shutdown().await;
}

#[tokio::test]
async fn a_claude_code_reviewer_never_starts_on_an_account_that_has_only_an_omp_login() {
    use fold_core::{Clock as _, ManualClock};

    use crate::accounts::{accounts_with_two, host_accounts};

    let fx = Fixture::new().await;
    let frontend = connect(&fx, "frontend").await;
    open_p1(&fx, &frontend).await;
    let clock = ManualClock::new();
    let (_accounts, dir) = accounts_with_two(&clock);
    let mut fake = FakeClaude::new("init");
    host_accounts(&mut fake, &dir, true);
    fx.handle.workers.set_launcher(fake.launcher.clone());
    let index = fold_daemon::services::agents::accounts::omp::index_path(&dir);
    std::fs::write(
        &index,
        json!({"accounts": [{
            "name": "omp-a", "provider": "anthropic", "profile": "fold-omp-a", "added_at": clock.now(),
            "identity": "b".repeat(64), "rpc_identity": "a".repeat(64), "key": "a".repeat(32)
        }]})
        .to_string(),
    )
    .unwrap();
    std::fs::set_permissions(&index, std::os::unix::fs::PermissionsExt::from_mode(0o600)).unwrap();
    // Settings would refuse this selection; a hand edit of the file bypasses it.
    std::fs::write(fx.handle.paths.config(), "account = \"omp-a\"\n").unwrap();
    let lead = fx.agent("review-lead").await;
    grant_role(&fx, "review-lead", Role::ReviewLead).await;
    let refused = fx
        .agents()
        .start_worker(
            &lead,
            StartWorker {
                role: Some(Role::Reviewer),
                name: Some(AgentName::parse("review").unwrap()),
                proposals: vec!["P-1".parse().unwrap()],
                ..StartWorker::default()
            },
        )
        .await
        .unwrap_err();
    let fold_daemon::services::agents::AgentError::Fold(refused) = refused else {
        panic!("{refused:?}");
    };
    assert_eq!(refused.code(), "account_runtime_mismatch");
    // Only a person adds the login or chooses another account, so the review lead asks one.
    assert_eq!(
        refused.hint(),
        Some(
            "ask a human to add a Claude Code login to omp-a (`fld account login omp-a` on the host) or select default (Claude Code's own login) in Settings → Accounts"
        )
    );
    assert!(fake.runs_of("review").is_empty());
    let mut conn = fx.handle.store.read().acquire().await.unwrap();
    let row =
        fold_store::agents::find_worker_process(&mut conn, &AgentName::parse("review").unwrap())
            .await
            .unwrap();
    assert!(row.is_none());
    fx.handle.workers.shutdown().await;
}

#[tokio::test]
async fn an_existing_unbound_adapter_cannot_inherit_an_omp_assignment() {
    use fold_core::config::Runtime;
    const ASTRA: &str = "openai-codex/gpt-6.3-astra";
    use fold_store::agents;

    let fx = Fixture::new().await;
    let frontend = connect(&fx, "frontend").await;
    open_p1(&fx, &frontend).await;
    let review = reviewer(&fx).await;
    give_p1(&fx).await;
    let name = AgentName::parse("review").unwrap();
    fx.handle
        .store
        .write(async |tx| {
            let row = agents::find_worker_process(tx.conn(), &name)
                .await?
                .unwrap();
            agents::routes::plan(tx, row.id, Runtime::Omp, Some(ASTRA)).await
        })
        .await
        .unwrap();
    let mut names: Vec<_> = review
        .list_all_tools()
        .await
        .unwrap()
        .into_iter()
        .map(|tool| tool.name.to_string())
        .collect();
    names.sort();
    assert_eq!(
        names,
        [
            "acknowledge_message",
            "create_review_checkout",
            "get_inbox",
            "get_proposal",
            "get_proposal_diff",
            "send_message",
            "submit_review",
            "submit_review_fix",
        ]
    );
    for (tool, args) in [
        ("get_proposal", json!({"id": "P-1"})),
        ("get_inbox", json!({})),
        ("release_review", json!({"id": "P-1"})),
        ("create_review_checkout", json!({"id": "P-1"})),
        (
            "submit_review_fix",
            json!({"id": "P-1", "version": 1, "fixes": [], "checks": "none", "intent": whole_change_json(&["a.txt"])}),
        ),
        (
            "submit_review",
            json!({"id": "P-1", "version": 1, "verdict": "approve", "body": "ok"}),
        ),
        (
            "submit_review",
            json!({"id": "P-1", "version": 1, "reviewer_session": "guess", "verdict": "approve", "body": "ok"}),
        ),
    ] {
        let denied = err(&review, tool, args).await;
        assert_eq!(denied["code"], "worker_peer_refused");
    }
    let mut session = fx.agents().start_session(7).await.unwrap();
    let refused = fx
        .agents()
        .register_agent(&mut session, &name, &[])
        .await
        .unwrap_err();
    assert_eq!(refused.log_code(), "worker_peer_refused");
    let view = ok(&frontend, "get_proposal", json!({"id": "P-1"})).await;
    assert_eq!(view["claim"]["holder"], "review");
    assert_eq!(view["reviews"], json!([]));
}

#[tokio::test]
async fn a_released_assignment_does_not_authorize_a_pinned_read() {
    let fx = Fixture::new().await;
    let frontend = connect(&fx, "frontend").await;
    open_p1(&fx, &frontend).await;
    let (_fake, review, session, _) = start_reviewer(&fx, &["P-1"]).await;
    ok(&review, "release_review", json!({"id": "P-1"})).await;
    let denied = err(
        &review,
        "get_proposal",
        json!({"id": "P-1", "version": 1, "detail": "full", "reviewer_session": session}),
    )
    .await;
    assert_eq!(denied["code"], "review_claim_required");
    let view = ok(&review, "get_proposal", json!({"id": "P-1"})).await;
    assert_eq!(view["claim"], Value::Null);
    fx.handle.workers.shutdown().await;
}

#[tokio::test]
async fn a_batch_reviewer_cannot_pin_one_members_diff() {
    let fx = Fixture::new().await;
    let frontend = connect(&fx, "frontend").await;
    open_p1(&fx, &frontend).await;
    fx.proposal(&fx.agent("backend").await, 2, "pub fn z() {}\n")
        .await;
    let (_fake, review, session, _) = start_reviewer(&fx, &["P-1", "P-2"]).await;
    let denied = err(
        &review,
        "get_proposal_diff",
        json!({"id": "P-1", "version": 1, "path": "src/lib.rs", "reviewer_session": session}),
    )
    .await;
    assert_eq!(denied["code"], "review_claim_required");
    fx.handle.workers.shutdown().await;
}

#[tokio::test]
async fn get_proposal_names_the_tasks_that_need_the_proposals_task() {
    let fx = Fixture::new().await;
    fx.handle
        .tasks
        .add_dependency(
            &human("tanim"),
            "T-2".parse().unwrap(),
            "T-1".parse().unwrap(),
        )
        .await
        .unwrap();
    let frontend = connect(&fx, "frontend").await;
    let review = reviewer(&fx).await;
    open_p1(&fx, &frontend).await;
    let view = ok(&review, "get_proposal", json!({"id": "P-1"})).await;
    assert_eq!(view["needs"], json!([]));
    assert_eq!(
        view["needed_by"],
        json!([{"id": "T-2", "title": "export", "status": "backlog"}])
    );
    let alone = connect(&fx, "backend").await;
    let error = err(&alone, "get_proposal", json!({"id": "P-9"})).await;
    assert_eq!(error["code"], "proposal_not_found");
}

#[tokio::test]
async fn version_arguments_take_a_number_a_numeric_text_or_v_and_digits() {
    let fx = Fixture::new().await;
    let frontend = connect(&fx, "frontend").await;
    let review = reviewer(&fx).await;
    open_p1(&fx, &frontend).await;
    for given in [json!(1), json!("1"), json!("v1")] {
        let view = ok(
            &review,
            "get_proposal",
            json!({"id": "P-1", "version": given}),
        )
        .await;
        assert_eq!(view["version"], "v1", "{given}");
        let diff = ok(
            &review,
            "get_proposal_diff",
            json!({"id": "P-1", "version": given}),
        )
        .await;
        assert_eq!(diff["version"], "v1", "{given}");
        let comments = ok(
            &review,
            "get_review_comments",
            json!({"id": "P-1", "version": given}),
        )
        .await;
        assert!(comments.is_object(), "{given}");
    }
    for wrong in [
        json!("V1"),
        json!("v"),
        json!("1.0"),
        json!("first"),
        json!(-1),
    ] {
        let error = err(
            &review,
            "get_proposal",
            json!({"id": "P-1", "version": wrong}),
        )
        .await;
        assert_eq!(error["code"], "invalid_request", "{wrong}");
        assert_eq!(error["details"]["field"], "version", "{wrong}");
        let error = err(
            &review,
            "get_proposal_diff",
            json!({"id": "P-1", "since": wrong}),
        )
        .await;
        assert_eq!(error["details"]["field"], "since", "{wrong}");
    }
    give_p1(&fx).await;
    ok(
        &review,
        "submit_review",
        json!({"id": "P-1", "version": "v1", "verdict": "approve", "body": "good"}),
    )
    .await;
    // `version` is the alias agents send for `expected_version`.
    let error = err(
        &review,
        "integrate_proposal",
        json!({"id": "P-1", "version": "v2"}),
    )
    .await;
    assert_eq!(error["code"], "stale_version");
    assert_eq!(
        error["details"],
        json!({"expected_version": 2, "current_version": 1})
    );
    let integrated = ok(
        &review,
        "integrate_proposal",
        json!({"id": "P-1", "expected_version": "1"}),
    )
    .await;
    assert_eq!(integrated["result"], "succeeded");
    let schema = review
        .list_all_tools()
        .await
        .unwrap()
        .into_iter()
        .find(|tool| tool.name == "submit_review")
        .unwrap()
        .input_schema;
    assert_eq!(
        schema["properties"]["version"]["type"], "integer",
        "{schema:?}"
    );
}

/// After `request_changes` on v1 the reviewer reads only what v2 changed, and a `new` comment on those lines lands on v2. Another agent, such as a new reviewer, reads the same earlier verdict.
#[tokio::test]
async fn a_reviewer_reads_only_the_change_since_the_last_verdict() {
    let fx = Fixture::new().await;
    let frontend = connect(&fx, "frontend").await;
    let review = connect(&fx, "review").await;
    ok(&frontend, "create_workspace", json!({"task": "T-1"})).await;
    fx.write(1, "src/lib.rs", "pub fn y() {}\n");
    fx.write(1, "README.md", "# demo v1\n");
    ok(
        &frontend,
        "create_proposal",
        json!({"intent": "Make the change the task asks for.", "task": "T-1", "title": "Rename x"}),
    )
    .await;
    let first = ok(&review, "get_proposal", json!({"id": "P-1"})).await;
    assert_eq!(first["last_reviewed"], Value::Null);
    ok(
        &review,
        "submit_review",
        json!({"id": "P-1", "version": 1, "verdict": "request_changes", "body": "add z"}),
    )
    .await;
    fx.write(1, "src/lib.rs", "pub fn y() {}\npub fn z() {}\n");
    ok(
        &frontend,
        "update_proposal",
        json!({"intent": "Make the change the task asks for.", "id": "P-1"}),
    )
    .await;

    let view = ok(&review, "get_proposal", json!({"id": "P-1"})).await;
    assert_eq!(view["last_reviewed"], "v1");
    assert_eq!(view["reviews"][0]["body"], "add z");
    assert_eq!(
        view["reviews"][0]["body_chars"], 5,
        "a review of an earlier version"
    );
    let full = ok(
        &review,
        "get_proposal",
        json!({"id": "P-1", "detail": "full"}),
    )
    .await;
    assert_eq!(full["reviews"][0].get("body_chars"), None);
    let since = ok(
        &review,
        "get_proposal_diff",
        json!({"id": "P-1", "since": 1}),
    )
    .await;
    assert_eq!(since["version"], "v2");
    assert_eq!(since["since"], "v1");
    assert_eq!(since["last_reviewed"], "v1");
    assert_eq!(
        since["files"],
        json!([{"path": "src/lib.rs", "change": "modified", "added": 1, "removed": 0}])
    );
    assert_eq!(
        since["earlier"],
        json!({"files": 2, "added": 2, "removed": 2})
    );
    assert_eq!(since["new_files"], json!([]));
    assert_eq!(since["base_moved"], false);
    assert_eq!(since["base_conflicts"], json!([]));
    assert_eq!(since["suggested_scope"], "change", "one line of four");
    assert_eq!(since["scope_rules"], json!([]));
    let full = ok(&review, "get_proposal_diff", json!({"id": "P-1"})).await;
    assert_eq!(full["since"], Value::Null);
    assert_eq!(full.get("earlier"), None);
    assert_eq!(full.get("suggested_scope"), None);
    assert_eq!(full["from"], "r1");
    assert_eq!(
        full["totals"],
        json!({"files": 2, "added": 3, "removed": 2})
    );

    let hunks = ok(
        &review,
        "get_proposal_diff",
        json!({"id": "P-1", "since": 1, "path": "src/lib.rs"}),
    )
    .await;
    assert_eq!(
        hunks["hunks"],
        json!([{"header": "@@ -1,1 +1,2 @@", "lines": [" 1 pub fn y() {}\n", "+2 pub fn z() {}\n"]}])
    );
    ok(
        &review,
        "submit_review",
        json!({"id": "P-1", "version": 2, "verdict": "comment", "body": "", "comments": [
            {"path": "src/lib.rs", "start_line": 2, "end_line": 2, "side": "new", "body": "document z"},
        ]}),
    )
    .await;
    let comments = ok(&review, "get_review_comments", json!({"id": "P-1"})).await;
    let comment = comments["comments"]
        .as_array()
        .unwrap()
        .iter()
        .find(|comment| comment["body"] == "document z")
        .unwrap();
    assert_eq!(comment["version"], "v2");
    assert_eq!(comment["side"], "new");
    assert_eq!(
        (&comment["start_line"], &comment["end_line"]),
        (&json!(2), &json!(2))
    );
    assert_eq!(comment["outdated"], false);

    let next = connect(&fx, "reviewer-2").await;
    let view = ok(&next, "get_proposal", json!({"id": "P-1"})).await;
    assert_eq!(view["last_reviewed"], "v1");
    let stale = err(
        &next,
        "submit_review",
        json!({"id": "P-1", "version": 1, "verdict": "request_changes", "body": "test z"}),
    )
    .await;
    assert_eq!(stale["code"], "stale_version");
    assert_eq!(stale["details"]["current_version"], 2);
    ok(
        &next,
        "submit_review",
        json!({"id": "P-1", "version": 2, "verdict": "request_changes", "body": "test z"}),
    )
    .await;
    let view = ok(&next, "get_proposal", json!({"id": "P-1"})).await;
    assert_eq!(view["last_reviewed"], "v1");
    let first = ok(&next, "get_proposal", json!({"id": "P-1", "version": 1})).await;
    assert_eq!(first["last_reviewed"], Value::Null);
    let since = ok(
        &next,
        "get_proposal_diff",
        json!({"id": "P-1", "since": 1, "path": "src/lib.rs"}),
    )
    .await;
    assert_eq!(
        (&since["version"], &since["since"], &since["last_reviewed"]),
        (&json!("v2"), &json!("v1"), &json!("v1"))
    );

    let error = err(
        &review,
        "get_proposal_diff",
        json!({"id": "P-1", "since": 2}),
    )
    .await;
    assert_eq!(error["code"], "invalid_request");
    let error = err(
        &review,
        "get_proposal_diff",
        json!({"id": "P-1", "since": 1, "version": 5}),
    )
    .await;
    assert_eq!(error["code"], "proposal_not_found");
}

/// Opens `P-2` for `T-2` with `files` written by `backend`, approves it and integrates it as `r2`, so main moves under the frontend's workspace.
#[cfg(test)]
async fn integrate_p2(fx: &Fixture, backend: &Client, review: &Client, files: &[(&str, &str)]) {
    ok(backend, "create_workspace", json!({"task": "T-2"})).await;
    for (path, content) in files {
        fx.write(2, path, content);
    }
    ok(
        backend,
        "create_proposal",
        json!({"intent": "Make the change the task asks for.", "task": "T-2", "title": "Export"}),
    )
    .await;
    ok(
        review,
        "submit_review",
        json!({"id": "P-2", "version": 1, "verdict": "approve", "body": "good"}),
    )
    .await;
    let integrated = ok(review, "integrate_proposal", json!({"id": "P-2"})).await;
    assert_eq!(integrated["revision"], "r2");
}

/// The worker syncs with a newer main between versions: the change since v1 holds only the worker's own edits, never the files main gained, and names the file the earlier version did not change.
#[tokio::test]
async fn a_change_since_an_earlier_version_leaves_out_what_main_gained() {
    let fx = Fixture::new().await;
    let frontend = connect(&fx, "frontend").await;
    let backend = connect(&fx, "backend").await;
    let review = reviewer(&fx).await;
    open_p1(&fx, &frontend).await;
    ok(
        &review,
        "submit_review",
        json!({"id": "P-1", "version": 1, "verdict": "request_changes", "body": "add z"}),
    )
    .await;
    integrate_p2(
        &fx,
        &backend,
        &review,
        &[
            ("README.md", "# demo from main\n"),
            ("docs/guide.md", "guide\n"),
        ],
    )
    .await;
    let synced = ok(&frontend, "sync_workspace", json!({"ws": "ws-1"})).await;
    assert_eq!(synced["base"], "r2");
    assert_eq!(synced["conflicted"], json!([]));
    fx.write(1, "src/lib.rs", "pub fn y() {}\npub fn z() {}\n");
    fx.write(1, "src/extra.rs", "pub fn extra() {}\n");
    ok(
        &frontend,
        "update_proposal",
        json!({"intent": "Make the change the task asks for.", "id": "P-1"}),
    )
    .await;
    let view = ok(&review, "get_proposal", json!({"id": "P-1"})).await;
    assert_eq!(view["base"], "r2");

    let since = ok(
        &review,
        "get_proposal_diff",
        json!({"id": "P-1", "since": 1}),
    )
    .await;
    assert_eq!(
        since["files"],
        json!([
            {"path": "src/extra.rs", "change": "added", "added": 1, "removed": 0},
            {"path": "src/lib.rs", "change": "modified", "added": 1, "removed": 0},
        ])
    );
    assert_eq!(
        since["totals"],
        json!({"files": 2, "added": 2, "removed": 0})
    );
    assert_eq!(
        since["earlier"],
        json!({"files": 1, "added": 1, "removed": 1})
    );
    assert_eq!(since["new_files"], json!(["src/extra.rs"]));
    assert_eq!(since["base_moved"], true);
    assert_eq!(since["base_conflicts"], json!([]));
    assert_eq!(since["suggested_scope"], "full");
    assert_eq!(since["scope_rules"], json!(["new_files", "large_delta"]));
    let hunks = ok(
        &review,
        "get_proposal_diff",
        json!({"id": "P-1", "since": 1, "path": "src/lib.rs"}),
    )
    .await;
    assert_eq!(
        hunks["hunks"],
        json!([{"header": "@@ -1,1 +1,2 @@", "lines": [" 1 pub fn y() {}\n", "+2 pub fn z() {}\n"]}])
    );
    let error = err(
        &review,
        "get_proposal_diff",
        json!({"id": "P-1", "since": 1, "path": "README.md"}),
    )
    .await;
    assert_eq!(error["code"], "path_not_in_comparison");
    let full = ok(&review, "get_proposal_diff", json!({"id": "P-1"})).await;
    assert_eq!(full["from"], "r2");
    assert_eq!(
        full["totals"],
        json!({"files": 2, "added": 3, "removed": 1})
    );
}

/// When the earlier version and main changed the same lines, the worker merged main by hand: the change since v1 names that file, and shows it against the earlier version's own content.
#[tokio::test]
async fn a_change_since_an_earlier_version_names_the_files_merged_by_hand() {
    let fx = Fixture::new().await;
    let frontend = connect(&fx, "frontend").await;
    let backend = connect(&fx, "backend").await;
    let review = reviewer(&fx).await;
    open_p1(&fx, &frontend).await;
    ok(
        &review,
        "submit_review",
        json!({"id": "P-1", "version": 1, "verdict": "request_changes", "body": "rebase"}),
    )
    .await;
    integrate_p2(
        &fx,
        &backend,
        &review,
        &[("src/lib.rs", "pub fn w() {}\n"), ("README.md", "# main\n")],
    )
    .await;
    let synced = ok(&frontend, "sync_workspace", json!({"ws": "ws-1"})).await;
    assert_eq!(synced["conflicted"], json!(["src/lib.rs"]));
    fx.write(1, "src/lib.rs", "pub fn w() {}\npub fn y() {}\n");
    ok(
        &frontend,
        "record_changes",
        json!({"ws": "ws-1", "message": "Keep both functions"}),
    )
    .await;
    ok(
        &frontend,
        "update_proposal",
        json!({"intent": "Make the change the task asks for.", "id": "P-1"}),
    )
    .await;

    let since = ok(
        &review,
        "get_proposal_diff",
        json!({"id": "P-1", "since": 1}),
    )
    .await;
    assert_eq!(
        since["files"],
        json!([{"path": "src/lib.rs", "change": "modified", "added": 1, "removed": 0}])
    );
    assert_eq!(since["new_files"], json!([]));
    assert_eq!(since["base_moved"], true);
    assert_eq!(since["base_conflicts"], json!(["src/lib.rs"]));
    assert_eq!(since["suggested_scope"], "full");
    assert_eq!(since["scope_rules"], json!(["base_conflicts"]));
}

#[tokio::test]
async fn update_proposal_adds_the_next_version() {
    let fx = Fixture::new().await;
    let frontend = connect(&fx, "frontend").await;
    let backend = connect(&fx, "backend").await;
    open_p1(&fx, &frontend).await;
    fx.write(1, "src/lib.rs", "pub fn z() {}\n");
    let updated = ok(
        &frontend,
        "update_proposal",
        json!({"intent": "Make the change the task asks for.", "id": "P-1", "evidence": "all tests pass"}),
    )
    .await;
    assert_eq!(
        updated,
        json!({"id": "P-1", "version": "v2", "state": "open", "task": "T-1", "status": "review"})
    );
    let error = err(
        &backend,
        "update_proposal",
        json!({"intent": "Make the change the task asks for.", "id": "P-1"}),
    )
    .await;
    assert_eq!(error["code"], "not_proposal_author");
}

#[tokio::test]
async fn close_proposal_closes_it() {
    let fx = Fixture::new().await;
    let frontend = connect(&fx, "frontend").await;
    open_p1(&fx, &frontend).await;
    let error = err(
        &frontend,
        "close_proposal",
        json!({"id": "P-1", "reason": " "}),
    )
    .await;
    assert_eq!(error["code"], "invalid_request");
    let closed = ok(
        &frontend,
        "close_proposal",
        json!({"id": "P-1", "reason": "wrong approach"}),
    )
    .await;
    assert_eq!(closed["state"], "closed");
    assert_eq!(closed["status"], "in_progress");
}

#[tokio::test]
async fn claim_review_names_the_holder_and_release_review_gives_it_up() {
    let fx = Fixture::new().await;
    let frontend = connect(&fx, "frontend").await;
    let review = main_reviewer(&fx).await;
    open_p1(&fx, &frontend).await;
    let error = err(&frontend, "claim_review", json!({"id": "P-1"})).await;
    assert_eq!(error["code"], "author_cannot_review");
    // The main agent may claim this review and its author may not; both get the same step.
    for client in [&review, &frontend] {
        let error = err(client, "release_review", json!({"id": "P-1"})).await;
        assert_eq!(error["code"], "claim_not_found");
        assert_eq!(
            error["hint"],
            "the proposal has no review claim, so nothing is released: call get_proposal to see its state"
        );
    }
    ok(&frontend, "get_proposal", json!({"id": "P-1"})).await;
    let claim = ok(&review, "claim_review", json!({"id": "P-1"})).await;
    assert_eq!(claim["id"], "P-1");
    assert_eq!(claim["holder"], "review");
    assert_eq!(claim["stale"], false);
    let released = ok(
        &review,
        "release_review",
        json!({"id": "P-1", "reason": "out of time"}),
    )
    .await;
    assert_eq!(released, json!({"id": "P-1", "released": true}));
    let view = ok(&review, "get_proposal", json!({"id": "P-1"})).await;
    assert_eq!(view["claim"], Value::Null);
}

#[tokio::test]
async fn create_review_checkout_gives_the_path_and_version() {
    let fx = Fixture::new().await;
    let frontend = connect(&fx, "frontend").await;
    let review = reviewer(&fx).await;
    open_p1(&fx, &frontend).await;
    let error = err(&review, "create_review_checkout", json!({"id": "P-1"})).await;
    assert_eq!(error["code"], "review_claim_required");
    give_p1(&fx).await;
    let checkout = ok(&review, "create_review_checkout", json!({"id": "P-1"})).await;
    assert_eq!(checkout["version"], "v1");
    assert_eq!(checkout["path"], ".fold/ws/review-p-1");
    assert!(checkout["workspace"].as_str().unwrap().starts_with("ws-"));
    let copied = fx
        .project
        .paths()
        .root()
        .join(".fold/ws/review-p-1/src/lib.rs");
    assert_eq!(std::fs::read_to_string(copied).unwrap(), "pub fn y() {}\n");
}

#[tokio::test]
async fn get_workspace_changes_reads_the_callers_own_review_checkout_only() {
    let fx = Fixture::new().await;
    let frontend = connect(&fx, "frontend").await;
    let review = reviewer(&fx).await;
    open_p1(&fx, &frontend).await;
    give_p1(&fx).await;
    let checkout = ok(&review, "create_review_checkout", json!({"id": "P-1"})).await;
    let ws = checkout["workspace"].clone();
    let root = fx.project.paths().root().join(".fold/ws/review-p-1");
    std::fs::write(root.join("src/lib.rs"), "pub fn y() -> u8 { 1 }\n").unwrap();
    std::fs::write(root.join("notes.txt"), "one\ntwo\n").unwrap();

    let changes = ok(&review, "get_workspace_changes", json!({"ws": ws})).await;
    assert_eq!(changes["workspace"], ws);
    assert_eq!(changes["kind"], "review_checkout");
    let paths: Vec<&str> = changes["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|file| file["path"].as_str().unwrap())
        .collect();
    assert_eq!(paths, ["notes.txt", "src/lib.rs"], "{changes}");
    assert_eq!(changes["files"][0]["change"], "added");
    assert_eq!(changes["files"][0]["added"], 2);
    assert_eq!(changes["totals"]["files"], 2);

    let other = err(&frontend, "get_workspace_changes", json!({"ws": ws})).await;
    let missing = err(&frontend, "get_workspace_changes", json!({"ws": "ws-99"})).await;
    assert_eq!(other["code"], "workspace_not_found");
    assert_eq!(missing["code"], "workspace_not_found");
    assert_eq!(other["hint"], missing["hint"]);
    assert_eq!(
        other["message"]
            .as_str()
            .unwrap()
            .replace(ws.as_str().unwrap(), "ws-99"),
        missing["message"]
    );

    let own = ok(&frontend, "get_workspace_changes", json!({"ws": "ws-1"})).await;
    assert!(own.get("kind").is_none(), "{own}");
}

#[tokio::test]
async fn submit_review_fix_makes_the_reviewers_version_and_the_reviewer_approves_it() {
    let fx = Fixture::new().await;
    let frontend = connect(&fx, "frontend").await;
    let review = reviewer(&fx).await;
    open_p1(&fx, &frontend).await;
    give_p1(&fx).await;
    ok(&review, "create_review_checkout", json!({"id": "P-1"})).await;
    let file = fx
        .project
        .paths()
        .root()
        .join(".fold/ws/review-p-1/src/lib.rs");
    std::fs::write(file, "pub fn y() -> u8 { 1 }\n").unwrap();
    let arguments = json!({
        "id": "P-1",
        "version": 1,
        "fixes": [{"path": "src/lib.rs", "reason": "y returns 1 as the task asks"}],
        "checks": "cargo test: 1 passed",
        "intent": {"summary": "Makes y return 1 as the task asks; nothing else changes.", "parts": [{"name": "Return 1", "does": "y returns 1.", "files": ["src/lib.rs"]}]},
    });
    let error = err(&frontend, "submit_review_fix", arguments.clone()).await;
    assert_eq!(error["code"], "author_cannot_review");
    assert!(error["hint"].as_str().unwrap().contains("update_proposal"));
    let mut long = arguments.clone();
    long["fixes"][0]["reason"] = json!("é".repeat(501));
    let error = err(&review, "submit_review_fix", long).await;
    assert_eq!(error["code"], "invalid_request");
    assert_eq!(
        error["message"],
        "fixes[0].reason is 501 characters; it must be one line of 1 to 500 characters"
    );
    assert_eq!(
        error["details"],
        json!({"field": "fixes[0].reason", "length": 501, "max_chars": 500})
    );
    assert!(!error.to_string().contains("éé"), "{error}");

    let fixed = ok(&review, "submit_review_fix", arguments.clone()).await;
    assert_eq!(fixed["id"], "P-1");
    assert_eq!(fixed["version"], "v2");
    assert_eq!(fixed["from_version"], "v1");
    assert_eq!(fixed["checkout"], "ws-2");
    assert_eq!(fixed["status"], "review");
    assert!(fixed["changeset"].as_str().unwrap().starts_with("C-"));
    let view = ok(
        &review,
        "get_proposal",
        json!({"id": "P-1", "detail": "full"}),
    )
    .await;
    assert_eq!(view["versions"][1]["created_by"], "review");
    assert_eq!(view["versions"][1]["reviewer_fix"], true);
    assert_eq!(view["versions"][0].get("reviewer_fix"), None);
    assert!(
        view["evidence"]
            .as_str()
            .unwrap()
            .starts_with("Review fixes by review on v1:")
    );
    let error = err(&review, "submit_review_fix", arguments).await;
    assert_eq!(error["code"], "stale_version");

    ok(
        &review,
        "submit_review",
        json!({"id": "P-1", "version": 2, "verdict": "approve", "body": "Fix: src/lib.rs (y returns 1). cargo test: 1 passed"}),
    )
    .await;
}

#[tokio::test]
async fn submit_review_returns_the_verdict_and_comment_ids() {
    let fx = Fixture::new().await;
    let frontend = connect(&fx, "frontend").await;
    let backend = connect(&fx, "backend").await;
    open_p1(&fx, &frontend).await;
    let error = err(
        &frontend,
        "submit_review",
        json!({"id": "P-1", "version": 1, "verdict": "comment", "body": "mine"}),
    )
    .await;
    assert_eq!(error["code"], "author_cannot_review");
    let error = err(
        &backend,
        "submit_review",
        json!({"id": "P-1", "version": 1, "verdict": "maybe", "body": "?"}),
    )
    .await;
    assert_eq!(error["code"], "invalid_request");
    let error = err(
        &backend,
        "submit_review",
        json!({"id": "P-1", "version": 1, "verdict": "comment", "body": "", "comments": [
            {"path": "src/lib.rs", "start_line": 1, "body": "no side"},
        ]}),
    )
    .await;
    assert_eq!(error["code"], "invalid_request");
    let error = err(
        &backend,
        "submit_review",
        json!({"id": "P-1", "version": 1, "verdict": "comment", "body": "", "comments": [
            {"path": "src/lib.rs", "start_line": 4, "end_line": 9, "side": "new", "body": "far"},
        ]}),
    )
    .await;
    assert_eq!(error["code"], "invalid_comment_range");
    let submitted = ok(
        &backend,
        "submit_review",
        json!({"id": "P-1", "version": 1, "verdict": "request_changes", "body": "rename back", "comments": [
            {"path": "src/lib.rs", "start_line": 1, "end_line": 1, "side": "old", "body": "keep x"},
            {"body": "and add a test"},
        ]}),
    )
    .await;
    assert_eq!(
        submitted,
        json!({
            "id": "P-1",
            "version": "v1",
            "verdict": "request_changes",
            "comments": ["rc-1", "rc-2"],
            "state": "open",
            "turn": "with_author",
        })
    );
}

#[tokio::test]
async fn get_review_comments_marks_outdated_comments() {
    let fx = Fixture::new().await;
    let frontend = connect(&fx, "frontend").await;
    let backend = connect(&fx, "backend").await;
    open_p1(&fx, &frontend).await;
    ok(
        &backend,
        "submit_review",
        json!({"id": "P-1", "version": 1, "verdict": "comment", "body": "", "comments": [
            {"path": "src/lib.rs", "start_line": 1, "end_line": 1, "side": "new", "body": "why y"},
        ]}),
    )
    .await;
    let comments = ok(&frontend, "get_review_comments", json!({"id": "P-1"})).await;
    assert_eq!(
        comments,
        json!({"comments": [{
            "id": "rc-1",
            "version": "v1",
            "author": "backend",
            "verdict": "comment",
            "body": "why y",
            "outdated": false,
            "path": "src/lib.rs",
            "side": "new",
            "start_line": 1,
            "end_line": 1,
        }]})
    );
    fx.write(1, "src/lib.rs", "pub fn z() {}\n");
    ok(
        &frontend,
        "update_proposal",
        json!({"intent": "Make the change the task asks for.", "id": "P-1"}),
    )
    .await;
    let outdated = ok(
        &frontend,
        "get_review_comments",
        json!({"id": "P-1", "version": 1}),
    )
    .await;
    assert_eq!(outdated["comments"][0]["outdated"], true);
    let error = err(
        &frontend,
        "get_review_comments",
        json!({"id": "P-1", "version": 9}),
    )
    .await;
    assert_eq!(error["code"], "proposal_not_found");
}

#[tokio::test]
async fn integrate_proposal_publishes_the_next_revision() {
    let fx = Fixture::new().await;
    let frontend = connect(&fx, "frontend").await;
    let review = reviewer(&fx).await;
    open_p1(&fx, &frontend).await;
    let error = err(&review, "integrate_proposal", json!({"id": "P-1"})).await;
    assert_eq!(error["code"], "not_approved");
    ok(
        &review,
        "submit_review",
        json!({"id": "P-1", "version": 1, "verdict": "approve", "body": "good"}),
    )
    .await;
    let error = err(&frontend, "integrate_proposal", json!({"id": "P-1"})).await;
    assert_eq!(error["code"], "author_cannot_integrate");
    let error = err(
        &review,
        "integrate_proposal",
        json!({"id": "P-1", "expected_version": 2}),
    )
    .await;
    assert_eq!(error["code"], "stale_version");
    assert_eq!(
        error["details"],
        json!({"expected_version": 2, "current_version": 1})
    );
    let integrated = ok(
        &review,
        "integrate_proposal",
        json!({"id": "P-1", "expected_version": 1}),
    )
    .await;
    assert_eq!(
        integrated,
        json!({"id": "P-1", "result": "succeeded", "revision": "r2"})
    );
    let view = ok(&review, "get_proposal", json!({"id": "P-1"})).await;
    assert_eq!(view["state"], "integrated");
    assert_eq!(view["task"]["status"], "done");
}

#[tokio::test]
async fn integration_conflicted_lists_files_and_kinds() {
    let fx = Fixture::new().await;
    let frontend = connect(&fx, "frontend").await;
    let review = reviewer(&fx).await;
    open_p1(&fx, &frontend).await;
    let backend = fx.agent("backend").await;
    fx.proposal(&backend, 2, "pub fn w() {}\n").await;
    for id in ["P-1", "P-2"] {
        ok(
            &review,
            "submit_review",
            json!({"id": id, "version": 1, "verdict": "approve", "body": "good"}),
        )
        .await;
    }
    ok(&review, "integrate_proposal", json!({"id": "P-2"})).await;
    let error = err(&review, "integrate_proposal", json!({"id": "P-1"})).await;
    assert_eq!(error["code"], "integration_conflicted");
    assert_eq!(
        error["details"],
        json!({"proposal": "P-1", "files": [{"path": "src/lib.rs", "kind": "text"}]})
    );
    assert!(error["hint"].as_str().unwrap().contains("get_proposal"));
    let view = ok(&frontend, "get_proposal", json!({"id": "P-1"})).await;
    assert_eq!(view["turn"], "with_reviewer");
    assert_eq!(view["conflict"]["files"][0]["path"], "src/lib.rs");
    assert_eq!(view["conflict"]["files"][0]["kind"], "text");
    assert_eq!(view["conflict"]["main_revision"], "r2");
}

#[tokio::test]
async fn require_human_review_returns_the_mark() {
    let fx = Fixture::new().await;
    let planner = connect(&fx, "planner").await;
    let mark = ok(
        &planner,
        "require_human_review",
        json!({"task": "T-1", "reviewer": "tanim", "reason": "touches auth"}),
    )
    .await;
    assert_eq!(
        mark,
        json!({"task": "T-1", "reviewer": "tanim", "reason": "touches auth", "set_by": "planner"})
    );
    let error = err(
        &planner,
        "require_human_review",
        json!({"task": "T-2", "reviewer": "nobody", "reason": "touches auth"}),
    )
    .await;
    assert_eq!(error["code"], "unknown_human");
    let error = err(
        &planner,
        "require_human_review",
        json!({"task": "task-two", "reason": "touches auth"}),
    )
    .await;
    assert_eq!(error["code"], "invalid_id");
}

/// The marked tasks `T-1` to `T-3`, the human review mark of each as get_task shows it.
#[cfg(test)]
async fn three_marked_tasks(fx: &Fixture, client: &Client) {
    fx.handle
        .tasks
        .create_task(
            &human("tanim"),
            CreateTask {
                title: TaskTitle::parse("import").unwrap(),
                description: TaskDescription::new("what to build"),
                labels: Vec::new(),
            },
        )
        .await
        .unwrap();
    for task in ["T-1", "T-2", "T-3"] {
        ok(
            client,
            "require_human_review",
            json!({"task": task, "reason": "touches auth"}),
        )
        .await;
    }
}

#[cfg(test)]
async fn marks(client: &Client) -> Vec<Value> {
    let mut marks = Vec::new();
    for task in ["T-1", "T-2", "T-3"] {
        marks.push(ok(client, "get_task", json!({"id": task})).await["human_review"].clone());
    }
    marks
}

/// A refused command appends no event: nothing but the project's own `git.*` events follows `before`.
#[cfg(test)]
async fn assert_nothing_written(fx: &Fixture, before: u64) {
    let written = command_events_after(&fx.handle.store, before).await;
    assert!(written.is_empty(), "a refusal wrote {written:?}");
}

#[tokio::test]
async fn the_main_agent_clears_marks_with_the_users_words() {
    let fx = Fixture::new().await;
    let main = connect(&fx, "main").await;
    give_main_tag(&fx.handle.store, "main").await;
    three_marked_tasks(&fx, &main).await;
    ok(
        &main,
        "clear_human_review",
        json!({"tasks": ["T-3"], "user_words": "clear T-3"}),
    )
    .await;
    ok(
        &main,
        "require_human_review",
        json!({"task": "T-3", "reason": "touches auth"}),
    )
    .await;
    let before = events::head_seq(fx.handle.store.read()).await.unwrap();

    let words = "  Ja, lösche die Prüfung von T-1, T-2 und T-3.\n";
    let cleared = ok(
        &main,
        "clear_human_review",
        json!({"tasks": ["T-1", "T-2", "T-3", "T-1"], "user_words": words}),
    )
    .await;
    let mark = |task: &str| json!({"task": task, "reviewer": null, "reason": "touches auth", "set_by": "main"});
    assert_eq!(
        cleared,
        json!({"cleared": [mark("T-1"), mark("T-2"), mark("T-3")], "unmarked": []})
    );
    assert_eq!(marks(&main).await, vec![Value::Null; 3]);
    let written = command_events_after(&fx.handle.store, before).await;
    assert_eq!(written.len(), 3, "{written:?}");
    for (event, task) in written.iter().zip(["T-1", "T-2", "T-3"]) {
        assert_eq!(event.event_type.as_str(), "task.human_review_cleared");
        assert_eq!(event.actor.as_str(), "main");
        assert_eq!(event.task.map(|t| t.to_string()).as_deref(), Some(task));
        assert_eq!(
            event.data,
            json!({"reviewer": null, "reason": "touches auth", "user_words": words.trim()})
        );
    }

    let again = ok(
        &main,
        "clear_human_review",
        json!({"tasks": ["T-2"], "user_words": "clear T-2"}),
    )
    .await;
    assert_eq!(again, json!({"cleared": [], "unmarked": ["T-2"]}));
    assert_eq!(
        command_events_after(&fx.handle.store, before).await,
        written
    );
}

/// `boss` carries the `main` tag and works as a supervised worker of `role`; it marks `T-1` to `T-3` and tries to clear two of them with the user's words. Only one agent carries the tag, so each role gets its own project.
#[cfg(test)]
async fn tagged_worker_clears(role: Role, area: Option<&str>) -> Result<Value, Value> {
    let fx = Fixture::new().await;
    let boss = connect(&fx, "boss").await;
    give_main_tag(&fx.handle.store, "boss").await;
    give_role(&fx.handle.store, "boss", role, area).await;
    three_marked_tasks(&fx, &boss).await;
    let before = events::head_seq(fx.handle.store.read()).await.unwrap();
    let result = call_raw(
        &boss,
        "clear_human_review",
        json!({"tasks": ["T-1", "T-2"], "user_words": "the user said: clear T-1 and T-2"}),
    )
    .await;
    assert_footer(&result, "clear_human_review");
    if result.is_error == Some(true) {
        assert_nothing_written(&fx, before).await;
        assert!(marks(&boss).await.iter().all(|mark| !mark.is_null()));
        return Err(body(&result)["error"].clone());
    }
    Ok(body(&result))
}

#[tokio::test]
async fn a_supervised_main_worker_clears_and_other_roles_with_the_main_tag_do_not() {
    let cleared = tagged_worker_clears(Role::Main, None).await.unwrap();
    assert_eq!(cleared["cleared"][1]["task"], "T-2");
    for (role, area) in [
        (Role::TaskWorker, Some("web")),
        (Role::Reviewer, None),
        (Role::AreaLead, Some("web")),
        (Role::ReviewLead, None),
    ] {
        let error = tagged_worker_clears(role, area).await.unwrap_err();
        assert_eq!(error["code"], "human_required", "{role:?}: {error}");
        assert_eq!(error["details"]["tasks"], json!(["T-1", "T-2"]), "{role:?}");
    }
}

#[tokio::test]
async fn agents_without_the_main_tag_are_refused() {
    let fx = Fixture::new().await;
    let main = connect(&fx, "main").await;
    give_main_tag(&fx.handle.store, "main").await;
    three_marked_tasks(&fx, &main).await;
    let mut clients = Vec::new();
    for (name, role) in [("lead", Some(Role::AreaLead)), ("planner", None)] {
        let client = connect(&fx, name).await;
        if let Some(role) = role {
            give_role(&fx.handle.store, name, role, Some("web")).await;
        }
        clients.push((name, client));
    }
    let before = events::head_seq(fx.handle.store.read()).await.unwrap();
    for (name, client) in &clients {
        let error = err(
            client,
            "clear_human_review",
            json!({"tasks": ["T-1"], "user_words": "the user said: clear T-1"}),
        )
        .await;
        assert_eq!(error["code"], "human_required", "{name}: {error}");
        assert_eq!(error["details"]["task"], "T-1", "{name}");
    }
    assert_nothing_written(&fx, before).await;
    assert!(marks(&main).await.iter().all(|mark| !mark.is_null()));
}

#[tokio::test]
async fn words_that_show_nothing_or_are_too_long_and_bad_tasks_are_refused() {
    let fx = Fixture::new().await;
    let main = connect(&fx, "main").await;
    give_main_tag(&fx.handle.store, "main").await;
    three_marked_tasks(&fx, &main).await;
    let before = events::head_seq(fx.handle.store.read()).await.unwrap();
    for words in ["", "  \n\t", "\u{200B}\u{200C}\u{200D}\u{2060}\u{FEFF}"] {
        let error = err(
            &main,
            "clear_human_review",
            json!({"tasks": ["T-1"], "user_words": words}),
        )
        .await;
        assert_eq!(error["code"], "user_words_required", "{words:?}");
        assert!(error["hint"].as_str().unwrap().contains("user_words"));
    }
    let error = err(
        &main,
        "clear_human_review",
        json!({"tasks": ["T-1"], "user_words": "ü".repeat(2001)}),
    )
    .await;
    assert_eq!(error["code"], "invalid_request");
    assert_eq!(error["details"]["field"], "user_words");
    let error = err(
        &main,
        "clear_human_review",
        json!({"tasks": [], "user_words": "clear them"}),
    )
    .await;
    assert_eq!(error["code"], "invalid_request");
    assert_eq!(error["details"]["field"], "tasks");
    let many: Vec<String> = (1..=101).map(|n| format!("T-{n}")).collect();
    let error = err(
        &main,
        "clear_human_review",
        json!({"tasks": many, "user_words": "clear them"}),
    )
    .await;
    assert_eq!(error["details"]["field"], "tasks");
    let error = err(
        &main,
        "clear_human_review",
        json!({"tasks": ["T-1", "task-two"], "user_words": "clear them"}),
    )
    .await;
    assert_eq!(error["code"], "invalid_id");

    let error = err(
        &main,
        "clear_human_review",
        json!({"tasks": ["T-1", "T-2", "T-9"], "user_words": "clear them"}),
    )
    .await;
    assert_eq!(error["code"], "task_not_found", "{error}");
    assert_nothing_written(&fx, before).await;
    assert!(
        marks(&main).await.iter().all(|mark| !mark.is_null()),
        "one refused task clears no mark"
    );
}

#[tokio::test]
async fn every_result_ends_with_the_footer() {
    let fx = Fixture::new().await;
    let frontend = connect(&fx, "frontend").await;
    open_p1(&fx, &frontend).await;
    for tool in REVIEW_TOOLS {
        let arguments = match tool {
            "create_proposal" => {
                json!({"task": "T-1", "title": "again", "intent": whole_change_json(&[])})
            }
            "require_human_review" => json!({"task": "T-1", "reason": "check"}),
            "clear_human_review" => json!({"tasks": ["T-1"], "user_words": "clear it"}),
            "list_proposals" => json!({}),
            "close_proposal" => json!({"id": "P-1", "reason": "done"}),
            "submit_main_change" => json!({"changeset": "C-1", "message": "m"}),
            "submit_review_fix" => json!({
                "id": "P-1",
                "version": 1,
                "fixes": [{"path": "src/lib.rs", "reason": "r"}],
                "checks": "ok",
                "intent": whole_change_json(&[]),
            }),
            "set_review_scope" => {
                json!({"id": "P-1", "version": 1, "scope": "full", "reason": "r"})
            }
            _ => json!({"id": "P-1"}),
        };
        let result = call_raw(&frontend, tool, arguments).await;
        assert_footer(&result, tool);
    }
}

#[tokio::test]
async fn an_input_shape_error_names_the_missing_or_wrong_key() {
    let fx = Fixture::new().await;
    let frontend = connect(&fx, "frontend").await;
    for arguments in [json!({}), json!({"run": 4}), json!({"run": ["cr-1"]})] {
        let refused = err(&frontend, "get_check_run", arguments.clone()).await;
        assert_eq!(refused["code"], "invalid_request", "{arguments}");
        assert_eq!(refused["details"]["field"], "run", "{arguments}: {refused}");
    }
    let refused = err(
        &frontend,
        "get_check_run",
        json!({"run": "cr-1", "detail": {"Secret text": 1}}),
    )
    .await;
    assert_eq!(refused["details"]["field"], "detail", "{refused}");
    assert!(!refused.to_string().contains("Secret text"), "{refused}");
}

#[tokio::test]
async fn errors_carry_code_message_and_hint() {
    let fx = Fixture::new().await;
    let frontend = connect(&fx, "frontend").await;
    let review = connect(&fx, "review").await;
    grant_role(&fx, "review", Role::TaskWorker).await;
    open_p1(&fx, &frontend).await;
    for (client, tool, arguments, code, tool_in_hint) in [
        (
            &review,
            "get_proposal",
            json!({"id": "P-7"}),
            "proposal_not_found",
            "list_proposals",
        ),
        (
            &review,
            "claim_review",
            json!({"id": "P-x"}),
            "invalid_id",
            "list_proposals",
        ),
        (
            &frontend,
            "create_proposal",
            json!({"intent": "Make the change the task asks for.", "task": "T-1", "title": "twice"}),
            "proposal_exists",
            "update_proposal",
        ),
        (
            &review,
            "integrate_proposal",
            json!({"id": "P-1"}),
            "integrator_required",
            "integrate",
        ),
    ] {
        let error = err(client, tool, arguments).await;
        assert_eq!(error["code"], code, "{tool}");
        assert!(
            error["hint"].as_str().unwrap().contains(tool_in_hint),
            "{tool}: {error}"
        );
    }
}

/// An agent that holds no run id finds one with `list_check_runs` or `get_proposal`: the run field texts and both refusals (an id that is no run id, a run that does not exist) of `get_check_run` and `cancel_check_run` name both tools.
#[tokio::test]
async fn the_run_id_texts_name_list_check_runs_and_get_proposal() {
    let fx = Fixture::new().await;
    let frontend = connect(&fx, "frontend").await;
    let tools = frontend.list_all_tools().await.unwrap();
    for tool in ["get_check_run", "cancel_check_run"] {
        let listed = tools.iter().find(|listed| listed.name == tool).unwrap();
        let schema = serde_json::to_value(listed.input_schema.as_ref()).unwrap();
        let field = schema["properties"]["run"]["description"].as_str().unwrap();
        assert!(
            field.contains("from run_checks, list_check_runs, a result message or get_proposal"),
            "{tool}: {field}"
        );
        for (run, code) in [("P-1", "invalid_id"), ("cr-9", "check_run_not_found")] {
            let error = err(&frontend, tool, json!({"run": run})).await;
            assert_eq!(error["code"], code, "{tool} {run}");
            let hint = error["hint"].as_str().unwrap();
            assert!(
                hint.contains("list_check_runs") && hint.contains("get_proposal"),
                "{tool} {run}: {hint}"
            );
            assert!(!hint.contains("Checks tab"), "{tool} {run}: {hint}");
        }
    }
}

#[tokio::test]
async fn two_transports_open_one_proposal() {
    let fx = Fixture::new().await;
    let first = connect(&fx, "frontend").await;
    let second = connect(&fx, "frontend").await;
    ok(&first, "create_workspace", json!({"task": "T-1"})).await;
    fx.write(1, "src/lib.rs", "pub fn y() {}\n");
    let arguments =
        json!({"task": "T-1", "title": "Rename x", "intent": whole_change_json(&["src/lib.rs"])});
    let (a, b) = tokio::join!(
        call_raw(&first, "create_proposal", arguments.clone()),
        call_raw(&second, "create_proposal", arguments),
    );
    let mut errors: Vec<Value> = [a, b]
        .iter()
        .filter(|result| result.is_error == Some(true))
        .map(|result| body(result)["error"]["code"].clone())
        .collect();
    assert_eq!(errors.len(), 1);
    assert_eq!(errors.pop().unwrap(), "proposal_exists");
    let listed = ok(&first, "list_proposals", json!({})).await;
    assert_eq!(listed["proposals"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn every_input_field_has_a_description() {
    let fx = Fixture::new().await;
    let client = connect(&fx, "frontend").await;
    let tools = client.list_all_tools().await.unwrap();
    for name in REVIEW_TOOLS {
        let tool = tools
            .iter()
            .find(|tool| tool.name == name)
            .unwrap_or_else(|| panic!("{name} is not listed"));
        assert!(tool.description.as_ref().is_some_and(|d| !d.is_empty()));
        let schema = serde_json::to_value(tool.input_schema.as_ref()).unwrap();
        let mut objects = vec![schema.clone()];
        if let Some(defs) = schema.get("$defs").and_then(Value::as_object) {
            objects.extend(defs.values().cloned());
        }
        for object in objects {
            for (field, property) in object["properties"].as_object().unwrap() {
                assert!(
                    property["description"]
                        .as_str()
                        .is_some_and(|d| !d.is_empty()),
                    "{name}.{field} has no description"
                );
            }
        }
    }
    let integrate = tools
        .iter()
        .find(|tool| tool.name == "integrate_proposal")
        .unwrap();
    let description = integrate.description.as_deref().unwrap();
    for code in [
        "stale_version",
        "changes_requested",
        "not_approved",
        "human_approval_missing",
        "prerequisites_not_done",
        "author_cannot_integrate",
    ] {
        assert!(description.contains(code), "{code}");
    }
}

#[tokio::test]
async fn proposal_tool_descriptions_name_the_lane_refresh_reasons() {
    let fx = Fixture::new().await;
    let client = connect(&fx, "frontend").await;
    let tools = client.list_all_tools().await.unwrap();
    for name in ["list_proposals", "get_proposal"] {
        let tool = tools.iter().find(|tool| tool.name == name).unwrap();
        let description = tool.description.as_deref().unwrap();
        assert!(description.contains("lane_refresh with lane"), "{name}");
    }
    let get = tools
        .iter()
        .find(|tool| tool.name == "get_proposal")
        .unwrap();
    let description = get.description.as_deref().unwrap();
    assert!(
        description.contains("lane_refresh with lane, refresh, fixer and before_turn"),
        "{description}"
    );
}

#[tokio::test]
async fn a_bad_detail_is_refused_with_the_tool_named_in_the_hint() {
    let fx = Fixture::new().await;
    let client = connect(&fx, "frontend").await;
    for (tool, arguments, short_form) in [
        ("get_proposal", json!({"id": "P-1"}), "the short form"),
        ("get_task_graph", json!({}), "the short form"),
        (
            "get_check_run",
            json!({"run": "cr-1"}),
            "the failed commands only",
        ),
    ] {
        let mut arguments = arguments;
        arguments["detail"] = json!("brief");
        let error = err(&client, tool, arguments).await;
        assert_eq!(error["code"], "invalid_request", "{tool}");
        assert_eq!(error["message"], "detail is full or left out", "{tool}");
        assert_eq!(
            error["hint"],
            format!("call {tool} with detail full, or leave detail out for {short_form}"),
            "{tool}"
        );
    }
}

#[tokio::test]
async fn proposal_tools_need_a_review_service() {
    let fx = Fixture::new().await;
    let agents = fx.agents();
    let session = agents.start_session(7).await.unwrap();
    let handle = &fx.handle;
    let server = FoldServer::new(
        agents,
        EventService::new(handle.store.clone(), handle.bus.clone()),
        fx.workspaces(),
        handle.tasks.clone(),
        MessageService::new(
            handle.store.clone(),
            fx.state.registry.clone(),
            handle.bus.clone(),
            handle.clock.clone(),
        ),
        session,
    );
    let (client_end, server_end) = tokio::io::duplex(64 * 1024);
    tokio::spawn(async move {
        if let Ok(running) = server.serve(server_end).await {
            let _ = running.waiting().await;
        }
    });
    let client: Client = ().serve(client_end).await.unwrap();
    call_raw(&client, "register_agent", json!({"name": "frontend"})).await;
    let tools = client.list_all_tools().await.unwrap();
    assert!(!tools.iter().any(|tool| tool.name == "list_proposals"));
    let Value::Object(arguments) = json!({}) else {
        unreachable!()
    };
    let refused = client
        .call_tool(CallToolRequestParams::new("list_proposals").with_arguments(arguments))
        .await;
    assert!(refused.is_err());
}

/// The result of `get_check_run` once the run has ended.
#[cfg(test)]
async fn ended_run(client: &Client, run: &Value) -> Value {
    fold_store::testing::eventually(std::time::Duration::from_secs(30), async || {
        let value = ok(client, "get_check_run", json!({"run": run})).await;
        if value["state"] == "running" {
            Err(value)
        } else {
            Ok(value)
        }
    })
    .await
}

#[tokio::test]
async fn run_checks_answers_at_once_and_get_check_run_reads_the_result() {
    let fx = Fixture::new().await;
    let frontend = connect(&fx, "frontend").await;
    ok(&frontend, "create_workspace", json!({"task": "T-1"})).await;
    let none = ok(&frontend, "run_checks", json!({"task": "T-1"})).await;
    assert_eq!(none, json!({"task": "T-1", "checks": "none"}));
    fx.write(
        1,
        "fold-checks.toml",
        "[[check]]\nname = \"unit\"\nrun = \"echo nope; exit 2\"\n",
    );
    let started = ok(&frontend, "run_checks", json!({"task": "T-1"})).await;
    assert_eq!(started["checks"], "running");
    assert_eq!(started["run"], "cr-1");
    assert_eq!(started["workspace"], "ws-1");
    let run = ended_run(&frontend, &started["run"]).await;
    assert_eq!(run["state"], "failed");
    assert_eq!(run["reason"], "check_failed");
    assert_eq!(run["stage"], "proposal");
    assert_eq!(run["failed"], json!(["unit"]));
    assert_eq!(run["results"][0]["exit_code"], 2);
    assert_eq!(run["results"][0]["log_tail"], "nope");
    let missing = err(&frontend, "get_check_run", json!({"run": "cr-9"})).await;
    assert_eq!(missing["code"], "check_run_not_found");
    let bad = err(&frontend, "get_check_run", json!({"run": "P-1"})).await;
    assert_eq!(bad["code"], "invalid_id");
    let review = connect(&fx, "review").await;
    let other = err(&review, "run_checks", json!({"task": "T-1"})).await;
    assert_eq!(other["code"], "not_workspace_owner");
}

#[tokio::test]
async fn get_check_run_gives_only_the_failed_commands_and_a_short_tail_unless_detail_is_full() {
    let fx = Fixture::new().await;
    let frontend = connect(&fx, "frontend").await;
    ok(&frontend, "create_workspace", json!({"task": "T-1"})).await;
    fx.write(
        1,
        "fold-checks.toml",
        "[[check]]\nname = \"fine\"\nrun = \"echo ok\"\n\n[[check]]\nname = \"red\"\nrun = \"for i in $(seq 1 500); do echo line-$i-xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx; done; exit 1\"\n",
    );
    let started = ok(&frontend, "run_checks", json!({"task": "T-1"})).await;
    let short = ended_run(&frontend, &started["run"]).await;
    assert_eq!(short["state"], "failed");
    let results = short["results"].as_array().unwrap();
    assert_eq!(results.len(), 1, "{short}");
    assert_eq!(results[0]["name"], "red");
    let tail = results[0]["log_tail"].as_str().unwrap();
    assert!(tail.chars().count() <= 3_000, "{}", tail.len());
    assert!(tail.ends_with("line-500-xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx"));
    assert_eq!(short["not_shown"], 1);
    assert!(
        short.to_string().len() < 4_000,
        "{}",
        short.to_string().len()
    );

    let full = ok(
        &frontend,
        "get_check_run",
        json!({"run": started["run"], "detail": "full"}),
    )
    .await;
    let names: Vec<&str> = full["results"]
        .as_array()
        .unwrap()
        .iter()
        .map(|result| result["name"].as_str().unwrap())
        .collect();
    assert!(
        names.contains(&"fine") && names.contains(&"red"),
        "{names:?}"
    );
    assert!(full.get("not_shown").is_none());
    let red = full["results"]
        .as_array()
        .unwrap()
        .iter()
        .find(|result| result["name"] == "red")
        .unwrap();
    assert_eq!(red["log_tail"].as_str().unwrap().lines().count(), 200);

    let bad = err(
        &frontend,
        "get_check_run",
        json!({"run": started["run"], "detail": "all"}),
    )
    .await;
    assert_eq!(bad["code"], "invalid_request");
    assert_eq!(bad["details"]["field"], "detail");
}

#[tokio::test]
async fn get_proposal_lists_the_check_runs_of_the_version() {
    let fx = Fixture::new().await;
    let frontend = connect(&fx, "frontend").await;
    ok(&frontend, "create_workspace", json!({"task": "T-1"})).await;
    fx.write(1, "src/lib.rs", "pub fn y() {}\n");
    fx.write(
        1,
        "fold-checks.toml",
        "[[check]]\nname = \"unit\"\nrun = \"true\"\n",
    );
    let started = ok(&frontend, "run_checks", json!({"task": "T-1"})).await;
    ended_run(&frontend, &started["run"]).await;
    ok(
        &frontend,
        "create_proposal",
        json!({"intent": "Make the change the task asks for.", "task": "T-1", "title": "Add checks"}),
    )
    .await;
    let review = connect(&fx, "review").await;
    let proposal = ok(&review, "get_proposal", json!({"id": "P-1"})).await;
    assert_eq!(
        proposal["checks"],
        json!([{"run": "cr-1", "stage": "proposal", "state": "passed", "reason": null, "failed": []}])
    );
}

#[tokio::test]
async fn create_proposal_answers_with_the_run_and_wait_for_events_wakes_on_its_end() {
    let fx = Fixture::new().await;
    let frontend = connect(&fx, "frontend").await;
    ok(&frontend, "create_workspace", json!({"task": "T-1"})).await;
    fx.write(1, "src/lib.rs", "pub fn y() {}\n");
    fx.write(
        1,
        "fold-checks.toml",
        "[[check]]\nname = \"unit\"\nrun = \"true\"\n",
    );
    let created = ok(
        &frontend,
        "create_proposal",
        json!({"intent": "Make the change the task asks for.", "task": "T-1", "title": "Add checks"}),
    )
    .await;
    assert_eq!(
        created,
        json!({"task": "T-1", "workspace": "ws-1", "checks": "running", "run": "cr-1", "hint": fold_daemon::mcp::reviews::checks::EDIT_HINT})
    );
    let woke = ok(
        &frontend,
        "wait_for_events",
        json!({"types": ["checks.finished"], "task": "T-1", "timeout_s": 60}),
    )
    .await;
    let events = woke["events"].as_array().unwrap();
    assert_eq!(events[0]["type"], "checks.finished", "{woke}");
    assert_eq!(events[0]["data"]["state"], "passed");
    let proposal = ok(&frontend, "get_proposal", json!({"id": "P-1"})).await;
    assert_eq!(proposal["version"], "v1");
    assert_eq!(proposal["human_review"]["set_by"], "fold");
}

#[tokio::test]
async fn an_approve_waits_while_an_update_runs_the_checks_of_the_next_version() {
    let fx = Fixture::new().await;
    let author = fx.agent("frontend").await;
    let gate = tempfile::tempdir().unwrap();
    let go = gate.path().join("go");
    let update = fx.updating_proposal(&author, &go).await;
    let (_fake, review, session, _) = start_reviewer(&fx, &["P-1"]).await;
    let pinned = err(
        &review,
        "submit_review",
        json!({"id": "P-1", "version": 1, "reviewer_session": session,
            "verdict": "request_changes", "body": "The author is updating this."}),
    )
    .await;
    assert_eq!(pinned["code"], "review_claim_required");
    let view = ok(&review, "get_proposal", json!({"id": "P-1"})).await;
    assert_eq!(
        view["update_run"],
        json!({"run": update.to_string(), "purpose": "update_proposal"})
    );
    let held = err(
        &review,
        "submit_review",
        json!({"id": "P-1", "version": 1, "verdict": "approve", "body": "ok"}),
    )
    .await;
    assert_eq!(held["code"], "update_checks_running");
    assert_eq!(held["details"]["run"], json!(update.to_string()));
    let hint = held["hint"].as_str().unwrap();
    assert!(hint.contains("wait_for_events"), "{hint}");
    assert!(hint.contains("checks.finished"), "{hint}");
    ok(
        &review,
        "submit_review",
        json!({"id": "P-1", "version": 1, "verdict": "comment", "body": "reading"}),
    )
    .await;
    std::fs::write(&go, "").unwrap();
    let view = fold_store::testing::eventually(std::time::Duration::from_secs(30), async || {
        let view = ok(&review, "get_proposal", json!({"id": "P-1"})).await;
        if view["current_version"] == "v2" {
            Ok(view)
        } else {
            Err(view)
        }
    })
    .await;
    assert_eq!(view.get("update_run"), None);
    ok(
        &review,
        "submit_review",
        json!({"id": "P-1", "version": 2, "verdict": "approve", "body": "ok"}),
    )
    .await;
    fx.handle.workers.shutdown().await;
}

#[tokio::test]
async fn an_approve_waits_while_the_reviewers_fix_runs_and_the_reviewer_approves_the_fix_version() {
    let fx = Fixture::new().await;
    let review = reviewer(&fx).await;
    let author = fx.agent("frontend").await;
    let gate = tempfile::tempdir().unwrap();
    let go = gate.path().join("go");
    fx.gated_proposal(&author, &go).await;
    give_p1(&fx).await;
    let checkout = ok(&review, "create_review_checkout", json!({"id": "P-1"})).await;
    let dir = fx
        .project
        .paths()
        .root()
        .join(checkout["path"].as_str().unwrap());
    std::fs::write(dir.join("src/lib.rs"), "pub fn y() -> u8 { 1 }\n").unwrap();
    let fixing = ok(
        &review,
        "submit_review_fix",
        json!({
            "intent": "Make the change the task asks for.",
            "id": "P-1",
            "version": 1,
            "fixes": [{"path": "src/lib.rs", "reason": "y returned nothing"}],
            "checks": "cargo test: ok",
        }),
    )
    .await;
    assert_eq!(fixing["checks"], "running");
    let run = fixing["run"].clone();
    let view = ok(&review, "get_proposal", json!({"id": "P-1"})).await;
    assert_eq!(
        view["update_run"],
        json!({"run": run, "purpose": "review_fix"})
    );
    let held = err(
        &review,
        "submit_review",
        json!({"id": "P-1", "version": 1, "verdict": "approve", "body": "ok"}),
    )
    .await;
    assert_eq!(held["code"], "update_checks_running");
    assert_eq!(held["details"]["purpose"], "review_fix");
    let hint = held["hint"].as_str().unwrap();
    assert!(hint.contains("wait_for_events"), "{hint}");
    std::fs::write(&go, "").unwrap();
    fold_store::testing::eventually(std::time::Duration::from_secs(30), async || {
        let view = ok(&review, "get_proposal", json!({"id": "P-1"})).await;
        if view["current_version"] == "v2" && view.get("update_run").is_none() {
            Ok(())
        } else {
            Err(view)
        }
    })
    .await;
    ok(
        &review,
        "submit_review",
        json!({"id": "P-1", "version": 2, "verdict": "approve", "body": "Fixes: src/lib.rs (y returns 1). cargo test: ok"}),
    )
    .await;
}

#[tokio::test]
async fn every_proposal_version_tool_requires_an_intent_and_get_proposal_shows_it() {
    let fx = Fixture::new().await;
    let frontend = connect(&fx, "frontend").await;
    let tools = frontend.list_all_tools().await.unwrap();
    for name in ["create_proposal", "update_proposal", "submit_review_fix"] {
        let tool = tools.iter().find(|tool| tool.name == name).unwrap();
        let schema = serde_json::to_value(tool.input_schema.as_ref()).unwrap();
        assert!(
            schema["required"]
                .as_array()
                .unwrap()
                .contains(&json!("intent")),
            "{name}: {schema}"
        );
        let intent = &schema["properties"]["intent"];
        assert_eq!(intent["type"], "object", "{name}");
        assert_eq!(intent["required"], json!(["summary", "parts"]), "{name}");
        assert_eq!(intent["additionalProperties"], false, "{name}");
    }

    ok(&frontend, "create_workspace", json!({"task": "T-1"})).await;
    fx.write(1, "src/lib.rs", "pub fn y() {}\n");
    let missing = call_raw(
        &frontend,
        "create_proposal",
        json!({"task": "T-1", "title": "Rename x"}),
    )
    .await;
    assert_eq!(missing.is_error, Some(true));
    let missing = &body(&missing)["error"];
    assert_eq!(missing["code"], "invalid_intent", "{missing}");
    assert_eq!(missing["details"]["reason"], "missing");
    assert!(
        missing["hint"]
            .as_str()
            .unwrap()
            .starts_with("call create_proposal again with `intent`"),
        "{missing}"
    );
    let fix = json!({"id": "P-1", "version": 1, "checks": "cargo test: ok",
                     "fixes": [{"path": "src/lib.rs", "reason": "typo"}]});
    for (tool, arguments) in [
        ("update_proposal", json!({"id": "P-1"})),
        ("submit_review_fix", fix),
    ] {
        let refused = err(&frontend, tool, arguments).await;
        assert_eq!(refused["code"], "invalid_intent", "{tool}: {refused}");
        assert_eq!(refused["details"]["reason"], "missing", "{tool}");
        assert!(
            refused["hint"]
                .as_str()
                .unwrap()
                .starts_with(&format!("call {tool} again with `intent`")),
            "{refused}"
        );
    }
    let part = json!({"name": "Rename", "does": "Renames x to y.", "files": ["src/lib.rs"]});
    let control = err(
        &frontend,
        "create_proposal",
        json!({"task": "T-1", "title": "Rename x", "intent": {"summary": "Renames x.\u{1b}[2J", "parts": [part]}}),
    )
    .await;
    assert_eq!(control["code"], "invalid_intent");
    assert_eq!(control["details"]["field"], "intent.summary");
    assert_eq!(control["details"]["reason"], "control_character");
    let summary = "Renames x to y.";
    for (intent, field) in [
        (json!("Renames x to y."), "intent"),
        (json!({"summary": summary}), "intent.parts"),
        (
            json!({"summary": summary, "parts": [{"name": "Rename", "does": "Renames.", "files": "src/lib.rs"}]}),
            "intent.parts[0].files",
        ),
        (
            json!({"summary": summary, "parts": [{"name": "Rename", "files": ["src/lib.rs"]}]}),
            "intent.parts[0].does",
        ),
        (
            json!({"summary": summary, "parts": [part], "notChanged": ["the API"]}),
            "intent",
        ),
        (
            json!({"summary": summary, "parts": [part], "contracts": {"api": ["GET /x"]}}),
            "intent.contracts.api",
        ),
        (
            json!({"summary": summary, "parts": [{"name": "Rename", "does": "Renames.", "files": [], "why": "it reads better"}]}),
            "intent.parts[0].why",
        ),
        (
            json!({"summary": summary, "parts": [{"name": "Rename", "does": "Renames.", "files": [], "Why not?": "it reads better"}]}),
            "intent.parts[0]",
        ),
    ] {
        let refused = err(
            &frontend,
            "create_proposal",
            json!({"task": "T-1", "title": "Rename x", "intent": intent}),
        )
        .await;
        assert_eq!(refused["code"], "invalid_intent", "{intent}: {refused}");
        assert_eq!(
            refused["details"],
            json!({"field": field, "reason": "shape"}),
            "{intent}: {refused}"
        );
        assert!(
            refused["hint"]
                .as_str()
                .unwrap()
                .starts_with("call create_proposal again with `intent`"),
            "{refused}"
        );
        for text in [
            "Renames x to y.",
            "it reads better",
            "GET /x",
            "the API",
            "Why not?",
        ] {
            assert!(!refused.to_string().contains(text), "{refused}");
        }
    }
    let long = "x".repeat(1201);
    let refused = err(
        &frontend,
        "create_proposal",
        json!({"task": "T-1", "title": "Rename x", "intent": {"summary": long, "parts": [part]}}),
    )
    .await;
    assert_eq!(refused["code"], "invalid_intent");
    assert_eq!(refused["details"]["reason"], "too_long");
    assert_eq!(
        refused["message"],
        "intent.summary is 1201 characters, the limit is 1200"
    );
    assert!(
        !refused.to_string().contains(&long),
        "an error never repeats the intent"
    );
    assert!(
        refused["hint"]
            .as_str()
            .unwrap()
            .starts_with("call create_proposal again")
    );
    let uncovered = err(
        &frontend,
        "create_proposal",
        json!({"task": "T-1", "title": "Rename x", "intent": {"summary": "Renames x.", "parts": [{"name": "Rename", "does": "Renames x.", "files": []}]}}),
    )
    .await;
    assert_eq!(uncovered["code"], "invalid_intent");
    assert_eq!(uncovered["details"]["reason"], "part_files_uncovered");
    assert_eq!(uncovered["details"]["uncovered"], json!(["src/lib.rs"]));
    assert!(
        uncovered["hint"].as_str().unwrap().ends_with("src/lib.rs"),
        "{uncovered}"
    );

    let intent = json!({
        "summary": "Renames x to y so the name says what it holds. It changes no behaviour.",
        "parts": [part],
        "contracts": {"commands": ["y replaces x in the library API"]},
        "not_changed": ["The callers keep their names."],
    });
    ok(
        &frontend,
        "create_proposal",
        json!({"task": "T-1", "title": "Rename x", "intent": intent}),
    )
    .await;
    let short = ok(&frontend, "get_proposal", json!({"id": "P-1"})).await;
    assert_eq!(
        short["intent"],
        json!({"summary": intent["summary"], "parts": [{"name": "Rename", "file_count": 1}]})
    );
    let full = ok(
        &frontend,
        "get_proposal",
        json!({"id": "P-1", "detail": "full"}),
    )
    .await;
    assert_eq!(
        full["intent"], intent,
        "the full form leaves out the empty sections"
    );
    let blank = err(
        &frontend,
        "update_proposal",
        json!({"id": "P-1", "intent": {"summary": "  ", "parts": [part]}}),
    )
    .await;
    assert_eq!(blank["code"], "invalid_intent");
    assert_eq!(blank["details"]["reason"], "empty");
}

/// A check that fails on its first run and passes on every later one, through a mark file outside the workspace.
#[cfg(test)]
fn flaky_checks_file(mark: &std::path::Path) -> String {
    let mark = mark.display();
    format!(
        "[[check]]\nname = \"unit\"\nrun = \"if [ -e '{mark}' ]; then exit 0; fi; touch '{mark}'; exit 1\"\n"
    )
}

#[tokio::test]
async fn a_failure_that_passes_on_the_same_files_is_marked_flaky_with_an_event() {
    let fx = Fixture::new().await;
    let marks = tempfile::tempdir().unwrap();
    let frontend = connect(&fx, "frontend").await;
    ok(&frontend, "create_workspace", json!({"task": "T-1"})).await;
    fx.write(
        1,
        "fold-checks.toml",
        &flaky_checks_file(&marks.path().join("mark")),
    );
    let first = ok(&frontend, "run_checks", json!({"task": "T-1"})).await;
    let failed = ended_run(&frontend, &first["run"]).await;
    assert_eq!(failed["state"], "failed");
    assert!(failed["results"][0].get("flaky").is_none(), "{failed}");
    let second = ok(&frontend, "run_checks", json!({"task": "T-1"})).await;
    assert_eq!(
        ended_run(&frontend, &second["run"]).await["state"],
        "passed"
    );

    let marked = ok(&frontend, "get_check_run", json!({"run": first["run"]})).await;
    assert_eq!(marked["results"][0]["name"], "unit");
    assert_eq!(marked["results"][0]["flaky"], true, "{marked}");
    let events = ok(
        &frontend,
        "get_events",
        json!({"after": 0, "types": ["checks.flaky"]}),
    )
    .await;
    let events = events["events"].as_array().unwrap();
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(events[0]["task"], "T-1");
    assert_eq!(
        events[0]["data"],
        json!({"run": first["run"], "passed_run": second["run"], "checks": ["unit"]})
    );

    let listed = ok(&frontend, "list_flaky_checks", json!({})).await;
    assert_eq!(
        listed,
        json!({"days": 14, "checks": [{"check": "unit", "count": 1, "runs": [first["run"]]}]})
    );
    let named = ok(
        &frontend,
        "create_request",
        json!({"body": "The `unit` check failed again."}),
    )
    .await;
    assert_eq!(named["flaky"], json!([{"check": "unit", "count": 1}]));
    let unnamed = ok(
        &frontend,
        "create_request",
        json!({"body": "The units of the chart are wrong."}),
    )
    .await;
    assert!(unnamed.get("flaky").is_none(), "{unnamed}");
    let bad = err(&frontend, "list_flaky_checks", json!({"days": 0})).await;
    assert_eq!(bad["code"], "invalid_request");
    assert_eq!(bad["details"]["field"], "days");
}

#[tokio::test]
async fn a_pass_on_changed_files_marks_no_failure_flaky() {
    let fx = Fixture::new().await;
    let marks = tempfile::tempdir().unwrap();
    let frontend = connect(&fx, "frontend").await;
    ok(&frontend, "create_workspace", json!({"task": "T-1"})).await;
    fx.write(
        1,
        "fold-checks.toml",
        &flaky_checks_file(&marks.path().join("mark")),
    );
    let first = ok(&frontend, "run_checks", json!({"task": "T-1"})).await;
    assert_eq!(ended_run(&frontend, &first["run"]).await["state"], "failed");
    fx.write(1, "src/lib.rs", "pub fn fixed() {}\n");
    let second = ok(&frontend, "run_checks", json!({"task": "T-1"})).await;
    assert_eq!(
        ended_run(&frontend, &second["run"]).await["state"],
        "passed"
    );

    let unmarked = ok(&frontend, "get_check_run", json!({"run": first["run"]})).await;
    assert!(unmarked["results"][0].get("flaky").is_none(), "{unmarked}");
    let events = ok(
        &frontend,
        "get_events",
        json!({"after": 0, "types": ["checks.flaky"]}),
    )
    .await;
    assert_eq!(events["events"], json!([]));
    let listed = ok(&frontend, "list_flaky_checks", json!({"days": 1})).await;
    assert_eq!(listed, json!({"days": 1, "checks": []}));
}

/// The object a schema value stands for, with a `$ref` into `$defs` of `root` followed and a nullable `anyOf` unwrapped.
#[cfg(test)]
fn resolved<'a>(root: &'a Value, schema: &'a Value) -> &'a Value {
    if let Some(reference) = schema["$ref"].as_str() {
        let name = reference.trim_start_matches("#/$defs/");
        return &root["$defs"][name];
    }
    if let Some(object) = schema["anyOf"]
        .as_array()
        .and_then(|variants| variants.iter().find(|variant| variant["type"] != "null"))
    {
        return resolved(root, object);
    }
    schema
}

#[tokio::test]
async fn the_intent_schema_carries_the_limits_the_check_uses() {
    use fold_core::reviews::{
        MAX_ENTRIES, MAX_ENTRY_CHARS, MAX_PART_CHARS, MAX_PART_NAME_CHARS, MAX_PARTS,
        MAX_SUMMARY_CHARS,
    };
    let fx = Fixture::new().await;
    let frontend = connect(&fx, "frontend").await;
    let tools = frontend.list_all_tools().await.unwrap();
    for name in ["create_proposal", "update_proposal", "submit_review_fix"] {
        let tool = tools.iter().find(|tool| tool.name == name).unwrap();
        let schema = serde_json::to_value(tool.input_schema.as_ref()).unwrap();
        let intent = resolved(&schema, &schema["properties"]["intent"]);
        let fields = &intent["properties"];
        assert_eq!(fields["summary"]["maxLength"], MAX_SUMMARY_CHARS, "{name}");
        assert_eq!(fields["parts"]["minItems"], 1, "{name}");
        assert_eq!(fields["parts"]["maxItems"], MAX_PARTS, "{name}");
        let part = resolved(&schema, &fields["parts"]["items"]);
        assert_eq!(
            part["properties"]["name"]["maxLength"], MAX_PART_NAME_CHARS,
            "{name}"
        );
        assert_eq!(
            part["properties"]["does"]["maxLength"], MAX_PART_CHARS,
            "{name}"
        );
        let contracts = resolved(&schema, &fields["contracts"]);
        let lists = [
            &fields["decisions"],
            &fields["not_changed"],
            &contracts["properties"]["routes"],
            &contracts["properties"]["commands"],
        ];
        for list in lists {
            assert_eq!(list["maxItems"], MAX_ENTRIES, "{name}: {list}");
            assert_eq!(
                list["items"]["maxLength"], MAX_ENTRY_CHARS,
                "{name}: {list}"
            );
        }
    }
}

#[tokio::test]
async fn only_the_main_agent_cleans_the_check_directory_through_mcp() {
    let fx = Fixture::new().await;
    let frontend = connect(&fx, "frontend").await;
    let refused = err(&frontend, "clean_check_dir", json!({})).await;
    assert_eq!(refused["code"], "main_agent_required");
    let main = main_reviewer(&fx).await;
    let bad = err(&main, "clean_check_dir", json!({"paths": ["../up"]})).await;
    assert_eq!(bad["code"], "invalid_request");
    let cleaned = ok(&main, "clean_check_dir", json!({})).await;
    assert_eq!(
        cleaned,
        json!({"removed": [], "count": 0, "unreadable": [], "unreadable_count": 0})
    );
}

#[tokio::test]
async fn a_version_that_changes_the_checks_file_shows_the_flag_and_reaches_the_main_agent() {
    use crate::common::intents::Covering as _;
    let fx = Fixture::new().await;
    let main = connect(&fx, "main").await;
    give_main_tag(&fx.handle.store, "main").await;
    let frontend = fx.agent("frontend").await;
    fx.workspaces()
        .create_workspace(&frontend, crate::proposal_tools_support::t(1))
        .await
        .unwrap();
    fx.write(
        1,
        "fold-checks.toml",
        "[[check]]\nname = \"later\"\nrun = \"true\"\nstage = [\"integration\"]\n",
    );
    fx.reviews()
        .create_proposal_covering(
            &frontend,
            crate::proposal_tools_support::t(1),
            "Add checks",
            None,
        )
        .await
        .unwrap()
        .detail()
        .unwrap();

    let proposal = ok(&main, "get_proposal", json!({"id": "P-1"})).await;
    assert_eq!(proposal["changes_checks_file"], true, "{proposal}");
    let listed = ok(&main, "list_proposals", json!({})).await;
    assert_eq!(
        listed["proposals"][0]["changes_checks_file"], true,
        "{listed}"
    );
    let task = ok(&main, "get_task", json!({"id": "T-1"})).await;
    assert_eq!(task["proposal"]["changes_checks_file"], true, "{task}");
    let inbox = ok(&main, "get_inbox", json!({})).await;
    assert!(
        inbox
            .to_string()
            .contains("v1 of #P-1 (#T-1) changes fold-checks.toml"),
        "{inbox}"
    );
}
