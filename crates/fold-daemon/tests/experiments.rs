#![cfg(test)]

use std::path::Path;

use fold_core::experiments::{Arm, Decision, Variable};
use fold_core::{Actor, AgentActor, AgentName, HumanName, Role, WorkerName, WorkerState, codes};
use fold_daemon::services::agents::claude::ClaudeVersion;
use fold_daemon::services::agents::{AgentError, StartExperiment};
use fold_store::agents::routes;
use serde_json::json;

use crate::common::acceptance::Harness;
use crate::worker_models::{
    LEAD, advisor_of, lead_after_its_turn, project, until_runs, until_state, worker, write_config,
};

fn code(error: &AgentError) -> &'static str {
    match error {
        AgentError::Fold(error) => error.code(),
        other => panic!("{other:?}"),
    }
}

fn agent(name: &str) -> Actor {
    Actor::Agent(AgentActor {
        agent: AgentName::parse(name).unwrap(),
        worker: WorkerName::parse(name).unwrap(),
        tags: Vec::new(),
    })
}

fn human() -> Actor {
    Actor::human(HumanName::parse("ana").unwrap())
}

fn effort_test(min_tasks: Option<u32>) -> StartExperiment<'static> {
    StartExperiment {
        role: Role::TaskWorker,
        variable: Variable::Effort,
        control: "high",
        treatment: "low",
        min_tasks,
    }
}

/// The lead of `web` starts a task worker on `task` and waits for its first turn; returns its name.
async fn task_worker(h: &Harness, task: &str) -> String {
    let started = h
        .call(
            LEAD,
            "start_worker",
            json!({"role": "task_worker", "tasks": [task]}),
        )
        .await;
    started["worker"]["name"].as_str().unwrap().to_owned()
}

/// The arm id the latest launch of `agent` recorded.
async fn arm_of(h: &Harness, agent: &str) -> Option<i64> {
    let row = worker(h, agent).await;
    routes::latest(h.handle.store.read(), row.id, &row.session_id)
        .await
        .unwrap()
        .unwrap()
        .experiment_arm
}

/// The lead stops `agent`, and a human resumes it in the same session.
async fn resume(h: &Harness, agent: &str) {
    h.call(LEAD, "stop_worker", json!({"name": agent})).await;
    until_state(h, agent, WorkerState::Stopped).await;
    h.handle
        .agents()
        .resume_worker(
            &human(),
            &AgentName::parse(agent).unwrap(),
            "Go on with the task.".to_owned(),
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn the_arms_alternate_by_task_apply_only_to_the_launch_and_a_restart_or_resume_keeps_its_arm()
{
    let (fake, mut h) = project(Some(ClaudeVersion::new(2, 1, 352))).await;
    let config = Path::new(h.root()).join(".fold/config.toml");
    write_config(&h, "[roles.task_worker]\neffort = \"medium\"\n");
    let before = std::fs::read(&config).unwrap();
    let agents = h.handle.agents();
    let started = agents
        .start_experiment(&human(), effort_test(Some(1)))
        .await
        .unwrap();
    assert_eq!(started.row.number.to_string(), "X-1");
    lead_after_its_turn(&fake, &mut h, json!({"role": "area_lead", "area": "web"})).await;

    let first = task_worker(&h, "T-1").await;
    let run = until_runs(&fake, &first, 1).await.remove(0);
    assert_eq!(run.flag("--effort"), Some("high"));
    until_state(&h, &first, WorkerState::Idle).await;
    let second = task_worker(&h, "T-2").await;
    let run = until_runs(&fake, &second, 1).await.remove(0);
    assert_eq!(run.flag("--effort"), Some("low"));
    until_state(&h, &second, WorkerState::Idle).await;
    let treatment_arm = arm_of(&h, &second).await;
    assert!(treatment_arm.is_some());
    assert_ne!(arm_of(&h, &first).await, treatment_arm);
    // The treatment never reaches the config.
    assert_eq!(std::fs::read(&config).unwrap(), before);

    h.call(LEAD, "restart_worker", json!({"name": second}))
        .await;
    let runs = until_runs(&fake, &second, 2).await;
    assert_eq!(runs[1].flag("--effort"), Some("low"));
    until_state(&h, &second, WorkerState::Idle).await;
    assert_eq!(arm_of(&h, &second).await, treatment_arm);
    // A resume of the same session keeps the arm too.
    resume(&h, &second).await;
    let runs = until_runs(&fake, &second, 3).await;
    assert!(runs[2].has("--resume"));
    assert_eq!(runs[2].flag("--effort"), Some("low"));
    until_state(&h, &second, WorkerState::Idle).await;
    assert_eq!(arm_of(&h, &second).await, treatment_arm);

    let view = agents
        .experiment(&human(), started.row.number)
        .await
        .unwrap();
    assert_eq!(view.report.control.tasks, 1);
    assert_eq!(view.report.treatment.tasks, 1);
    assert_eq!(view.report.treatment.arm, Arm::Treatment);
    // Each arm's launches joined their turns, the treatment's restart included.
    for arm in [&view.report.control, &view.report.treatment] {
        assert!(arm.turns >= 1, "{arm:?}");
        assert!(
            arm.cost_micro_usd > 0 || arm.cost_unknown_turns > 0,
            "{arm:?}"
        );
    }
    assert!(
        view.report.treatment.turns >= 2,
        "{:?}",
        view.report.treatment
    );
    assert!(view.report.comparison.is_some());

    let decided = agents
        .decide_experiment(
            &human(),
            started.row.number,
            Decision::Adopt,
            "cheaper, same outcomes",
        )
        .await
        .unwrap();
    assert_eq!(
        decided.diff.as_deref(),
        Some(" [roles.task_worker]\n-effort = \"medium\"\n+effort = \"low\"\n")
    );
    assert_eq!(std::fs::read(&config).unwrap(), before);
    // A decided experiment no longer applies, so a new assignment runs with the config.
    let third = task_worker(&h, "T-3").await;
    let run = until_runs(&fake, &third, 1).await.remove(0);
    assert_eq!(run.flag("--effort"), Some("medium"));
    until_state(&h, &third, WorkerState::Idle).await;
    assert_eq!(arm_of(&h, &third).await, None);
    // Once decided, the treatment's own worker resumes with the config's effort and in no arm.
    resume(&h, &second).await;
    let runs = until_runs(&fake, &second, 4).await;
    assert!(runs[3].has("--resume"));
    assert_eq!(runs[3].flag("--effort"), Some("medium"));
    until_state(&h, &second, WorkerState::Idle).await;
    assert_eq!(arm_of(&h, &second).await, None);
    let again = agents
        .decide_experiment(&human(), started.row.number, Decision::Reject, "no")
        .await
        .unwrap_err();
    assert_eq!(code(&again), codes::EXPERIMENT_DECIDED);
}

#[tokio::test]
async fn one_experiment_of_a_role_runs_at_a_time_and_only_a_human_runs_one() {
    let (fake, mut h) = project(Some(ClaudeVersion::new(2, 1, 352))).await;
    let agents = h.handle.agents();
    agents
        .start_experiment(&human(), effort_test(None))
        .await
        .unwrap();
    let second = agents
        .start_experiment(&human(), effort_test(None))
        .await
        .unwrap_err();
    assert_eq!(code(&second), codes::EXPERIMENT_RUNNING);
    lead_after_its_turn(&fake, &mut h, json!({"role": "area_lead", "area": "web"})).await;
    let lead = agent(LEAD);
    let refused = agents
        .start_experiment(&lead, effort_test(None))
        .await
        .unwrap_err();
    assert_eq!(code(&refused), codes::HUMAN_REQUIRED);
    let listed = agents.experiments(&lead).await.unwrap_err();
    assert_eq!(code(&listed), codes::HUMAN_REQUIRED);
    let blank = agents
        .decide_experiment(&human(), "X-1".parse().unwrap(), Decision::Reject, "  ")
        .await
        .unwrap_err();
    assert_eq!(code(&blank), codes::INVALID_REQUEST);
}

#[tokio::test]
async fn the_routes_start_show_and_decide_and_adoption_leaves_the_config_alone() {
    use axum::http::{Method, StatusCode};

    use crate::common::acceptance::HUMAN;

    let (_fake, h) = project(Some(ClaudeVersion::new(2, 1, 352))).await;
    write_config(&h, "[roles.task_worker]\neffort = \"high\" # keep\n");
    let config = Path::new(h.root()).join(".fold/config.toml");
    let before = std::fs::read(&config).unwrap();
    let base = "/api/v1/projects/demo/experiments";
    let start = json!({"role": "task_worker", "variable": "effort", "control": "high", "treatment": "minimal"});
    let (status, body) = h.http(Method::POST, base, Some(&start), HUMAN).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], codes::INVALID_REQUEST);
    let start = json!({"role": "task_worker", "variable": "effort", "control": "high", "treatment": "low", "min_tasks": 2});
    let (status, body) = h.http(Method::POST, base, Some(&start), HUMAN).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["id"], "X-1");
    assert_eq!(body["state"], "running");
    assert!(body["comparison"].is_null());
    assert_eq!(body["control_arm"]["tasks"], 0);
    let (status, body) = h
        .http(Method::GET, &format!("{base}/X-1"), None, HUMAN)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["treatment"], "low");
    let (status, body) = h
        .http(Method::GET, &format!("{base}/X-9"), None, HUMAN)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["error"]["code"], codes::EXPERIMENT_NOT_FOUND);
    let (status, body) = h.http(Method::GET, base, None, HUMAN).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["experiments"].as_array().unwrap().len(), 1);

    let decide = json!({"decision": "adopt", "reason": "fewer tokens"});
    let (status, body) = h
        .http(
            Method::POST,
            &format!("{base}/X-1/decision"),
            Some(&decide),
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["experiment"]["decision"], "adopt");
    assert_eq!(body["experiment"]["decided_by"], "ana");
    assert_eq!(
        body["config_diff"],
        " [roles.task_worker]\n-effort = \"high\"\n+effort = \"low\"\n"
    );
    assert_eq!(std::fs::read(&config).unwrap(), before);
    let (status, body) = h
        .http(
            Method::POST,
            &format!("{base}/X-1/decision"),
            Some(&decide),
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], codes::EXPERIMENT_DECIDED);
}

#[tokio::test]
async fn an_advisor_experiment_skips_a_launch_that_gets_no_advisor_either_way() {
    use fold_core::roles::{DEFAULT_ADVISOR, DEFAULT_TASK_WORKER_MODEL};

    let (fake, mut h) = project(Some(ClaudeVersion::new(2, 1, 352))).await;
    write_config(
        &h,
        &format!("[roles.task_worker]\nmodel = \"{DEFAULT_ADVISOR}\"\n"),
    );
    h.handle
        .agents()
        .start_experiment(
            &human(),
            StartExperiment {
                role: Role::TaskWorker,
                variable: Variable::Advisor,
                control: "on",
                treatment: "off",
                min_tasks: None,
            },
        )
        .await
        .unwrap();
    lead_after_its_turn(&fake, &mut h, json!({"role": "area_lead", "area": "web"})).await;
    // A worker on its advisor's model runs without one in both arms, so it takes none.
    let same = task_worker(&h, "T-1").await;
    until_runs(&fake, &same, 1).await;
    until_state(&h, &same, WorkerState::Idle).await;
    assert_eq!(arm_of(&h, &same).await, None);
    crate::worker_models::set_task_model(&h, 2, DEFAULT_TASK_WORKER_MODEL).await;
    let weaker = task_worker(&h, "T-2").await;
    let run = until_runs(&fake, &weaker, 1).await.remove(0);
    assert_eq!(run.flag("--model"), Some(DEFAULT_TASK_WORKER_MODEL));
    assert_eq!(advisor_of(&run).as_deref(), Some(DEFAULT_ADVISOR));
    until_state(&h, &weaker, WorkerState::Idle).await;
    assert!(arm_of(&h, &weaker).await.is_some());
}
