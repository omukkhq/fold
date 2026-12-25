#![cfg(test)]

use crate::common::intents::Covering as _;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use fold_core::ProposalId;
use fold_core::roles::Role;
use fold_daemon::http::host::CLIENT_HEADER;
use fold_daemon::http::socket_router;
use fold_daemon::services::agents::{NeedsYouItem, NeedsYouKind};
use fold_daemon::services::reviews::{BlockedReason, IntegrationOutcome};
use fold_daemon::services::tasks::WaitKind;
use fold_store::reviews::ProposalState;
use fold_store::testing::eventually;
use http_body_util::BodyExt;
use serde_json::Value;
use tower::ServiceExt;

use crate::auto_integrate::{approve, reviewer};
use crate::common::roles::{give_main_tag, give_role};
use crate::proposal_tools_support::{Fixture, human, t};

const WAIT: Duration = Duration::from_secs(30);

/// A setup that fails while `.fold/broken` exists, and one integration check that passes.
const CHECKS: &str = "[setup]\nrun = \"test ! -f ../../broken\"\n\n[[check]]\nname = \"suite\"\nrun = \"true\"\nstage = \"integration\"\n";

const RUNS: &str = "SELECT COUNT(*) FROM check_runs WHERE stage = 'integration'";

fn p(number: u32) -> ProposalId {
    ProposalId::from_number(number).unwrap()
}

/// `boss` is the main agent, `rlead` the review lead when `lead`, and the reviewer `review` approves. `frontend` brings in [`CHECKS`] as P-1, which `tanim` integrates; then `backend` opens P-2 for T-2, which `review` approves, so the automatic integration takes it next.
async fn scene(lead: bool) -> Fixture {
    let fx = Fixture::new().await;
    let review = reviewer(&fx, "review").await;
    fx.agent("boss").await;
    give_main_tag(&fx.handle.store, "boss").await;
    if lead {
        fx.agent("rlead").await;
        give_role(&fx.handle.store, "rlead", Role::ReviewLead, None).await;
    }
    let frontend = fx.agent("frontend").await;
    fx.workspaces()
        .create_workspace(&frontend, t(1))
        .await
        .unwrap();
    fx.write(1, "fold-checks.toml", CHECKS);
    fx.reviews()
        .create_proposal_covering(&frontend, t(1), "Checks", Some("tests pass"))
        .await
        .unwrap()
        .detail()
        .unwrap();
    approve(&fx, &review, 1).await;
    fx.reviews()
        .integrate_proposal(&human("tanim"), p(1), Some(1))
        .await
        .unwrap();
    integrated(&fx, 1).await;
    let backend = fx.agent("backend").await;
    fx.workspaces()
        .create_workspace(&backend, t(2))
        .await
        .unwrap();
    fx.write(2, "README.md", "# demo, exported\n");
    fx.reviews()
        .create_proposal_covering(&backend, t(2), "Export it", None)
        .await
        .unwrap()
        .detail()
        .unwrap();
    approve(&fx, &review, 2).await;
    fx
}

async fn integrated(fx: &Fixture, proposal: u32) {
    eventually(WAIT, async || {
        let state = fx
            .reviews()
            .get_proposal(p(proposal), None)
            .await
            .unwrap()
            .summary
            .state;
        if state == ProposalState::Integrated {
            Ok(())
        } else {
            Err(state)
        }
    })
    .await;
}

async fn count(fx: &Fixture, sql: &'static str) -> i64 {
    sqlx::query_scalar(sql)
        .fetch_one(fx.handle.store.read())
        .await
        .unwrap()
}

/// The state and reason of the newest integration run, and its public id.
async fn newest_run(fx: &Fixture) -> (String, String) {
    sqlx::query_as(
        "SELECT state || ' ' || COALESCE(reason, ''), 'cr-' || number FROM check_runs
         WHERE stage = 'integration' ORDER BY id DESC LIMIT 1",
    )
    .fetch_one(fx.handle.store.read())
    .await
    .unwrap()
}

/// fold's notices about the blocked integration of P-2: each body with its recipients in name order.
async fn notices(fx: &Fixture) -> Vec<(String, Vec<String>)> {
    let rows: Vec<(i64, String)> = sqlx::query_as(
        "SELECT m.id, m.body FROM messages m JOIN proposals p ON p.id = m.proposal_id
         WHERE m.sender_kind = 'fold' AND p.number = 2
           AND (m.body LIKE 'The setup of the integration checks of P-2 %'
                OR m.body LIKE 'fold could not run the integration checks of P-2 %')
         ORDER BY m.id",
    )
    .fetch_all(fx.handle.store.read())
    .await
    .unwrap();
    let mut told = Vec::new();
    for (id, body) in rows {
        let names: Vec<String> = sqlx::query_scalar(
            "SELECT w.name FROM message_recipients r JOIN workers w ON w.id = r.worker_id
             WHERE r.message_id = ?1 ORDER BY w.name",
        )
        .bind(id)
        .fetch_all(fx.handle.store.read())
        .await
        .unwrap();
        told.push((body, names));
    }
    told
}

async fn blocked_items(fx: &Fixture) -> Vec<NeedsYouItem> {
    fx.handle
        .needs_you(None)
        .await
        .unwrap()
        .items
        .iter()
        .filter(|item| item.kind == NeedsYouKind::IntegrationBlocked)
        .cloned()
        .collect()
}

/// The `integration_blocked` items of the Needs you route, read over the socket.
pub(crate) async fn blocked_on_route(fx: &Fixture) -> Vec<Value> {
    let request = Request::builder()
        .header(CLIENT_HEADER, "test")
        .method(Method::GET)
        .uri("/api/v1/projects/demo/needs-you")
        .body(Body::empty())
        .unwrap();
    let response = socket_router(fx.state.clone())
        .oneshot(request)
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    body["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| item["kind"] == "integration_blocked")
        .cloned()
        .collect()
}

/// Checks the one `integration_blocked` item of P-2 v1 for `run` in the service list and on the route.
async fn assert_blocked(fx: &Fixture, run: &str, reason: BlockedReason) {
    let items = blocked_items(fx).await;
    assert_eq!(items.len(), 1, "{items:?}");
    let item = &items[0];
    assert_eq!(item.proposal, Some(p(2)));
    assert_eq!(item.task, Some(t(2)));
    assert_eq!(item.version, Some(1));
    assert_eq!(item.run.map(|run| run.to_string()).as_deref(), Some(run));
    assert_eq!(item.blocked, Some(reason));
    assert_eq!(item.title.as_deref(), Some("Export it"));
    let shown = blocked_on_route(fx).await;
    assert_eq!(shown.len(), 1, "{shown:?}");
    assert_eq!(shown[0]["proposal"], "P-2");
    assert_eq!(shown[0]["version"], 1);
    assert_eq!(shown[0]["run"], run);
    assert_eq!(shown[0]["integration_reason"], reason.as_str());
    assert_eq!(shown[0]["screen"], "proposal");
}

async fn next_of(fx: &Fixture) -> String {
    let wait = fx.handle.waits_for(t(2)).await.unwrap().unwrap();
    assert_eq!(
        (wait.kind, wait.item.as_str()),
        (WaitKind::Integration, "P-2")
    );
    wait.next
}

#[tokio::test]
async fn a_first_setup_failure_of_the_automatic_integration_tells_the_review_lead_and_main_once() {
    let fx = scene(true).await;
    let broken = fx.project.paths().fold_dir().join("broken");
    std::fs::write(&broken, "").unwrap();
    fx.reviews().integrate_ready().await.unwrap();
    let (ended, run) = newest_run(&fx).await;
    assert_eq!(ended, "failed setup_failed");

    let told = notices(&fx).await;
    assert_eq!(told.len(), 1, "{told:?}");
    let (body, to) = &told[0];
    assert_eq!(to, &["boss", "rlead"], "one message to both");
    assert!(body.contains(&format!("P-2 v1 ({run})")), "{body}");
    assert!(body.contains("check_dir_setup"), "{body}");
    assert!(body.contains("call clean_check_dir"), "{body}");
    assert_blocked(&fx, &run, BlockedReason::CheckDirSetup).await;
    assert_eq!(next_of(&fx).await, "rlead", "a person acts, not fold");

    let before = count(&fx, RUNS).await;
    fx.reviews().integrate_ready().await.unwrap();
    fx.reviews().integrate_ready().await.unwrap();
    assert_eq!(count(&fx, RUNS).await, before, "the job skips it");
    assert_eq!(notices(&fx).await.len(), 1, "the job tells nobody again");
    assert_eq!(blocked_items(&fx).await.len(), 1);

    std::fs::remove_file(&broken).unwrap();
    fx.reviews()
        .clean_check_dir(&human("tanim"), None)
        .await
        .unwrap();
    assert!(
        blocked_items(&fx).await.is_empty(),
        "a clean after the run lets the job try again"
    );
    fx.reviews().integrate_ready().await.unwrap();
    integrated(&fx, 2).await;
    assert!(blocked_items(&fx).await.is_empty());
    assert_eq!(notices(&fx).await.len(), 1);
}

#[tokio::test]
async fn a_fold_failure_of_the_automatic_integration_tells_main_when_no_review_lead_runs() {
    let fx = scene(false).await;
    // A file where fold's check directory belongs keeps fold from preparing it.
    let checks = fx.project.paths().checks_dir();
    let parent = checks.parent().unwrap().to_path_buf();
    eventually(WAIT, async || {
        if checks.join("fold-checks.toml").is_file() {
            Ok(())
        } else {
            Err(())
        }
    })
    .await;
    std::fs::remove_dir_all(&parent).unwrap();
    std::fs::write(&parent, "").unwrap();
    fx.reviews().integrate_ready().await.unwrap();
    let (ended, run) = newest_run(&fx).await;
    assert_eq!(ended, "stopped fold_failed");

    let told = notices(&fx).await;
    assert_eq!(told.len(), 1, "{told:?}");
    let (body, to) = &told[0];
    assert_eq!(to, &["boss"]);
    assert!(
        body.starts_with(&format!(
            "fold could not run the integration checks of P-2 v1 ({run})"
        )),
        "{body}"
    );
    assert!(body.contains("fold_failed"), "{body}");
    assert!(body.contains("get_check_run"), "{body}");
    assert_blocked(&fx, &run, BlockedReason::FoldFailed).await;
    assert_eq!(next_of(&fx).await, "boss");

    let before = count(&fx, RUNS).await;
    fx.reviews().integrate_ready().await.unwrap();
    assert_eq!(count(&fx, RUNS).await, before);
    assert_eq!(notices(&fx).await.len(), 1);

    std::fs::remove_file(&parent).unwrap();
    let outcome = fx
        .reviews()
        .integrate_proposal(&human("tanim"), p(2), Some(1))
        .await
        .unwrap();
    assert_eq!(outcome, IntegrationOutcome::Queued);
    integrated(&fx, 2).await;
    assert!(blocked_items(&fx).await.is_empty(), "a new run ends it");
    assert_eq!(notices(&fx).await.len(), 1);
}

#[tokio::test]
async fn a_review_lead_that_integrates_gets_its_refusal_and_main_the_notice() {
    let fx = scene(true).await;
    std::fs::write(fx.project.paths().fold_dir().join("broken"), "").unwrap();
    let lead = fx.agent("rlead").await;
    let outcome = fx
        .reviews()
        .integrate_proposal(&lead, p(2), Some(1))
        .await
        .unwrap();
    assert_eq!(outcome, IntegrationOutcome::Queued);
    eventually(WAIT, async || {
        let told = notices(&fx).await;
        if told.len() == 1 { Ok(told) } else { Err(told) }
    })
    .await;
    let told = notices(&fx).await;
    assert_eq!(told[0].1, ["boss"], "the caller hears from its refusal");
    let (_, run) = newest_run(&fx).await;
    assert_blocked(&fx, &run, BlockedReason::CheckDirSetup).await;
}
