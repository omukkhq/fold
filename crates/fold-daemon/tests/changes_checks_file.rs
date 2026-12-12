#![cfg(test)]

use crate::common::intents::Covering as _;
use crate::common::signed_in_router;
use crate::proposal_tools_support::{Fixture, t};
use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use fold_core::reviews::Verdict;
use fold_core::{Actor, AgentName, ProposalId, Tag};
use fold_daemon::http::host::CLIENT_HEADER;
use fold_daemon::services::agents::{NeedsYouKind, needs_you};
use http_body_util::BodyExt;
use serde_json::Value;
use tower::ServiceExt;

/// A checks file whose one check runs only at integration, so a proposal that adds it opens at once.
const CHECKS: &str = "[[check]]\nname = \"later\"\nrun = \"true\"\nstage = [\"integration\"]\n";

fn p(number: u32) -> ProposalId {
    ProposalId::from_number(number).unwrap()
}

async fn main_agent(fx: &Fixture) -> Actor {
    let agents = fx.agents();
    let mut session = agents.start_session(1).await.unwrap();
    agents
        .register_agent(
            &mut session,
            &AgentName::parse("boss").unwrap(),
            &[Tag::parse("main").unwrap()],
        )
        .await
        .unwrap();
    agents.actor(&session).await.unwrap()
}

/// The texts of the messages from fold that the main agent `boss` got about a changed checks file, oldest first.
async fn told_main(fx: &Fixture) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT m.body FROM messages m
         JOIN message_recipients r ON r.message_id = m.id
         JOIN workers w ON w.id = r.worker_id
         JOIN agents a ON a.id = w.agent_id
         WHERE m.sender_kind = 'fold' AND a.name = 'boss' AND m.body LIKE '%fold-checks.toml%'
         ORDER BY m.number",
    )
    .fetch_all(fx.project.store().read())
    .await
    .unwrap()
}

async fn get(fx: &Fixture, path: &str) -> Value {
    let request = Request::builder()
        .header(CLIENT_HEADER, "test")
        .method(Method::GET)
        .uri(format!("/api/v1/projects/demo{path}"))
        .body(Body::empty())
        .unwrap();
    let router = signed_in_router(&fx.state, "tanim").await;
    let response = router.oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK, "{path}");
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&bytes).unwrap()
}

async fn flagged_in_needs_you(fx: &Fixture) -> Vec<(String, bool)> {
    needs_you(&fx.handle.store, fx.project.now())
        .await
        .unwrap()
        .into_iter()
        .filter(|item| item.kind == NeedsYouKind::HumanReview)
        .map(|item| (item.proposal.unwrap().to_string(), item.changes_checks_file))
        .collect()
}

#[tokio::test]
async fn a_version_that_changes_the_checks_file_is_flagged_with_or_without_a_mark_and_tells_main_once()
 {
    let fx = Fixture::new().await;
    let main = main_agent(&fx).await;
    let frontend = fx.agent("frontend").await;
    let backend = fx.agent("backend").await;
    let planner = fx.agent("planner").await;
    fx.reviews()
        .require_human_review(&planner, t(1), None, "touches auth")
        .await
        .unwrap();
    for (author, task) in [(&frontend, 1), (&backend, 2)] {
        fx.workspaces()
            .create_workspace(author, t(task))
            .await
            .unwrap();
        fx.write(task, "fold-checks.toml", CHECKS);
        fx.reviews()
            .create_proposal_covering(author, t(task), "Add checks", None)
            .await
            .unwrap()
            .detail()
            .unwrap();
    }
    let reviews = fx.reviews();
    let marked = reviews.get_proposal(p(1), None).await.unwrap();
    let unmarked = reviews.get_proposal(p(2), None).await.unwrap();
    assert_eq!(
        marked
            .summary
            .human_review
            .as_ref()
            .map(|mark| &*mark.reason),
        Some("touches auth"),
        "the task's own mark stays"
    );
    assert!(
        unmarked.summary.human_review.is_some(),
        "fold marks an unmarked task"
    );
    assert!(marked.summary.changes_checks_file && marked.selected.changes_checks_file);
    assert!(unmarked.summary.changes_checks_file && unmarked.selected.changes_checks_file);
    assert_eq!(
        told_main(&fx).await,
        [
            "v1 of #P-1 (#T-1) changes fold-checks.toml",
            "v1 of #P-2 (#T-2) changes fold-checks.toml"
        ],
        "one message for each version, with a mark or without one"
    );

    let list = get(&fx, "/proposals?state=open").await;
    for row in list["proposals"].as_array().unwrap() {
        assert_eq!(row["changes_checks_file"], true, "{row}");
    }
    let detail = get(&fx, "/proposals/P-1").await;
    assert_eq!(detail["summary"]["changes_checks_file"], true, "{detail}");
    assert_eq!(detail["versions"][0]["changes_checks_file"], true);
    let task = get(&fx, "/tasks/T-2").await;
    assert_eq!(task["proposal"]["changes_checks_file"], true, "{task}");

    for proposal in [1, 2] {
        reviews
            .submit_review(&main, p(proposal), 1, Verdict::Approve, "ok", Vec::new())
            .await
            .unwrap();
    }
    assert_eq!(
        flagged_in_needs_you(&fx).await,
        [("P-1".to_owned(), true), ("P-2".to_owned(), true)]
    );

    // v2 puts the file back as main has it: no flag and no second message.
    std::fs::remove_file(
        fx.project
            .paths()
            .root()
            .join(".fold/ws/t-1/fold-checks.toml"),
    )
    .unwrap();
    fx.write(1, "README.md", "# changed\n");
    reviews
        .update_proposal_covering(&frontend, p(1), None)
        .await
        .unwrap()
        .detail()
        .unwrap();
    let current = reviews.get_proposal(p(1), None).await.unwrap();
    assert!(!current.summary.changes_checks_file && !current.selected.changes_checks_file);
    assert!(current.versions[0].changes_checks_file, "v1 keeps its flag");
    assert_eq!(told_main(&fx).await.len(), 2);
    let detail = get(&fx, "/proposals/P-1").await;
    assert_eq!(detail["summary"]["changes_checks_file"], false);
    reviews
        .submit_review(&main, p(1), 2, Verdict::Approve, "ok", Vec::new())
        .await
        .unwrap();
    assert_eq!(
        flagged_in_needs_you(&fx).await,
        [("P-1".to_owned(), false), ("P-2".to_owned(), true)]
    );
}

#[tokio::test]
async fn a_proposal_that_leaves_the_checks_file_alone_is_not_flagged_and_tells_no_one() {
    let fx = Fixture::new().await;
    main_agent(&fx).await;
    let frontend = fx.agent("frontend").await;
    fx.proposal(&frontend, 1, "pub fn y() {}\n").await;
    let current = fx.reviews().get_proposal(p(1), None).await.unwrap();
    assert!(!current.summary.changes_checks_file);
    assert!(current.summary.human_review.is_none());
    assert!(told_main(&fx).await.is_empty());
    let task = get(&fx, "/tasks/T-1").await;
    assert_eq!(task["proposal"]["changes_checks_file"], false, "{task}");
}

#[tokio::test]
async fn a_project_without_a_main_agent_opens_the_proposal_and_tells_no_one() {
    let fx = Fixture::new().await;
    let frontend = fx.agent("frontend").await;
    fx.workspaces()
        .create_workspace(&frontend, t(1))
        .await
        .unwrap();
    fx.write(1, "fold-checks.toml", CHECKS);
    let made = fx
        .reviews()
        .create_proposal_covering(&frontend, t(1), "Add checks", None)
        .await
        .unwrap()
        .detail()
        .unwrap();
    assert!(made.summary.changes_checks_file);
    assert!(told_main(&fx).await.is_empty());
}

#[tokio::test]
async fn a_reviewer_fix_that_changes_the_checks_file_flags_its_version_and_tells_main() {
    use crate::common::roles::{give_review_claim, give_role};
    use fold_core::roles::Role;
    use fold_daemon::services::reviews::ReviewFix;

    let fx = Fixture::new().await;
    main_agent(&fx).await;
    let frontend = fx.agent("frontend").await;
    let review = fx.agent("review").await;
    give_role(&fx.handle.store, "review", Role::Reviewer, None).await;
    fx.proposal(&frontend, 1, "pub fn y() {}\n").await;
    assert!(told_main(&fx).await.is_empty());
    give_review_claim(&fx.handle.store, "review", p(1), fx.handle.clock.now()).await;
    let checkout = fx
        .reviews()
        .create_review_checkout(&review, p(1))
        .await
        .unwrap();
    std::fs::write(
        fx.project
            .paths()
            .root()
            .join(&checkout.workspace.path)
            .join("fold-checks.toml"),
        CHECKS,
    )
    .unwrap();
    let fix = ReviewFix {
        path: "fold-checks.toml".to_owned(),
        reason: "the integration check belongs to this change".to_owned(),
    };
    let fixed = fx
        .reviews()
        .submit_review_fix_covering(&review, p(1), 1, &[fix], "ok")
        .await
        .unwrap()
        .fixed()
        .unwrap();
    assert_eq!(fixed.version, 2);
    assert!(fixed.detail.summary.changes_checks_file);
    assert!(!fixed.detail.versions[0].changes_checks_file);
    assert!(fixed.detail.versions[1].changes_checks_file);
    assert_eq!(
        told_main(&fx).await,
        ["v2 of #P-1 (#T-1) changes fold-checks.toml"]
    );
}
