#![cfg(test)]

use std::path::Path;

use axum::http::{Method, StatusCode};
use fold_core::WorkerState;
use serde_json::{Value, json};

use crate::acceptance_50_a_serial_lane_integrates_in_turn::{
    LEAD, SECOND_REVIEWER, approve, integrated_in_order, migration, proposed_with, status,
};
use crate::acceptance_85_a_conflict_only_fix_keeps_the_human_approval::{
    human_approves, mark_t2_for_the_human,
};
use crate::auto_integrate::Running;
use crate::common::acceptance::{HUMAN, Harness, SLUG};
use crate::worker_resume::{REVIEWER, TASK_WORKER, until_runs, until_state};
use crate::workers_support::FakeClaude;

pub(crate) const REFRESH: &str = "put the migration on the current head";

/// main's checks: the lane `migrations` with a `refresh`, and an integration check that refuses two migrations on the same parent.
pub(crate) const CHECKS: &str = r#"
[[serial]]
name    = "migrations"
paths   = ["alembic/versions/*.py"]
refresh = "put the migration on the current head"

[[check]]
name  = "one-head"
run   = "test -z \"$(cat alembic/versions/*.py | grep '^down' | sort | uniq -d)\""
stage = "integration"
"#;

pub(crate) async fn refresh_events(harness: &Harness) -> Vec<Value> {
    harness
        .events()
        .await
        .into_iter()
        .filter(|event| event.kind == "integration.conflicted")
        .map(|event| event.data)
        .collect()
}

/// The integration check runs of `proposal` as the HTTP proposal detail lists them.
pub(crate) async fn integration_runs(harness: &Harness, proposal: &str) -> (Value, Vec<Value>) {
    let (code, page) = harness
        .http(
            Method::GET,
            &format!("/api/v1/projects/{SLUG}/proposals/{proposal}"),
            None,
            HUMAN,
        )
        .await;
    assert_eq!(code, StatusCode::OK, "{page}");
    let runs = page["checks"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|run| run["stage"] == "integration")
        .cloned()
        .collect();
    (page, runs)
}

/// Acceptance 73: two approved members of the lane `migrations`, whose `refresh` names the step to redo, each add a migration on `0001`. `P-1` is the front, its base is main, and it integrates without a refresh. Then main has changed a path of the lane since `P-2`'s base, so fold starts no integration run for `P-2`: it goes to the reviewer that approved it, resumed in its own session with the lane's refresh text. `get_proposal`, the HTTP detail and the queue name the refresh, and the event carries the lane, the text and no conflicting file. The reviewer redoes the migration on the new main and approves the fix, whose base is main, and fold integrates it. The author is never told or resumed.
#[tokio::test]
async fn acceptance_73_a_moved_lane_with_refresh_sends_its_front_member_to_its_reviewer() {
    let fake = FakeClaude::new("result");
    let mut harness = proposed_with(
        &fake,
        CHECKS,
        &["Add the users table", "Add the posts table"],
        &[
            vec![(
                "alembic/versions/0002_users.py",
                migration("0002_users", "0001"),
            )],
            vec![(
                "alembic/versions/0002_posts.py",
                migration("0002_posts", "0001"),
            )],
        ],
    )
    .await;
    approve(&mut harness, "P-1", REVIEWER).await;
    approve(&mut harness, "P-2", SECOND_REVIEWER).await;
    let author_runs = fake.runs_of(TASK_WORKER).len();

    let integrate = Running::start(&harness.state);
    let runs = until_runs(&fake, SECOND_REVIEWER, 2).await;
    let turn = &runs[1].stdin[1];
    for wanted in [
        "fold resumed you because P-2 v1 for T-2, which you approved, needs its lane's refresh on main at r2 and was not integrated",
        "Lane migrations moved",
        &format!("The lane asks for a refresh: {REFRESH}"),
        "create_review_checkout for P-2",
        "submit_review_fix",
    ] {
        assert!(turn.contains(wanted), "{wanted}: {turn}");
    }
    assert_eq!(integrated_in_order(&harness, 1).await, ["P-1"]);
    let (_, first_runs) = integration_runs(&harness, "P-1").await;
    assert_eq!(first_runs.len(), 1, "P-1 integrated after its own run");

    let found = refresh_events(&harness).await;
    assert_eq!(found.len(), 1, "{found:?}");
    for (key, wanted) in [
        ("proposal", json!("P-2")),
        ("main_revision", json!("r2")),
        ("fixer", json!(SECOND_REVIEWER)),
        ("lane", json!("migrations")),
        ("refresh", json!(REFRESH)),
        ("files", json!(0)),
    ] {
        assert_eq!(found[0][key], wanted, "{key}: {}", found[0]);
    }
    let view = harness
        .call(LEAD, "get_proposal", json!({"id": "P-2"}))
        .await;
    assert_eq!(view["conflicted_reason"]["kind"], "lane_refresh", "{view}");
    assert_eq!(view["conflicted_reason"]["refresh"], REFRESH, "{view}");
    assert_eq!(
        view["conflicted_reason"]["fixer"], SECOND_REVIEWER,
        "{view}"
    );
    assert_eq!(
        view["waits_for"],
        json!({"reason": "lane_refresh", "lane": "migrations"}),
        "{view}"
    );
    let (page, second_runs) = integration_runs(&harness, "P-2").await;
    assert!(second_runs.is_empty(), "no integration run for P-2: {page}");
    assert_eq!(
        page["conflicted_reason"],
        json!({"kind": "lane_refresh", "lane": "migrations", "refresh": REFRESH, "fixer": SECOND_REVIEWER}),
        "{page}"
    );
    assert_eq!(
        page["waits_for"],
        json!({"reason": "lane_refresh", "lane": "migrations"}),
        "{page}"
    );
    assert_eq!(status(&harness, "T-2").await, "review");

    until_state(&harness, SECOND_REVIEWER, WorkerState::Idle).await;
    let checkout = harness
        .call(
            SECOND_REVIEWER,
            "create_review_checkout",
            json!({"id": "P-2"}),
        )
        .await;
    let dir = Path::new(harness.root()).join(checkout["path"].as_str().unwrap());
    assert!(
        dir.join("alembic/versions/0002_users.py").exists(),
        "the checkout holds the main that P-1 made"
    );
    std::fs::write(
        dir.join("alembic/versions/0002_posts.py"),
        migration("0002_posts", "0002_users"),
    )
    .unwrap();
    let fixed = harness
        .call(
            SECOND_REVIEWER,
            "submit_review_fix",
            json!({
                "intent": "Make the change the task asks for.",
                "id": "P-2",
                "version": 1,
                "fixes": [{"path": "alembic/versions/0002_posts.py", "reason": REFRESH}],
                "checks": "read the migration chain",
            }),
        )
        .await;
    assert_eq!(fixed["version"], "v2", "{fixed}");
    harness
        .call(
            SECOND_REVIEWER,
            "submit_review",
            json!({"id": "P-2", "version": 2, "verdict": "approve", "body": "One head again."}),
        )
        .await;

    assert_eq!(integrated_in_order(&harness, 2).await, ["P-1", "P-2"]);
    integrate.stop().await;
    for task in ["T-1", "T-2"] {
        assert_eq!(status(&harness, task).await, "done", "{task}");
    }
    assert_eq!(
        refresh_events(&harness).await.len(),
        1,
        "v2 needs no refresh"
    );
    assert_eq!(fake.runs_of(TASK_WORKER).len(), author_runs);
}

const THIRD_REVIEWER: &str = "reviewer-3";

/// The status of the gate `name` in a `get_proposal` view.
fn gate(view: &Value, name: &str) -> Value {
    view["gates"]
        .as_array()
        .unwrap()
        .iter()
        .find(|gate| gate["gate"] == name)
        .map_or(Value::Null, |gate| gate["status"].clone())
}
const REGENERATE: &str = "regenerate the client from the spec";

/// main's checks: the lane `client` of the generated client, whose `refresh` regenerates it on the new main.
const CLIENT_CHECKS: &str = r#"
[[serial]]
name    = "client"
paths   = ["gen/*.ts"]
refresh = "regenerate the client from the spec"
"#;

/// `reviewer`, resumed for the lane refresh of `proposal` v1, checks it out merged onto main and regenerates the client there, which gives the same files, so it sends the fix with no file and approves the version it made, which no approval of v1 stands for. Returns the proposal as `get_proposal` shows it after the fix, before that approval.
async fn refresh_with_the_same_files(
    harness: &mut Harness,
    fake: &FakeClaude,
    reviewer: &str,
    proposal: &str,
    main: &str,
) -> Value {
    until_runs(fake, reviewer, 2).await;
    until_state(harness, reviewer, WorkerState::Idle).await;
    let checkout = harness
        .call(reviewer, "create_review_checkout", json!({"id": proposal}))
        .await;
    let dir = Path::new(harness.root()).join(checkout["path"].as_str().unwrap());
    assert!(
        dir.join("gen/users.ts").exists(),
        "the checkout holds the main that P-1 made"
    );
    let fixed = harness
        .call(
            reviewer,
            "submit_review_fix",
            json!({
                "intent": "Make the change the task asks for.",
                "id": proposal,
                "version": 1,
                "fixes": [],
                "checks": "regenerated the client: no file changed",
            }),
        )
        .await;
    assert_eq!(fixed["version"], "v2", "{fixed}");
    let view = harness
        .call(
            LEAD,
            "get_proposal",
            json!({"id": proposal, "detail": "full"}),
        )
        .await;
    assert_eq!(view["versions"][1]["base"], main, "{view}");
    let evidence = view["evidence"].as_str().unwrap_or_default();
    assert!(
        evidence.contains(&format!(
            "No file changed: the version only moves onto the new main {main}."
        )),
        "{view}"
    );
    assert_eq!(gate(&view, "approval"), "unmet", "{view}");
    harness
        .call(
            reviewer,
            "submit_review",
            json!({"id": proposal, "version": 2, "verdict": "approve", "body": "The client is current."}),
        )
        .await;
    view
}

/// Acceptance 73: three approved members of the lane `client` each add a generated file, and `T-2` has the human review mark, so the human approves `P-2 v1` too. `P-1` integrates first; then the lane moved since `P-2`'s base, so `P-2` goes to its reviewer for the lane's refresh, while `P-3` waits behind it. The reviewer regenerates the client in its checkout merged onto main and gets the same files, so it sends the fix with no file: `v2` holds the same files on the new main, its evidence says it only moves onto that main, and the human approval of `v1` stands on it as conflict only. The reviewer's approval of `v2` integrates it without a new human approval, and `P-3` moves up to the front of the lane, gets its own refresh the same way and integrates last.
#[tokio::test]
async fn acceptance_73_a_refresh_that_gives_the_same_files_moves_the_version_onto_main() {
    let fake = FakeClaude::new("result");
    let mut harness = proposed_with(
        &fake,
        CLIENT_CHECKS,
        &[
            "Add the users client",
            "Add the posts client",
            "Add the tags client",
        ],
        &[
            vec![("gen/users.ts", "export const users = 1;\n".to_owned())],
            vec![("gen/posts.ts", "export const posts = 1;\n".to_owned())],
            vec![("gen/tags.ts", "export const tags = 1;\n".to_owned())],
        ],
    )
    .await;
    mark_t2_for_the_human(&harness).await;
    approve(&mut harness, "P-1", REVIEWER).await;
    approve(&mut harness, "P-2", SECOND_REVIEWER).await;
    approve(&mut harness, "P-3", THIRD_REVIEWER).await;
    human_approves(&harness, "P-2", 1).await;

    let integrate = Running::start(&harness.state);
    let runs = until_runs(&fake, SECOND_REVIEWER, 2).await;
    assert!(
        runs[1].stdin[1].contains(&format!("The lane asks for a refresh: {REGENERATE}")),
        "{}",
        runs[1].stdin[1]
    );
    assert_eq!(integrated_in_order(&harness, 1).await, ["P-1"]);
    let held = harness
        .call(LEAD, "get_proposal", json!({"id": "P-3"}))
        .await;
    assert_eq!(held["lane"]["position"], 2, "{held}");

    let view = refresh_with_the_same_files(&mut harness, &fake, SECOND_REVIEWER, "P-2", "r2").await;
    assert_eq!(view["human_approval"], "approved", "{view}");
    assert_eq!(view["human_approval_kept"], "conflict only", "{view}");
    assert_eq!(gate(&view, "human_review"), "met", "{view}");
    assert_eq!(integrated_in_order(&harness, 2).await, ["P-1", "P-2"]);

    refresh_with_the_same_files(&mut harness, &fake, THIRD_REVIEWER, "P-3", "r3").await;
    assert_eq!(
        integrated_in_order(&harness, 3).await,
        ["P-1", "P-2", "P-3"]
    );
    integrate.stop().await;
    for task in ["T-1", "T-2", "T-3"] {
        assert_eq!(status(&harness, task).await, "done", "{task}");
    }
    let lanes: Vec<Value> = refresh_events(&harness)
        .await
        .into_iter()
        .map(|event| json!([event["proposal"], event["version"], event["main_revision"]]))
        .collect();
    assert_eq!(
        lanes,
        [json!(["P-2", 1, "r2"]), json!(["P-3", 1, "r3"])],
        "each refresh once, and no refresh of a v2"
    );
}

/// Acceptance 73: a refresh that regenerates a file differently is new content the human has not seen. `T-2` has the human review mark and the human approved `P-2 v1`; the reviewer's refresh on the new main changes `gen/posts.ts`, so the human approval of `v1` does not stand on `v2`, and the reviewer's approval alone does not integrate it.
#[tokio::test]
async fn acceptance_73_a_refresh_that_changes_a_file_needs_a_new_human_approval() {
    let fake = FakeClaude::new("result");
    let mut harness = proposed_with(
        &fake,
        CLIENT_CHECKS,
        &["Add the users client", "Add the posts client"],
        &[
            vec![("gen/users.ts", "export const users = 1;\n".to_owned())],
            vec![("gen/posts.ts", "export const posts = 1;\n".to_owned())],
        ],
    )
    .await;
    mark_t2_for_the_human(&harness).await;
    approve(&mut harness, "P-1", REVIEWER).await;
    approve(&mut harness, "P-2", SECOND_REVIEWER).await;
    human_approves(&harness, "P-2", 1).await;

    let integrate = Running::start(&harness.state);
    until_runs(&fake, SECOND_REVIEWER, 2).await;
    assert_eq!(integrated_in_order(&harness, 1).await, ["P-1"]);
    until_state(&harness, SECOND_REVIEWER, WorkerState::Idle).await;
    let checkout = harness
        .call(
            SECOND_REVIEWER,
            "create_review_checkout",
            json!({"id": "P-2"}),
        )
        .await;
    let dir = Path::new(harness.root()).join(checkout["path"].as_str().unwrap());
    std::fs::write(dir.join("gen/posts.ts"), "export const posts = 2;\n").unwrap();
    let fixed = harness
        .call(
            SECOND_REVIEWER,
            "submit_review_fix",
            json!({
                "intent": "Make the change the task asks for.",
                "id": "P-2",
                "version": 1,
                "fixes": [{"path": "gen/posts.ts", "reason": REGENERATE}],
                "checks": "regenerated the client",
            }),
        )
        .await;
    assert_eq!(fixed["version"], "v2", "{fixed}");
    harness
        .call(
            SECOND_REVIEWER,
            "submit_review",
            json!({"id": "P-2", "version": 2, "verdict": "approve", "body": "The client is current."}),
        )
        .await;

    let view = harness
        .call(LEAD, "get_proposal", json!({"id": "P-2"}))
        .await;
    assert_eq!(view["versions"][1]["base"], "r2", "{view}");
    assert_eq!(view["human_approval"], "waiting", "{view}");
    assert!(view.get("human_approval_kept").is_none(), "{view}");
    assert_eq!(gate(&view, "human_review"), "unmet", "{view}");
    let refused = harness
        .refused(
            LEAD,
            "integrate_proposal",
            json!({"id": "P-2", "expected_version": 2}),
        )
        .await;
    assert_eq!(refused["code"], "human_approval_missing", "{refused}");
    integrate.stop().await;
    assert_eq!(status(&harness, "T-2").await, "review");
}
