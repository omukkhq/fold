#![cfg(test)]

use fold_core::roles::{DEFAULT_ADVISOR, DEFAULT_LEAD_MODEL};
use fold_core::{WorkerState, codes};
use fold_daemon::services::agents::claude::ClaudeVersion;
use serde_json::json;

use crate::worker_models::{
    LEAD, MAIN, advisor_of, lead_after_its_turn, project, restart, set_task_model, stop,
    until_runs, until_state, worker, write_config,
};

/// Acceptance 86: every launch of a worker, a restart and a resume too, runs the model of the latest `start_worker` call that named one, else of its task, else of its area, else of the role setting its assignment started with, else fold's default, and never the model Claude Code reported at a turn start; a Claude Code that takes an advisor gets it in the worker's settings file, unless the advisor is the model the launch runs.
#[tokio::test]
async fn acceptance_86_a_restart_or_resume_runs_the_model_of_the_request_task_area_role_or_default()
{
    let (fake, mut h) = project(Some(ClaudeVersion::new(2, 1, 337))).await;

    // No model anywhere: the lead runs the default of its role, which is the default advisor, so it runs without an advisor.
    lead_after_its_turn(&fake, &mut h, json!({"role": "area_lead", "area": "web"})).await;
    let first = fake.runs_of(LEAD).remove(0);
    assert_eq!(first.flag("--model"), Some(DEFAULT_LEAD_MODEL));
    assert_eq!(advisor_of(&first), None);

    // The user adds a role model: it belongs to new assignments, so the restart keeps the model its assignment started with.
    write_config(&h, "[roles.area_lead]\nmodel = \"claude-sonnet-5-5\"\n");
    restart(&h).await;
    let runs = until_runs(&fake, LEAD, 2).await;
    assert_eq!(runs[1].flag("--model"), Some(DEFAULT_LEAD_MODEL));
    until_state(&h, LEAD, WorkerState::Idle).await;

    // The area's model comes before the role's.
    h.call(
        MAIN,
        "update_area",
        json!({"name": "web", "model": "claude-haiku-5-5"}),
    )
    .await;
    restart(&h).await;
    let runs = until_runs(&fake, LEAD, 3).await;
    assert_eq!(runs[2].flag("--model"), Some("claude-haiku-5-5"));
    assert_eq!(advisor_of(&runs[2]).as_deref(), Some(DEFAULT_ADVISOR));
    until_state(&h, LEAD, WorkerState::Idle).await;

    // A start_worker model resumes the stopped lead with it and stays its request.
    stop(&h).await;
    let resumed = h
        .call(
            MAIN,
            "start_worker",
            json!({"role": "area_lead", "area": "web", "model": "claude-opus-5-5"}),
        )
        .await;
    assert_eq!(resumed["resumed"], true, "{resumed}");
    assert_eq!(resumed["worker"]["requested_model"], "claude-opus-5-5");
    let runs = until_runs(&fake, LEAD, 4).await;
    assert!(runs[3].has("--resume"));
    assert_eq!(runs[3].flag("--model"), Some("claude-opus-5-5"));
    assert_eq!(advisor_of(&runs[3]), None);
    until_state(&h, LEAD, WorkerState::Idle).await;
    assert_eq!(
        worker(&h, LEAD).await.requested_model.as_deref(),
        Some("claude-opus-5-5")
    );

    // A task's model comes before the area's; tasks that name different models need one worker each.
    set_task_model(&h, 1, "claude-fable-5-2").await;
    set_task_model(&h, 2, "claude-sonnet-5-5").await;
    let refused = h
        .refused(
            LEAD,
            "start_worker",
            json!({"role": "task_worker", "tasks": ["T-1", "T-2"]}),
        )
        .await;
    assert_eq!(refused["code"], codes::TASK_MODELS_DIFFER, "{refused}");
    let started = h
        .call(
            LEAD,
            "start_worker",
            json!({"role": "task_worker", "tasks": ["T-1", "T-3"]}),
        )
        .await;
    let task_worker = started["worker"]["name"].as_str().unwrap().to_owned();
    let run = until_runs(&fake, &task_worker, 1).await.remove(0);
    assert_eq!(run.flag("--model"), Some("claude-fable-5-2"));
    assert_eq!(advisor_of(&run).as_deref(), Some(DEFAULT_ADVISOR));
}
