#![cfg(test)]

use crate::common::intents::Covering as _;
use std::path::Path;
use std::time::Duration;

use fold_core::policy::SessionPeer;
use fold_core::reviews::Verdict;
use fold_core::reviews::checks::{RunState, Stage};
use fold_core::roles::Role;
use fold_core::{FoldError, TaskDescription, TaskStatus, TaskTitle, codes};
use fold_daemon::services::agents::peers;
use fold_daemon::services::reviews::{IntegrationOutcome, Turn};
use fold_daemon::services::tasks::{CreateTask, TaskPatch};
use fold_store::reviews::ProposalState;
use fold_store::testing::eventually;

use crate::common::roles::give_role;
use crate::reviews_support::{Fixture, by, human, p, t};

const WAIT: Duration = Duration::from_secs(30);

/// `frontend` opens a proposal for `task` in a fresh workspace after `edit`, and the reviewer `review` approves its v1. Returns the proposal's number.
#[cfg(test)]
async fn approved(fx: &Fixture, task: u32, edit: impl FnOnce(&Path)) -> u32 {
    let author = by(&fx.frontend.worker);
    fx.workspaces
        .create_workspace(&author, t(task))
        .await
        .unwrap();
    edit(&fx.project.paths().root().join(format!(".fold/ws/t-{task}")));
    let detail = fx
        .reviews
        .create_proposal_covering(&author, t(task), "Change", None)
        .await
        .unwrap()
        .detail()
        .expect("the file has no proposal check");
    let id = detail.summary.id;
    fx.reviews
        .submit_review(
            &by(&fx.review.worker),
            id,
            1,
            Verdict::Approve,
            "ok",
            Vec::new(),
        )
        .await
        .unwrap();
    id.number()
}

#[cfg(test)]
fn checks_file(dir: &Path, run: &str) {
    std::fs::write(
        dir.join("fold-checks.toml"),
        format!("[[check]]\nname = \"e2e\"\nrun = \"{run}\"\nstage = \"integration\"\n"),
    )
    .unwrap();
}

#[cfg(test)]
async fn state_of(fx: &Fixture, proposal: u32) -> ProposalState {
    fx.reviews
        .get_proposal(p(proposal), None)
        .await
        .unwrap()
        .summary
        .state
}

/// Moves `T-2` into the area that `frontend` leads, so that [`approved`] can let `frontend` work on it: a task has one area.
#[cfg(test)]
async fn second_task_to_frontend(fx: &Fixture) {
    fx.tasks
        .update_task(
            &human(),
            t(2),
            TaskPatch {
                labels: Some(crate::common::roles::work_labels_of("frontend")),
                ..TaskPatch::default()
            },
        )
        .await
        .unwrap();
}

#[cfg(test)]
async fn integrated(fx: &Fixture, proposal: u32) {
    eventually(WAIT, async || match state_of(fx, proposal).await {
        ProposalState::Integrated => Ok(()),
        other => Err(other),
    })
    .await;
}

#[cfg(test)]
async fn revision_of(fx: &Fixture, proposal: u32) -> i64 {
    fx.count(&format!(
        "SELECT r.number FROM integrations i JOIN revisions r ON r.id = i.revision_id
         JOIN proposals p ON p.id = i.proposal_id
         WHERE p.number = {proposal} AND i.result = 'succeeded'"
    ))
    .await
}

#[tokio::test]
async fn green_integration_checks_let_the_proposal_reach_main() {
    let fx = Fixture::new().await;
    give_role(fx.project.store(), "review", Role::Reviewer, None).await;
    let proposal = approved(&fx, 1, |dir| {
        checks_file(dir, "test -f src/lib.rs && echo merged");
    })
    .await;
    let outcome = fx
        .reviews
        .integrate_proposal(&human(), p(proposal), Some(1))
        .await
        .unwrap();
    assert_eq!(outcome, IntegrationOutcome::Queued);
    integrated(&fx, proposal).await;
    assert_eq!(revision_of(&fx, proposal).await, 2);
    assert_eq!(fx.status(1).await, TaskStatus::Done);
    let view = fx
        .reviews
        .view_proposal(&human(), p(proposal), None)
        .await
        .unwrap();
    let run = view
        .checks
        .iter()
        .find(|view| view.run.stage == Stage::Integration)
        .expect("the integration run is shown on the version");
    assert_eq!(run.run.state, RunState::Passed);
    assert_eq!(run.run.version, Some(1));
    assert_eq!(run.results[0].check.as_deref(), Some("e2e"));
    let checked = fx.project.paths().checks_dir();
    assert!(
        checked.join("src/lib.rs").is_file(),
        "the check directory holds the merge"
    );
    assert!(checked.join("fold-checks.toml").is_file());
}

/// A shared reference folder of the project folder is linked into fold's check folder too, so an integration check reads it.
#[tokio::test]
async fn an_integration_check_reads_a_shared_path_through_its_link() {
    let fx = Fixture::new().await;
    give_role(fx.project.store(), "review", Role::Reviewer, None).await;
    let paths = fx.project.paths();
    std::fs::create_dir_all(paths.root().join("design")).unwrap();
    std::fs::write(paths.root().join("design/home.pen"), "pen").unwrap();
    let exclude = paths.fold_dir().join("exclude");
    let mut rules = std::fs::read_to_string(&exclude).unwrap_or_default();
    rules.push_str("/design\n");
    std::fs::write(&exclude, rules).unwrap();
    std::fs::write(paths.fold_dir().join("shared"), "design\n").unwrap();
    let proposal = approved(&fx, 1, |dir| {
        checks_file(dir, "test -f design/home.pen && echo seen");
    })
    .await;
    fx.reviews
        .integrate_proposal(&human(), p(proposal), Some(1))
        .await
        .unwrap();
    integrated(&fx, proposal).await;
    assert_eq!(
        std::fs::read_link(paths.checks_dir().join("design")).unwrap(),
        paths.root().canonicalize().unwrap().join("design")
    );
}

#[tokio::test]
async fn red_integration_checks_send_the_proposal_back_to_its_author() {
    let fx = Fixture::new().await;
    give_role(fx.project.store(), "review", Role::Reviewer, None).await;
    let proposal = approved(&fx, 1, |dir| {
        checks_file(dir, "echo the suite broke; exit 3");
    })
    .await;
    assert_eq!(
        fx.reviews
            .integrate_proposal(&human(), p(proposal), Some(1))
            .await
            .unwrap(),
        IntegrationOutcome::Queued
    );
    let summary = eventually(WAIT, async || {
        let summary = fx
            .reviews
            .get_proposal(p(proposal), None)
            .await
            .unwrap()
            .summary;
        if summary.checks_failed {
            Ok(summary)
        } else {
            Err(summary.state)
        }
    })
    .await;
    assert_eq!(summary.state, ProposalState::Open);
    assert_eq!(summary.turn, Some(Turn::WithAuthor));
    assert_eq!(fx.status(1).await, TaskStatus::InProgress);
    let card = fx
        .tasks
        .board()
        .await
        .unwrap()
        .columns
        .into_iter()
        .flat_map(|column| column.cards)
        .find(|card| card.id == t(1))
        .unwrap();
    assert!(card.proposal.unwrap().checks_failed, "the card shows it");
    let view = fx.tasks.get_view(t(1)).await.unwrap();
    assert!(view.proposal.unwrap().checks_failed, "the task shows it");
    assert_eq!(
        fx.count("SELECT COUNT(*) FROM revisions").await,
        1,
        "main did not move"
    );
    let body = fx
        .text(
            "SELECT m.body FROM messages m
             JOIN message_recipients r ON r.message_id = m.id
             JOIN workers w ON w.id = r.worker_id
             WHERE m.sender_kind = 'fold' AND w.name = 'frontend'
             ORDER BY m.number DESC LIMIT 1",
        )
        .await
        .unwrap();
    assert!(body.contains("e2e failed (exit 3)"), "{body}");
    assert!(body.contains("fold did not integrate it"), "{body}");
    assert!(body.contains("the suite broke"), "{body}");

    fx.write("README.md", "# next\n");
    let next = fx
        .reviews
        .update_proposal_covering(&by(&fx.frontend.worker), p(proposal), None)
        .await
        .unwrap()
        .detail()
        .unwrap();
    assert!(!next.summary.checks_failed, "a new version clears the flag");
    let view = fx.tasks.get_view(t(1)).await.unwrap();
    assert!(!view.proposal.unwrap().checks_failed);
}

#[tokio::test]
async fn a_version_whose_integration_checks_failed_is_refused_approval_and_integration_until_a_new_version()
 {
    let fx = Fixture::new().await;
    give_role(fx.project.store(), "review", Role::Reviewer, None).await;
    let proposal = approved(&fx, 1, |dir| checks_file(dir, "exit 3")).await;
    fx.reviews
        .integrate_proposal(&human(), p(proposal), Some(1))
        .await
        .unwrap();
    eventually(WAIT, async || {
        let summary = fx
            .reviews
            .get_proposal(p(proposal), None)
            .await
            .unwrap()
            .summary;
        if summary.checks_failed {
            Ok(())
        } else {
            Err(summary.state)
        }
    })
    .await;
    for actor in [human(), by(&fx.review.worker)] {
        let refused = crate::reviews_support::refusal(
            fx.reviews
                .integrate_proposal(&actor, p(proposal), Some(1))
                .await,
        );
        assert_eq!(refused.code(), fold_core::codes::INVALID_REQUEST);
        assert_eq!(refused.details().unwrap()["reason"], "checks_failed");
        assert!(refused.hint().unwrap_or_default().contains("new version"));
        let approve = crate::reviews_support::refusal(
            fx.reviews
                .submit_review(&actor, p(proposal), 1, Verdict::Approve, "ok", Vec::new())
                .await,
        );
        assert_eq!(approve.code(), fold_core::codes::INVALID_REQUEST);
        assert_eq!(approve.details().unwrap()["reason"], "checks_failed");
    }
    fx.reviews
        .submit_review(
            &by(&fx.review.worker),
            p(proposal),
            1,
            Verdict::RequestChanges,
            "the e2e check fails",
            Vec::new(),
        )
        .await
        .unwrap();
    assert_eq!(
        fx.count("SELECT COUNT(*) FROM check_runs WHERE stage = 'integration'")
            .await,
        1,
        "a refused integration runs no checks"
    );
}

#[tokio::test]
async fn queued_integrations_run_one_at_a_time_in_the_order_asked() {
    let fx = Fixture::new().await;
    give_role(fx.project.store(), "review", Role::Reviewer, None).await;
    let outside = tempfile::tempdir().unwrap();
    let (hold, go) = (outside.path().join("hold"), outside.path().join("go"));
    let wait = format!(
        "if [ -e '{}' ]; then until [ -e '{}' ]; do sleep 0.05; done; fi",
        hold.display(),
        go.display()
    );
    let first = approved(&fx, 1, |dir| checks_file(dir, &wait)).await;
    fx.reviews
        .integrate_proposal(&human(), p(first), Some(1))
        .await
        .unwrap();
    integrated(&fx, first).await;

    fx.tasks
        .create_task(
            &by(&fx.frontend.worker),
            CreateTask {
                title: TaskTitle::parse("third").unwrap(),
                description: TaskDescription::new("body"),
                labels: crate::common::roles::work_labels(),
            },
        )
        .await
        .unwrap();
    second_task_to_frontend(&fx).await;
    let second = approved(&fx, 2, |dir| {
        std::fs::write(dir.join("two.txt"), "2\n").unwrap();
    })
    .await;
    let third = approved(&fx, 3, |dir| {
        std::fs::write(dir.join("three.txt"), "3\n").unwrap();
    })
    .await;
    std::fs::write(&hold, "").unwrap();
    let review = by(&fx.review.worker);
    for proposal in [second, third] {
        assert_eq!(
            fx.reviews
                .integrate_proposal(&review, p(proposal), Some(1))
                .await
                .unwrap(),
            IntegrationOutcome::Queued
        );
    }
    eventually(WAIT, async || {
        let running = fx
            .count("SELECT COUNT(*) FROM check_runs WHERE state = 'running'")
            .await;
        if running == 1 { Ok(()) } else { Err(running) }
    })
    .await;
    assert_eq!(state_of(&fx, second).await, ProposalState::Open);
    assert_eq!(state_of(&fx, third).await, ProposalState::Open);
    std::fs::write(&go, "").unwrap();
    integrated(&fx, second).await;
    integrated(&fx, third).await;
    assert_eq!(revision_of(&fx, second).await, 3);
    assert_eq!(revision_of(&fx, third).await, 4);
    assert!(
        fx.project.paths().checks_dir().join("three.txt").is_file(),
        "the check directory follows main"
    );
}

#[tokio::test]
async fn a_queued_integration_that_conflicts_is_told_to_the_integrating_agent() {
    let fx = Fixture::new().await;
    give_role(fx.project.store(), "review", Role::Reviewer, None).await;
    let first = approved(&fx, 1, |dir| checks_file(dir, "true")).await;
    fx.reviews
        .integrate_proposal(&human(), p(first), Some(1))
        .await
        .unwrap();
    integrated(&fx, first).await;

    fx.tasks
        .create_task(
            &by(&fx.frontend.worker),
            CreateTask {
                title: TaskTitle::parse("third").unwrap(),
                description: TaskDescription::new("body"),
                labels: crate::common::roles::work_labels(),
            },
        )
        .await
        .unwrap();
    second_task_to_frontend(&fx).await;
    let second = approved(&fx, 2, |dir| {
        std::fs::write(dir.join("same.txt"), "two\n").unwrap();
    })
    .await;
    let third = approved(&fx, 3, |dir| {
        std::fs::write(dir.join("same.txt"), "three\n").unwrap();
    })
    .await;
    let review = by(&fx.review.worker);
    for proposal in [second, third] {
        assert_eq!(
            fx.reviews
                .integrate_proposal(&review, p(proposal), Some(1))
                .await
                .unwrap(),
            IntegrationOutcome::Queued
        );
    }
    integrated(&fx, second).await;
    let to_review = format!(
        "FROM messages m
         JOIN message_recipients r ON r.message_id = m.id
         JOIN workers w ON w.id = r.worker_id
         WHERE m.sender_kind = 'fold' AND w.name = 'review' AND m.body LIKE 'fold did not integrate P-{third}:%'"
    );
    eventually(WAIT, async || {
        let told = fx.count(&format!("SELECT COUNT(*) {to_review}")).await;
        if told == 1 { Ok(()) } else { Err(told) }
    })
    .await;
    let told = fx
        .text(&format!("SELECT m.body {to_review}"))
        .await
        .unwrap();
    assert!(told.contains("conflicts with main"), "{told}");
    assert_eq!(state_of(&fx, third).await, ProposalState::Open);
}

#[tokio::test]
async fn a_queued_integration_shows_on_the_proposal_and_a_second_request_is_refused() {
    let fx = Fixture::new().await;
    give_role(fx.project.store(), "review", Role::Reviewer, None).await;
    let outside = tempfile::tempdir().unwrap();
    let go = outside.path().join("go");
    let wait = format!("until [ -e '{}' ]; do sleep 0.05; done", go.display());
    let proposal = approved(&fx, 1, |dir| checks_file(dir, &wait)).await;
    assert_eq!(
        fx.reviews
            .integrate_proposal(&human(), p(proposal), Some(1))
            .await
            .unwrap(),
        IntegrationOutcome::Queued
    );
    let summary = fx
        .reviews
        .get_proposal(p(proposal), None)
        .await
        .unwrap()
        .summary;
    assert!(summary.integration_queued);
    for expected in [Some(1), None] {
        let refused = crate::reviews_support::refusal(
            fx.reviews
                .integrate_proposal(&human(), p(proposal), expected)
                .await,
        );
        assert_eq!(refused.code(), fold_core::codes::INVALID_REQUEST);
        assert_eq!(refused.details().unwrap()["reason"], "integration_queued");
    }
    std::fs::write(&go, "").unwrap();
    integrated(&fx, proposal).await;
    eventually(WAIT, async || {
        let ended = fx
            .count("SELECT COUNT(*) FROM events WHERE type = 'integration.unqueued'")
            .await;
        if ended == 1 { Ok(()) } else { Err(ended) }
    })
    .await;
    assert_eq!(
        fx.count("SELECT COUNT(*) FROM events WHERE type = 'integration.queued'")
            .await,
        1
    );
    assert!(
        !fx.reviews
            .get_proposal(p(proposal), None)
            .await
            .unwrap()
            .summary
            .integration_queued
    );
}

#[tokio::test]
async fn a_fault_of_folds_own_stops_the_run_sends_nothing_back_and_is_not_retried_on_its_own() {
    let fx = Fixture::new().await;
    give_role(fx.project.store(), "review", Role::Reviewer, None).await;
    let first = approved(&fx, 1, |dir| checks_file(dir, "true")).await;
    fx.reviews
        .integrate_proposal(&human(), p(first), Some(1))
        .await
        .unwrap();
    integrated(&fx, first).await;
    second_task_to_frontend(&fx).await;
    let second = approved(&fx, 2, |dir| {
        std::fs::write(dir.join("two.txt"), "2\n").unwrap();
    })
    .await;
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
    let review = by(&fx.review.worker);
    assert_eq!(
        fx.reviews
            .integrate_proposal(&review, p(second), Some(1))
            .await
            .unwrap(),
        IntegrationOutcome::Queued
    );
    let to_review = format!(
        "FROM messages m
         JOIN message_recipients r ON r.message_id = m.id
         JOIN workers w ON w.id = r.worker_id
         WHERE m.sender_kind = 'fold' AND w.name = 'review' AND m.body LIKE 'fold did not integrate P-{second}:%'"
    );
    eventually(WAIT, async || {
        let told = fx.count(&format!("SELECT COUNT(*) {to_review}")).await;
        if told == 1 { Ok(()) } else { Err(told) }
    })
    .await;
    let told = fx
        .text(&format!("SELECT m.body {to_review}"))
        .await
        .unwrap();
    assert!(told.contains("integrate again"), "{told}");
    eventually(WAIT, async || {
        let summary = fx
            .reviews
            .get_proposal(p(second), None)
            .await
            .unwrap()
            .summary;
        if summary.integration_queued {
            Err(())
        } else {
            Ok(())
        }
    })
    .await;
    assert_eq!(
        fx.text("SELECT state || ' ' || reason FROM check_runs WHERE stage = 'integration' ORDER BY id DESC LIMIT 1")
            .await
            .as_deref(),
        Some("stopped fold_failed")
    );
    let summary = fx
        .reviews
        .get_proposal(p(second), None)
        .await
        .unwrap()
        .summary;
    assert!(!summary.checks_failed, "fold's own fault flags nothing");
    assert_eq!(summary.turn, Some(Turn::WithReviewer));
    assert_eq!(
        fx.count(
            "SELECT COUNT(*) FROM messages m
             JOIN message_recipients r ON r.message_id = m.id
             JOIN workers w ON w.id = r.worker_id
             WHERE m.sender_kind = 'fold' AND w.name = 'frontend' AND m.body LIKE '%failed on its merge%'"
        )
        .await,
        0,
        "the author is not sent back"
    );

    let runs = "SELECT COUNT(*) FROM check_runs WHERE stage = 'integration'";
    let before = fx.count(runs).await;
    fx.reviews.integrate_ready().await.unwrap();
    fx.reviews.integrate_ready().await.unwrap();
    assert_eq!(
        fx.count(runs).await,
        before,
        "fold does not retry on its own"
    );

    // A human who asks is told as well.
    assert_eq!(
        fx.reviews
            .integrate_proposal(&human(), p(second), Some(1))
            .await
            .unwrap(),
        IntegrationOutcome::Queued
    );
    let to_human = format!(
        "SELECT COUNT(*) FROM messages m JOIN message_recipients r ON r.message_id = m.id
         WHERE m.sender_kind = 'fold' AND r.human = 'tanim' AND m.body LIKE 'fold did not integrate P-{second}:%'"
    );
    eventually(WAIT, async || {
        let told = fx.count(&to_human).await;
        if told == 1 { Ok(()) } else { Err(told) }
    })
    .await;
    eventually(WAIT, async || {
        let summary = fx
            .reviews
            .get_proposal(p(second), None)
            .await
            .unwrap()
            .summary;
        if summary.integration_queued {
            Err(())
        } else {
            Ok(())
        }
    })
    .await;

    std::fs::remove_file(&parent).unwrap();
    assert_eq!(
        fx.reviews
            .integrate_proposal(&review, p(second), Some(1))
            .await
            .unwrap(),
        IntegrationOutcome::Queued
    );
    integrated(&fx, second).await;
}

#[tokio::test]
async fn a_project_without_integration_checks_integrates_at_once() {
    let fx = Fixture::new().await;
    give_role(fx.project.store(), "review", Role::Reviewer, None).await;
    let proposal = approved(&fx, 1, |dir| {
        std::fs::write(dir.join("src/lib.rs"), "pub fn y() {}\n").unwrap();
    })
    .await;
    let outcome = fx
        .reviews
        .integrate_proposal(&by(&fx.review.worker), p(proposal), Some(1))
        .await
        .unwrap();
    assert!(matches!(outcome, IntegrationOutcome::Succeeded { .. }));
    assert!(!fx.project.paths().checks_dir().exists());
}

#[tokio::test]
async fn an_invalid_checks_file_of_the_merge_sends_the_proposal_back() {
    let fx = Fixture::new().await;
    give_role(fx.project.store(), "review", Role::Reviewer, None).await;
    let proposal = approved(&fx, 1, |dir| checks_file(dir, "true")).await;
    // A human edit makes a version without running the proposal checks, so only the integration finds the file invalid.
    fx.reviews
        .edit_as_human(
            &human(),
            p(proposal),
            1,
            "fold-checks.toml",
            "[[check]]\nname = \"e2e\"\nrun = \"true\"\nstage = \"integration\"\nretries = 2\n",
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        fx.reviews
            .integrate_proposal(&human(), p(proposal), Some(2))
            .await
            .unwrap(),
        IntegrationOutcome::Queued
    );
    let summary = eventually(WAIT, async || {
        let summary = fx
            .reviews
            .get_proposal(p(proposal), None)
            .await
            .unwrap()
            .summary;
        if summary.checks_failed {
            Ok(summary)
        } else {
            Err(summary.state)
        }
    })
    .await;
    assert_eq!(summary.state, ProposalState::Open);
    assert_eq!(
        fx.text("SELECT reason FROM check_runs WHERE stage = 'integration'")
            .await
            .as_deref(),
        Some("checks_file_invalid")
    );
    let body = fx
        .text(
            "SELECT m.body FROM messages m
             JOIN message_recipients r ON r.message_id = m.id
             JOIN workers w ON w.id = r.worker_id
             WHERE m.sender_kind = 'fold' AND w.name = 'frontend'
             ORDER BY m.number DESC LIMIT 1",
        )
        .await
        .unwrap();
    assert!(body.contains("fold-checks.toml is not valid"), "{body}");
    assert!(body.contains("line 5"), "{body}");
}

/// The worker as the session `fld claude` starts acts: with the `main` tag.
fn main_actor(worker: &fold_store::agents::WorkerRow) -> fold_core::Actor {
    fold_core::Actor::Agent(fold_core::AgentActor {
        agent: worker.name.agent(),
        worker: worker.name.clone(),
        tags: vec![fold_core::Tag::parse(fold_core::MAIN_TAG).unwrap()],
    })
}

/// The main agent `actor` prepares `fold-checks.toml` with `text` in its main workspace, and a human records the changeset's tree straight onto main, which runs no checks, so even a file that is not valid lands. The main workspace is then abandoned.
async fn checks_file_on_main(fx: &Fixture, actor: &fold_core::Actor, text: &str) {
    use fold_daemon::services::reviews::{
        HumanRecord, PullOutcome, RecordAuthor, RecordIntegration,
    };
    let opened = fx.workspaces.open_main_workspace(actor).await.unwrap();
    let dir = fx.project.paths().root().join(&opened.workspace.path);
    std::fs::write(dir.join("fold-checks.toml"), text).unwrap();
    let changes = fx
        .workspaces
        .record_changes(actor, opened.workspace.id, "the checks")
        .await
        .unwrap();
    let store = fx.project.store();
    let changeset = fold_store::workspaces::get_changeset(store.read(), changes.changeset)
        .await
        .unwrap()
        .unwrap();
    let base_tree = fold_store::workspaces::get_by_number(store.read(), changeset.base_revision)
        .await
        .unwrap()
        .tree_hash;
    let outcome = fx
        .reviews
        .integrate_record(
            &human(),
            RecordIntegration {
                commit: None,
                base_tree,
                tree: changeset.tree,
                by: RecordAuthor::Human(HumanRecord {
                    human: fold_core::HumanName::parse("tanim").unwrap(),
                    data: serde_json::json!({}),
                }),
                title: None,
            },
        )
        .await
        .unwrap();
    assert!(matches!(outcome, PullOutcome::Succeeded { .. }));
    fx.workspaces
        .abandon_workspace(actor, opened.workspace.id, "recorded by the human")
        .await
        .unwrap();
}

async fn held_items(fx: &Fixture) -> Vec<fold_daemon::services::agents::NeedsYouItem> {
    fold_daemon::services::agents::needs_you(fx.project.store(), fx.project.now())
        .await
        .unwrap()
        .into_iter()
        .filter(|item| {
            item.kind == fold_daemon::services::agents::NeedsYouKind::ChecksFileInvalidOnMain
        })
        .collect()
}

#[tokio::test]
async fn an_invalid_checks_file_on_main_holds_the_integrations_until_main_fixes_it() {
    // `backend` is the main agent, which writes onto main directly.
    let fx = Fixture::with_reviewers().await;
    give_role(fx.project.store(), "review", Role::Reviewer, None).await;
    let proposal = approved(&fx, 1, |dir| {
        std::fs::write(dir.join("one.txt"), "1\n").unwrap();
    })
    .await;
    // The file breaks on main after the proposal was made: a proposal made from a broken file is refused at its own checks.
    let main = main_actor(&fx.backend.worker);
    checks_file_on_main(
        &fx,
        &main,
        "[[check]]\nname = \"e2e\"\nrun = \"true\"\nstage = \"integration\"\nretries = 2\n",
    )
    .await;
    assert_eq!(
        fx.reviews
            .integrate_proposal(&human(), p(proposal), Some(1))
            .await
            .unwrap(),
        IntegrationOutcome::Queued
    );
    let held = "SELECT COUNT(*) FROM events WHERE type = 'integration.held'";
    eventually(WAIT, async || {
        let count = fx.count(held).await;
        if count == 1 { Ok(()) } else { Err(count) }
    })
    .await;
    let summary = fx
        .reviews
        .get_proposal(p(proposal), None)
        .await
        .unwrap()
        .summary;
    assert_eq!(summary.state, ProposalState::Open);
    assert!(
        !summary.checks_failed,
        "the fault is main's, not the proposal's"
    );
    assert!(summary.integration_queued, "the integration stays queued");
    assert_eq!(
        fx.count("SELECT COUNT(*) FROM check_runs WHERE stage = 'integration'")
            .await,
        0
    );
    let items = held_items(&fx).await;
    assert_eq!(items.len(), 1);
    let title = items[0].title.as_deref().unwrap_or_default();
    assert!(title.starts_with("fold-checks.toml line 5: "), "{title}");
    assert_eq!(items[0].paths, ["fold-checks.toml"]);

    // The automatic integration holds it too, and the main agent hears of main's file once.
    fx.reviews.integrate_ready().await.unwrap();
    assert_eq!(fx.count(held).await, 1);

    checks_file_on_main(
        &fx,
        &main,
        "[[check]]\nname = \"e2e\"\nrun = \"true\"\nstage = \"integration\"\n",
    )
    .await;
    integrated(&fx, proposal).await;
    assert!(held_items(&fx).await.is_empty());
}

#[tokio::test]
async fn a_queued_integration_that_a_stop_cut_short_runs_again_at_the_next_start() {
    let mut fx = Fixture::new().await;
    give_role(fx.project.store(), "review", Role::Reviewer, None).await;
    let outside = tempfile::tempdir().unwrap();
    let go = outside.path().join("go");
    let wait = format!("until [ -e '{}' ]; do sleep 0.05; done", go.display());
    let proposal = approved(&fx, 1, |dir| checks_file(dir, &wait)).await;
    let runner = fold_daemon::services::reviews::checks::CheckRunner::new(
        fold_daemon::services::reviews::checks::CheckPermits::new(1),
    );
    let reviews = fx.service().with_checks(runner.clone());
    assert_eq!(
        reviews
            .integrate_proposal(&human(), p(proposal), Some(1))
            .await
            .unwrap(),
        IntegrationOutcome::Queued
    );
    eventually(WAIT, async || {
        let running = fx
            .count("SELECT COUNT(*) FROM check_runs WHERE state = 'running'")
            .await;
        if running == 1 { Ok(()) } else { Err(running) }
    })
    .await;
    runner.shutdown().await;
    assert_eq!(
        fx.count("SELECT COUNT(*) FROM integration_requests WHERE ended_at IS NULL")
            .await,
        1,
        "the stop left the request waiting"
    );

    fx.restart().await;
    let clock = fx.project.clock().clone();
    fold_daemon::services::reviews::checks::recover_check_runs(fx.project.store(), &fx.bus, &clock)
        .await
        .unwrap();
    std::fs::write(&go, "").unwrap();
    assert_eq!(fx.reviews.requeue_integrations().await.unwrap(), 1);
    integrated(&fx, proposal).await;
    eventually(WAIT, async || {
        let waiting = fx
            .count("SELECT COUNT(*) FROM integration_requests WHERE ended_at IS NULL")
            .await;
        if waiting == 0 { Ok(()) } else { Err(waiting) }
    })
    .await;
    assert_eq!(fx.reviews.requeue_integrations().await.unwrap(), 0);
}

#[tokio::test]
async fn a_process_of_an_integration_check_acts_as_no_agent() {
    let fx = Fixture::new().await;
    give_role(fx.project.store(), "review", Role::Reviewer, None).await;
    let gate = tempfile::tempdir().unwrap();
    let (pids, go) = (gate.path().join("pids"), gate.path().join("go"));
    let run = format!(
        "sleep 60 & echo $$ $! > '{}'; until [ -e '{}' ]; do sleep 0.05; done",
        pids.display(),
        go.display()
    );
    let proposal = approved(&fx, 1, |dir| checks_file(dir, &run)).await;
    let outcome = fx
        .reviews
        .integrate_proposal(&human(), p(proposal), Some(1))
        .await
        .unwrap();
    assert_eq!(outcome, IntegrationOutcome::Queued);
    let line = eventually(WAIT, async || match std::fs::read_to_string(&pids) {
        Ok(line) if line.ends_with('\n') => Ok(line),
        other => Err(format!("{other:?}")),
    })
    .await;
    let found: Vec<u32> = line
        .split_whitespace()
        .map(|pid| pid.parse().unwrap())
        .collect();
    let chain = peers::process_chain(found[1]).unwrap();
    let peer = peers::check_peer(&chain);
    assert_eq!(peer.as_ref().and_then(|peer| peer.agent.clone()), None);
    assert_eq!(peers::session_peer(peer, ""), SessionPeer::Check);
    std::fs::write(&go, "").unwrap();
    integrated(&fx, proposal).await;
    assert_eq!(peers::check_peer(&[found[0], std::process::id()]), None);
}

/// The start and the end of an integration run name the task, the proposal and the stage, and the board card shows the run only while it goes.
#[tokio::test]
async fn an_integration_run_names_its_task_proposal_and_stage_and_shows_on_the_card_while_it_goes()
{
    let fx = Fixture::new().await;
    give_role(fx.project.store(), "review", Role::Reviewer, None).await;
    let gate = tempfile::tempdir().unwrap();
    let go = gate.path().join("go");
    let run = format!("until [ -e '{}' ]; do sleep 0.05; done", go.display());
    let proposal = approved(&fx, 1, |dir| checks_file(dir, &run)).await;
    fx.reviews
        .integrate_proposal(&human(), p(proposal), Some(1))
        .await
        .unwrap();
    let card_run = async || {
        let board = fx.tasks.board().await.unwrap();
        board
            .columns
            .into_iter()
            .flat_map(|column| column.cards)
            .find(|card| card.id == t(1))
            .expect("T-1 is on the board")
            .check_run
    };
    let going = eventually(WAIT, async || card_run().await.ok_or("no run yet")).await;
    assert_eq!(going.stage, Stage::Integration);
    assert_eq!(going.proposal, Some(p(proposal)));
    std::fs::write(&go, "").unwrap();
    integrated(&fx, proposal).await;
    assert_eq!(card_run().await, None);
    let events = fold_store::events::read_after(
        fx.project.store().read(),
        0,
        &fold_core::EventFilter::default(),
        1000,
    )
    .await
    .unwrap();
    for name in ["checks.started", "checks.finished"] {
        let event = events
            .iter()
            .filter(|event| event.event_type.as_str() == name)
            .find(|event| event.data["stage"] == "integration")
            .unwrap_or_else(|| panic!("an integration {name}"));
        assert_eq!(event.task, Some(t(1)), "{name}");
        assert_eq!(event.proposal, Some(p(proposal)), "{name}");
        assert_eq!(event.data["run"], going.run.to_string(), "{name}");
    }
}

/// Adds `lines` to the project's `.fold/exclude`, whose rules fold's check directory follows.
#[cfg(test)]
fn exclude(fx: &Fixture, lines: &str) {
    let path = fx.project.paths().fold_dir().join("exclude");
    let mut rules = std::fs::read_to_string(&path).unwrap_or_default();
    rules.push_str(lines);
    std::fs::write(&path, rules).unwrap();
}

/// Writes `files` into fold's check directory, as a check run leaves them.
#[cfg(test)]
fn leave_in_check_dir(fx: &Fixture, files: &[&str]) {
    let dir = fx.project.paths().checks_dir();
    for file in files {
        let path = dir.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "left").unwrap();
    }
}

#[tokio::test]
async fn a_clean_removes_the_ignored_files_of_the_check_directory_and_keeps_main() {
    let fx = Fixture::new().await;
    exclude(&fx, "node_modules/\n*.log\n");
    let dir = fx.project.paths().checks_dir();
    let none = fx.reviews.clean_check_dir(&human(), None).await.unwrap();
    assert_eq!(none.count, 0);
    assert!(!dir.exists(), "a clean makes no check directory");
    leave_in_check_dir(
        &fx,
        &["node_modules/react/index.js", "build.log", "src/out.log"],
    );
    std::fs::write(dir.join("README.md"), "changed by a check").unwrap();
    let cleaned = fx.reviews.clean_check_dir(&human(), None).await.unwrap();
    assert_eq!(
        cleaned.removed,
        ["build.log", "node_modules/", "src/out.log"]
    );
    assert_eq!(cleaned.count, 3);
    assert!(!dir.join("node_modules").exists());
    assert!(dir.join("src/lib.rs").is_file(), "tracked files stay");
    assert_ne!(
        std::fs::read_to_string(dir.join("README.md")).unwrap(),
        "changed by a check",
        "the directory holds main's tracked files"
    );
    let again = fx.reviews.clean_check_dir(&human(), None).await.unwrap();
    assert_eq!(again.count, 0);
}

#[tokio::test]
async fn a_clean_of_named_paths_removes_only_those_and_refuses_a_tracked_one() {
    let fx = Fixture::new().await;
    exclude(&fx, "node_modules/\n*.log\n");
    leave_in_check_dir(&fx, &["node_modules/react/index.js", "build.log"]);
    let dir = fx.project.paths().checks_dir();
    for paths in [
        vec!["src/lib.rs"],
        vec!["node_modules", "src"],
        vec!["../x"],
        vec!["/etc"],
        vec![".fold/x"],
    ] {
        let refused = fx
            .reviews
            .clean_check_dir(
                &human(),
                Some(paths.iter().map(|path| (*path).to_owned()).collect()),
            )
            .await
            .unwrap_err();
        assert_eq!(
            FoldError::from(refused).code(),
            codes::INVALID_REQUEST,
            "{paths:?}"
        );
        assert!(
            dir.join("node_modules/react/index.js").is_file(),
            "{paths:?}"
        );
    }
    let refused = fx
        .reviews
        .clean_check_dir(&human(), Some(Vec::new()))
        .await
        .unwrap_err();
    assert_eq!(FoldError::from(refused).code(), codes::INVALID_REQUEST);
    let cleaned = fx
        .reviews
        .clean_check_dir(
            &human(),
            Some(vec![
                "node_modules/".to_owned(),
                "node_modules/react".to_owned(),
                "gone.log".to_owned(),
            ]),
        )
        .await
        .unwrap();
    assert_eq!(cleaned.removed, ["node_modules/"]);
    assert!(
        dir.join("build.log").is_file(),
        "an ignored file not named stays"
    );
}

#[tokio::test]
async fn only_a_human_or_the_main_agent_cleans_the_check_directory() {
    let fx = Fixture::new().await;
    let refused = fx
        .reviews
        .clean_check_dir(&by(&fx.frontend.worker), None)
        .await
        .unwrap_err();
    assert_eq!(FoldError::from(refused).code(), codes::MAIN_AGENT_REQUIRED);
}

#[tokio::test]
async fn a_clean_is_refused_while_an_integration_checks_in_the_directory_and_the_next_run_installs_again()
 {
    let fx = Fixture::new().await;
    give_role(fx.project.store(), "review", Role::Reviewer, None).await;
    second_task_to_frontend(&fx).await;
    exclude(&fx, "node_modules/\ngo\n");
    let go = fx.project.paths().fold_dir().join("go");
    let first = approved(&fx, 1, |dir| {
        std::fs::write(
            dir.join("fold-checks.toml"),
            "[setup]\nrun = \"mkdir -p node_modules && touch node_modules/installed\"\n\n[[check]]\nname = \"e2e\"\nrun = \"test -f node_modules/installed && until [ -f ../../go ]; do sleep 0.05; done\"\nstage = \"integration\"\n",
        )
        .unwrap();
    })
    .await;
    fx.reviews
        .integrate_proposal(&human(), p(first), Some(1))
        .await
        .unwrap();
    let dir = fx.project.paths().checks_dir();
    let installed = dir.join("node_modules/installed");
    eventually(
        WAIT,
        async || if installed.is_file() { Ok(()) } else { Err(()) },
    )
    .await;
    let busy = fx
        .reviews
        .clean_check_dir(&human(), None)
        .await
        .unwrap_err();
    let busy = FoldError::from(busy);
    assert_eq!(busy.code(), codes::CHECKS_RUNNING);
    assert_eq!(busy.details().unwrap()["reason"], "check_dir_busy");
    assert!(installed.is_file(), "a refused clean removes nothing");
    std::fs::write(&go, "").unwrap();
    integrated(&fx, first).await;
    // After the integration the directory follows main in the background, which holds it too.
    fx.checks.wait_idle().await;
    let cleaned = fx.reviews.clean_check_dir(&human(), None).await.unwrap();
    assert_eq!(cleaned.removed, ["node_modules/"]);
    let second = approved(&fx, 2, |dir| {
        std::fs::write(dir.join("README.md"), "second").unwrap();
    })
    .await;
    fx.reviews
        .integrate_proposal(&human(), p(second), Some(1))
        .await
        .unwrap();
    integrated(&fx, second).await;
    assert!(
        dir.join("node_modules/installed").is_file(),
        "the setup installed again"
    );
}

#[tokio::test]
async fn a_clean_removes_an_ignored_symlink_as_a_link_and_refuses_a_path_below_it() {
    let fx = Fixture::new().await;
    exclude(&fx, "linked\n");
    let outside = fx.project.paths().fold_dir().join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("keep"), "keep").unwrap();
    let dir = fx.project.paths().checks_dir();
    std::fs::create_dir_all(&dir).unwrap();
    std::os::unix::fs::symlink(&outside, dir.join("linked")).unwrap();
    let below = fx
        .reviews
        .clean_check_dir(&human(), Some(vec!["linked/keep".to_owned()]))
        .await
        .unwrap_err();
    let below = FoldError::from(below);
    assert_eq!(below.code(), codes::INVALID_REQUEST);
    assert_eq!(below.details().unwrap()["reason"], "not_ignored");
    let cleaned = fx.reviews.clean_check_dir(&human(), None).await.unwrap();
    assert_eq!(cleaned.removed, ["linked"]);
    assert!(std::fs::symlink_metadata(dir.join("linked")).is_err());
    assert!(outside.join("keep").is_file(), "the link's target stays");
}

#[tokio::test]
async fn a_clean_keeps_the_links_of_the_shared_paths_and_refuses_to_name_them() {
    let fx = Fixture::new().await;
    exclude(&fx, "design\n");
    let root = fx.project.paths().root();
    std::fs::create_dir_all(root.join("design")).unwrap();
    std::fs::write(root.join("design/logo.svg"), "logo").unwrap();
    fold_vcs::shared::write_shared(
        &fx.project.paths().fold_dir(),
        &[fold_vcs::paths::RepoPath::parse(b"design").unwrap()],
    )
    .unwrap();
    let dir = fx.project.paths().checks_dir();
    std::fs::create_dir_all(&dir).unwrap();
    for named in ["design", "design/logo.svg"] {
        let refused = fx
            .reviews
            .clean_check_dir(&human(), Some(vec![named.to_owned()]))
            .await
            .unwrap_err();
        let refused = FoldError::from(refused);
        assert_eq!(
            refused.details().unwrap()["reason"],
            "not_ignored",
            "{named}"
        );
    }
    let cleaned = fx.reviews.clean_check_dir(&human(), None).await.unwrap();
    assert_eq!(cleaned.count, 0);
    assert!(
        std::fs::symlink_metadata(dir.join("design"))
            .unwrap()
            .is_symlink(),
        "the shared path keeps its link"
    );
    assert!(root.join("design/logo.svg").is_file());
}

#[tokio::test]
async fn a_clean_that_cannot_remove_a_path_names_it_and_the_paths_removed_before_it() {
    use std::os::unix::fs::PermissionsExt;
    let fx = Fixture::new().await;
    exclude(&fx, "node_modules/\n");
    leave_in_check_dir(&fx, &["node_modules/react/index.js"]);
    let react = fx.project.paths().checks_dir().join("node_modules/react");
    let mode = |bits| std::fs::Permissions::from_mode(bits);
    std::fs::set_permissions(&react, mode(0o555)).unwrap();
    // A root user writes in the folder anyway, and the check has nothing to prove then.
    let denied = std::fs::write(react.join("probe"), "").is_err();
    let _ = std::fs::remove_file(react.join("probe"));
    let result = fx.reviews.clean_check_dir(&human(), None).await;
    std::fs::set_permissions(&react, mode(0o755)).unwrap();
    if denied {
        let failed = FoldError::from(result.unwrap_err());
        assert_eq!(failed.code(), codes::WORKSPACE_IO);
        let details = failed.details().unwrap();
        assert_eq!(details["path"], "node_modules");
        assert_eq!(details["removed"], 0);
        assert!(react.join("index.js").is_file());
    }
}

/// Makes `backend` the main agent and integrates a first proposal whose checks file has a setup that fails while `.fold/broken` exists, as a check directory the daemon's user cannot write makes it fail, and one integration check that passes. Then `frontend` opens a plain change of `T-2`, which `review` approves; returns its number. A plain change gets no human review mark, so the reviewer integrates it.
#[cfg(test)]
async fn plain_change_on_a_breakable_setup(fx: &Fixture) -> u32 {
    give_role(fx.project.store(), "review", Role::Reviewer, None).await;
    crate::common::roles::give_main_tag(fx.project.store(), "backend").await;
    let first = approved(fx, 1, |dir| {
        std::fs::write(
            dir.join("fold-checks.toml"),
            "[setup]\nrun = \"echo setup ran; test ! -f ../../broken\"\n\n[[check]]\nname = \"e2e\"\nrun = \"true\"\nstage = \"integration\"\n",
        )
        .unwrap();
    })
    .await;
    fx.reviews
        .integrate_proposal(&human(), p(first), Some(1))
        .await
        .unwrap();
    integrated(fx, first).await;
    second_task_to_frontend(fx).await;
    approved(fx, 2, |dir| {
        std::fs::write(dir.join("two.txt"), "2\n").unwrap();
    })
    .await
}

/// Makes the setup of [`plain_change_on_a_breakable_setup`] fail, or pass again.
#[cfg(test)]
fn break_setup(fx: &Fixture, broken: bool) {
    let path = fx.project.paths().fold_dir().join("broken");
    if broken {
        std::fs::write(path, "").unwrap();
    } else {
        std::fs::remove_file(path).unwrap();
    }
}

/// The state and reason of the newest integration run of `proposal`, once `runs` of them ended.
#[cfg(test)]
async fn integration_run_ended(fx: &Fixture, proposal: u32, runs: i64) -> String {
    let of = format!(
        "FROM check_runs c JOIN proposals p ON p.id = c.proposal_id
         WHERE c.stage = 'integration' AND c.state <> 'running' AND p.number = {proposal}"
    );
    eventually(WAIT, async || {
        let ended = fx.count(&format!("SELECT COUNT(*) {of}")).await;
        if ended >= runs { Ok(()) } else { Err(ended) }
    })
    .await;
    fx.text(&format!(
        "SELECT c.state || ' ' || COALESCE(c.reason, '') {of} ORDER BY c.id DESC LIMIT 1"
    ))
    .await
    .unwrap()
}

/// The bodies of fold's messages to the main agent `backend` about the setup failure of `proposal`, linked to the proposal.
#[cfg(test)]
async fn main_told_of_setup(fx: &Fixture, proposal: u32) -> Vec<String> {
    let bodies = fx
        .text(&format!(
            "SELECT COALESCE(json_group_array(m.body), '[]') FROM messages m
             JOIN message_recipients r ON r.message_id = m.id
             JOIN workers w ON w.id = r.worker_id
             JOIN proposals p ON p.id = m.proposal_id
             WHERE m.sender_kind = 'fold' AND w.name = 'backend' AND p.number = {proposal}
               AND m.body LIKE 'The setup of the integration checks of P-{proposal} %'"
        ))
        .await
        .unwrap();
    serde_json::from_str(&bodies).unwrap()
}

/// Waits until the queued integration of `proposal` left the queue.
#[cfg(test)]
async fn unqueued(fx: &Fixture, proposal: u32) {
    eventually(WAIT, async || {
        let summary = fx
            .reviews
            .get_proposal(p(proposal), None)
            .await
            .unwrap()
            .summary;
        if summary.integration_queued {
            Err(())
        } else {
            Ok(())
        }
    })
    .await;
}

#[tokio::test]
async fn a_setup_failure_keeps_the_version_and_after_a_clean_the_same_version_integrates() {
    let fx = Fixture::new().await;
    let proposal = plain_change_on_a_breakable_setup(&fx).await;
    break_setup(&fx, true);
    let review = by(&fx.review.worker);
    assert_eq!(
        fx.reviews
            .integrate_proposal(&review, p(proposal), Some(1))
            .await
            .unwrap(),
        IntegrationOutcome::Queued
    );
    assert_eq!(
        integration_run_ended(&fx, proposal, 1).await,
        "failed setup_failed"
    );
    unqueued(&fx, proposal).await;
    let summary = fx
        .reviews
        .get_proposal(p(proposal), None)
        .await
        .unwrap()
        .summary;
    assert!(!summary.checks_failed, "the version is not sent back");
    assert_eq!(summary.turn, Some(Turn::WithReviewer));
    assert_eq!(summary.state, ProposalState::Open);
    let told = fx
        .text(&format!(
            "SELECT m.body FROM messages m
             JOIN message_recipients r ON r.message_id = m.id
             JOIN workers w ON w.id = r.worker_id
             WHERE m.sender_kind = 'fold' AND w.name = 'review' AND m.body LIKE 'fold did not integrate P-{proposal}:%'"
        ))
        .await
        .unwrap();
    assert!(told.contains("clean_check_dir"), "{told}");
    let to_main = main_told_of_setup(&fx, proposal).await;
    assert_eq!(
        to_main.len(),
        1,
        "a reviewer's call tells the main agent too"
    );
    assert!(
        to_main[0].contains("on the user's word, call clean_check_dir, and fold integrates the same version once more"),
        "{to_main:?}"
    );
    assert_eq!(
        fx.count(&format!(
            "SELECT COUNT(*) FROM messages m
             JOIN message_recipients r ON r.message_id = m.id
             JOIN workers w ON w.id = r.worker_id
             WHERE m.sender_kind = 'fold' AND w.name = 'frontend' AND m.body LIKE '%P-{proposal}%'"
        ))
        .await,
        0,
        "the author is not told"
    );

    let runs = "SELECT COUNT(*) FROM check_runs WHERE stage = 'integration'";
    let before = fx.count(runs).await;
    fx.reviews.integrate_ready().await.unwrap();
    assert_eq!(
        fx.count(runs).await,
        before,
        "without a clean fold does not run it again on its own"
    );

    break_setup(&fx, false);
    fx.reviews.clean_check_dir(&human(), None).await.unwrap();
    assert_eq!(
        fx.text("SELECT data FROM events WHERE type = 'checks.dir_cleaned'")
            .await
            .map(|data| serde_json::from_str::<serde_json::Value>(&data).unwrap()),
        Some(serde_json::json!({"count": 0, "unreadable": 0, "named": false}))
    );
    fx.reviews.integrate_ready().await.unwrap();
    integrated(&fx, proposal).await;
    assert_eq!(
        fx.count(&format!(
            "SELECT COUNT(*) FROM proposal_versions v JOIN proposals p ON p.id = v.proposal_id WHERE p.number = {proposal}"
        ))
        .await,
        1,
        "the same version integrated"
    );
}

#[tokio::test]
async fn the_automatic_integration_holds_a_setup_failure_and_takes_it_after_a_clean_across_a_restart()
 {
    let mut fx = Fixture::new().await;
    let proposal = plain_change_on_a_breakable_setup(&fx).await;
    // A clean from before the failure does not let the version go again.
    fx.reviews.clean_check_dir(&human(), None).await.unwrap();
    fx.project.clock().advance(Duration::from_secs(1)).unwrap();
    break_setup(&fx, true);
    fx.reviews.integrate_ready().await.unwrap();
    assert_eq!(
        integration_run_ended(&fx, proposal, 1).await,
        "failed setup_failed"
    );
    break_setup(&fx, false);

    let runs = "SELECT COUNT(*) FROM check_runs WHERE stage = 'integration'";
    let before = fx.count(runs).await;
    fx.restart().await;
    fx.reviews.integrate_ready().await.unwrap();
    assert_eq!(
        fx.count(runs).await,
        before,
        "a restart without a clean after the failure does not run it again"
    );

    fx.reviews.clean_check_dir(&human(), None).await.unwrap();
    fx.restart().await;
    fx.reviews.integrate_ready().await.unwrap();
    integrated(&fx, proposal).await;
    assert_eq!(
        fx.count(&format!(
            "SELECT COUNT(*) FROM proposal_versions v JOIN proposals p ON p.id = v.proposal_id WHERE p.number = {proposal}"
        ))
        .await,
        1,
        "the same version integrated after the restart"
    );
}

#[tokio::test]
async fn a_setup_failure_of_the_automatic_integration_tells_the_main_agent() {
    let fx = Fixture::new().await;
    let proposal = plain_change_on_a_breakable_setup(&fx).await;
    break_setup(&fx, true);
    fx.reviews.integrate_ready().await.unwrap();
    assert_eq!(
        integration_run_ended(&fx, proposal, 1).await,
        "failed setup_failed"
    );
    let to_main = main_told_of_setup(&fx, proposal).await;
    assert_eq!(to_main.len(), 1, "{to_main:?}");
    assert!(to_main[0].contains("(cr-"), "{to_main:?}");
    let summary = fx
        .reviews
        .get_proposal(p(proposal), None)
        .await
        .unwrap()
        .summary;
    assert!(!summary.checks_failed);
}

#[tokio::test]
async fn the_main_agent_that_integrates_gets_only_the_refusal_of_a_setup_failure() {
    let fx = Fixture::new().await;
    let proposal = plain_change_on_a_breakable_setup(&fx).await;
    break_setup(&fx, true);
    let main = main_actor(&fx.backend.worker);
    assert_eq!(
        fx.reviews
            .integrate_proposal(&main, p(proposal), Some(1))
            .await
            .unwrap(),
        IntegrationOutcome::Queued
    );
    assert_eq!(
        integration_run_ended(&fx, proposal, 1).await,
        "failed setup_failed"
    );
    unqueued(&fx, proposal).await;
    let refused = fx
        .text(&format!(
            "SELECT m.body FROM messages m
             JOIN message_recipients r ON r.message_id = m.id
             JOIN workers w ON w.id = r.worker_id
             WHERE m.sender_kind = 'fold' AND w.name = 'backend' AND m.body LIKE 'fold did not integrate P-{proposal}:%'"
        ))
        .await
        .unwrap();
    assert!(refused.contains("clean_check_dir"), "{refused}");
    assert!(
        main_told_of_setup(&fx, proposal).await.is_empty(),
        "no second message to the main agent"
    );
}

#[tokio::test]
async fn a_second_setup_failure_of_the_same_version_sends_it_back() {
    let fx = Fixture::new().await;
    let proposal = plain_change_on_a_breakable_setup(&fx).await;
    break_setup(&fx, true);
    let review = by(&fx.review.worker);
    for runs in 1..=2 {
        fx.reviews
            .integrate_proposal(&review, p(proposal), Some(1))
            .await
            .unwrap();
        assert_eq!(
            integration_run_ended(&fx, proposal, runs).await,
            "failed setup_failed"
        );
        unqueued(&fx, proposal).await;
    }
    let summary = fx
        .reviews
        .get_proposal(p(proposal), None)
        .await
        .unwrap()
        .summary;
    assert!(
        summary.checks_failed,
        "the second setup failure sends it back"
    );
    assert_eq!(summary.turn, Some(Turn::WithAuthor));
    let refused = fx
        .reviews
        .integrate_proposal(&review, p(proposal), Some(1))
        .await
        .unwrap_err();
    assert_eq!(
        FoldError::from(refused).details().unwrap()["reason"],
        "checks_failed",
        "only a new version runs again"
    );
}

#[tokio::test]
async fn a_failed_check_step_after_a_passed_setup_still_needs_a_new_version() {
    let fx = Fixture::new().await;
    give_role(fx.project.store(), "review", Role::Reviewer, None).await;
    let proposal = approved(&fx, 1, |dir| {
        std::fs::write(
            dir.join("fold-checks.toml"),
            "[setup]\nrun = \"true\"\n\n[[check]]\nname = \"e2e\"\nrun = \"exit 3\"\nstage = \"integration\"\n",
        )
        .unwrap();
    })
    .await;
    fx.reviews
        .integrate_proposal(&human(), p(proposal), Some(1))
        .await
        .unwrap();
    assert_eq!(
        integration_run_ended(&fx, proposal, 1).await,
        "failed check_failed"
    );
    eventually(WAIT, async || {
        let summary = fx
            .reviews
            .get_proposal(p(proposal), None)
            .await
            .unwrap()
            .summary;
        if summary.checks_failed {
            Ok(())
        } else {
            Err(())
        }
    })
    .await;
    fx.reviews.clean_check_dir(&human(), None).await.unwrap();
    let refused = fx
        .reviews
        .integrate_proposal(&human(), p(proposal), Some(1))
        .await
        .unwrap_err();
    assert_eq!(
        FoldError::from(refused).details().unwrap()["reason"],
        "checks_failed",
        "a clean does not forgive a failed check"
    );
}

#[tokio::test]
async fn a_clean_reports_the_venvs_and_links_left_that_the_daemon_cannot_read() {
    use std::os::unix::fs::PermissionsExt;
    let fx = Fixture::new().await;
    give_role(fx.project.store(), "review", Role::Reviewer, None).await;
    exclude(&fx, "node_modules/\n");
    let dir = fx.project.paths().checks_dir();
    let outside = fx.project.paths().fold_dir().join("outside");
    let locked = outside.join("locked");
    std::fs::create_dir_all(&locked).unwrap();
    std::fs::write(locked.join("python"), "").unwrap();
    std::fs::write(outside.join("open"), "").unwrap();
    // Main tracks the links, so the clean brings them back and they stay; an untracked one would be removed.
    let links = approved(&fx, 1, |ws| {
        std::os::unix::fs::symlink(locked.join("python"), ws.join("py")).unwrap();
        std::os::unix::fs::symlink(outside.join("open"), ws.join("fine")).unwrap();
        std::os::unix::fs::symlink(outside.join("gone"), ws.join("dangling")).unwrap();
    })
    .await;
    fx.reviews
        .integrate_proposal(&human(), p(links), Some(1))
        .await
        .unwrap();
    integrated(&fx, links).await;
    leave_in_check_dir(&fx, &["node_modules/react/index.js"]);
    let venv = dir.join("tools/.venv");
    std::fs::create_dir_all(&venv).unwrap();
    let readable_venv = dir.join("api/env");
    std::fs::create_dir_all(&readable_venv).unwrap();
    std::fs::write(readable_venv.join("pyvenv.cfg"), "home = /usr/bin\n").unwrap();
    let mode = |bits| std::fs::Permissions::from_mode(bits);
    std::fs::set_permissions(&locked, mode(0o000)).unwrap();
    std::fs::set_permissions(&venv, mode(0o000)).unwrap();
    std::fs::set_permissions(readable_venv.join("pyvenv.cfg"), mode(0o000)).unwrap();
    // A root user reads them anyway, and the report has nothing to show then.
    let denied = std::fs::read_dir(&venv).is_err();
    let named = fx
        .reviews
        .clean_check_dir(&human(), Some(vec!["node_modules".to_owned()]))
        .await;
    let every = fx.reviews.clean_check_dir(&human(), None).await;
    std::fs::set_permissions(&locked, mode(0o755)).unwrap();
    std::fs::set_permissions(&venv, mode(0o755)).unwrap();
    std::fs::set_permissions(readable_venv.join("pyvenv.cfg"), mode(0o644)).unwrap();
    let named = named.unwrap();
    assert_eq!(named.removed, ["node_modules/"]);
    assert!(
        named.unreadable.is_empty(),
        "a clean of named paths reports none"
    );
    let every = every.unwrap();
    if denied {
        let found: Vec<(&str, Option<&str>)> = every
            .unreadable
            .iter()
            .map(|found| (found.path.as_str(), found.target.as_deref()))
            .collect();
        let target = locked.join("python");
        assert_eq!(
            found,
            [
                ("api/env/pyvenv.cfg", None),
                ("py", Some(target.to_str().unwrap())),
                ("tools/.venv/", None),
            ]
        );
        assert_eq!(every.unreadable_count, 3);
        assert_eq!(
            fx.text("SELECT data FROM events WHERE type = 'checks.dir_cleaned' ORDER BY seq DESC LIMIT 1")
                .await
                .map(|data| serde_json::from_str::<serde_json::Value>(&data).unwrap()),
            Some(serde_json::json!({"count": 0, "unreadable": 3, "named": false}))
        );
    }
    assert_eq!(
        fx.count("SELECT COUNT(*) FROM events WHERE type = 'checks.dir_cleaned'")
            .await,
        2,
        "each clean appends its event"
    );
}
