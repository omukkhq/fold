#![cfg(test)]

use fold_core::config::Runtime;
use fold_core::experiments::Arm;
use fold_core::experiments::{Decision, ExperimentState, Variable};
use fold_core::{Role, Timestamp};
use fold_store::agents::experiments::{self, ArmSubject, NewExperiment};
use fold_store::{Store, StoreError};

use crate::common::{exec, open};

fn at(millis: i64) -> Timestamp {
    Timestamp::from_millis(millis).unwrap()
}

fn subject(task_id: i64) -> ArmSubject {
    ArmSubject {
        task_id,
        task_kind: "proposal".to_owned(),
        human_review: false,
        area: None,
        runtime: Runtime::Claude,
        model: Some("sonnet".to_owned()),
    }
}

async fn start(store: &Store, role: Role) -> Result<experiments::ExperimentRow, StoreError> {
    store
        .write(async |tx| {
            experiments::insert(
                tx,
                &NewExperiment {
                    role,
                    variable: Variable::Effort,
                    control: "high",
                    treatment: "low",
                    min_tasks: 3,
                    started_by: "ana",
                },
                at(10),
            )
            .await
        })
        .await
}

#[tokio::test]
async fn one_experiment_of_a_role_runs_and_a_decided_one_never_changes_or_goes() {
    let (_dir, _, store) = open().await;
    let first = start(&store, Role::TaskWorker).await.unwrap();
    assert_eq!(first.number.to_string(), "X-1");
    assert_eq!(first.state, ExperimentState::Running);
    assert!(start(&store, Role::TaskWorker).await.is_err());
    let other = start(&store, Role::Reviewer).await.unwrap();
    // The refused start took no number.
    assert_eq!(other.number.to_string(), "X-2");
    assert!(
        exec(
            &store,
            "UPDATE experiments SET treatment = 'max' WHERE number = 1"
        )
        .await
        .is_err()
    );
    assert!(
        exec(&store, "INSERT INTO experiments (number, role, variable, control, treatment, min_tasks, state, started_by, started_at) VALUES (9, 'area_lead', 'effort', 'a', 'b', 1, 'running', 'ana', 1)")
            .await
            .is_err(),
        "an experiment runs only on a role with tasks"
    );
    let decided = store
        .write(async |tx| {
            experiments::decide(tx, first.id, Decision::Reject, "ana", "no saving", at(20)).await
        })
        .await
        .unwrap();
    assert!(decided);
    let row = experiments::find(store.read(), first.number)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.decision, Some(Decision::Reject));
    assert_eq!(row.ended_at, Some(at(20)));
    let again = store
        .write(async |tx| {
            experiments::decide(tx, first.id, Decision::Adopt, "ana", "changed", at(30)).await
        })
        .await
        .unwrap();
    assert!(!again);
    assert!(
        exec(
            &store,
            "UPDATE experiments SET reason = 'other' WHERE number = 1"
        )
        .await
        .is_err()
    );
    assert!(
        exec(&store, "DELETE FROM experiments WHERE number = 1")
            .await
            .is_err()
    );
    // The role can run a new experiment once its last one is decided.
    start(&store, Role::TaskWorker).await.unwrap();
}

#[tokio::test]
async fn an_arm_is_append_only() {
    let (_dir, _, store) = open().await;
    let experiment = start(&store, Role::TaskWorker).await.unwrap();
    exec(
        &store,
        "INSERT INTO tasks (id, number, title, created_by, created_at, updated_at) VALUES (7, 7, 'one', 'fold', 0, 0)",
    )
    .await
    .unwrap();
    exec(
        &store,
        &format!(
            "INSERT INTO experiment_arms (experiment_id, task_id, arm, task_kind, human_review, runtime, assigned_at)
             VALUES ({}, 7, 'control', 'proposal', 0, 'claude', 10)",
            experiment.id
        ),
    )
    .await
    .unwrap();
    for sql in [
        "UPDATE experiment_arms SET arm = 'treatment'",
        "DELETE FROM experiment_arms",
    ] {
        assert!(exec(&store, sql).await.is_err(), "{sql}");
    }
    let duplicate = exec(
        &store,
        &format!(
            "INSERT INTO experiment_arms (experiment_id, task_id, arm, task_kind, human_review, runtime, assigned_at)
             VALUES ({}, 7, 'treatment', 'proposal', 0, 'claude', 11)",
            experiment.id
        ),
    )
    .await;
    assert!(duplicate.is_err(), "one arm per task");
    let tasks = experiments::arm_tasks(store.read(), experiment.id)
        .await
        .unwrap();
    assert_eq!(tasks.len(), 1);
    assert_eq!((tasks[0].turns, tasks[0].completed_at), (0, None));
}

#[tokio::test]
async fn the_arms_alternate_by_task_and_a_decided_experiment_takes_no_new_one() {
    let (_dir, _, store) = open().await;
    let experiment = start(&store, Role::TaskWorker).await.unwrap();
    exec(
        &store,
        "INSERT INTO tasks (id, number, title, created_by, created_at, updated_at) VALUES (7, 7, 'one', 'fold', 0, 0), (8, 8, 'two', 'fold', 0, 0), (9, 9, 'three', 'fold', 0, 0)",
    )
    .await
    .unwrap();
    let assign = async |task: i64| {
        store
            .write(async |tx| experiments::assign(tx, &experiment, &subject(task), at(20)).await)
            .await
            .unwrap()
            .map(|arm| arm.arm)
    };
    assert_eq!(assign(7).await, Some(Arm::Control));
    assert_eq!(assign(8).await, Some(Arm::Treatment));
    // A task keeps the arm it has.
    assert_eq!(assign(7).await, Some(Arm::Control));
    store
        .write(async |tx| {
            experiments::decide(
                tx,
                experiment.id,
                Decision::Reject,
                "ana",
                "no saving",
                at(30),
            )
            .await
        })
        .await
        .unwrap();
    // A launch that read the experiment as running before the decision takes no arm.
    assert_eq!(assign(9).await, None);
    let insert = exec(
        &store,
        &format!(
            "INSERT INTO experiment_arms (experiment_id, task_id, arm, task_kind, human_review, runtime, assigned_at)
             VALUES ({}, 9, 'control', 'proposal', 0, 'claude', 40)",
            experiment.id
        ),
    )
    .await;
    assert!(insert.is_err(), "a decided experiment takes no arm");
    // An experiment runs until it is decided; there is no other state.
    let running = start(&store, Role::Reviewer).await.unwrap();
    assert!(
        exec(
            &store,
            &format!(
                "UPDATE experiments SET state = 'stopped', ended_at = 1 WHERE id = {}",
                running.id
            )
        )
        .await
        .is_err()
    );
}

/// Two tasks, `T-1` with proposal `P-1` v1, a task worker whose one launch ran in T-1's treatment arm and worked on both tasks, and T-1's integration.
const RUN: &str = r#"
INSERT INTO agents (id, name, created_at) VALUES (1, 'builder', 0);
INSERT INTO workers (id, agent_id, name, created_at) VALUES (1, 1, 'builder', 0);
INSERT INTO tasks (id, number, title, created_by, created_at, updated_at) VALUES (1, 1, 'one', 'fold', 0, 0), (2, 2, 'two', 'fold', 0, 0);
INSERT INTO revisions (id, number, hash, tree_hash, created_at) VALUES (1, 1, 'h1', 't1', 0);
INSERT INTO workspaces (id, number, task_id, worker_id, kind, path, base_revision_id, state, created_at) VALUES (1, 1, 1, 1, 'task', 'ws/t-1', 1, 'active', 0);
INSERT INTO changesets (id, number, workspace_id, task_id, base_revision_id, tree_hash, message, stats, created_by, created_at) VALUES (1, 1, 1, 1, 1, 't2', 'm', '{"files_added":1,"files_modified":0,"files_deleted":0}', 'builder', 0);
INSERT INTO proposals (id, number, task_id, author_worker_id, title, created_at, updated_at) VALUES (1, 1, 1, 1, 'p', 0, 0);
INSERT INTO proposal_versions (id, proposal_id, version, base_revision_id, tree_hash, head_changeset_id, created_by, created_at) VALUES (1, 1, 1, 1, '0707070707070707070707070707070707070707070707070707070707070707', 1, 'builder', 20);
INSERT INTO labels (id, name, color, created_at) VALUES (11, 'ui', 'sage', 0);
INSERT INTO areas (id, name, label_id, created_by, created_at) VALUES (11, 'web', 11, 'main', 0);
INSERT INTO worker_processes (id, agent_id, role, area_id, session_id, state, started_by, started_at) VALUES (1, 1, 'task_worker', 11, 's1', 'starting', 'main', 10);
INSERT INTO worker_tasks (worker_process_id, task_id) VALUES (1, 1);
"#;

#[tokio::test]
async fn a_task_counts_only_its_own_turns_and_is_verified_by_passed_integration_checks() {
    let (_dir, _, store) = open().await;
    for statement in RUN.lines().filter(|line| !line.is_empty()) {
        exec(&store, statement).await.unwrap();
    }
    let experiment = start(&store, Role::TaskWorker).await.unwrap();
    let id = experiment.id;
    for sql in [
        format!(
            "INSERT INTO experiment_arms (id, experiment_id, task_id, arm, task_kind, human_review, runtime, assigned_at)
             VALUES (1, {id}, 1, 'treatment', 'proposal', 0, 'claude', 10)"
        ),
        "INSERT INTO worker_session_routes (id, worker_process_id, session_id, started_at, account, experiment_arm_id)
         VALUES (1, 1, 's1', 10, 'default', 1)"
            .to_owned(),
        // A failed turn on T-1, a reviewed turn on P-1, a turn on T-2 and one of unknown cost.
        "INSERT INTO worker_turns (worker_process_id, role, area_id, task_id, cost_micro_usd, input_tokens, output_tokens, cache_read_tokens, cache_write_tokens, failed, interrupted, created_at, launch_id, cost_reported, tokens_reported)
         VALUES (1, 'task_worker', 11, 1, 300, 10, 5, 100, 20, 1, 0, 11, 1, 1, 1),
                (1, 'task_worker', 11, 1, 200, 1, 1, 1, 1, 0, 0, 12, 1, 1, 1),
                (1, 'task_worker', 11, 2, 9000, 1, 1, 1, 1, 0, 0, 13, 1, 1, 1),
                (1, 'task_worker', 11, 1, 0, 0, 0, 0, 0, 0, 0, 14, 1, 0, 0)"
            .to_owned(),
        "INSERT INTO integrations (id, number, kind, proposal_id, version_id, result, actor, created_at)
         VALUES (1, 1, 'proposal', 1, 1, 'succeeded', 'fold', 30)"
            .to_owned(),
        "INSERT INTO check_runs (number, stage, purpose, task_id, proposal_id, version_id, base_revision_id, tree_hash, actor, state, created_at, finished_at)
         VALUES (1, 'integration', 'integrate', 1, 1, 1, 1, 't3', 'fold', 'passed', 25, 29)"
            .to_owned(),
        "INSERT INTO completions (task_id, kind, integration_id, created_at) VALUES (1, 'integration', 1, 30)"
            .to_owned(),
    ] {
        exec(&store, &sql).await.unwrap_or_else(|error| panic!("{sql}: {error}"));
    }
    let tasks = experiments::arm_tasks(store.read(), id).await.unwrap();
    assert_eq!(tasks.len(), 1);
    let task = &tasks[0];
    assert_eq!(task.arm, fold_core::experiments::Arm::Treatment);
    // T-2's turn belongs to no arm of this task, though the same launch ran it.
    assert_eq!((task.turns, task.failed_turns), (3, 1));
    assert_eq!((task.cost_micro_usd, task.cost_unknown_turns), (500, 1));
    assert_eq!((task.input_tokens, task.tokens_unknown_turns), (11, 1));
    assert_eq!(task.first_request_tokens, Some(130));
    assert_eq!(
        (
            task.outside_turns,
            task.outside_cost_micro_usd,
            task.outside_cost_unknown_turns
        ),
        (1, 9000, 0)
    );
    assert_eq!(task.versions, 1);
    assert_eq!(task.completed_at, Some(at(30)));
    assert_eq!(task.checks_passed, Some(true));
    assert!(task.verified());

    exec(
        &store,
        "INSERT INTO task_reopens (task_id, completion_id, reopened_by_human, created_at, defect, how_found, evidence)
         SELECT 1, id, 'ana', 40, 'lost edits', 'by hand', 'the save failed' FROM completions WHERE task_id = 1",
    )
    .await
    .unwrap();
    let tasks = experiments::arm_tasks(store.read(), id).await.unwrap();
    assert_eq!(tasks[0].reopened_at, Some(at(40)));
    assert!(!tasks[0].verified());
}

#[tokio::test]
async fn a_reviewer_arm_counts_the_version_it_found_under_review() {
    let (_dir, _, store) = open().await;
    for statement in RUN.lines().filter(|line| !line.is_empty()) {
        exec(&store, statement).await.unwrap();
    }
    exec(
        &store,
        "INSERT INTO proposal_versions (id, proposal_id, version, base_revision_id, tree_hash, head_changeset_id, created_by, created_at) VALUES (2, 1, 2, 1, '0808080808080808080808080808080808080808080808080808080808080808', 1, 'builder', 40)",
    )
    .await
    .unwrap();
    // Both arms start after v1 and before v2: the reviewer found v1 under review, while a task worker that starts then makes v2 as its first.
    for (role, versions, extra) in [(Role::Reviewer, 2, 1), (Role::TaskWorker, 1, 0)] {
        let experiment = start(&store, role).await.unwrap();
        exec(
            &store,
            &format!(
                "INSERT INTO experiment_arms (experiment_id, task_id, arm, task_kind, human_review, runtime, assigned_at)
                 VALUES ({}, 1, 'control', 'proposal', 0, 'claude', 25)",
                experiment.id
            ),
        )
        .await
        .unwrap();
        let tasks = experiments::arm_tasks(store.read(), experiment.id)
            .await
            .unwrap();
        assert_eq!(tasks[0].versions, versions, "{role}");
        let report = fold_core::experiments::experiment_report(&tasks, 1);
        assert_eq!(report.control.extra_versions, extra, "{role}");
    }
}

#[tokio::test]
async fn tasks_and_launches_from_before_experiments_take_arms_and_read_without_one() {
    use fold_store::agents::routes;

    let rows = "
        INSERT INTO agents (id, name, created_at) VALUES (1, 'builder', 0);
        INSERT INTO worker_processes (id, agent_id, role, session_id, state, started_by, started_at)
            VALUES (1, 1, 'review_lead', 's1', 'starting', 'main', 10);
        INSERT INTO worker_session_routes (id, worker_process_id, session_id, started_at, account, model, advisor, advisor_disabled, effort)
            VALUES (5, 1, 's1', 10, 'default', 'sonnet', NULL, 1, 'high');
        INSERT INTO tasks (id, number, title, created_by, created_at, updated_at) VALUES (7, 7, 'one', 'fold', 0, 0), (8, 8, 'two', 'fold', 0, 0);
    ";
    let upgraded = crate::common::upgraded(127, rows).await;
    let store = &upgraded.store;
    let launch = &routes::all(store.read()).await.unwrap()["s1"];
    assert_eq!(
        (launch.experiment_arm, launch.prompt_fingerprint.as_deref()),
        (None, None)
    );
    assert!(launch.advisor_disabled);
    let experiment = start(store, Role::TaskWorker).await.unwrap();
    assert_eq!(experiment.number.to_string(), "X-1");
    for (task, arm) in [(7, Arm::Control), (8, Arm::Treatment)] {
        let assigned = store
            .write(async |tx| experiments::assign(tx, &experiment, &subject(task), at(20)).await)
            .await
            .unwrap()
            .map(|launch| launch.arm);
        assert_eq!(assigned, Some(arm));
    }
}
