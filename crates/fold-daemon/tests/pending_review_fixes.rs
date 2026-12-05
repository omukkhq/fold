#![cfg(test)]

use std::path::{Path, PathBuf};

use axum::http::{Method, StatusCode};
use fold_core::reviews::ProposalIntent;
use fold_core::roles::Role;
use fold_core::{Actor, AgentName, FoldError, ProposalId, WorkerState, codes};
use fold_daemon::services::reviews::{FixOutcome, ReviewError, ReviewFix};
use fold_store::agents::WorkerProcessRow;
use fold_store::reviews::pending_fixes;
use fold_store::testing::eventually;
use fold_store::workspaces;
use fold_store::{StoreError, agents};
use serde_json::{Value, json};

use crate::common::acceptance::{HUMAN, Harness, SLUG, StoredEvent, WAIT, Work};
use crate::common::intents::{covering_with, whole_change};
use crate::common::roles::{give_review_claim, give_role};
use crate::proposal_tools_support::{Fixture, t};
use crate::worker_resume::{
    MAIN, REVIEWER, TASK_WORKER, post_next_version, proposed_by_a_task_worker, request_changes,
    review_claim_holder, reviewed_by_a_started_reviewer, task_worker_for, until_runs, until_state,
    worker,
};
use crate::workers_support::FakeClaude;

const APPLIED: &str = "fold applied your review fix of v1 of P-1 as v2";
const DROPPED: &str = "fold dropped your review fix of v1 of P-1";

fn fix_arguments() -> Value {
    json!({
        "intent": "Make the change the task asks for.",
        "id": "P-1",
        "version": 1,
        "fixes": [{"path": "page.txt", "reason": "the page had no title"}],
        "checks": "none",
    })
}

/// A task worker sent `P-1` v1 and stopped; `review` fixes `page.txt` in its checkout and asks for changes, which resumes the author in a turn that holds until the test releases it.
async fn while_the_author_works(fake: &FakeClaude) -> (Harness, Work) {
    let (harness, work) = proposed_by_a_task_worker(fake, &[("page.txt", "page\n")]).await;
    harness.give_review("review", "P-1").await;
    let checkout = harness
        .call("review", "create_review_checkout", json!({"id": "P-1"}))
        .await;
    let dir = Path::new(harness.root()).join(checkout["path"].as_str().unwrap());
    std::fs::write(dir.join("page.txt"), "page with a title\n").unwrap();
    request_changes(&harness, "P-1", "the page needs a title").await;
    until_state(&harness, TASK_WORKER, WorkerState::Working).await;
    (harness, work)
}

fn of_kind<'a>(events: &'a [StoredEvent], kind: &str) -> Vec<&'a StoredEvent> {
    events.iter().filter(|event| event.kind == kind).collect()
}

async fn until_event(harness: &Harness, kind: &str) -> StoredEvent {
    eventually(WAIT, async || {
        let events = harness.events().await;
        match of_kind(&events, kind).first() {
            Some(event) => Ok((*event).clone()),
            None => Err(events.len()),
        }
    })
    .await
}

fn with_text(messages: &[String], text: &str) -> usize {
    messages
        .iter()
        .filter(|body| body.starts_with(text))
        .count()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fix_while_the_author_works_waits_and_becomes_the_next_version_when_its_turn_ends() {
    let fake = FakeClaude::new("result").holding_resumed_turns();
    let (harness, _work) = while_the_author_works(&fake).await;

    let pending = harness
        .call("review", "submit_review_fix", fix_arguments())
        .await;
    assert_eq!(pending["pending"], json!(true), "{pending}");
    assert_eq!(pending["proposal"], "P-1");
    assert_eq!(pending["version"], "v1");
    assert_eq!(pending["reason"], "working");
    assert_eq!(harness.version_of("review", "P-1").await, 1);
    let held = until_event(&harness, "proposal.review_fix_pending").await;
    assert_eq!(held.proposal.as_deref(), Some("P-1"));
    assert_eq!(held.data["version"], 1);
    assert_eq!(held.data["reason"], "working");
    assert_eq!(held.data["checkout"], pending["checkout"]);

    // A second fix waits for the first one's notice.
    let second = harness
        .refused("review", "submit_review_fix", fix_arguments())
        .await;
    assert_eq!(second["code"], codes::WORKER_BUSY, "{second}");
    assert_eq!(second["details"]["reason"], "fix_pending");
    assert_eq!(second["details"]["version"], 1);
    assert_eq!(
        second["hint"],
        "do not send a fix again and do not approve: end your turn and act on fold's message. When fold applied the fix, review and approve the new version with submit_review; when fold dropped it, read the current version and fix it again if it still needs the fix"
    );

    fake.release(1, None);
    eventually(WAIT, async || {
        let version = harness.version_of("review", "P-1").await;
        if version == 2 { Ok(()) } else { Err(version) }
    })
    .await;
    let events = harness.events().await;
    let fixed = of_kind(&events, "proposal.reviewer_fixed");
    assert_eq!(fixed.len(), 1);
    assert_eq!(fixed[0].actor, "review");
    assert_eq!(fixed[0].data["from_version"], 1);
    assert!(of_kind(&events, "proposal.review_fix_dropped").is_empty());
    let told = harness.fold_messages("review").await;
    assert_eq!(with_text(&told, APPLIED), 1, "{told:?}");
    let row = pending_fixes::get(
        harness.handle.store.read(),
        ProposalId::from_number(1).unwrap(),
    )
    .await
    .unwrap();
    assert!(row.is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_new_version_of_the_author_drops_the_pending_fix_and_tells_the_reviewer() {
    let fake = FakeClaude::new("result").holding_resumed_turns();
    let (harness, work) = while_the_author_works(&fake).await;
    let pending = harness
        .call("review", "submit_review_fix", fix_arguments())
        .await;
    assert_eq!(pending["pending"], json!(true), "{pending}");

    work.write(&[("page.txt", "page by the author\n")]);
    post_next_version(&harness, &work).await;
    let dropped = until_event(&harness, "proposal.review_fix_dropped").await;
    assert_eq!(dropped.proposal.as_deref(), Some("P-1"));
    assert_eq!(dropped.actor, "fold");
    assert_eq!(dropped.data["version"], 1);
    assert_eq!(dropped.data["reason"], "new_version");
    let told = harness.fold_messages("review").await;
    assert_eq!(
        with_text(
            &told,
            &format!("{DROPPED}: the author sent a new version first")
        ),
        1,
        "{told:?}"
    );

    // The end of the author's turn finds no fix to apply.
    fake.release(1, None);
    until_state(&harness, TASK_WORKER, WorkerState::Stopped).await;
    assert_eq!(harness.version_of("review", "P-1").await, 2);
    let events = harness.events().await;
    assert!(of_kind(&events, "proposal.reviewer_fixed").is_empty());
    assert_eq!(
        with_text(&harness.fold_messages("review").await, APPLIED),
        0
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_pending_fix_that_a_refusal_stops_at_the_turn_end_is_dropped_with_a_notice() {
    let fake = FakeClaude::new("result").holding_resumed_turns();
    let (harness, work) = while_the_author_works(&fake).await;
    let pending = harness
        .call("review", "submit_review_fix", fix_arguments())
        .await;
    assert_eq!(pending["pending"], json!(true), "{pending}");

    // The author records work that the version does not hold, and its turn ends.
    work.write(&[("notes.txt", "more work\n")]);
    harness
        .call(
            TASK_WORKER,
            "record_changes",
            json!({"ws": work.workspace, "message": "More work"}),
        )
        .await;
    fake.release(1, None);
    let dropped = until_event(&harness, "proposal.review_fix_dropped").await;
    assert_eq!(dropped.data["reason"], "worker_busy");
    assert_eq!(dropped.data["busy"], "newer_work");
    assert_eq!(dropped.data["version"], 1);
    let told = harness.fold_messages("review").await;
    assert_eq!(
        with_text(
            &told,
            &format!("{DROPPED}: the fix was refused with worker_busy")
        ),
        1,
        "{told:?}"
    );
    assert_eq!(harness.version_of("review", "P-1").await, 1);
    assert!(of_kind(&harness.events().await, "proposal.reviewer_fixed").is_empty());
}

/// `frontend` proposes `P-1` for `T-1`; `review`, a reviewer, holds its review claim and fixed `src/lib.rs` in its checkout.
struct Scene {
    fx: Fixture,
    frontend: Actor,
    review: Actor,
}

impl Scene {
    async fn new() -> Self {
        let fx = Fixture::new().await;
        let frontend = fx.agent("frontend").await;
        let review = fx.agent("review").await;
        give_role(&fx.handle.store, "review", Role::Reviewer, None).await;
        fx.proposal(&frontend, 1, "pub fn y() {}\n").await;
        give_review_claim(&fx.handle.store, "review", p1(), fx.handle.clock.now()).await;
        let checkout = fx
            .reviews()
            .create_review_checkout(&review, p1())
            .await
            .unwrap();
        let dir: PathBuf = fx.project.paths().root().join(&checkout.workspace.path);
        std::fs::write(dir.join("src/lib.rs"), "pub fn y() -> u8 { 1 }\n").unwrap();
        Self {
            fx,
            frontend,
            review,
        }
    }

    async fn fix(&self) -> Result<FixOutcome, ReviewError> {
        let intent = ProposalIntent {
            summary: "Makes y return 1 as the task asks; nothing else changes.".to_owned(),
            ..whole_change(&[])
        };
        let fixes = [ReviewFix {
            path: "src/lib.rs".to_owned(),
            reason: "y returned nothing; it returns 1".to_owned(),
        }];
        covering_with(intent, async |intent| {
            self.fx
                .reviews()
                .submit_review_fix(
                    &self.review,
                    p1(),
                    1,
                    &fixes,
                    "cargo test: 1 passed",
                    intent,
                )
                .await
        })
        .await
    }

    async fn set_author_state(&self, state: WorkerState) {
        let agent = AgentName::parse("frontend").unwrap();
        let now = self.fx.handle.clock.now();
        self.fx
            .handle
            .store
            .write(async |tx| {
                let row = agents::find_worker_process(tx.conn(), &agent)
                    .await?
                    .unwrap();
                agents::set_worker_state(tx, row.id, state, now).await?;
                Ok::<_, StoreError>(())
            })
            .await
            .unwrap();
    }

    async fn version(&self) -> u32 {
        self.fx
            .reviews()
            .get_proposal(p1(), None)
            .await
            .unwrap()
            .summary
            .current_version
    }
}

fn p1() -> ProposalId {
    ProposalId::from_number(1).unwrap()
}

fn refusal<T: std::fmt::Debug>(result: Result<T, ReviewError>) -> FoldError {
    match result {
        Err(ReviewError::Fold(error)) => error,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

#[tokio::test]
async fn a_restarted_daemon_applies_the_fix_of_an_author_that_does_not_run() {
    let mut scene = Scene::new().await;
    scene.set_author_state(WorkerState::Working).await;
    let pending = scene.fix().await.unwrap();
    assert!(
        matches!(pending, FixOutcome::Pending { version: 1, .. }),
        "{pending:?}"
    );
    let row = pending_fixes::get(scene.fx.handle.store.read(), p1())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.files, vec!["src/lib.rs".to_owned()]);
    assert_eq!(scene.version().await, 1);

    // The author's process ended while the daemon was down, so no turn end tells of it.
    scene.set_author_state(WorkerState::Stopped).await;
    scene.fx.restart().await;
    eventually(WAIT, async || {
        let version = scene.version().await;
        if version == 2 { Ok(()) } else { Err(version) }
    })
    .await;
    assert!(
        pending_fixes::get(scene.fx.handle.store.read(), p1())
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn only_a_working_author_holds_a_fix_and_a_workspace_that_waits_or_holds_newer_work_refuses_it()
 {
    let scene = Scene::new().await;
    let workspace = workspaces::live_task_workspace(scene.fx.handle.store.read(), t(1))
        .await
        .unwrap()
        .unwrap()
        .id;
    // A sync or restore that has not finished refuses, also while the author works.
    let mark = scene
        .fx
        .workspaces()
        .record_checkpoint(&scene.frontend, workspace, None)
        .await
        .unwrap();
    scene
        .fx
        .handle
        .store
        .write(async |tx| {
            workspaces::set_sync_checkpoint(tx, workspace, Some(mark.id)).await?;
            Ok::<_, StoreError>(())
        })
        .await
        .unwrap();
    for state in [WorkerState::Stopped, WorkerState::Working] {
        scene.set_author_state(state).await;
        let unfinished = refusal(scene.fix().await);
        assert_eq!(unfinished.code(), codes::WORKER_BUSY);
        assert_eq!(
            unfinished.details().unwrap()["reason"],
            json!("unfinished_write")
        );
        assert_eq!(
            unfinished.hint(),
            Some(
                "comment and request changes, or wait until the author syncs the workspace, then review the current version"
            )
        );
    }
    scene
        .fx
        .handle
        .store
        .write(async |tx| {
            workspaces::set_sync_checkpoint(tx, workspace, None).await?;
            Ok::<_, StoreError>(())
        })
        .await
        .unwrap();

    // Work recorded after the version refuses too.
    scene.fx.write(1, "src/lib.rs", "pub fn z() {}\n");
    scene
        .fx
        .workspaces()
        .record_changes(&scene.frontend, workspace, "more work")
        .await
        .unwrap();
    for state in [WorkerState::Stopped, WorkerState::Working] {
        scene.set_author_state(state).await;
        let newer = refusal(scene.fix().await);
        assert_eq!(newer.code(), codes::WORKER_BUSY);
        assert_eq!(newer.details().unwrap()["reason"], json!("newer_work"));
        assert_eq!(
            newer.hint(),
            Some(
                "comment and request changes, or wait until the author sends the work as a new version, then review that version"
            )
        );
    }
    assert!(
        pending_fixes::get(scene.fx.handle.store.read(), p1())
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(scene.version().await, 1);
}

/// Records `state` on the author's worker row, as fold would while its process works; the fake process itself stays idle.
async fn set_author_row(harness: &Harness, state: WorkerState) {
    let agent = AgentName::parse(TASK_WORKER).unwrap();
    let now = harness.project.now();
    harness
        .handle
        .store
        .write(async |tx| {
            let row = agents::find_worker_process(tx.conn(), &agent)
                .await?
                .unwrap();
            agents::set_worker_state(tx, row.id, state, now).await?;
            Ok::<_, StoreError>(())
        })
        .await
        .unwrap();
}

/// `reviewer` fixes `page.html` of `P-1` v1 in its checkout while the author's row says it works, so the fix waits.
async fn pend_the_reviewers_fix(harness: &Harness) {
    let checkout = harness
        .call(REVIEWER, "create_review_checkout", json!({"id": "P-1"}))
        .await;
    let dir = Path::new(harness.root()).join(checkout["path"].as_str().unwrap());
    std::fs::write(dir.join("page.html"), "<h1>page</h1>\n").unwrap();
    set_author_row(harness, WorkerState::Working).await;
    let pending = harness
        .call(
            REVIEWER,
            "submit_review_fix",
            json!({
                "intent": "Make the change the task asks for.",
                "id": "P-1",
                "version": 1,
                "fixes": [{"path": "page.html", "reason": "the page had no heading"}],
                "checks": "none",
            }),
        )
        .await;
    assert_eq!(pending["pending"], json!(true), "{pending}");
}

/// [`reviewed_by_a_started_reviewer`]: the reviewer asked for changes and fold stopped it with its claim, the author runs idle; then the reviewer's fix waits.
async fn a_stopped_reviewer_with_a_pending_fix(
    fake: &FakeClaude,
) -> (Harness, Work, WorkerProcessRow) {
    let (harness, work) = reviewed_by_a_started_reviewer(fake).await;
    let stopped = worker(&harness, REVIEWER).await;
    assert_eq!(stopped.state, WorkerState::Stopped);
    pend_the_reviewers_fix(&harness).await;
    (harness, work, stopped)
}

/// The author sent `P-1` and runs idle, as it holds a second task; the reviewer asked the humans and fold parked it in its own name; then its fix waits.
async fn a_self_parked_reviewer_with_a_pending_fix(
    fake: &FakeClaude,
) -> (Harness, Work, WorkerProcessRow) {
    let mut harness = task_worker_for(
        fake,
        &["Draw the page", "Draw the footer"],
        WorkerState::Idle,
    )
    .await;
    let work = harness.start_work(TASK_WORKER, "T-1").await;
    work.write(&[("page.html", "<p>page</p>\n")]);
    assert_eq!(
        harness.propose(TASK_WORKER, &work, "Draw the page").await,
        "P-1"
    );
    harness
        .call(MAIN, "start_worker", json!({"role": "review_lead"}))
        .await;
    until_state(&harness, "review-lead", WorkerState::Idle).await;
    harness.connect("review-lead").await;
    harness
        .call(
            "review-lead",
            "start_worker",
            json!({"role": "reviewer", "proposals": ["P-1"]}),
        )
        .await;
    until_state(&harness, REVIEWER, WorkerState::Idle).await;
    harness.connect(REVIEWER).await;
    know_the_human(&harness).await;
    harness
        .send_with(
            REVIEWER,
            json!({"to": ["humans"], "body": "Must the page have a heading?", "proposal": "P-1", "asks_human": true}),
        )
        .await;
    harness
        .send(
            "review-lead",
            &[REVIEWER],
            "Tell me when the human answers.",
        )
        .await;
    let parked = until_state(&harness, REVIEWER, WorkerState::Stopped).await;
    assert_eq!(parked.park.as_ref().expect("parked").by.as_str(), REVIEWER);
    pend_the_reviewers_fix(&harness).await;
    (harness, work, parked)
}

/// `HUMAN` becomes a known human, as their first use of the web interface makes them.
async fn know_the_human(harness: &Harness) {
    fold_daemon::services::projects::ensure_human(
        harness.project.registry(),
        harness.project.clock(),
        &fold_core::HumanName::parse(HUMAN).unwrap(),
    )
    .await
    .unwrap();
}

/// The author's row goes idle and a message gives the running author a turn, whose end applies or drops the waiting fix.
async fn end_an_author_turn(harness: &Harness) {
    set_author_row(harness, WorkerState::Idle).await;
    harness
        .send("web-lead", &[TASK_WORKER], "Note the review.")
        .await;
}

/// The author records work that `P-1` v1 does not hold, so the waiting fix meets `newer_work`.
async fn record_newer_work(harness: &Harness, work: &Work) {
    work.write(&[("notes.html", "<p>notes</p>\n")]);
    harness
        .call(
            TASK_WORKER,
            "record_changes",
            json!({"ws": work.workspace, "message": "More work"}),
        )
        .await;
}

/// The second run of the reviewer, which resumed its own session, and the text of its first turn.
async fn the_resumed_reviewer(fake: &FakeClaude, stopped: &WorkerProcessRow) -> String {
    the_resumed(fake, REVIEWER, stopped).await
}

/// The second run of the reviewer `agent`, which resumed its own session, and the text of its first turn.
async fn the_resumed(fake: &FakeClaude, agent: &str, stopped: &WorkerProcessRow) -> String {
    let runs = until_runs(fake, agent, 2).await;
    assert_eq!(runs[1].flag("--resume"), Some(stopped.session_id.as_str()));
    runs[1].stdin.join("\n")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_applied_fix_resumes_the_stopped_reviewer() {
    let fake = FakeClaude::new("result");
    let (harness, _work, stopped) = a_stopped_reviewer_with_a_pending_fix(&fake).await;
    end_an_author_turn(&harness).await;
    let turn = the_resumed_reviewer(&fake, &stopped).await;
    assert!(turn.contains("v2"), "{turn}");
    assert_eq!(harness.version_of(REVIEWER, "P-1").await, 2);
    let told = harness.fold_messages(REVIEWER).await;
    assert_eq!(with_text(&told, APPLIED), 1, "{told:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_applied_fix_resumes_a_reviewer_that_parked_itself() {
    let fake = FakeClaude::new("result");
    let (harness, _work, parked) = a_self_parked_reviewer_with_a_pending_fix(&fake).await;
    end_an_author_turn(&harness).await;
    the_resumed_reviewer(&fake, &parked).await;
    assert_eq!(harness.version_of(REVIEWER, "P-1").await, 2);
    let told = harness.fold_messages(REVIEWER).await;
    assert_eq!(with_text(&told, APPLIED), 1, "{told:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fix_dropped_for_a_refusal_resumes_the_stopped_reviewer_with_the_notice() {
    let fake = FakeClaude::new("result");
    let (harness, work, stopped) = a_stopped_reviewer_with_a_pending_fix(&fake).await;
    record_newer_work(&harness, &work).await;
    end_an_author_turn(&harness).await;
    let dropped = until_event(&harness, "proposal.review_fix_dropped").await;
    assert_eq!(dropped.data["busy"], "newer_work");
    let notice = format!(
        "{DROPPED}: the fix was refused with worker_busy; read the current version and fix it again if it still needs the fix."
    );
    let turn = the_resumed_reviewer(&fake, &stopped).await;
    assert!(turn.contains(&notice), "{turn}");
    let told = harness.fold_messages(REVIEWER).await;
    assert_eq!(
        told.iter().filter(|body| **body == notice).count(),
        1,
        "{told:?}"
    );
    assert_eq!(fake.runs_of(REVIEWER).len(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fix_dropped_for_a_refusal_resumes_a_reviewer_that_parked_itself() {
    let fake = FakeClaude::new("result");
    let (harness, work, parked) = a_self_parked_reviewer_with_a_pending_fix(&fake).await;
    record_newer_work(&harness, &work).await;
    end_an_author_turn(&harness).await;
    let turn = the_resumed_reviewer(&fake, &parked).await;
    assert!(
        turn.contains(&format!("{DROPPED}: the fix was refused with worker_busy")),
        "{turn}"
    );
    let told = harness.fold_messages(REVIEWER).await;
    assert_eq!(with_text(&told, DROPPED), 1, "{told:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fix_dropped_for_a_new_version_resumes_the_stopped_reviewer() {
    let fake = FakeClaude::new("result");
    let (harness, work, stopped) = a_stopped_reviewer_with_a_pending_fix(&fake).await;
    work.write(&[("page.html", "<h1>page by the author</h1>\n")]);
    post_next_version(&harness, &work).await;
    let dropped = until_event(&harness, "proposal.review_fix_dropped").await;
    assert_eq!(dropped.data["reason"], "new_version");
    let turn = the_resumed_reviewer(&fake, &stopped).await;
    assert!(turn.contains("P-1 v2"), "{turn}");
    let told = harness.fold_messages(REVIEWER).await;
    assert_eq!(
        with_text(
            &told,
            &format!("{DROPPED}: the author sent a new version first")
        ),
        1,
        "{told:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fix_dropped_for_a_new_version_resumes_a_reviewer_that_parked_itself() {
    let fake = FakeClaude::new("result");
    let (harness, work, parked) = a_self_parked_reviewer_with_a_pending_fix(&fake).await;
    work.write(&[("page.html", "<h1>page by the author</h1>\n")]);
    post_next_version(&harness, &work).await;
    let dropped = until_event(&harness, "proposal.review_fix_dropped").await;
    assert_eq!(dropped.data["reason"], "new_version");
    the_resumed_reviewer(&fake, &parked).await;
    let told = harness.fold_messages(REVIEWER).await;
    assert_eq!(
        with_text(
            &told,
            &format!("{DROPPED}: the author sent a new version first")
        ),
        1,
        "{told:?}"
    );
}

/// The second reviewer that the review lead starts for `P-1` once the first one stopped, so the review claim moves to it.
const SECOND: &str = "reviewer-2";

/// [`a_stopped_reviewer_with_a_pending_fix`], then the review lead starts [`SECOND`] for `P-1`, which takes the claim over; its own fix meets `fix_pending`, and the review lead stops it with the claim.
async fn a_second_reviewer_stopped_after_fix_pending(
    fake: &FakeClaude,
) -> (Harness, WorkerProcessRow) {
    let (mut harness, _work, _first) = a_stopped_reviewer_with_a_pending_fix(fake).await;
    let started = harness
        .call(
            "review-lead",
            "start_worker",
            json!({"role": "reviewer", "proposals": ["P-1"]}),
        )
        .await;
    assert_eq!(started["worker"]["name"], SECOND, "{started}");
    until_state(&harness, SECOND, WorkerState::Idle).await;
    harness.connect(SECOND).await;
    assert_eq!(review_claim_holder(&harness).await, SECOND);
    let checkout = harness
        .call(SECOND, "create_review_checkout", json!({"id": "P-1"}))
        .await;
    let dir = Path::new(harness.root()).join(checkout["path"].as_str().unwrap());
    std::fs::write(dir.join("page.html"), "<h1>the page</h1>\n").unwrap();
    let busy = harness
        .refused(
            SECOND,
            "submit_review_fix",
            json!({
                "intent": "Make the change the task asks for.",
                "id": "P-1",
                "version": 1,
                "fixes": [{"path": "page.html", "reason": "the page had no heading"}],
                "checks": "none",
            }),
        )
        .await;
    assert_eq!(busy["code"], codes::WORKER_BUSY, "{busy}");
    assert_eq!(busy["details"]["reason"], "fix_pending", "{busy}");
    harness
        .call("review-lead", "stop_worker", json!({"name": SECOND}))
        .await;
    let second = until_state(&harness, SECOND, WorkerState::Stopped).await;
    assert_eq!(review_claim_holder(&harness).await, SECOND);
    (harness, second)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_dropped_fix_tells_and_resumes_the_reviewer_that_holds_the_claim_now_not_its_sender() {
    let fake = FakeClaude::new("result");
    let (harness, second) = a_second_reviewer_stopped_after_fix_pending(&fake).await;
    assert_eq!(fake.runs_of(REVIEWER).len(), 1);
    end_an_author_turn(&harness).await;
    let dropped = until_event(&harness, "proposal.review_fix_dropped").await;
    assert_eq!(dropped.data["reason"], "review_claim_required");
    let notice = format!(
        "{DROPPED}: the fix was refused with review_claim_required; read the current version and fix it again if it still needs the fix."
    );
    let turn = the_resumed(&fake, SECOND, &second).await;
    assert!(turn.contains(&notice), "{turn}");
    let told = harness.fold_messages(SECOND).await;
    assert_eq!(
        told.iter().filter(|body| **body == notice).count(),
        1,
        "{told:?}"
    );
    let sender = harness.fold_messages(REVIEWER).await;
    assert_eq!(with_text(&sender, DROPPED), 0, "{sender:?}");
    assert_eq!(fake.runs_of(REVIEWER).len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fix_dropped_while_nobody_holds_the_claim_of_the_open_proposal_tells_and_resumes_nobody()
{
    let fake = FakeClaude::new("result");
    let (harness, _work, _stopped) = a_stopped_reviewer_with_a_pending_fix(&fake).await;
    harness
        .call(REVIEWER, "release_review", json!({"id": "P-1"}))
        .await;
    assert_eq!(review_claim_holder(&harness).await, Value::Null);
    end_an_author_turn(&harness).await;
    let dropped = until_event(&harness, "proposal.review_fix_dropped").await;
    assert_eq!(dropped.data["reason"], "review_claim_required");
    let told = harness.fold_messages(REVIEWER).await;
    assert_eq!(with_text(&told, DROPPED), 0, "{told:?}");
    assert_eq!(fake.runs_of(REVIEWER).len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fix_dropped_because_its_proposal_closed_tells_and_resumes_nobody() {
    let fake = FakeClaude::new("result");
    let (harness, _work, _stopped) = a_stopped_reviewer_with_a_pending_fix(&fake).await;
    harness
        .call(
            TASK_WORKER,
            "close_proposal",
            json!({"id": "P-1", "reason": "the task changed"}),
        )
        .await;
    let dropped = until_event(&harness, "proposal.review_fix_dropped").await;
    assert_eq!(dropped.data["reason"], "proposal_not_open");
    assert_eq!(dropped.data["version"], 1);
    let told = harness.fold_messages(REVIEWER).await;
    assert_eq!(with_text(&told, DROPPED), 0, "{told:?}");
    assert_eq!(fake.runs_of(REVIEWER).len(), 1);
}

/// The human `HUMAN` reviews `T-1` and edits `page.html` of `P-1` v1 over HTTP while the reviewer's fix of v1 waits. The author's row goes idle without a turn end, so the fix still waits when the edit, v2, drops it.
async fn edit_as_the_human(harness: &Harness) {
    know_the_human(harness).await;
    harness
        .call(
            MAIN,
            "require_human_review",
            json!({"task": "T-1", "reviewer": HUMAN, "reason": "the page is public"}),
        )
        .await;
    set_author_row(harness, WorkerState::Idle).await;
    let (code, made) = harness
        .http(
            Method::POST,
            &format!("/api/v1/projects/{SLUG}/proposals/P-1/edits"),
            Some(&json!({"version": 1, "path": "page.html", "content": "<h1>page by a human</h1>\n"})),
            HUMAN,
        )
        .await;
    assert_eq!(code, StatusCode::CREATED, "{made}");
    assert_eq!(made["version"], 2);
    let dropped = until_event(harness, "proposal.review_fix_dropped").await;
    assert_eq!(dropped.data["reason"], "new_version");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fix_dropped_for_a_human_edit_resumes_the_stopped_reviewer() {
    let fake = FakeClaude::new("result");
    let (harness, _work, stopped) = a_stopped_reviewer_with_a_pending_fix(&fake).await;
    assert_eq!(fake.runs_of(REVIEWER).len(), 1);
    edit_as_the_human(&harness).await;
    let turn = the_resumed_reviewer(&fake, &stopped).await;
    assert!(turn.contains("P-1 v2"), "{turn}");
    let told = harness.fold_messages(REVIEWER).await;
    assert_eq!(with_text(&told, DROPPED), 1, "{told:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fix_dropped_for_a_human_edit_leaves_a_reviewer_its_lead_parked_until_the_go() {
    let fake = FakeClaude::new("result");
    let (mut harness, _work, stopped) = a_stopped_reviewer_with_a_pending_fix(&fake).await;
    let parked = harness
        .call(
            "review-lead",
            "stop_worker",
            json!({"name": REVIEWER, "wait_for": "my go after the human's answer"}),
        )
        .await;
    assert_eq!(parked["worker"]["parked"]["by"], "review-lead", "{parked}");
    edit_as_the_human(&harness).await;
    // A daemon start serves every owed resume before it returns.
    harness.restart().await;
    harness.connect("review-lead").await;
    let row = worker(&harness, REVIEWER).await;
    assert_eq!(row.state, WorkerState::Stopped, "no new turn while parked");
    assert!(row.park.is_some(), "the park stays");
    assert_eq!(fake.runs_of(REVIEWER).len(), 1, "the edit resumes nobody");

    harness
        .send("review-lead", &[REVIEWER], "Go: the human answered")
        .await;
    let turn = the_resumed_reviewer(&fake, &stopped).await;
    assert!(
        turn.contains("P-1 v2"),
        "the go names the edit version: {turn}"
    );
}

#[tokio::test]
async fn closing_the_proposal_drops_its_pending_fix_with_its_event() {
    let scene = Scene::new().await;
    scene.set_author_state(WorkerState::Working).await;
    let pending = scene.fix().await.unwrap();
    assert!(matches!(pending, FixOutcome::Pending { .. }), "{pending:?}");
    scene
        .fx
        .reviews()
        .close_proposal(&scene.frontend, p1(), "the task changed")
        .await
        .unwrap();
    let dropped = eventually(WAIT, async || {
        let events = fold_store::events::read_after(
            scene.fx.handle.store.read(),
            0,
            &fold_core::EventFilter::default(),
            1000,
        )
        .await
        .unwrap();
        events
            .into_iter()
            .find(|event| event.event_type.as_str() == "proposal.review_fix_dropped")
            .ok_or(())
    })
    .await;
    assert_eq!(dropped.proposal, Some(p1()));
    assert_eq!(dropped.data["reason"], "proposal_not_open");
    assert_eq!(dropped.data["version"], 1);
    assert!(
        pending_fixes::get(scene.fx.handle.store.read(), p1())
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn a_fix_of_a_closed_proposal_names_no_step_of_its_author() {
    let scene = Scene::new().await;
    scene
        .fx
        .reviews()
        .close_proposal(&scene.frontend, p1(), "the task changed")
        .await
        .unwrap();
    let closed = refusal(scene.fix().await);
    assert_eq!(closed.code(), codes::PROPOSAL_NOT_OPEN);
    assert_eq!(
        closed.hint(),
        Some(
            "the proposal takes no fix: call get_proposal to see its state, then end your turn; describe work it still misses with create_request"
        )
    );
}
