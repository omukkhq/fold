#![cfg(test)]

use std::path::Path;

use axum::http::{Method, StatusCode};
use fold_core::roles::{DEFAULT_ADVISOR, DEFAULT_LEAD_MODEL, DEFAULT_TASK_WORKER_MODEL};
use fold_core::{AgentName, WorkerState, codes};
use fold_daemon::services::agents::claude::ClaudeVersion;
use fold_store::agents::{WorkerProcessRow, routes};
use fold_store::testing::eventually;
use serde_json::{Value, json};

use crate::common::acceptance::{Harness, SLUG, WAIT};
use crate::workers_support::{FakeClaude, Run};

pub const MAIN: &str = "frontend";
pub const LEAD: &str = "web-lead";
/// The model the `result` fixture reports at each turn start.
const REPORTED: &str = "claude-haiku-5-5";
const DISABLE_ADVISOR: &str = "CLAUDE_CODE_DISABLE_ADVISOR_TOOL";
const RUNNING_HINT: &str = "the running lead keeps its model until its next restart; to change it, call stop_worker for it, then start_worker with model to resume it; else message the lead";

pub async fn worker(h: &Harness, agent: &str) -> WorkerProcessRow {
    h.handle
        .agents()
        .get_worker(&AgentName::parse(agent).unwrap())
        .await
        .unwrap()
}

pub async fn until_state(h: &Harness, agent: &str, state: WorkerState) -> WorkerProcessRow {
    eventually(WAIT, async || {
        let row = worker(h, agent).await;
        if row.state == state {
            Ok(row)
        } else {
            Err(row.state)
        }
    })
    .await
}

/// The runs of `agent` once there are `count` of them and the newest has read its first turn.
pub async fn until_runs(fake: &FakeClaude, agent: &str, count: usize) -> Vec<Run> {
    eventually(WAIT, async || {
        let runs = fake.runs_of(agent);
        match runs.last() {
            Some(last) if runs.len() == count && last.stdin.len() >= 2 => Ok(runs),
            _ => Err(runs.len()),
        }
    })
    .await
}

/// The `advisorModel` of the settings file a run was given, if any.
pub fn advisor_of(run: &Run) -> Option<String> {
    let text = std::fs::read_to_string(run.flag("--settings").unwrap()).unwrap();
    let settings: Value = serde_json::from_str(&text).unwrap();
    settings
        .get("advisorModel")
        .and_then(Value::as_str)
        .map(str::to_owned)
}

pub fn write_config(h: &Harness, text: &str) {
    std::fs::write(Path::new(h.root()).join(".fold/config.toml"), text).unwrap();
}

/// A fake Claude Code of `version`, a project with the main agent, the label `ui`, the area `web` over it and the tasks `T-1` to `T-3` labelled `ui`.
pub async fn project(version: Option<ClaudeVersion>) -> (FakeClaude, Harness) {
    let mut fake = FakeClaude::new("result");
    fake.launcher.claude_version = version;
    project_with(fake).await
}

async fn project_with(fake: FakeClaude) -> (FakeClaude, Harness) {
    let h = Harness::start_with_launcher(fake.launcher.clone()).await;
    h.make_main(MAIN).await;
    h.call(MAIN, "create_label", json!({"name": "ui", "color": "sage"}))
        .await;
    h.call(MAIN, "define_area", json!({"name": "web", "label": "ui"}))
        .await;
    for title in ["Draw the page", "Draw the menu", "Draw the footer"] {
        h.call(
            MAIN,
            "create_task",
            json!({"title": title, "labels": ["ui"]}),
        )
        .await;
    }
    (fake, h)
}

/// The main agent starts the lead of `web`, which runs its first turn, reports the fixture's model and connects.
pub async fn lead_after_its_turn(fake: &FakeClaude, h: &mut Harness, start: Value) -> Value {
    let started = h.call(MAIN, "start_worker", start).await;
    until_runs(fake, LEAD, 1).await;
    let idle = until_state(h, LEAD, WorkerState::Idle).await;
    assert_eq!(idle.model.as_deref(), Some(REPORTED));
    h.connect(LEAD).await;
    started
}

pub async fn restart(h: &Harness) {
    h.call(MAIN, "restart_worker", json!({"name": LEAD})).await;
}

pub async fn stop(h: &Harness) {
    h.call(MAIN, "stop_worker", json!({"name": LEAD})).await;
    until_state(h, LEAD, WorkerState::Stopped).await;
}

/// The main agent gives task `T-<task>` the model `model` with `update_task`.
pub async fn set_task_model(h: &Harness, task: u32, model: &str) {
    h.call(
        MAIN,
        "update_task",
        json!({"id": format!("T-{task}"), "model": model}),
    )
    .await;
}

#[tokio::test]
async fn a_lead_without_a_model_runs_the_role_default_and_a_reported_model_never_reaches_its_restart()
 {
    let (fake, mut h) = project(None).await;
    lead_after_its_turn(&fake, &mut h, json!({"role": "area_lead", "area": "web"})).await;
    restart(&h).await;
    let runs = until_runs(&fake, LEAD, 2).await;
    for run in &runs {
        assert_eq!(
            run.flag("--model"),
            Some(DEFAULT_LEAD_MODEL),
            "{:?}",
            run.args
        );
    }
    let row = worker(&h, LEAD).await;
    assert_eq!(row.requested_model, None);
}

#[tokio::test]
async fn a_role_edit_does_not_change_the_model_of_a_restarted_assignment() {
    let (fake, mut h) = project(None).await;
    lead_after_its_turn(&fake, &mut h, json!({"role": "area_lead", "area": "web"})).await;
    write_config(&h, "[roles.area_lead]\nmodel = \"claude-sonnet-5-5\"\n");
    restart(&h).await;
    let runs = until_runs(&fake, LEAD, 2).await;
    assert_eq!(runs[0].flag("--model"), Some(DEFAULT_LEAD_MODEL));
    assert_eq!(runs[1].flag("--model"), runs[0].flag("--model"));
}

#[tokio::test]
async fn a_start_worker_model_resumes_a_stopped_lead_with_it_and_a_start_without_one_keeps_it() {
    let (fake, mut h) = project(None).await;
    lead_after_its_turn(&fake, &mut h, json!({"role": "area_lead", "area": "web"})).await;
    stop(&h).await;
    let resumed = h
        .call(
            MAIN,
            "start_worker",
            json!({"role": "area_lead", "area": "web", "model": "claude-sonnet-5-5"}),
        )
        .await;
    assert_eq!(resumed["resumed"], true, "{resumed}");
    assert_eq!(resumed["worker"]["requested_model"], "claude-sonnet-5-5");
    let runs = until_runs(&fake, LEAD, 2).await;
    assert!(runs[1].has("--resume"));
    assert_eq!(runs[1].flag("--model"), Some("claude-sonnet-5-5"));
    until_state(&h, LEAD, WorkerState::Idle).await;
    // A restart keeps the request.
    restart(&h).await;
    let runs = until_runs(&fake, LEAD, 3).await;
    assert_eq!(runs[2].flag("--model"), Some("claude-sonnet-5-5"));
    until_state(&h, LEAD, WorkerState::Idle).await;
    stop(&h).await;
    let again = h
        .call(
            MAIN,
            "start_worker",
            json!({"role": "area_lead", "area": "web"}),
        )
        .await;
    // A start without a model keeps the request: it lasts until the next start that names a model.
    assert_eq!(again["resumed"], true, "{again}");
    assert_eq!(
        again["worker"]["requested_model"], "claude-sonnet-5-5",
        "{again}"
    );
    let runs = until_runs(&fake, LEAD, 4).await;
    assert!(runs[3].has("--resume"));
    assert_eq!(runs[3].flag("--model"), Some("claude-sonnet-5-5"));
    assert_eq!(
        worker(&h, LEAD).await.requested_model.as_deref(),
        Some("claude-sonnet-5-5")
    );
    until_state(&h, LEAD, WorkerState::Idle).await;
    // The next start with a model changes it.
    stop(&h).await;
    let other = h
        .call(
            MAIN,
            "start_worker",
            json!({"role": "area_lead", "area": "web", "model": "claude-opus-5-5"}),
        )
        .await;
    assert_eq!(
        other["worker"]["requested_model"], "claude-opus-5-5",
        "{other}"
    );
    let runs = until_runs(&fake, LEAD, 5).await;
    assert_eq!(runs[4].flag("--model"), Some("claude-opus-5-5"));
}

#[tokio::test]
async fn an_area_model_set_after_the_start_reaches_the_restart() {
    let (fake, mut h) = project(None).await;
    write_config(&h, "[roles.area_lead]\nmodel = \"claude-sonnet-5-5\"\n");
    lead_after_its_turn(&fake, &mut h, json!({"role": "area_lead", "area": "web"})).await;
    let updated = h
        .call(
            MAIN,
            "update_area",
            json!({"name": "web", "model": "claude-fable-5-2"}),
        )
        .await;
    assert_eq!(updated["area"]["model"], "claude-fable-5-2");
    restart(&h).await;
    let runs = until_runs(&fake, LEAD, 2).await;
    assert_eq!(runs[0].flag("--model"), Some("claude-sonnet-5-5"));
    assert_eq!(runs[1].flag("--model"), Some("claude-fable-5-2"));
}

#[tokio::test]
async fn a_running_lead_refuses_a_start_with_a_model_for_the_main_agent_and_a_human_and_keeps_its_model()
 {
    let (fake, mut h) = project(None).await;
    lead_after_its_turn(&fake, &mut h, json!({"role": "area_lead", "area": "web"})).await;
    let refused = h
        .refused(
            MAIN,
            "start_worker",
            json!({"role": "area_lead", "area": "web", "model": "claude-sonnet-5-5"}),
        )
        .await;
    assert_eq!(refused["code"], codes::AREA_HAS_LEAD, "{refused}");
    assert_eq!(refused["hint"], RUNNING_HINT);
    let (status, human) = h
        .socket(
            Method::POST,
            &format!("/api/v1/projects/{SLUG}/workers"),
            Some(&json!({"role": "area_lead", "area": "web", "model": "claude-sonnet-5-5"})),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{human}");
    assert_eq!(human["error"]["code"], codes::AREA_HAS_LEAD);
    assert_eq!(human["error"]["details"]["hint"], RUNNING_HINT, "{human}");
    let without = h
        .refused(
            MAIN,
            "start_worker",
            json!({"role": "area_lead", "area": "web"}),
        )
        .await;
    assert_eq!(
        without["hint"],
        "call list_workers; message the lead instead"
    );
    assert_eq!(worker(&h, LEAD).await.requested_model, None);
    assert_eq!(fake.runs_of(LEAD).len(), 1);
}

#[tokio::test]
async fn a_task_worker_runs_the_model_of_its_lowest_task_that_names_one() {
    let (fake, mut h) = project(None).await;
    write_config(&h, "[roles.task_worker]\nmodel = \"claude-haiku-5-5\"\n");
    lead_after_its_turn(&fake, &mut h, json!({"role": "area_lead", "area": "web"})).await;
    set_task_model(&h, 2, "claude-opus-5-5").await;
    set_task_model(&h, 3, "claude-opus-5-5").await;
    let started = h
        .call(
            LEAD,
            "start_worker",
            json!({"role": "task_worker", "tasks": ["T-3", "T-1", "T-2"]}),
        )
        .await;
    let name = started["worker"]["name"].as_str().unwrap().to_owned();
    assert_eq!(started["worker"]["model"], "claude-opus-5-5", "{started}");
    let run = until_runs(&fake, &name, 1).await.remove(0);
    assert_eq!(run.flag("--model"), Some("claude-opus-5-5"));
}

#[tokio::test]
async fn a_claude_code_project_keeps_its_custom_gateway_aliases_for_roles_and_tasks() {
    let (fake, mut h) = project(None).await;
    write_config(&h, "[roles.area_lead]\nmodel = \"corp-lead\"\n");
    lead_after_its_turn(&fake, &mut h, json!({"role": "area_lead", "area": "web"})).await;
    assert_eq!(fake.runs_of(LEAD)[0].flag("--model"), Some("corp-lead"));
    set_task_model(&h, 1, "corp-gateway-sonnet").await;
    let started = h
        .call(
            LEAD,
            "start_worker",
            json!({"role": "task_worker", "tasks": ["T-1"]}),
        )
        .await;
    let name = started["worker"]["name"].as_str().unwrap().to_owned();
    let run = until_runs(&fake, &name, 1).await.remove(0);
    assert_eq!(run.flag("--model"), Some("corp-gateway-sonnet"));
}

#[tokio::test]
async fn a_task_worker_without_a_task_model_follows_the_role_then_the_default() {
    let (fake, mut h) = project(None).await;
    lead_after_its_turn(&fake, &mut h, json!({"role": "area_lead", "area": "web"})).await;
    let started = h
        .call(
            LEAD,
            "start_worker",
            json!({"role": "task_worker", "tasks": ["T-1"]}),
        )
        .await;
    let name = started["worker"]["name"].as_str().unwrap().to_owned();
    let run = until_runs(&fake, &name, 1).await.remove(0);
    assert_eq!(run.flag("--model"), Some(DEFAULT_TASK_WORKER_MODEL));
}

#[tokio::test]
async fn a_task_worker_start_whose_tasks_name_different_models_is_refused_and_starts_nothing() {
    let (fake, mut h) = project(None).await;
    lead_after_its_turn(&fake, &mut h, json!({"role": "area_lead", "area": "web"})).await;
    set_task_model(&h, 1, "claude-opus-5-5").await;
    set_task_model(&h, 3, "claude-haiku-5-5").await;
    let refused = h
        .refused(
            LEAD,
            "start_worker",
            json!({"role": "task_worker", "tasks": ["T-1", "T-2", "T-3"]}),
        )
        .await;
    assert_eq!(refused["code"], codes::TASK_MODELS_DIFFER, "{refused}");
    assert_eq!(
        refused["hint"],
        "start one task worker for each model: pass in tasks only the tasks that name the same model or none, or give the tasks one model with update_task"
    );
    assert_eq!(
        refused["details"]["models"],
        json!({"T-1": "claude-opus-5-5", "T-3": "claude-haiku-5-5"})
    );
    let task = h.call(LEAD, "get_task", json!({"id": "T-1"})).await;
    assert!(task["claim"].is_null(), "{task}");
    // The lead takes the step the hint names: it gives the tasks one model, and the start goes on.
    h.call(
        LEAD,
        "update_task",
        json!({"id": "T-3", "model": "claude-opus-5-5"}),
    )
    .await;
    let started = h
        .call(
            LEAD,
            "start_worker",
            json!({"role": "task_worker", "tasks": ["T-1", "T-2", "T-3"]}),
        )
        .await;
    let name = started["worker"]["name"].as_str().unwrap().to_owned();
    let run = until_runs(&fake, &name, 1).await.remove(0);
    assert_eq!(run.flag("--model"), Some("claude-opus-5-5"));
}

#[tokio::test]
async fn the_advisor_reaches_the_settings_of_a_claude_code_that_takes_it_and_never_an_older_one() {
    let table = [
        (Some(ClaudeVersion::new(2, 1, 337)), Some(DEFAULT_ADVISOR)),
        (Some(ClaudeVersion::new(2, 1, 335)), Some(DEFAULT_ADVISOR)),
        (Some(ClaudeVersion::new(2, 1, 334)), None),
        (None, None),
    ];
    for (version, expected) in table {
        let (fake, mut h) = project(version).await;
        let start = json!({"role": "area_lead", "area": "web", "model": "sonnet"});
        lead_after_its_turn(&fake, &mut h, start).await;
        let run = fake.runs_of(LEAD).remove(0);
        assert_eq!(advisor_of(&run).as_deref(), expected, "{version:?}");
        assert!(!run.has("--advisor"), "{:?}", run.args);
    }
}

#[tokio::test]
async fn an_advisor_opt_out_overrides_inherited_settings_only_for_its_own_role() {
    let mut fake = FakeClaude::new("result");
    fake.launcher.claude_version = Some(ClaudeVersion::new(2, 1, 337));
    fake.launcher.env.push((DISABLE_ADVISOR.into(), "0".into()));
    let (fake, mut h) = project_with(fake).await;
    let parent = std::env::var_os(DISABLE_ADVISOR);
    let settings = Path::new(h.root()).join(".claude/settings.json");
    std::fs::create_dir_all(settings.parent().unwrap()).unwrap();
    let inherited = r#"{"advisorModel":"opus"}"#;
    std::fs::write(&settings, inherited).unwrap();
    write_config(&h, "[roles.area_lead]\nadvisor_enabled = false\n");
    h.call(
        MAIN,
        "update_area",
        json!({"name": "web", "advisor": "fable", "model": "sonnet"}),
    )
    .await;
    lead_after_its_turn(&fake, &mut h, json!({"role": "area_lead", "area": "web"})).await;
    let lead = fake.runs_of(LEAD).remove(0);
    assert_eq!(lead.env[DISABLE_ADVISOR], "1");
    assert_eq!(advisor_of(&lead), None);
    assert!(!lead.has("--advisor"));
    assert_eq!(lead.flag("--model"), Some("sonnet"));

    let started = h
        .call(
            LEAD,
            "start_worker",
            json!({"role": "task_worker", "tasks": ["T-1"]}),
        )
        .await;
    let name = started["worker"]["name"].as_str().unwrap();
    let worker = until_runs(&fake, name, 1).await.remove(0);
    assert_eq!(worker.env[DISABLE_ADVISOR], "0");
    assert_eq!(advisor_of(&worker).as_deref(), Some("fable"));
    assert_eq!(worker.flag("--model"), Some("sonnet"));
    assert_eq!(std::env::var_os(DISABLE_ADVISOR), parent);
    assert_eq!(std::fs::read_to_string(settings).unwrap(), inherited);
    // Each launch records whether it turned the advisor off, which a missing advisor alone cannot tell.
    for (agent, disabled, advisor) in [(LEAD, true, None), (name, false, Some("fable"))] {
        let row = until_state(&h, agent, WorkerState::Idle).await;
        let route = routes::latest(h.handle.store.read(), row.id, &row.session_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            (route.advisor_disabled, route.advisor.as_deref()),
            (disabled, advisor),
            "{agent}"
        );
    }
}

#[tokio::test]
async fn the_advisor_switch_is_read_again_at_restart_and_resume() {
    let (fake, mut h) = project(Some(ClaudeVersion::new(2, 1, 337))).await;
    let start = json!({"role": "area_lead", "area": "web", "model": "opus"});
    lead_after_its_turn(&fake, &mut h, start.clone()).await;
    let off = "[roles.area_lead]\nadvisor_enabled = false\n";
    write_config(&h, off);
    let first = fake.runs_of(LEAD).remove(0);
    assert_eq!(advisor_of(&first).as_deref(), Some(DEFAULT_ADVISOR));
    restart(&h).await;
    let runs = until_runs(&fake, LEAD, 2).await;
    assert_eq!(runs[1].env[DISABLE_ADVISOR], "1");
    assert_eq!(advisor_of(&runs[1]), None);
    assert_eq!(runs[1].flag("--model"), Some("opus"));
    until_state(&h, LEAD, WorkerState::Idle).await;

    stop(&h).await;
    write_config(
        &h,
        "[roles.area_lead]\nadvisor_enabled = true\nadvisor = \"fable\"\n",
    );
    h.call(MAIN, "start_worker", start.clone()).await;
    let runs = until_runs(&fake, LEAD, 3).await;
    assert!(runs[2].has("--resume"));
    assert_eq!(
        runs[2].env.get(DISABLE_ADVISOR),
        first.env.get(DISABLE_ADVISOR)
    );
    assert_eq!(advisor_of(&runs[2]).as_deref(), Some("fable"));
    until_state(&h, LEAD, WorkerState::Idle).await;

    stop(&h).await;
    write_config(&h, off);
    h.call(MAIN, "start_worker", start).await;
    let runs = until_runs(&fake, LEAD, 4).await;
    assert!(runs[3].has("--resume"));
    assert_eq!(runs[3].env[DISABLE_ADVISOR], "1");
    assert_eq!(advisor_of(&runs[3]), None);
    assert!(!runs[3].has("--advisor"));
}

#[tokio::test]
async fn enabling_the_role_advisor_does_not_override_a_host_disable() {
    let mut fake = FakeClaude::new("result");
    fake.launcher.claude_version = Some(ClaudeVersion::new(2, 1, 337));
    fake.launcher.env.push((DISABLE_ADVISOR.into(), "1".into()));
    let (fake, mut h) = project_with(fake).await;
    write_config(
        &h,
        "[roles.area_lead]\nadvisor_enabled = true\nmodel = \"sonnet\"\n",
    );
    lead_after_its_turn(&fake, &mut h, json!({"role": "area_lead", "area": "web"})).await;
    let run = fake.runs_of(LEAD).remove(0);
    assert_eq!(run.env[DISABLE_ADVISOR], "1");
    // The launch records the advisor as off, as Claude Code runs it, and names none.
    assert_eq!(advisor_of(&run), None);
    let row = until_state(&h, LEAD, WorkerState::Idle).await;
    let route = routes::latest(h.handle.store.read(), row.id, &row.session_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!((route.advisor_disabled, route.advisor), (true, None));
}

#[tokio::test]
async fn a_role_and_an_area_advisor_reach_the_restart() {
    let (fake, mut h) = project(Some(ClaudeVersion::new(2, 1, 337))).await;
    let start = json!({"role": "area_lead", "area": "web", "model": "sonnet"});
    lead_after_its_turn(&fake, &mut h, start).await;
    // Each launch writes the worker's settings file again, so it is read before the restart.
    let first = fake.runs_of(LEAD).remove(0);
    assert_eq!(advisor_of(&first).as_deref(), Some(DEFAULT_ADVISOR));
    write_config(&h, "[roles.area_lead]\nadvisor = \"claude-opus-5-5\"\n");
    restart(&h).await;
    let runs = until_runs(&fake, LEAD, 2).await;
    assert_eq!(advisor_of(&runs[1]).as_deref(), Some("claude-opus-5-5"));
    until_state(&h, LEAD, WorkerState::Idle).await;
    // The area's advisor comes before the role's.
    h.call(
        MAIN,
        "update_area",
        json!({"name": "web", "advisor": "claude-fable-5-2"}),
    )
    .await;
    restart(&h).await;
    let runs = until_runs(&fake, LEAD, 3).await;
    assert_eq!(advisor_of(&runs[2]).as_deref(), Some("claude-fable-5-2"));
}

#[tokio::test]
async fn a_worker_on_its_advisor_model_runs_without_one_and_a_weaker_worker_keeps_it() {
    let (fake, mut h) = project(Some(ClaudeVersion::new(2, 1, 337))).await;
    let settings = Path::new(h.root()).join(".claude/settings.json");
    std::fs::create_dir_all(settings.parent().unwrap()).unwrap();
    std::fs::write(&settings, r#"{"advisorModel":"opus"}"#).unwrap();
    lead_after_its_turn(&fake, &mut h, json!({"role": "area_lead", "area": "web"})).await;
    let lead = fake.runs_of(LEAD).remove(0);
    assert_eq!(lead.flag("--model"), Some(DEFAULT_LEAD_MODEL));
    assert_eq!(DEFAULT_LEAD_MODEL, DEFAULT_ADVISOR);
    assert_eq!(advisor_of(&lead), None);
    assert_eq!(lead.env[DISABLE_ADVISOR], "1");
    let row = worker(&h, LEAD).await;
    let route = fold_store::agents::routes::latest(h.handle.store.read(), row.id, &row.session_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(route.model.as_deref(), Some(DEFAULT_LEAD_MODEL));
    // The launch turned the advisor tool off, so its route records that and not only the missing advisor.
    assert_eq!((route.advisor_disabled, route.advisor), (true, None));

    let started = h
        .call(
            LEAD,
            "start_worker",
            json!({"role": "task_worker", "tasks": ["T-1"]}),
        )
        .await;
    let name = started["worker"]["name"].as_str().unwrap().to_owned();
    let run = until_runs(&fake, &name, 1).await.remove(0);
    assert_eq!(run.flag("--model"), Some(DEFAULT_TASK_WORKER_MODEL));
    assert_eq!(advisor_of(&run).as_deref(), Some(DEFAULT_ADVISOR));
    assert_eq!(run.env.get(DISABLE_ADVISOR), None);
    let row = until_state(&h, &name, WorkerState::Idle).await;
    let route = fold_store::agents::routes::latest(h.handle.store.read(), row.id, &row.session_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (route.advisor_disabled, route.advisor.as_deref()),
        (false, Some(DEFAULT_ADVISOR))
    );
}

/// The effort the latest launch of `agent`'s current session recorded.
async fn recorded_effort(h: &Harness, agent: &str) -> Option<fold_core::effort::Effort> {
    let row = worker(h, agent).await;
    routes::latest(h.handle.store.read(), row.id, &row.session_id)
        .await
        .unwrap()
        .unwrap()
        .effort
}

#[tokio::test]
async fn each_role_passes_its_own_effort_on_start_restart_and_resume_and_records_it() {
    use fold_core::effort::Effort;

    let (fake, mut h) = project(Some(ClaudeVersion::new(2, 1, 352))).await;
    write_config(
        &h,
        "[roles.area_lead]\neffort = \"high\"\n[roles.task_worker]\neffort = \"low\"\n",
    );
    let start = json!({"role": "area_lead", "area": "web"});
    lead_after_its_turn(&fake, &mut h, start.clone()).await;
    assert_eq!(fake.runs_of(LEAD)[0].flag("--effort"), Some("high"));
    assert_eq!(recorded_effort(&h, LEAD).await, Some(Effort::High));

    let started = h
        .call(
            LEAD,
            "start_worker",
            json!({"role": "task_worker", "tasks": ["T-1"]}),
        )
        .await;
    let name = started["worker"]["name"].as_str().unwrap().to_owned();
    let run = until_runs(&fake, &name, 1).await.remove(0);
    assert_eq!(run.flag("--effort"), Some("low"));
    until_state(&h, &name, WorkerState::Idle).await;
    assert_eq!(recorded_effort(&h, &name).await, Some(Effort::Low));

    restart(&h).await;
    let runs = until_runs(&fake, LEAD, 2).await;
    assert_eq!(runs[1].flag("--effort"), Some("high"));
    until_state(&h, LEAD, WorkerState::Idle).await;
    assert_eq!(recorded_effort(&h, LEAD).await, Some(Effort::High));

    stop(&h).await;
    h.call(MAIN, "start_worker", start.clone()).await;
    let runs = until_runs(&fake, LEAD, 3).await;
    assert!(runs[2].has("--resume"));
    assert_eq!(runs[2].flag("--effort"), Some("high"));
    until_state(&h, LEAD, WorkerState::Idle).await;
    assert_eq!(recorded_effort(&h, LEAD).await, Some(Effort::High));

    // Without an effort fold passes none and records the runtime's default.
    stop(&h).await;
    write_config(&h, "");
    h.call(MAIN, "start_worker", start).await;
    let runs = until_runs(&fake, LEAD, 4).await;
    assert!(!runs[3].has("--effort"));
    until_state(&h, LEAD, WorkerState::Idle).await;
    assert_eq!(recorded_effort(&h, LEAD).await, None);
}

#[tokio::test]
async fn a_claude_code_older_than_the_effort_floor_runs_at_its_own_default_and_records_none() {
    let (fake, mut h) = project(Some(ClaudeVersion::new(2, 1, 351))).await;
    write_config(&h, "[roles.area_lead]\neffort = \"high\"\n");
    lead_after_its_turn(&fake, &mut h, json!({"role": "area_lead", "area": "web"})).await;
    assert!(!fake.runs_of(LEAD)[0].has("--effort"));
    assert_eq!(recorded_effort(&h, LEAD).await, None);
}

/// A launcher whose `claude` is a shell script with `body`.
fn launcher_running(dir: &Path, body: &str) -> fold_daemon::services::agents::Launcher {
    use std::os::unix::fs::PermissionsExt;
    let program = dir.join("claude");
    std::fs::write(&program, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    fold_daemon::services::agents::Launcher {
        claude: program,
        ..Default::default()
    }
}

#[tokio::test]
async fn the_launcher_reads_the_claude_version_once_and_keeps_none_when_it_cannot() {
    let dir = tempfile::TempDir::new().unwrap();
    let read = launcher_running(dir.path(), "echo '2.1.337 (Claude Code)'")
        .with_claude_version()
        .await;
    assert_eq!(read.claude_version, Some(ClaudeVersion::new(2, 1, 337)));
    let other = tempfile::TempDir::new().unwrap();
    let garbled = launcher_running(other.path(), "echo 'Claude Code'")
        .with_claude_version()
        .await;
    assert_eq!(garbled.claude_version, None);
    let failing = tempfile::TempDir::new().unwrap();
    let failed = launcher_running(failing.path(), "exit 3")
        .with_claude_version()
        .await;
    assert_eq!(failed.claude_version, None);
    let missing = fold_daemon::services::agents::Launcher {
        claude: dir.path().join("no-claude"),
        ..Default::default()
    }
    .with_claude_version()
    .await;
    assert_eq!(missing.claude_version, None);
}

#[tokio::test]
async fn a_queued_start_keeps_its_model_as_the_workers_request() {
    let (fake, mut h) = project(None).await;
    write_config(&h, "[workers]\ntask_worker = 1\n");
    lead_after_its_turn(&fake, &mut h, json!({"role": "area_lead", "area": "web"})).await;
    let first = h
        .call(
            LEAD,
            "start_worker",
            json!({"role": "task_worker", "tasks": ["T-1"]}),
        )
        .await;
    let first = first["worker"]["name"].as_str().unwrap().to_owned();
    let queued = h
        .call(
            LEAD,
            "start_worker",
            json!({"role": "task_worker", "tasks": ["T-2"], "model": "claude-opus-5-5"}),
        )
        .await;
    assert_eq!(queued["queued"], true, "{queued}");
    h.call(LEAD, "stop_worker", json!({"name": first})).await;
    let second = eventually(WAIT, async || {
        let workers = h.handle.agents().list_workers().await.unwrap();
        workers
            .into_iter()
            .find(|row| row.tasks.iter().any(|task| task.to_string() == "T-2"))
            .ok_or(())
    })
    .await;
    assert_eq!(second.requested_model.as_deref(), Some("claude-opus-5-5"));
    let run = until_runs(&fake, second.agent.as_str(), 1).await.remove(0);
    assert_eq!(run.flag("--model"), Some("claude-opus-5-5"));
}

#[tokio::test]
async fn a_humans_review_lead_start_shows_its_model_and_a_running_review_lead_refuses_another() {
    let (fake, h) = project(None).await;
    let (status, started) = h
        .socket(
            Method::POST,
            &format!("/api/v1/projects/{SLUG}/workers"),
            Some(&json!({"role": "review_lead", "model": "claude-haiku-5-5"})),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{started}");
    assert_eq!(started["requested_model"], "claude-haiku-5-5");
    let lead = started["name"].as_str().unwrap().to_owned();
    let run = until_runs(&fake, &lead, 1).await.remove(0);
    assert_eq!(run.flag("--model"), Some("claude-haiku-5-5"));
    until_state(&h, &lead, WorkerState::Idle).await;
    let start = json!({"role": "review_lead", "model": "claude-sonnet-5-5"});
    let refused = h.refused(MAIN, "start_worker", start.clone()).await;
    assert_eq!(refused["code"], codes::WORKER_EXISTS, "{refused}");
    assert_eq!(refused["hint"], RUNNING_HINT);
    let (status, human) = h
        .socket(
            Method::POST,
            &format!("/api/v1/projects/{SLUG}/workers"),
            Some(&start),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{human}");
    assert_eq!(human["error"]["code"], codes::WORKER_EXISTS);
    assert_eq!(human["error"]["details"]["hint"], RUNNING_HINT, "{human}");
    assert_eq!(
        worker(&h, &lead).await.requested_model.as_deref(),
        Some("claude-haiku-5-5")
    );
}
