#![cfg(test)]

use crate::common::intents::Covering as _;
use fold_core::reviews::ProposalIntent;
use std::time::Duration;

use crate::common::invariants::assert_consistent;
use crate::common::roles::{give_main_tag, give_role};
use crate::proposal_tools_support::{Fixture, human, t};
use fold_core::reviews::Verdict;
use fold_core::roles::Role;
use fold_core::{
    Actor, AgentActor, AgentName, FoldError, ProposalId, ReviewBatchId, RevisionId,
    TaskDescription, TaskStatus, TaskTitle, WorkerName, codes,
};
use fold_daemon::services::reviews::{
    BatchIntegration, BatchIntegrationView, BatchVerdict, IntegrationOutcome, MemberIntegration,
    ProposalFilter, ReviewError,
};
use fold_daemon::services::tasks::{CreateTask, TaskError};
use fold_daemon::services::workspaces::{StateRef, WorkspaceRef};
use fold_store::reviews::ProposalState;
use fold_store::testing::eventually;
use serde_json::Value;

const WAIT: Duration = Duration::from_secs(30);

fn p(number: u32) -> ProposalId {
    ProposalId::from_number(number).unwrap()
}

fn r(number: u32) -> RevisionId {
    RevisionId::from_number(number).unwrap()
}

fn refusal<T: std::fmt::Debug>(result: Result<T, ReviewError>) -> FoldError {
    match result {
        Err(ReviewError::Fold(error) | ReviewError::Task(TaskError::Fold(error))) => error,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

fn reason(error: &FoldError) -> Option<String> {
    error
        .details()
        .and_then(|details| details.get("reason"))
        .and_then(Value::as_str)
        .map(str::to_owned)
}

/// The areas beyond the fixture's two, each led by the agent of the same name, so five tasks have five authors.
const MORE_AREAS: [&str; 3] = ["docs", "extra", "tools"];

/// Five open proposals, P-n for T-n, each by its own author and each adding its own file `src/m<n>.rs`, so no two conflict. `review`, the main agent, makes the batch and gives the verdicts.
struct Scene {
    fx: Fixture,
    authors: Vec<Actor>,
    review: Actor,
}

impl Scene {
    async fn new() -> Self {
        Self::with(|_, _| {}).await
    }

    /// [`Scene::with`], then main gets a `fold-checks.toml` whose one integration check runs `run`: a change of the checks file waits for a human, so `ops` brings it in as P-6 of T-6, which the main agent approves and `tanim` integrates as `r2`.
    async fn with_checks(run: &str, extra: impl Fn(u32, &std::path::Path)) -> Self {
        Self::with_main_checks(&checks_text(run), &[], extra).await
    }

    /// [`Scene::with_checks`] with `checks` as the whole `fold-checks.toml` of P-6, which also adds each of `files` to main.
    async fn with_main_checks(
        checks: &str,
        files: &[(&str, &str)],
        extra: impl Fn(u32, &std::path::Path),
    ) -> Self {
        let scene = Self::with(extra).await;
        give_role(&scene.fx.handle.store, "ops", Role::AreaLead, Some("ops")).await;
        scene.change_main(6, checks, files).await;
        scene
    }

    /// `ops` brings `checks` as the `fold-checks.toml` of main, and each of `files`, in as the proposal of the next task, whose number `task` both have.
    async fn change_main(&self, task: u32, checks: &str, files: &[(&str, &str)]) {
        let fx = &self.fx;
        fx.handle
            .tasks
            .create_task(
                &human("tanim"),
                CreateTask {
                    title: TaskTitle::parse("checks").unwrap(),
                    description: TaskDescription::new("the integration checks"),
                    labels: vec![fold_core::LabelName::parse("ops").unwrap()],
                },
            )
            .await
            .unwrap();
        let ops = fx.agent("ops").await;
        fx.workspaces()
            .create_workspace(&ops, t(task))
            .await
            .unwrap();
        let dir = fx.project.paths().root().join(format!(".fold/ws/t-{task}"));
        std::fs::write(dir.join("fold-checks.toml"), checks).unwrap();
        for (path, text) in files {
            let path = dir.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        fx.reviews()
            .create_proposal_covering(&ops, t(task), "Checks", Some("tests pass"))
            .await
            .unwrap()
            .detail()
            .unwrap();
        self.approve(task).await;
        fx.reviews()
            .integrate_proposal(&human("tanim"), p(task), Some(1))
            .await
            .unwrap();
        eventually(WAIT, async || match self.state(task).await {
            ProposalState::Integrated => Ok(()),
            other => Err(other),
        })
        .await;
    }

    /// The main agent approves the first version of `proposal` on its own.
    async fn approve(&self, proposal: u32) {
        self.fx
            .reviews()
            .submit_review(
                &self.review,
                p(proposal),
                1,
                Verdict::Approve,
                "ok",
                Vec::new(),
            )
            .await
            .unwrap();
    }

    /// The lane, the position and the members ahead of each open lane member, by a listing as the daemon reads it.
    async fn lanes(&self) -> Vec<(ProposalId, String, Option<u32>, u32)> {
        let (_, places, _) = self
            .fx
            .reviews()
            .list_proposals_in_lanes(ProposalFilter::default())
            .await
            .unwrap();
        places
            .into_iter()
            .map(|place| (place.proposal, place.lane, place.position, place.ahead))
            .collect()
    }

    /// [`Scene::new`] where `extra(task, dir)` may write more files into the workspace of each task before its proposal opens.
    async fn with(extra: impl Fn(u32, &std::path::Path)) -> Self {
        let fx = Fixture::new().await;
        for area in MORE_AREAS {
            give_role(&fx.handle.store, area, Role::AreaLead, Some(area)).await;
            fx.handle
                .tasks
                .create_task(
                    &human("tanim"),
                    CreateTask {
                        title: TaskTitle::parse(area).unwrap(),
                        description: TaskDescription::new("what to build"),
                        labels: vec![fold_core::LabelName::parse(area).unwrap()],
                    },
                )
                .await
                .unwrap();
        }
        let names = ["frontend", "backend", "docs", "extra", "tools"];
        let mut authors = Vec::new();
        for (task, name) in (1u32..).zip(names) {
            let author = fx.agent(name).await;
            fx.workspaces()
                .create_workspace(&author, t(task))
                .await
                .unwrap();
            fx.write(
                task,
                &format!("src/m{task}.rs"),
                &format!("member {task}\n"),
            );
            extra(
                task,
                &fx.project.paths().root().join(format!(".fold/ws/t-{task}")),
            );
            let intent = ProposalIntent {
                summary: format!("Changes m{task}.rs; nothing else changes."),
                ..crate::common::intents::whole_change(&[])
            };
            crate::common::intents::covering_with(intent, async |intent| {
                fx.reviews()
                    .create_proposal(&author, t(task), "Change", intent, Some("tests pass"))
                    .await
            })
            .await
            .unwrap()
            .detail()
            .unwrap();
            authors.push(author);
        }
        fx.agent("review").await;
        give_main_tag(&fx.handle.store, "review").await;
        let review = Actor::Agent(AgentActor {
            agent: AgentName::parse("review").unwrap(),
            worker: WorkerName::parse("review").unwrap(),
            tags: Vec::new(),
        });
        Self {
            fx,
            authors,
            review,
        }
    }

    async fn batch(&self, proposals: &[u32]) -> ReviewBatchId {
        self.fx
            .reviews()
            .create_review_batch(&self.review, proposals.iter().copied().map(p).collect())
            .await
            .unwrap()
            .id
    }

    /// Submits the batch's review: `changes` get changes requested, every other open member is approved.
    async fn review(&self, batch: ReviewBatchId, members: &[u32], changes: &[u32]) {
        let verdicts = members
            .iter()
            .map(|&number| BatchVerdict {
                proposal: p(number),
                verdict: if changes.contains(&number) {
                    Verdict::RequestChanges
                } else {
                    Verdict::Approve
                },
                body: if changes.contains(&number) {
                    "rename the module".to_owned()
                } else {
                    String::new()
                },
            })
            .collect();
        self.fx
            .reviews()
            .submit_batch_review(&self.review, batch, verdicts, Vec::new())
            .await
            .unwrap();
    }

    async fn state(&self, proposal: u32) -> ProposalState {
        self.fx
            .reviews()
            .get_proposal(p(proposal), None)
            .await
            .unwrap()
            .summary
            .state
    }

    async fn count(&self, sql: &str) -> i64 {
        sqlx::query_scalar::<_, i64>(sqlx::AssertSqlSafe(sql.to_owned()))
            .fetch_one(self.fx.handle.store.read())
            .await
            .unwrap()
    }

    /// The revision and the batch of each succeeded integration, in revision order, as `(proposal, revision, batch)`.
    async fn integrations(&self) -> Vec<(i64, i64, Option<i64>)> {
        sqlx::query_as::<_, (i64, i64, Option<i64>)>(
            "SELECT p.number, r.number, b.number FROM integrations i
             JOIN proposals p ON p.id = i.proposal_id
             JOIN revisions r ON r.id = i.revision_id
             LEFT JOIN review_batches b ON b.id = i.review_batch_id
             WHERE i.result = 'succeeded' ORDER BY r.number",
        )
        .fetch_all(self.fx.handle.store.read())
        .await
        .unwrap()
    }

    async fn events(&self, name: &str) -> Vec<fold_core::Event> {
        fold_store::events::read_after(
            self.fx.handle.store.read(),
            0,
            &fold_core::EventFilter::default(),
            1000,
        )
        .await
        .unwrap()
        .into_iter()
        .filter(|event| event.event_type.as_str() == name)
        .collect()
    }

    async fn status(&self, task: u32) -> TaskStatus {
        self.fx
            .handle
            .tasks
            .get_view(t(task))
            .await
            .unwrap()
            .task
            .status
    }
}

/// A `fold-checks.toml` with one integration check that runs `run` on the merged tree.
fn checks_text(run: &str) -> String {
    format!("[[check]]\nname = \"suite\"\nrun = \"{run}\"\nstage = \"integration\"\n")
}

fn succeeded(members: &[MemberIntegration]) -> Vec<(ProposalId, RevisionId)> {
    members
        .iter()
        .filter_map(|member| match member.outcome {
            IntegrationOutcome::Succeeded { revision } => Some((member.proposal, revision)),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn four_approved_members_of_a_five_member_batch_integrate_with_one_check_run() {
    let scene = Scene::with_checks("test -f src/lib.rs", |_, _| {}).await;
    let batch = scene.batch(&[1, 2, 3, 4, 5]).await;
    // P-5's author sends v2 before the review, so the batch review leaves it out and it is approved on its own later.
    scene.fx.write(5, "src/m5.rs", "member 5, second try\n");
    scene
        .fx
        .reviews()
        .update_proposal_covering(&scene.authors[4], p(5), Some("tests pass"))
        .await
        .unwrap();
    scene.review(batch, &[1, 2, 3, 4], &[1]).await;

    let none = scene.fx.reviews().integrate_ready().await.unwrap();
    assert!(none.is_empty(), "the batch waits for P-5: {none:?}");
    assert!(matches!(
        scene.fx.reviews().batch_integration_view(batch).await.unwrap(),
        BatchIntegrationView::Waiting { pending } if pending == [p(5)]
    ));

    scene
        .fx
        .reviews()
        .submit_review(&scene.review, p(5), 2, Verdict::Approve, "ok", Vec::new())
        .await
        .unwrap();
    let done = scene.fx.reviews().integrate_ready().await.unwrap();
    let revisions: Vec<(ProposalId, RevisionId)> = done
        .iter()
        .filter_map(|done| match done.outcome {
            IntegrationOutcome::Succeeded { revision } => Some((done.proposal, revision)),
            _ => None,
        })
        .collect();
    assert_eq!(
        revisions,
        [(p(2), r(3)), (p(3), r(4)), (p(4), r(5)), (p(5), r(6))]
    );
    assert_eq!(
        scene
            .count("SELECT COUNT(*) FROM check_runs WHERE stage = 'integration'")
            .await,
        2,
        "P-6's own run, then one run for the four members"
    );
    assert_eq!(
        scene
            .count(
                "SELECT COUNT(*) FROM check_runs WHERE stage = 'integration' AND state = 'passed'"
            )
            .await,
        2
    );
    assert_eq!(
        scene.integrations().await,
        [
            (6, 2, None),
            (2, 3, Some(1)),
            (3, 4, Some(1)),
            (4, 5, Some(1)),
            (5, 6, Some(1))
        ]
    );
    for task in 2..=5 {
        assert_eq!(scene.status(task).await, TaskStatus::Done);
    }
    // The one run names the batch and shows on the page of each member it checked, not on the member that went back.
    let mut shown = Vec::new();
    for member in 1..=5 {
        let view = scene
            .fx
            .reviews()
            .view_proposal(&human("tanim"), p(member), None)
            .await
            .unwrap();
        shown.push(
            view.checks
                .iter()
                .filter(|check| check.run.batch == Some(batch))
                .map(|check| check.run.id)
                .collect::<Vec<_>>(),
        );
    }
    assert!(shown[0].is_empty(), "P-1 went back: {shown:?}");
    assert!(
        shown[1..]
            .iter()
            .all(|runs| runs.len() == 1 && runs[0] == shown[4][0]),
        "{shown:?}"
    );
    assert_eq!(scene.state(1).await, ProposalState::Open);
    let batch_events = scene.events("review.batch_integrated").await;
    assert_eq!(batch_events.len(), 1);
    let data = &batch_events[0].data;
    assert_eq!(data["batch"], "rb-1");
    assert_eq!(data["outcome"], "together");
    let members: Vec<(String, String)> = data["members"]
        .as_array()
        .unwrap()
        .iter()
        .map(|member| {
            (
                member["proposal"].as_str().unwrap().to_owned(),
                member["revision"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    assert_eq!(
        members,
        [
            ("P-2".to_owned(), "r3".to_owned()),
            ("P-3".to_owned(), "r4".to_owned()),
            ("P-4".to_owned(), "r5".to_owned()),
            ("P-5".to_owned(), "r6".to_owned()),
        ]
    );
    let integrated = scene.events("proposal.integrated").await;
    assert_eq!(integrated.len(), 5);
    assert!(
        integrated[1..]
            .iter()
            .all(|event| event.data["batch"] == "rb-1"),
        "each member's event names the batch"
    );
    assert!(matches!(
        scene.fx.reviews().batch_integration_view(batch).await.unwrap(),
        BatchIntegrationView::Ended { revisions, .. } if revisions.len() == 4
    ));
    // The sent-back member is out of the batch: its next version integrates on its own.
    let again = scene
        .fx
        .reviews()
        .integrate_review_batch(&human("tanim"), batch)
        .await;
    assert_eq!(reason(&refusal(again)).as_deref(), Some("batch_integrated"));
    assert_consistent(&scene.fx.project).await;
}

#[tokio::test]
async fn an_approved_member_of_an_open_batch_leaves_it_and_integrates_alone() {
    let scene = Scene::new().await;
    scene.batch(&[1, 2]).await;
    scene
        .fx
        .reviews()
        .submit_review(&scene.review, p(1), 1, Verdict::Approve, "ok", Vec::new())
        .await
        .unwrap();
    let done = scene.fx.reviews().integrate_ready().await.unwrap();
    let integrated: Vec<ProposalId> = done.iter().map(|done| done.proposal).collect();
    assert_eq!(integrated, [p(1)]);
    assert_eq!(scene.state(1).await, ProposalState::Integrated);
    assert_eq!(scene.state(2).await, ProposalState::Open);
    assert_eq!(scene.integrations().await, [(1, 2, None)]);
}

#[tokio::test]
async fn a_failed_check_run_falls_back_to_one_member_at_a_time_and_sends_back_only_the_failing_one()
{
    let scene = Scene::with_checks("test ! -f src/m2.rs", |_, _| {}).await;
    let batch = scene.batch(&[1, 2, 3]).await;
    scene.review(batch, &[1, 2, 3], &[]).await;

    let done = scene.fx.reviews().integrate_ready().await.unwrap();
    let outcomes: Vec<(ProposalId, bool)> = done
        .iter()
        .map(|done| {
            (
                done.proposal,
                matches!(done.outcome, IntegrationOutcome::Succeeded { .. }),
            )
        })
        .collect();
    assert_eq!(outcomes, [(p(1), true), (p(2), false), (p(3), true)]);
    assert!(matches!(
        done[1].outcome,
        IntegrationOutcome::ChecksFailed { .. }
    ));
    assert_eq!(
        scene
            .count("SELECT COUNT(*) FROM check_runs WHERE stage = 'integration'")
            .await,
        5,
        "P-6's own run, the batch's run, then one run for each member"
    );
    assert_eq!(
        scene.integrations().await,
        [(6, 2, None), (1, 3, None), (3, 4, None)]
    );
    let summary = scene
        .fx
        .reviews()
        .get_proposal(p(2), None)
        .await
        .unwrap()
        .summary;
    assert!(summary.checks_failed, "only P-2 went back");
    assert_eq!(scene.status(2).await, TaskStatus::InProgress);
    let ended = scene.events("review.batch_integrated").await;
    assert_eq!(ended.len(), 1);
    assert_eq!(ended[0].data["outcome"], "one_at_a_time");
    assert_eq!(
        scene
            .count(
                "SELECT COUNT(*) FROM messages m JOIN message_recipients r ON r.message_id = m.id
                 JOIN workers w ON w.id = r.worker_id
                 WHERE m.sender_kind = 'fold' AND w.name = 'backend' AND m.body LIKE '%integration checks of P-2%'"
            )
            .await,
        1,
        "P-2's author hears why"
    );
    assert_eq!(
        scene
            .count(
                "SELECT COUNT(*) FROM messages m JOIN message_recipients r ON r.message_id = m.id
                 JOIN workers w ON w.id = r.worker_id
                 WHERE m.sender_kind = 'fold' AND w.name IN ('frontend', 'docs') AND m.body LIKE '%integration checks%'"
            )
            .await,
        0,
        "nobody else is sent back"
    );
    assert_consistent(&scene.fx.project).await;
}

#[tokio::test]
async fn after_a_batch_setup_failure_each_member_keeps_its_version_until_a_clean() {
    let scene = Scene::with_main_checks(BREAKABLE_SETUP, &[], |_, _| {}).await;
    let batch = scene.batch(&[1, 2]).await;
    scene.review(batch, &[1, 2], &[]).await;
    let broken = scene.fx.project.paths().fold_dir().join("broken");
    std::fs::write(&broken, "").unwrap();

    let done = scene.fx.reviews().integrate_ready().await.unwrap();
    assert!(done.is_empty(), "{done:?}");
    assert_eq!(
        scene
            .count(
                "SELECT COUNT(*) FROM check_runs
                 WHERE stage = 'integration' AND state = 'failed' AND reason = 'setup_failed'"
            )
            .await,
        3,
        "the batch's run, then one run for each member"
    );
    for member in [1, 2] {
        let summary = scene
            .fx
            .reviews()
            .get_proposal(p(member), None)
            .await
            .unwrap()
            .summary;
        assert!(!summary.checks_failed, "P-{member} is not sent back");
        assert_eq!(summary.state, ProposalState::Open);
    }
    assert_eq!(
        scene
            .count(
                "SELECT COUNT(*) FROM messages m JOIN message_recipients r ON r.message_id = m.id
                 JOIN workers w ON w.id = r.worker_id
                 WHERE m.sender_kind = 'fold' AND w.name = 'review'
                   AND m.body LIKE 'The setup of the integration checks of P-%'"
            )
            .await,
        2,
        "the main agent hears of each member's own run, not of the batch's"
    );
    let blocked = scene.fx.reviews().blocked_integrations().await.unwrap();
    assert_eq!(
        blocked
            .iter()
            .map(|item| (item.proposal, item.batch, item.blocked.reason))
            .collect::<Vec<_>>(),
        [
            (
                p(1),
                None,
                fold_daemon::services::reviews::BlockedReason::CheckDirSetup
            ),
            (
                p(2),
                None,
                fold_daemon::services::reviews::BlockedReason::CheckDirSetup
            ),
        ],
        "Needs you lists each member's own run, and no item for the batch"
    );
    assert!(
        told(&scene, "review", "fold did not integrate")
            .await
            .is_empty(),
        "the automatic integration has no caller"
    );
    assert!(
        scene
            .fx
            .reviews()
            .integrate_ready()
            .await
            .unwrap()
            .is_empty()
    );

    std::fs::remove_file(&broken).unwrap();
    scene
        .fx
        .reviews()
        .clean_check_dir(&human("tanim"), None)
        .await
        .unwrap();
    assert!(
        scene
            .fx
            .reviews()
            .blocked_integrations()
            .await
            .unwrap()
            .is_empty(),
        "the clean ends both items"
    );
    let done = scene.fx.reviews().integrate_ready().await.unwrap();
    assert_eq!(
        done.iter().map(|done| done.proposal).collect::<Vec<_>>(),
        [p(1), p(2)]
    );
    for member in [1, 2] {
        eventually(WAIT, async || match scene.state(member).await {
            ProposalState::Integrated => Ok(()),
            other => Err(other),
        })
        .await;
    }
}

/// The checks file of [`after_a_batch_setup_failure_each_member_keeps_its_version_until_a_clean`]: its setup fails while `.fold/broken` exists.
const BREAKABLE_SETUP: &str = "[setup]\nrun = \"test ! -f ../../broken\"\n\n[[check]]\nname = \"suite\"\nrun = \"true\"\nstage = \"integration\"\n";

/// The bodies of fold's messages to the worker `to` that start with `start`, in the order sent.
async fn told(scene: &Scene, to: &str, start: &str) -> Vec<String> {
    sqlx::query_scalar::<_, String>(
        "SELECT m.body FROM messages m JOIN message_recipients r ON r.message_id = m.id
         JOIN workers w ON w.id = r.worker_id
         WHERE m.sender_kind = 'fold' AND w.name = ?1 AND m.body LIKE ?2 || '%' ORDER BY m.id",
    )
    .bind(to)
    .bind(start)
    .fetch_all(scene.fx.handle.store.read())
    .await
    .unwrap()
}

#[tokio::test]
async fn the_main_agent_that_integrates_a_batch_hears_each_member_kept_after_a_setup_failure() {
    let scene = Scene::with_main_checks(BREAKABLE_SETUP, &[], |_, _| {}).await;
    let batch = scene.batch(&[1, 2]).await;
    scene.review(batch, &[1, 2], &[]).await;
    std::fs::write(scene.fx.project.paths().fold_dir().join("broken"), "").unwrap();

    let outcome = scene
        .fx
        .reviews()
        .integrate_review_batch(&scene.review, batch)
        .await
        .unwrap();
    assert_eq!(outcome, BatchIntegration::Queued);
    queued_batches_end(&scene).await;
    let refusals = told(&scene, "review", "fold did not integrate").await;
    assert_eq!(refusals.len(), 1, "one message for the batch: {refusals:?}");
    let lines: Vec<&str> = refusals[0].lines().collect();
    assert_eq!(lines.len(), 3, "{refusals:?}");
    for (line, member) in lines[1..].iter().zip(["P-1", "P-2"]) {
        assert!(
            line.starts_with(&format!("{member} (workspace_io, check_dir_setup): "))
                && line.contains("clean_check_dir"),
            "{line}"
        );
    }
    assert!(
        told(
            &scene,
            "review",
            "The setup of the integration checks of P-"
        )
        .await
        .is_empty(),
        "the main agent got the batch's message, not a notice for each member too"
    );
    for member in [1, 2] {
        let summary = scene
            .fx
            .reviews()
            .get_proposal(p(member), None)
            .await
            .unwrap()
            .summary;
        assert!(!summary.checks_failed, "P-{member} is not sent back");
    }
}

/// An integration check that fails the first time it sees all three members, so the batch falls back, and that breaks the settings file the second time, in the own run of P-3: fold cannot then read its check directory and ends that run as `fold_failed`.
const FOLD_FAILS_FOR_P3: &str = "if test -f src/m3.rs; then if test -f ../../ran; then echo '[' > ../../config.toml; else touch ../../ran; exit 1; fi; fi";

/// Waits until no stored request of a batch's integration waits: its turn ran and told what it had to.
async fn queued_batches_end(scene: &Scene) {
    eventually(WAIT, async || {
        match scene
            .count("SELECT COUNT(*) FROM review_batch_requests WHERE ended_at IS NULL")
            .await
        {
            0 => Ok(()),
            waiting => Err(waiting),
        }
    })
    .await;
}

#[tokio::test]
async fn a_queued_batch_tells_its_caller_of_the_member_fold_could_not_run_in_one_message() {
    let scene = Scene::with_checks(FOLD_FAILS_FOR_P3, |_, _| {}).await;
    let batch = scene.batch(&[1, 2, 3]).await;
    scene.review(batch, &[1, 2, 3], &[]).await;

    let outcome = scene
        .fx
        .reviews()
        .integrate_review_batch(&scene.review, batch)
        .await
        .unwrap();
    assert_eq!(outcome, BatchIntegration::Queued);
    queued_batches_end(&scene).await;

    assert_eq!(
        scene
            .integrations()
            .await
            .iter()
            .map(|row| row.0)
            .collect::<Vec<_>>(),
        [6, 1, 2],
        "the other members integrate"
    );
    let told = told(&scene, "review", "fold did not integrate").await;
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(
        told[0].contains("P-3 (workspace_io, fold_failed)")
            && told[0].contains("integrate again once it is fixed")
            && !told[0].contains("P-1")
            && !told[0].contains("P-2"),
        "{}",
        told[0]
    );
    assert_consistent(&scene.fx.project).await;
}

#[tokio::test]
async fn the_automatic_integration_tells_main_once_of_a_member_fold_could_not_run() {
    let scene = Scene::with_checks(FOLD_FAILS_FOR_P3, |_, _| {}).await;
    let batch = scene.batch(&[1, 2, 3]).await;
    scene.review(batch, &[1, 2, 3], &[]).await;
    let from_fold = "SELECT COUNT(*) FROM messages WHERE sender_kind = 'fold' AND (body LIKE '%P-3%' OR body LIKE '%rb-1%')";
    let before = scene.count(from_fold).await;

    let done = scene.fx.reviews().integrate_ready().await.unwrap();

    assert_eq!(
        done.iter().map(|done| done.proposal).collect::<Vec<_>>(),
        [p(1), p(2)]
    );
    assert_eq!(
        scene
            .count("SELECT COUNT(*) FROM check_runs WHERE reason = 'fold_failed'")
            .await,
        1
    );
    assert_eq!(
        told(
            &scene,
            "review",
            "fold could not run the integration checks of P-3 "
        )
        .await
        .len(),
        1,
        "the main agent hears of the member's own run once"
    );
    assert_eq!(
        scene.count(from_fold).await,
        before + 1,
        "and nobody else hears"
    );
    scene.fx.reviews().integrate_ready().await.unwrap();
    assert_eq!(
        scene.count(from_fold).await,
        before + 1,
        "the job tells nobody again"
    );
    let blocked = scene.fx.reviews().blocked_integrations().await.unwrap();
    assert_eq!(
        blocked.iter().map(|item| item.proposal).collect::<Vec<_>>(),
        [p(3)],
        "Needs you lists the member that fold told of"
    );
}

#[tokio::test]
async fn a_queued_batch_names_a_conflicting_member_to_its_caller() {
    let scene = Scene::with_checks("test -f src/lib.rs", |task, dir| match task {
        2 => std::fs::write(dir.join("README.md"), "# demo\nfrom two\n").unwrap(),
        4 => std::fs::write(dir.join("README.md"), "# demo\nfrom four\n").unwrap(),
        _ => {}
    })
    .await;
    let batch = scene.batch(&[2, 4]).await;
    scene.review(batch, &[2, 4], &[]).await;

    scene
        .fx
        .reviews()
        .integrate_review_batch(&scene.review, batch)
        .await
        .unwrap();
    queued_batches_end(&scene).await;

    let told = told(&scene, "review", "fold did not integrate").await;
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(
        told[0].contains("\nP-4 (integration_conflicted): ") && !told[0].contains("\nP-2 "),
        "{}",
        told[0]
    );
}

/// `fold-checks.toml` on main becomes not valid: the main agent prepares it and `tanim` records the tree straight onto main, which runs no checks.
async fn break_the_checks_file_on_main(scene: &Scene) {
    use fold_daemon::services::reviews::{HumanRecord, RecordAuthor, RecordIntegration};
    let workspaces = scene.fx.workspaces();
    // Only a session with the `main` tag writes onto main.
    let main = Actor::Agent(AgentActor {
        agent: AgentName::parse("review").unwrap(),
        worker: WorkerName::parse("review").unwrap(),
        tags: vec![fold_core::Tag::parse(fold_core::MAIN_TAG).unwrap()],
    });
    let opened = workspaces.open_main_workspace(&main).await.unwrap();
    let dir = scene.fx.project.paths().root().join(&opened.workspace.path);
    std::fs::write(dir.join("fold-checks.toml"), "[").unwrap();
    let changes = workspaces
        .record_changes(&main, opened.workspace.id, "the checks")
        .await
        .unwrap();
    let store = &scene.fx.handle.store;
    let changeset = fold_store::workspaces::get_changeset(store.read(), changes.changeset)
        .await
        .unwrap()
        .unwrap();
    let base_tree = fold_store::workspaces::get_by_number(store.read(), changeset.base_revision)
        .await
        .unwrap()
        .tree_hash;
    scene
        .fx
        .reviews()
        .integrate_record(
            &human("tanim"),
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
}

#[tokio::test]
async fn a_member_that_mains_invalid_checks_file_holds_in_the_fallback_is_named_to_the_caller() {
    // P-2 mends the checks file, so the batch's merged tree is valid and its run fails; P-1 alone leaves main's file as it is.
    let scene = Scene::with_checks("true", |_, _| {}).await;
    // A marked task never joins a batch, so P-2 joins before its change of the checks file marks it.
    let batch = scene.batch(&[1, 2]).await;
    break_the_checks_file_on_main(&scene).await;
    let author = &scene.authors[1];
    let workspace = scene
        .fx
        .workspaces()
        .get(WorkspaceRef::Task(t(2)))
        .await
        .unwrap()
        .id;
    scene
        .fx
        .workspaces()
        .sync_workspace(author, workspace)
        .await
        .unwrap();
    scene
        .fx
        .write(2, "fold-checks.toml", &checks_text("test ! -f src/m1.rs"));
    scene
        .fx
        .reviews()
        .update_proposal_covering(author, p(2), Some("tests pass"))
        .await
        .unwrap()
        .detail()
        .unwrap();
    scene.review(batch, &[1, 2], &[]).await;
    // A change of the checks file waits for a human, after an agent's approval.
    for approver in [&scene.review, &human("tanim")] {
        scene
            .fx
            .reviews()
            .submit_review(approver, p(2), 2, Verdict::Approve, "ok", Vec::new())
            .await
            .unwrap();
    }

    let outcome = scene
        .fx
        .reviews()
        .integrate_review_batch(&scene.review, batch)
        .await
        .unwrap();
    assert_eq!(outcome, BatchIntegration::Queued);
    queued_batches_end(&scene).await;

    assert_eq!(scene.state(2).await, ProposalState::Integrated);
    assert_eq!(scene.state(1).await, ProposalState::Open);
    let told = told(&scene, "review", "fold did not integrate").await;
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(
        told[0].contains("\nP-1 (checks_file_invalid, main): "),
        "{}",
        told[0]
    );
}

#[tokio::test]
async fn a_member_that_conflicts_goes_back_alone_and_the_others_integrate_together() {
    // P-2 and P-4 both end README.md with their own line.
    let scene = Scene::with(|task, dir| match task {
        2 => std::fs::write(dir.join("README.md"), "# demo\nfrom two\n").unwrap(),
        4 => std::fs::write(dir.join("README.md"), "# demo\nfrom four\n").unwrap(),
        _ => {}
    })
    .await;
    let batch = scene.batch(&[2, 3, 4]).await;
    scene.review(batch, &[2, 3, 4], &[]).await;

    let outcome = scene
        .fx
        .reviews()
        .integrate_review_batch(&human("tanim"), batch)
        .await
        .unwrap();
    let BatchIntegration::Together { members, .. } = outcome else {
        panic!("expected the members together, got {outcome:?}");
    };
    assert_eq!(succeeded(&members), [(p(2), r(2)), (p(3), r(3))]);
    assert!(matches!(
        members.last().unwrap(),
        MemberIntegration {
            proposal,
            outcome: IntegrationOutcome::Conflicted(_)
        } if *proposal == p(4)
    ));
    assert_eq!(
        scene.integrations().await,
        [(2, 2, Some(1)), (3, 3, Some(1))]
    );
    let summary = scene
        .fx
        .reviews()
        .get_proposal(p(4), None)
        .await
        .unwrap()
        .summary;
    assert!(summary.conflicted, "P-4 went back with its conflict report");
    assert_eq!(scene.events("integration.conflicted").await.len(), 1);
    assert_eq!(scene.status(4).await, TaskStatus::Review);
    assert_consistent(&scene.fx.project).await;
}

#[tokio::test]
async fn a_batch_whose_checks_fold_failed_to_run_waits_for_main_even_when_its_last_member_conflicts()
 {
    // P-4, the last ready member, conflicts with P-2, so the batch's run is stored on P-3.
    let scene = Scene::with_checks("test -f src/lib.rs", |task, dir| match task {
        2 => std::fs::write(dir.join("README.md"), "# demo\nfrom two\n").unwrap(),
        4 => std::fs::write(dir.join("README.md"), "# demo\nfrom four\n").unwrap(),
        _ => {}
    })
    .await;
    let batch = scene.batch(&[2, 3, 4]).await;
    scene.review(batch, &[2, 3, 4], &[]).await;
    block_the_check_dir(&scene).await;

    assert!(
        scene
            .fx
            .reviews()
            .integrate_ready()
            .await
            .unwrap()
            .is_empty()
    );
    let runs = "SELECT COUNT(*) FROM check_runs WHERE stage = 'integration'";
    assert_eq!(scene.count(runs).await, 2, "P-6's run and the batch's");
    let stored = scene
        .count(
            "SELECT p.number FROM check_runs c JOIN proposals p ON p.id = c.proposal_id
             WHERE c.reason = 'fold_failed'",
        )
        .await;
    assert_eq!(stored, 3, "the run is on P-3, the last member that merged");
    for _ in 0..2 {
        assert!(
            scene
                .fx
                .reviews()
                .integrate_ready()
                .await
                .unwrap()
                .is_empty()
        );
    }
    assert_eq!(
        scene.count(runs).await,
        2,
        "fold does not run the batch again on the same main"
    );
    assert!(scene.integrations().await.iter().all(|row| row.0 == 6));
}

/// Puts a file where fold's check directory belongs, which keeps fold from preparing it, once main's checks are in the directory; returns the file.
async fn block_the_check_dir(scene: &Scene) -> std::path::PathBuf {
    let checks = scene.fx.project.paths().checks_dir();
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
    parent
}

/// [`Scene::with_checks`] with a passing check, `rlead` as the review lead, and the submitted batch `rb-1` of P-2 and P-3, both approved, whose run fold cannot complete.
async fn blocked_batch_scene() -> (Scene, ReviewBatchId, std::path::PathBuf) {
    let scene = Scene::with_checks("test -f src/lib.rs", |_, _| {}).await;
    scene.fx.agent("rlead").await;
    give_role(&scene.fx.handle.store, "rlead", Role::ReviewLead, None).await;
    let batch = scene.batch(&[2, 3]).await;
    scene.review(batch, &[2, 3], &[]).await;
    let blocked = block_the_check_dir(&scene).await;
    (scene, batch, blocked)
}

/// fold's notices about a blocked integration of the batch `rb-1`: each body with its recipients in name order.
async fn batch_notices(scene: &Scene) -> Vec<(String, Vec<String>)> {
    let rows: Vec<(i64, String)> = sqlx::query_as(
        "SELECT id, body FROM messages
         WHERE sender_kind = 'fold' AND body LIKE 'fold could not run the integration checks of the review batch rb-1 %'
         ORDER BY id",
    )
    .fetch_all(scene.fx.handle.store.read())
    .await
    .unwrap();
    let mut told = Vec::new();
    for (id, body) in rows {
        let names: Vec<String> = sqlx::query_scalar(
            "SELECT w.name FROM message_recipients r JOIN workers w ON w.id = r.worker_id
             WHERE r.message_id = ?1 ORDER BY w.name",
        )
        .bind(id)
        .fetch_all(scene.fx.handle.store.read())
        .await
        .unwrap();
        told.push((body, names));
    }
    told
}

/// The public id of the newest integration run, which must have ended as `fold_failed`.
async fn newest_fold_failed_run(scene: &Scene) -> String {
    let (reason, run): (Option<String>, String) = sqlx::query_as(
        "SELECT reason, 'cr-' || number FROM check_runs
         WHERE stage = 'integration' ORDER BY id DESC LIMIT 1",
    )
    .fetch_one(scene.fx.handle.store.read())
    .await
    .unwrap();
    assert_eq!(reason.as_deref(), Some("fold_failed"));
    run
}

#[tokio::test]
async fn the_automatic_integration_tells_the_review_lead_and_main_once_of_a_batch_fold_could_not_run()
 {
    use fold_daemon::services::reviews::BlockedReason;
    let (scene, batch, blocked) = blocked_batch_scene().await;

    assert!(
        scene
            .fx
            .reviews()
            .integrate_ready()
            .await
            .unwrap()
            .is_empty()
    );
    let run = newest_fold_failed_run(&scene).await;

    let told = batch_notices(&scene).await;
    assert_eq!(told.len(), 1, "{told:?}");
    let (body, to) = &told[0];
    assert_eq!(
        to,
        &["review", "rlead"],
        "one message to the main agent and the review lead"
    );
    assert!(
        body.starts_with(&format!(
            "fold could not run the integration checks of the review batch rb-1 with P-2 v1, P-3 v1 ({run}) on main r2 (reason fold_failed)."
        )),
        "{body}"
    );
    assert!(
        body.contains("call integrate_review_batch for rb-1 again"),
        "{body}"
    );
    let linked: i64 = sqlx::query_scalar(
        "SELECT p.number FROM messages m JOIN proposals p ON p.id = m.proposal_id
         WHERE m.sender_kind = 'fold' AND m.body LIKE 'fold could not run the integration checks of the review batch%'",
    )
    .fetch_one(scene.fx.handle.store.read())
    .await
    .unwrap();
    assert_eq!(linked, 3, "linked to the member the run is stored on");

    let items = scene.fx.reviews().blocked_integrations().await.unwrap();
    assert_eq!(items.len(), 1, "{items:?}");
    assert_eq!(items[0].batch, Some(batch));
    assert_eq!(items[0].proposal, p(3));
    assert_eq!(items[0].version, 1);
    assert_eq!(items[0].blocked.run.to_string(), run);
    assert_eq!(items[0].blocked.reason, BlockedReason::FoldFailed);
    let shown = crate::blocked_integration::blocked_on_route(&scene.fx).await;
    assert_eq!(shown.len(), 1, "{shown:?}");
    assert_eq!(shown[0]["batch"], "rb-1");
    assert_eq!(shown[0]["proposal"], "P-3");
    assert_eq!(shown[0]["run"], run.as_str());
    assert_eq!(shown[0]["integration_reason"], "fold_failed");
    assert!(
        shown[0]["reason"]
            .as_str()
            .unwrap()
            .ends_with("then integrate the batch again"),
        "{}",
        shown[0]
    );
    for member in [2, 3] {
        let wait = scene.fx.handle.waits_for(t(member)).await.unwrap().unwrap();
        assert_eq!(wait.item.as_str(), format!("P-{member}"));
        assert_eq!(wait.next, "rlead", "a person acts on P-{member}, not fold");
    }

    let runs = "SELECT COUNT(*) FROM check_runs WHERE stage = 'integration'";
    let before = scene.count(runs).await;
    for _ in 0..2 {
        assert!(
            scene
                .fx
                .reviews()
                .integrate_ready()
                .await
                .unwrap()
                .is_empty()
        );
    }
    assert_eq!(scene.count(runs).await, before, "the job skips the batch");
    assert_eq!(
        batch_notices(&scene).await.len(),
        1,
        "the job tells nobody again"
    );

    std::fs::remove_file(&blocked).unwrap();
    scene
        .fx
        .reviews()
        .integrate_review_batch(&human("tanim"), batch)
        .await
        .unwrap();
    queued_batches_end(&scene).await;
    assert_eq!(
        scene.integrations().await,
        [(6, 2, None), (2, 3, Some(1)), (3, 4, Some(1))]
    );
    assert!(
        scene
            .fx
            .reviews()
            .blocked_integrations()
            .await
            .unwrap()
            .is_empty(),
        "the new batch run ends the item"
    );
    assert_eq!(batch_notices(&scene).await.len(), 1);
}

#[tokio::test]
async fn a_caller_whose_batch_fold_could_not_run_is_the_only_one_told() {
    let (scene, batch, _) = blocked_batch_scene().await;

    let outcome = scene
        .fx
        .reviews()
        .integrate_review_batch(&scene.review, batch)
        .await
        .unwrap();
    assert_eq!(outcome, BatchIntegration::Queued);
    queued_batches_end(&scene).await;
    newest_fold_failed_run(&scene).await;

    assert!(
        batch_notices(&scene).await.is_empty(),
        "the review lead and main get no notice"
    );
    let told = told(&scene, "review", "fold did not integrate").await;
    assert_eq!(
        told.len(),
        1,
        "the caller hears from its own answer: {told:?}"
    );
    assert!(told[0].contains("rb-1"), "{}", told[0]);
    let to_lead: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM message_recipients r JOIN workers w ON w.id = r.worker_id
         JOIN messages m ON m.id = r.message_id
         WHERE w.name = 'rlead' AND m.sender_kind = 'fold'",
    )
    .fetch_one(scene.fx.handle.store.read())
    .await
    .unwrap();
    assert_eq!(to_lead, 0);
    let items = scene.fx.reviews().blocked_integrations().await.unwrap();
    assert_eq!(
        items.iter().map(|item| item.batch).collect::<Vec<_>>(),
        [Some(batch)],
        "Needs you reads the stored run, whoever asked for it"
    );
}

#[tokio::test]
async fn a_member_that_needs_the_sent_back_member_waits_and_integrates_on_its_own_later() {
    let scene = Scene::new().await;
    scene
        .fx
        .handle
        .tasks
        .add_dependency(&human("tanim"), t(3), t(1))
        .await
        .unwrap();
    let batch = scene.batch(&[1, 2, 3]).await;
    scene.review(batch, &[1, 2, 3], &[1]).await;

    let done = scene.fx.reviews().integrate_ready().await.unwrap();
    assert_eq!(done.len(), 1, "{done:?}");
    assert_eq!(done[0].proposal, p(2));
    assert_eq!(scene.integrations().await, [(2, 2, Some(1))]);
    assert_eq!(scene.state(3).await, ProposalState::Open);

    // P-1 comes back as v2 and is approved alone; once it is Done, P-3 follows on its own rules.
    scene.fx.write(1, "src/m1.rs", "member 1, renamed\n");
    scene
        .fx
        .reviews()
        .update_proposal_covering(&scene.authors[0], p(1), Some("tests pass"))
        .await
        .unwrap();
    scene
        .fx
        .reviews()
        .submit_review(&scene.review, p(1), 2, Verdict::Approve, "ok", Vec::new())
        .await
        .unwrap();
    let later = scene.fx.reviews().integrate_ready().await.unwrap();
    let order: Vec<ProposalId> = later.iter().map(|done| done.proposal).collect();
    assert_eq!(order, [p(1), p(3)]);
    assert_eq!(
        scene.integrations().await,
        [(2, 2, Some(1)), (1, 3, None), (3, 4, None)]
    );
    assert_consistent(&scene.fx.project).await;
}

#[tokio::test]
async fn a_deciding_agent_or_a_human_integrates_a_batch_with_one_command() {
    let scene = Scene::new().await;
    let batch = scene.batch(&[1, 2]).await;
    let open = scene
        .fx
        .reviews()
        .integrate_review_batch(&scene.review, batch)
        .await;
    assert_eq!(
        reason(&refusal(open)).as_deref(),
        Some("batch_not_submitted")
    );
    scene.review(batch, &[1, 2], &[]).await;
    let author = scene
        .fx
        .reviews()
        .integrate_review_batch(&scene.authors[1], batch)
        .await;
    assert_eq!(refusal(author).code(), codes::INTEGRATOR_REQUIRED);

    let outcome = scene
        .fx
        .reviews()
        .integrate_review_batch(&scene.review, batch)
        .await
        .unwrap();
    let BatchIntegration::Together { members, .. } = outcome else {
        panic!("expected the members together, got {outcome:?}");
    };
    assert_eq!(succeeded(&members), [(p(1), r(2)), (p(2), r(3))]);
    // Each member is its own revision, so its commit has its own intent as the body.
    for (member, revision) in [(1, r(2)), (2, r(3))] {
        let row = fold_store::workspaces::get_by_number(scene.fx.handle.store.read(), revision)
            .await
            .unwrap();
        assert_eq!(
            fold_daemon::services::projects::commit_message(&row),
            format!(
                "Change\n\nChanges m{member}.rs; nothing else changes.\n\nThe change: Make the change the task asks for.\n\nFold-Proposal: P-{member}\nFold-Version: 1\nFold-Task: T-{member}\nFold-Revision: {revision}\n"
            )
        );
    }
    let integrated = scene.events("integration.succeeded").await;
    assert!(
        integrated
            .iter()
            .all(|event| event.actor.as_str() == "review" && event.data["batch"] == "rb-1")
    );
    assert_consistent(&scene.fx.project).await;
}

#[tokio::test]
async fn a_ready_batch_waits_while_an_update_of_a_member_runs_its_checks() {
    let scene = Scene::new().await;
    let batch = scene.batch(&[1, 2]).await;
    scene.review(batch, &[1, 2], &[]).await;
    let gate = tempfile::tempdir().unwrap();
    let go = gate.path().join("go");
    scene.fx.write(
        2,
        "fold-checks.toml",
        &format!(
            "[[check]]\nname = \"slow\"\nrun = \"until [ -e '{}' ]; do sleep 0.05; done; false\"\n",
            go.display()
        ),
    );
    let reviews = scene.fx.reviews();
    let fold_daemon::services::reviews::Proposed::Checking { run, .. } = reviews
        .update_proposal_covering(&scene.authors[1], p(2), None)
        .await
        .unwrap()
    else {
        panic!("expected a run");
    };
    assert!(reviews.integrate_ready().await.unwrap().is_empty());
    let updating = vec![(
        p(2),
        fold_daemon::services::reviews::checks::VersionRun {
            run,
            purpose: fold_core::reviews::checks::Purpose::UpdateProposal,
        },
    )];
    assert!(matches!(
        reviews.batch_integration_view(batch).await.unwrap(),
        BatchIntegrationView::Ready { updating: found, .. } if found == updating
    ));
    let held = refusal(reviews.integrate_review_batch(&scene.review, batch).await);
    assert_eq!(held.code(), codes::UPDATE_CHECKS_RUNNING);
    assert_eq!(held.details().unwrap()["purpose"], "update_proposal");
    assert_eq!(held.details().unwrap()["proposal"], "P-2");
    assert_eq!(held.details().unwrap()["run"], run.to_string());
    assert_eq!(scene.integrations().await, []);
    std::fs::write(&go, "").unwrap();
    crate::checks::ended(&reviews, run).await;
    let done = reviews.integrate_ready().await.unwrap();
    assert_eq!(
        done.iter().map(|done| done.proposal).collect::<Vec<_>>(),
        [p(1), p(2)]
    );
    assert_eq!(
        scene.integrations().await,
        [(1, 2, Some(1)), (2, 3, Some(1))]
    );
}

#[tokio::test]
async fn a_batch_waits_in_the_queue_when_the_project_has_integration_checks() {
    let scene = Scene::with_checks("test -f src/lib.rs", |_, _| {}).await;
    let batch = scene.batch(&[1, 2]).await;
    scene.review(batch, &[1, 2], &[]).await;
    let outcome = scene
        .fx
        .reviews()
        .integrate_review_batch(&human("tanim"), batch)
        .await
        .unwrap();
    assert_eq!(outcome, BatchIntegration::Queued);
    eventually(WAIT, async || {
        match scene
            .fx
            .reviews()
            .batch_integration_view(batch)
            .await
            .unwrap()
        {
            BatchIntegrationView::Ended { revisions, .. } if revisions.len() == 2 => Ok(()),
            other => Err(other),
        }
    })
    .await;
    assert_eq!(
        scene.integrations().await,
        [(6, 2, None), (1, 3, Some(1)), (2, 4, Some(1))]
    );
    assert_eq!(
        scene
            .count("SELECT COUNT(*) FROM check_runs WHERE stage = 'integration'")
            .await,
        2
    );
    eventually(WAIT, async || {
        match scene
            .count("SELECT COUNT(*) FROM review_batch_requests WHERE ended_at IS NULL")
            .await
        {
            0 => Ok(()),
            waiting => Err(waiting),
        }
    })
    .await;
    let queued = scene.events("integration.queued").await;
    assert_eq!(queued.len(), 2, "P-6's and the batch's");
    assert_eq!(queued[1].data["batch"], "rb-1");
}

#[cfg(feature = "failpoints")]
#[tokio::test]
async fn a_crash_inside_the_batch_transaction_publishes_none_of_its_revisions() {
    let scenario = fail::FailScenario::setup();
    let mut scene = Scene::new().await;
    let batch = scene.batch(&[1, 2, 3]).await;
    scene.review(batch, &[1, 2, 3], &[]).await;
    fail::cfg("batch_integration_in_transaction", "return").unwrap();
    let stopped = scene
        .fx
        .reviews()
        .integrate_review_batch(&human("tanim"), batch)
        .await;
    fail::remove("batch_integration_in_transaction");
    assert_eq!(refusal(stopped).code(), "failpoint");
    scene.fx.restart().await;

    assert_eq!(scene.count("SELECT COUNT(*) FROM revisions").await, 1);
    assert_eq!(scene.count("SELECT COUNT(*) FROM integrations").await, 0);
    assert_eq!(scene.count("SELECT COUNT(*) FROM completions").await, 0);
    assert_eq!(
        scene
            .count("SELECT COUNT(*) FROM review_batch_integrations")
            .await,
        0
    );
    for proposal in 1..=3 {
        assert_eq!(scene.state(proposal).await, ProposalState::Open);
    }
    assert!(scene.events("proposal.integrated").await.is_empty());
    assert_consistent(&scene.fx.project).await;

    let outcome = scene
        .fx
        .reviews()
        .integrate_review_batch(&human("tanim"), batch)
        .await
        .unwrap();
    let BatchIntegration::Together { members, .. } = outcome else {
        panic!("expected the members together, got {outcome:?}");
    };
    assert_eq!(succeeded(&members).len(), 3);
    assert_eq!(scene.count("SELECT COUNT(*) FROM revisions").await, 4);
    assert_consistent(&scene.fx.project).await;
    scenario.teardown();
}

#[cfg(feature = "failpoints")]
#[tokio::test]
async fn a_stop_after_the_revision_objects_publishes_none_of_them_and_the_batch_integrates_again() {
    let scenario = fail::FailScenario::setup();
    let mut scene = Scene::new().await;
    let batch = scene.batch(&[1, 2, 3]).await;
    scene.review(batch, &[1, 2, 3], &[]).await;
    fail::cfg("batch_integration_after_objects", "return").unwrap();
    let stopped = scene
        .fx
        .reviews()
        .integrate_review_batch(&human("tanim"), batch)
        .await;
    fail::remove("batch_integration_after_objects");
    assert_eq!(refusal(stopped).code(), "failpoint");
    scene.fx.restart().await;

    // The three revision objects are written, but no row names them, so main and every member stay as they were.
    assert_eq!(scene.count("SELECT COUNT(*) FROM revisions").await, 1);
    assert_eq!(scene.count("SELECT COUNT(*) FROM integrations").await, 0);
    assert_eq!(scene.count("SELECT COUNT(*) FROM completions").await, 0);
    assert_eq!(
        scene
            .count("SELECT COUNT(*) FROM review_batch_integrations")
            .await,
        0
    );
    for proposal in 1..=3 {
        assert_eq!(scene.state(proposal).await, ProposalState::Open);
    }
    assert_consistent(&scene.fx.project).await;

    let outcome = scene
        .fx
        .reviews()
        .integrate_review_batch(&human("tanim"), batch)
        .await
        .unwrap();
    let BatchIntegration::Together { members, .. } = outcome else {
        panic!("expected the members together, got {outcome:?}");
    };
    assert_eq!(
        succeeded(&members),
        [(p(1), r(2)), (p(2), r(3)), (p(3), r(4))]
    );
    assert_consistent(&scene.fx.project).await;
    scenario.teardown();
}

#[tokio::test]
async fn a_batch_with_no_member_ready_ends_its_turn_and_frees_the_rest() {
    let scene = Scene::new().await;
    scene
        .fx
        .handle
        .tasks
        .add_dependency(&human("tanim"), t(2), t(1))
        .await
        .unwrap();
    let batch = scene.batch(&[1, 2]).await;
    scene.review(batch, &[1, 2], &[1]).await;
    assert!(
        scene
            .fx
            .reviews()
            .integrate_ready()
            .await
            .unwrap()
            .is_empty()
    );
    assert!(matches!(
        scene.fx.reviews().batch_integration_view(batch).await.unwrap(),
        BatchIntegrationView::Ended { revisions, .. } if revisions.is_empty()
    ));
    assert_eq!(
        scene.events("review.batch_integrated").await[0].data["outcome"],
        "none"
    );
}

#[tokio::test]
async fn a_member_with_only_a_comment_holds_the_batch_and_the_review_lead_hears_of_it_once() {
    let scene = Scene::new().await;
    give_role(&scene.fx.handle.store, "lead", Role::ReviewLead, None).await;
    let heard = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let sink = std::sync::Arc::clone(&heard);
    scene.fx.handle.push.register_stdin(
        &AgentName::parse("lead").unwrap(),
        std::sync::Arc::new(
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
    let batch = scene.batch(&[1, 2]).await;
    scene
        .fx
        .reviews()
        .submit_batch_review(
            &scene.review,
            batch,
            vec![
                BatchVerdict {
                    proposal: p(1),
                    verdict: Verdict::Approve,
                    body: String::new(),
                },
                BatchVerdict {
                    proposal: p(2),
                    verdict: Verdict::Comment,
                    body: "What happens on an empty list?".to_owned(),
                },
            ],
            Vec::new(),
        )
        .await
        .unwrap();

    assert!(
        scene
            .fx
            .reviews()
            .integrate_ready()
            .await
            .unwrap()
            .is_empty()
    );
    assert!(matches!(
        scene.fx.reviews().batch_integration_view(batch).await.unwrap(),
        BatchIntegrationView::Waiting { pending } if pending == [p(2)]
    ));
    assert_eq!(scene.fx.reviews().note_batch_waits().await.unwrap(), 1);
    assert_eq!(scene.fx.reviews().note_batch_waits().await.unwrap(), 0);
    let waiting = scene.events("review.batch_waiting").await;
    assert_eq!(waiting.len(), 1, "one notice per member and version");
    assert_eq!(waiting[0].proposal, Some(p(2)));
    assert_eq!(waiting[0].data["batch"], "rb-1");
    assert_eq!(waiting[0].data["version"], 1);
    let notice = "fold: rb-1 waits for a verdict on P-2 v1: its reviewer must approve or request changes. Call get_review_batch.";
    eventually(WAIT, async || {
        let told: Vec<String> = heard
            .lock()
            .unwrap()
            .iter()
            .filter(|text| text.contains("waits for a verdict"))
            .cloned()
            .collect();
        if told.len() == 1 && told[0].contains(notice) {
            Ok(())
        } else {
            Err(told)
        }
    })
    .await;

    // A verdict that decides ends the wait: the approved member integrates and nothing more is told.
    scene
        .fx
        .reviews()
        .submit_review(&scene.review, p(2), 1, Verdict::Approve, "fine", Vec::new())
        .await
        .unwrap();
    assert_eq!(scene.fx.reviews().note_batch_waits().await.unwrap(), 0);
    let done = scene.fx.reviews().integrate_ready().await.unwrap();
    assert_eq!(done.len(), 2);
    assert_eq!(scene.events("review.batch_waiting").await.len(), 1);
}

/// The review lead hears every notice that contains `text`, collected through its session's input.
fn listen(scene: &Scene, text: &'static str) -> std::sync::Arc<std::sync::Mutex<Vec<String>>> {
    let heard = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let sink = std::sync::Arc::clone(&heard);
    scene.fx.handle.push.register_stdin(
        &AgentName::parse("lead").unwrap(),
        std::sync::Arc::new(
            move |line: &str, receipt: Option<fold_daemon::push::Receipt>| {
                // The turn stands for one whose answer is still to come.
                if let Some(receipt) = receipt {
                    receipt.forget();
                }
                if line.contains(text) {
                    sink.lock().unwrap().push(line.to_owned());
                }
                true
            },
        ),
    );
    heard
}

#[tokio::test]
async fn an_hour_after_the_review_the_members_without_a_verdict_leave_and_the_approved_ones_integrate()
 {
    let scene = Scene::new().await;
    give_role(&scene.fx.handle.store, "lead", Role::ReviewLead, None).await;
    let heard = listen(&scene, "the wait of");
    let batch = scene.batch(&[1, 2, 3]).await;
    // P-3's author sends v2 before the review, so the batch review leaves it out and nobody reviews it yet.
    scene.fx.write(3, "src/m3.rs", "member 3, second try\n");
    scene
        .fx
        .reviews()
        .update_proposal_covering(&scene.authors[2], p(3), Some("tests pass"))
        .await
        .unwrap();
    scene.review(batch, &[1, 2], &[]).await;
    assert!(
        scene
            .fx
            .reviews()
            .integrate_ready()
            .await
            .unwrap()
            .is_empty()
    );

    scene
        .fx
        .project
        .clock()
        .advance(Duration::from_secs(59 * 60))
        .unwrap();
    assert_eq!(scene.fx.reviews().end_due_batch_waits().await.unwrap(), 0);
    assert!(scene.events("review.batch_wait_ended").await.is_empty());
    scene
        .fx
        .project
        .clock()
        .advance(Duration::from_secs(60))
        .unwrap();
    assert_eq!(scene.fx.reviews().end_due_batch_waits().await.unwrap(), 1);
    assert_eq!(scene.fx.reviews().end_due_batch_waits().await.unwrap(), 0);
    let ended = scene.events("review.batch_wait_ended").await;
    assert_eq!(ended.len(), 1, "the wait ends once");
    assert_eq!(ended[0].data["batch"], "rb-1");
    assert_eq!(ended[0].data["left"], serde_json::json!(["P-3"]));
    let notice = "fold: the wait of rb-1 ended: its approved members integrate together, and P-3 left the batch to be reviewed alone. Call get_review_batch.";
    eventually(WAIT, async || {
        let told = heard.lock().unwrap().clone();
        if told.len() == 1 && told[0].contains(notice) {
            Ok(())
        } else {
            Err(told)
        }
    })
    .await;
    assert!(matches!(
        scene.fx.reviews().batch_integration_view(batch).await.unwrap(),
        BatchIntegrationView::Ready { members, .. } if members == [p(1), p(2)]
    ));

    let done = scene.fx.reviews().integrate_ready().await.unwrap();
    assert_eq!(
        succeeded(&done_members(&done)),
        [(p(1), r(2)), (p(2), r(3))]
    );
    assert_eq!(
        scene.integrations().await,
        [(1, 2, Some(1)), (2, 3, Some(1))]
    );
    assert_eq!(scene.state(3).await, ProposalState::Open);
    // P-3 left the batch's turn, so its approval later integrates it on its own.
    scene
        .fx
        .reviews()
        .submit_review(&scene.review, p(3), 2, Verdict::Approve, "ok", Vec::new())
        .await
        .unwrap();
    let alone = scene.fx.reviews().integrate_ready().await.unwrap();
    assert_eq!(alone.len(), 1);
    assert_eq!(
        scene.integrations().await,
        [(1, 2, Some(1)), (2, 3, Some(1)), (3, 4, None)]
    );
    assert_consistent(&scene.fx.project).await;
}

fn done_members(
    done: &[fold_daemon::services::reviews::AutomaticIntegration],
) -> Vec<MemberIntegration> {
    done.iter()
        .map(|done| MemberIntegration {
            proposal: done.proposal,
            outcome: done.outcome.clone(),
        })
        .collect()
}

#[tokio::test]
async fn without_automatic_integration_a_batch_that_becomes_ready_later_is_told_once() {
    let scene = Scene::new().await;
    give_role(&scene.fx.handle.store, "lead", Role::ReviewLead, None).await;
    let heard = listen(&scene, "is ready");
    let waiting = scene.batch(&[1, 2]).await;
    scene
        .fx
        .reviews()
        .submit_batch_review(
            &scene.review,
            waiting,
            vec![
                BatchVerdict {
                    proposal: p(1),
                    verdict: Verdict::Approve,
                    body: String::new(),
                },
                BatchVerdict {
                    proposal: p(2),
                    verdict: Verdict::Comment,
                    body: "What happens on an empty list?".to_owned(),
                },
            ],
            Vec::new(),
        )
        .await
        .unwrap();
    // A batch ready at its submission is the holder's to integrate, so it is not told.
    let at_once = scene.batch(&[3, 4]).await;
    scene.review(at_once, &[3, 4], &[]).await;
    assert_eq!(
        scene.fx.reviews().settle_batches_by_hand().await.unwrap(),
        0
    );

    scene
        .fx
        .reviews()
        .submit_review(&scene.review, p(2), 1, Verdict::Approve, "fine", Vec::new())
        .await
        .unwrap();
    assert_eq!(
        scene.fx.reviews().settle_batches_by_hand().await.unwrap(),
        1
    );
    assert_eq!(
        scene.fx.reviews().settle_batches_by_hand().await.unwrap(),
        0
    );
    let ready = scene.events("review.batch_ready").await;
    assert_eq!(ready.len(), 1, "told once");
    assert_eq!(ready[0].data["batch"], "rb-1");
    assert_eq!(ready[0].data["members"], serde_json::json!(["P-1", "P-2"]));
    assert_eq!(ready[0].data["holder"], "review");
    let notice = "fold: rb-1 is ready: P-1, P-2 integrate together. Call integrate_review_batch.";
    eventually(WAIT, async || {
        let told = heard.lock().unwrap().clone();
        if told.len() == 1 && told[0].contains(notice) {
            Ok(())
        } else {
            Err(told)
        }
    })
    .await;
    assert!(
        scene.integrations().await.is_empty(),
        "nothing integrates by itself"
    );
}

#[tokio::test]
async fn without_automatic_integration_a_batch_with_no_member_left_ends_its_turn() {
    let scene = Scene::new().await;
    scene
        .fx
        .handle
        .tasks
        .add_dependency(&human("tanim"), t(2), t(1))
        .await
        .unwrap();
    let batch = scene.batch(&[1, 2]).await;
    scene.review(batch, &[1, 2], &[1]).await;
    assert_eq!(
        scene.fx.reviews().settle_batches_by_hand().await.unwrap(),
        1
    );
    assert!(matches!(
        scene.fx.reviews().batch_integration_view(batch).await.unwrap(),
        BatchIntegrationView::Ended { outcome: fold_core::reviews::batches::BatchOutcome::Nothing, revisions, .. } if revisions.is_empty()
    ));
    let ended = scene.events("review.batch_integrated").await;
    assert_eq!(ended.len(), 1);
    assert_eq!(ended[0].data["outcome"], "none");
    assert!(scene.events("review.batch_ready").await.is_empty());
    assert_eq!(
        scene.fx.reviews().settle_batches_by_hand().await.unwrap(),
        0
    );
}

const SCHEMA_REFRESH: &str = "regenerate the schema on the current head";

/// main's checks with the lane `schema` over `schema/*`, which names [`SCHEMA_REFRESH`] when `refresh` is true.
fn schema_lane(refresh: bool) -> String {
    let mut text = "[[serial]]\nname = \"schema\"\npaths = [\"schema/*\"]\n".to_owned();
    if refresh {
        text.push_str(&format!("refresh = \"{SCHEMA_REFRESH}\"\n"));
    }
    text
}

/// Writes `schema/m<task>.txt` into the workspace of each task of `tasks`, so its proposal is a member of the lane `schema`.
fn schema_change(tasks: &'static [u32]) -> impl Fn(u32, &std::path::Path) {
    move |task, dir| {
        if tasks.contains(&task) {
            std::fs::create_dir_all(dir.join("schema")).unwrap();
            std::fs::write(dir.join(format!("schema/m{task}.txt")), "table\n").unwrap();
        }
    }
}

/// The data of each `integration.conflicted` event that names the lane's refresh.
async fn refreshes(scene: &Scene) -> Vec<Value> {
    scene
        .events("integration.conflicted")
        .await
        .into_iter()
        .map(|event| event.data)
        .filter(|data| !data["refresh"].is_null())
        .collect()
}

async fn assert_sent_back_for_refresh(scene: &Scene, proposal: u32) {
    let found = refreshes(scene).await;
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0]["proposal"], p(proposal).to_string());
    assert_eq!(found[0]["lane"], "schema");
    assert_eq!(found[0]["refresh"], SCHEMA_REFRESH);
    assert_eq!(found[0]["files"], 0);
    let summary = scene
        .fx
        .reviews()
        .get_proposal(p(proposal), None)
        .await
        .unwrap()
        .summary;
    assert!(summary.conflicted, "P-{proposal} went to its reviewer");
    assert_eq!(scene.status(proposal).await, TaskStatus::Review);
    assert_eq!(
        scene
            .count("SELECT COUNT(*) FROM check_runs WHERE stage = 'integration'")
            .await,
        0,
        "no integration run starts"
    );
}

#[tokio::test]
async fn a_batch_member_whose_lane_moved_on_main_goes_back_for_its_refresh_and_the_rest_integrate()
{
    // P-6 adds schema/base.txt with the lane, so main has changed a path of the lane since P-2's base.
    let scene = Scene::with_main_checks(
        &schema_lane(true),
        &[("schema/base.txt", "base\n")],
        schema_change(&[2]),
    )
    .await;
    let batch = scene.batch(&[2, 3, 4]).await;
    scene.review(batch, &[2, 3, 4], &[]).await;

    let outcome = scene
        .fx
        .reviews()
        .integrate_review_batch(&human("tanim"), batch)
        .await
        .unwrap();
    let BatchIntegration::Together { members, .. } = outcome else {
        panic!("expected the members together, got {outcome:?}");
    };
    assert_eq!(succeeded(&members), [(p(3), r(3)), (p(4), r(4))]);
    assert!(matches!(
        members.last().unwrap(),
        MemberIntegration {
            proposal,
            outcome: IntegrationOutcome::Conflicted(files)
        } if *proposal == p(2) && files.is_empty()
    ));
    assert_eq!(
        scene.integrations().await,
        [(6, 2, None), (3, 3, Some(1)), (4, 4, Some(1))]
    );
    assert_sent_back_for_refresh(&scene, 2).await;
    assert_consistent(&scene.fx.project).await;
}

#[tokio::test]
async fn a_member_that_needs_a_member_sent_back_for_its_refresh_waits() {
    let scene = Scene::with_main_checks(
        &schema_lane(true),
        &[("schema/base.txt", "base\n")],
        schema_change(&[2]),
    )
    .await;
    scene
        .fx
        .handle
        .tasks
        .add_dependency(&human("tanim"), t(3), t(2))
        .await
        .unwrap();
    let batch = scene.batch(&[2, 3, 4]).await;
    scene.review(batch, &[2, 3, 4], &[]).await;

    let outcome = scene
        .fx
        .reviews()
        .integrate_review_batch(&human("tanim"), batch)
        .await
        .unwrap();
    let BatchIntegration::Together { members, .. } = outcome else {
        panic!("expected the members together, got {outcome:?}");
    };
    assert_eq!(succeeded(&members), [(p(4), r(3))]);
    assert!(
        members.iter().all(|member| member.proposal != p(3)),
        "P-3 waits for T-2: {members:?}"
    );
    assert_eq!(scene.integrations().await, [(6, 2, None), (4, 3, Some(1))]);
    assert_eq!(scene.state(3).await, ProposalState::Open);
    assert_sent_back_for_refresh(&scene, 2).await;
    assert_consistent(&scene.fx.project).await;
}

#[tokio::test]
async fn a_batch_member_after_an_earlier_member_of_its_lane_goes_back_for_its_refresh() {
    let scene = Scene::with_main_checks(&schema_lane(true), &[], schema_change(&[2, 3])).await;
    let batch = scene.batch(&[2, 3, 4]).await;
    scene.review(batch, &[2, 3, 4], &[]).await;

    let outcome = scene
        .fx
        .reviews()
        .integrate_review_batch(&human("tanim"), batch)
        .await
        .unwrap();
    let BatchIntegration::Together { members, .. } = outcome else {
        panic!("expected the members together, got {outcome:?}");
    };
    assert_eq!(succeeded(&members), [(p(2), r(3)), (p(4), r(4))]);
    assert_eq!(members.len(), 3, "{members:?}");
    assert_sent_back_for_refresh(&scene, 3).await;
    assert_consistent(&scene.fx.project).await;
}

#[tokio::test]
async fn a_second_read_of_the_same_open_proposals_loads_no_tree() {
    let scene = Scene::with_main_checks(&schema_lane(false), &[], schema_change(&[2, 3])).await;
    for proposal in [2, 3] {
        scene.approve(proposal).await;
    }
    let reviewer = human("tanim");
    // Each read takes a service of its own from the project, as each request does.
    let read = async || {
        let reviews = scene.fx.reviews();
        (
            reviews
                .list_proposals_in_lanes(ProposalFilter::default())
                .await
                .unwrap(),
            reviews.blocked_integrations().await.unwrap(),
            reviews.view_proposal(&reviewer, p(3), None).await.unwrap(),
        )
    };
    let first = read().await;
    let lane = first.2.lane.as_ref().unwrap();
    assert_eq!((lane.lane.as_str(), lane.ahead), ("schema", 1));
    assert_eq!(first.2.files.len(), 2);

    let objects = scene.fx.project.paths().fold_dir().join("objects");
    std::fs::rename(&objects, objects.with_extension("away")).unwrap();
    assert_eq!(read().await, first);
    assert!(
        scene
            .fx
            .workspaces()
            .compare_states(StateRef::Revision(r(2)), StateRef::Revision(r(1)))
            .await
            .is_err(),
        "a comparison nobody read before still loads its trees"
    );
}

#[tokio::test]
async fn a_new_version_and_a_moved_main_change_the_lanes_of_the_next_read() {
    let scene = Scene::with_main_checks(&schema_lane(false), &[], schema_change(&[2])).await;
    scene.approve(2).await;
    let member =
        |number, lane: &str, position, ahead| (p(number), lane.to_owned(), position, ahead);
    assert_eq!(scene.lanes().await, [member(2, "schema", Some(1), 0)]);

    scene.fx.write(3, "schema/m3.txt", "table\n");
    scene
        .fx
        .reviews()
        .update_proposal_covering(&scene.authors[2], p(3), None)
        .await
        .unwrap()
        .detail()
        .unwrap();
    assert_eq!(
        scene.lanes().await,
        [
            member(2, "schema", Some(1), 0),
            member(3, "schema", None, 1)
        ],
        "the new version of P-3 changes a path of the lane"
    );

    let tables = "[[serial]]\nname = \"tables\"\npaths = [\"schema/m3*\"]\n";
    scene.change_main(7, tables, &[]).await;
    assert_eq!(
        scene.lanes().await,
        [member(3, "tables", None, 0)],
        "main's new checks file names another lane"
    );
}

#[tokio::test]
async fn a_batch_whose_lane_names_no_refresh_integrates_together_after_main_moved_in_it() {
    let scene = Scene::with_main_checks(
        &schema_lane(false),
        &[("schema/base.txt", "base\n")],
        schema_change(&[2, 3]),
    )
    .await;
    let batch = scene.batch(&[2, 3]).await;
    scene.review(batch, &[2, 3], &[]).await;

    let outcome = scene
        .fx
        .reviews()
        .integrate_review_batch(&human("tanim"), batch)
        .await
        .unwrap();
    let BatchIntegration::Together { members, .. } = outcome else {
        panic!("expected the members together, got {outcome:?}");
    };
    assert_eq!(succeeded(&members), [(p(2), r(3)), (p(3), r(4))]);
    assert!(scene.events("integration.conflicted").await.is_empty());
    assert_eq!(
        scene.integrations().await,
        [(6, 2, None), (2, 3, Some(1)), (3, 4, Some(1))]
    );
    assert_consistent(&scene.fx.project).await;
}
