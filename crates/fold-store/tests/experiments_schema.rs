#![cfg(test)]

use fold_core::experiments::{Decision, ExperimentState, Variable};
use fold_core::{Role, Timestamp};
use fold_store::agents::experiments::{self, NewExperiment};
use fold_store::{Store, StoreError};

use crate::common::{exec, open};

fn at(millis: i64) -> Timestamp {
    Timestamp::from_millis(millis).unwrap()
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
