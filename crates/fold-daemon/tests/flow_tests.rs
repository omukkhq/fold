#![cfg(test)]

use std::time::Duration;

use axum::http::{Method, StatusCode};
use fold_core::roles::Role;
use fold_core::{HumanName, codes};
use fold_daemon::services::projects::ensure_human;
use serde_json::{Value, json};

use crate::common::acceptance::{HUMAN, Harness, SLUG};
use crate::common::roles::give_role;

const MAIN: &str = "frontend";
const LEAD: &str = "backend";
const REVIEWER: &str = "review";
const LONER: &str = "loner";
const WAIT: Duration = Duration::from_secs(20);

fn path(task: &str) -> String {
    format!("/api/v1/projects/{SLUG}/tasks/{task}/flow-tests")
}

/// A project with the main agent `frontend`, the area lead `backend` and the reviewer `review`, and the roleless session `loner`.
async fn project(files: &[(&str, &str)]) -> Harness {
    let mut h = Harness::start_with_files(Default::default(), files).await;
    give_role(&h.handle.store, REVIEWER, Role::Reviewer, None).await;
    ensure_human(
        h.project.registry(),
        h.project.clock(),
        &HumanName::parse(HUMAN).unwrap(),
    )
    .await
    .unwrap();
    h.lead_area(LEAD).await;
    h.make_main(MAIN).await;
    h.connect(LONER).await;
    h
}

async fn feature(h: &Harness, title: &str) -> String {
    let created = h
        .call(
            MAIN,
            "create_task",
            json!({"title": title, "feature": true}),
        )
        .await;
    created["id"].as_str().unwrap().to_owned()
}

async fn human_child(h: &Harness, parent: &str) -> String {
    let created = h
        .call(
            MAIN,
            "create_task",
            json!({"title": "Part", "kind": "human", "parent": parent}),
        )
        .await;
    created["id"].as_str().unwrap().to_owned()
}

async fn complete(h: &Harness, task: &str) {
    let (status, body) = h
        .http(
            Method::POST,
            &format!("/api/v1/projects/{SLUG}/tasks/{task}/complete"),
            None,
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

async fn task_updates(h: &Harness) -> Vec<Value> {
    h.events()
        .await
        .into_iter()
        .filter(|event| event.kind == "task.updated")
        .map(|event| event.data)
        .collect()
}

async fn until_a_notice(h: &Harness) -> String {
    tokio::time::timeout(WAIT, async {
        loop {
            let notices: Vec<String> = h
                .fold_messages(MAIN)
                .await
                .into_iter()
                .filter(|body| body.contains("is ready to test."))
                .collect();
            if let Some(first) = notices.into_iter().next() {
                return first;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("a ready-to-test notice within the wait")
}

#[tokio::test]
async fn only_the_main_agent_or_a_human_records_a_flow_test_and_each_other_actor_gets_its_own_step()
{
    let h = project(&[]).await;
    let task = feature(&h, "Whole flow").await;
    let arguments = json!({"task": task, "passed": true, "evidence": "ran it"});
    let lead = h.refused(LEAD, "record_flow_test", arguments.clone()).await;
    assert_eq!(lead["code"], codes::MAIN_AGENT_REQUIRED, "{lead}");
    let hint = lead["hint"].as_str().unwrap();
    assert!(
        hint.contains("send_message") && hint.contains("record_flow_test"),
        "{hint}"
    );
    let reviewer = h
        .refused(REVIEWER, "record_flow_test", arguments.clone())
        .await;
    assert_eq!(reviewer["code"], codes::MAIN_AGENT_REQUIRED, "{reviewer}");
    let hint = reviewer["hint"].as_str().unwrap();
    assert!(
        hint.contains("area lead") && hint.contains("review lead"),
        "{hint}"
    );
    let loner = h.refused(LONER, "record_flow_test", arguments).await;
    assert_eq!(loner["code"], codes::ORCHESTRATOR_REQUIRED, "{loner}");
    assert!(
        loner["hint"]
            .as_str()
            .unwrap()
            .contains("ask the main agent"),
        "{loner}"
    );
    let view = h.call(MAIN, "get_task", json!({"id": task})).await;
    assert_eq!(
        view["flow_tests"],
        json!([]),
        "nothing was recorded: {view}"
    );
}

#[tokio::test]
async fn the_target_refusals_carry_the_hint_of_the_main_agent_and_of_a_human() {
    let h = project(&[]).await;
    let plain = h
        .call(MAIN, "create_task", json!({"title": "Plain task"}))
        .await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let open = feature(&h, "Whole flow").await;
    let part = human_child(&h, &open).await;
    let empty = feature(&h, "No child").await;
    let args = |task: &str| json!({"task": task, "passed": true, "evidence": "ran it"});

    let not_feature = h.refused(MAIN, "record_flow_test", args(&plain)).await;
    assert_eq!(
        not_feature["code"],
        codes::TASK_NOT_FEATURE_PARENT,
        "{not_feature}"
    );
    assert!(not_feature["hint"].as_str().unwrap().contains("get_task"));
    let (status, body) = h
        .http(
            Method::POST,
            &path(&plain),
            Some(&json!({"passed": true, "evidence": "ran it"})),
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], codes::TASK_NOT_FEATURE_PARENT);
    assert!(
        body["error"]["details"]["hint"]
            .as_str()
            .unwrap()
            .contains("web interface"),
        "{body}"
    );

    for task in [&open, &empty] {
        let not_done = h.refused(MAIN, "record_flow_test", args(task)).await;
        assert_eq!(
            not_done["code"],
            codes::FEATURE_CHILDREN_NOT_DONE,
            "{not_done}"
        );
        assert!(
            not_done["hint"]
                .as_str()
                .unwrap()
                .contains("fold tells the main agent")
        );
        let (status, body) = h
            .http(
                Method::POST,
                &path(task),
                Some(&json!({"passed": true, "evidence": "ran it"})),
                HUMAN,
            )
            .await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert_eq!(body["error"]["code"], codes::FEATURE_CHILDREN_NOT_DONE);
        assert!(
            body["error"]["details"]["hint"]
                .as_str()
                .unwrap()
                .contains("its page lists"),
            "{body}"
        );
    }
    let missing = h.refused(MAIN, "record_flow_test", args("T-99")).await;
    assert_eq!(missing["code"], codes::TASK_NOT_FOUND, "{missing}");

    complete(&h, &part).await;
    for evidence in ["   ", &"x".repeat(20_001)] {
        let (status, body) = h
            .http(
                Method::POST,
                &path(&open),
                Some(&json!({"passed": true, "evidence": evidence})),
                HUMAN,
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(body["error"]["code"], codes::INVALID_REQUEST);
    }
    let view = h.call(MAIN, "get_task", json!({"id": open})).await;
    assert_eq!(view["flow_tests"], json!([]), "{view}");
}

#[tokio::test]
async fn a_human_records_a_flow_test_through_the_route_and_the_view_lists_it() {
    let h = project(&[]).await;
    let task = feature(&h, "Whole flow").await;
    let part = human_child(&h, &task).await;
    h.project.clock().advance(Duration::from_secs(1)).unwrap();
    complete(&h, &part).await;
    h.project.clock().advance(Duration::from_secs(1)).unwrap();
    let (status, view) = h
        .http(
            Method::POST,
            &path(&task),
            Some(&json!({"passed": true, "evidence": "Signed in"})),
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(view["status"], "done", "{view}");
    assert_eq!(view["feature"], true);
    assert_eq!(
        view["flow_tests"],
        json!([{"result": "passed", "evidence": "Signed in", "by": format!("human:{HUMAN}"), "at": view["flow_tests"][0]["at"]}])
    );
    let events = h.events().await;
    let recorded: Vec<_> = events
        .iter()
        .filter(|e| e.kind == "flow_test.recorded")
        .collect();
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].actor, format!("human:{HUMAN}"));
    assert_eq!(recorded[0].data, json!({"result": "passed"}));
}

#[tokio::test]
async fn the_notice_names_a_missing_or_invalid_preview_section() {
    for (files, line) in [
        (&[][..], "main's fold-checks.toml has no [preview] section"),
        (
            &[(
                "fold-checks.toml",
                "[[check]]\nname = \"t\"\nrun = \"true\"\nstage = \"proposal\"\n",
            )][..],
            "main's fold-checks.toml has no [preview] section",
        ),
        (
            &[("fold-checks.toml", "[preview]\nup = \"up\"\n")][..],
            "main's fold-checks.toml is invalid",
        ),
        (
            &[(
                "fold-checks.toml",
                "[preview]\nup = \"up\"\nurl = \"https://dev.local\"\n",
            )][..],
            "Start the preview with `up`. Open it at https://dev.local.",
        ),
    ] {
        let h = project(files).await;
        let task = feature(&h, "Whole flow").await;
        let part = human_child(&h, &task).await;
        complete(&h, &part).await;
        let notice = until_a_notice(&h).await;
        assert!(
            notice.starts_with(&format!("#{task} is ready to test. Every child is Done. ")),
            "{notice}"
        );
        assert!(notice.contains(line), "{notice}");
        assert!(
            notice.ends_with("then call record_flow_test with the result and the evidence."),
            "{notice}"
        );
        let wait = h.call(MAIN, "get_task", json!({"id": task})).await["waits_for"].clone();
        assert_eq!(wait["kind"], "flow_test", "{wait}");
        assert_eq!(wait["item"], task.as_str());
        assert_eq!(wait["next"], MAIN);
    }
}

#[tokio::test]
async fn a_child_that_is_done_by_integration_makes_its_feature_parent_ready_to_test() {
    let h = project(&[]).await;
    let labels = Harness::work_labels_of(LEAD);
    let parent = h
        .call(
            MAIN,
            "create_task",
            json!({"title": "Whole flow", "feature": true, "labels": labels}),
        )
        .await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let child = h
        .call(
            MAIN,
            "create_task",
            json!({"title": "Add the login endpoint", "parent": parent, "labels": labels}),
        )
        .await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let work = h.start_work(LEAD, &child).await;
    work.write(&[("src/login.txt", "done\n")]);
    let proposal = h.propose(LEAD, &work, "Add the login endpoint").await;
    h.give_review(REVIEWER, &proposal).await;
    h.approve(&proposal).await;
    h.call(REVIEWER, "integrate_proposal", json!({"id": proposal}))
        .await;
    let view = h.call(MAIN, "get_task", json!({"id": child})).await;
    assert_eq!(view["status"], "done", "{view}");
    let notice = until_a_notice(&h).await;
    assert!(
        notice.starts_with(&format!("#{parent} is ready to test. ")),
        "{notice}"
    );
}

#[tokio::test]
async fn a_plan_publishes_a_feature_parent_with_its_flag_in_the_creation_and_no_update_event() {
    let h = project(&[]).await;
    let before = h.events().await.len();
    let plan = h
        .call(
            MAIN,
            "create_task_plan",
            json!({"tasks": [
                {"key": "yes", "title": "Feature", "description": "Acceptance: whole flow", "feature": true},
                {"key": "no", "title": "Plain", "description": "Acceptance: a thing"},
            ]}),
        )
        .await;
    let ids: Vec<String> = plan["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|task| task["id"].as_str().unwrap().to_owned())
        .collect();
    let [yes, no] = [&ids[0], &ids[1]];
    let first = h.call(MAIN, "get_task", json!({"id": yes})).await;
    let second = h.call(MAIN, "get_task", json!({"id": no})).await;
    assert_eq!(first["feature"], true, "{first}");
    assert!(second.get("feature").is_none(), "{second}");
    let new_events: Vec<_> = h.events().await.into_iter().skip(before).collect();
    assert!(
        new_events.iter().all(|event| event.kind != "task.updated"),
        "{new_events:?}"
    );
    let created: Vec<_> = new_events
        .iter()
        .filter(|event| event.kind == "task.created")
        .collect();
    assert_eq!(created.len(), 2);
    assert_eq!(created[0].data["feature"], true);
    assert!(created[1].data.get("feature").is_none());
    let graph = h.call(MAIN, "get_task_graph", json!({})).await;
    let nodes = graph["tasks"].as_array().unwrap();
    assert_eq!(
        nodes.iter().find(|n| n["id"] == yes.as_str()).unwrap()["feature"],
        true
    );
    assert!(
        nodes
            .iter()
            .find(|n| n["id"] == no.as_str())
            .unwrap()
            .get("feature")
            .is_none()
    );
    let full = h
        .call(MAIN, "get_task_graph", json!({"detail": "full"}))
        .await;
    let full_nodes = full["tasks"].as_array().unwrap();
    assert_eq!(
        full_nodes.iter().find(|n| n["id"] == no.as_str()).unwrap()["feature"],
        false
    );

    let added = h
        .call(
            MAIN,
            "create_task_plan",
            json!({"draft": "big", "tasks": [{"key": "f", "title": "F", "description": "Acceptance: x", "feature": true}]}),
        )
        .await;
    assert_eq!(added["added"], 1, "{added}");
}

#[tokio::test]
async fn a_draft_keeps_the_feature_mark_of_one_task_shows_it_and_publishes_one_feature_parent() {
    let h = project(&[]).await;
    let added = h
        .call(
            MAIN,
            "create_task_plan",
            json!({"draft": "flow", "tasks": [
                {"key": "yes", "title": "Feature", "description": "Acceptance: whole flow", "feature": true},
                {"key": "no", "title": "Plain", "description": "Acceptance: a thing"},
            ]}),
        )
        .await;
    assert_eq!(added["added"], 2, "{added}");

    let plan = h.call(MAIN, "get_task_plan", json!({"name": "flow"})).await;
    let tasks = plan["tasks"].as_array().unwrap();
    let planned = |key: &str| tasks.iter().find(|task| task["key"] == key).unwrap();
    assert_eq!(planned("yes")["feature"], true, "{plan}");
    assert!(planned("no").get("feature").is_none(), "{plan}");

    let published = h
        .call(
            MAIN,
            "publish_task_plan",
            json!({"draft": "flow", "summary": "One feature and one plain task", "approval": "Yes, publish it"}),
        )
        .await;
    let created = published["tasks"].as_array().unwrap();
    let id_of = |key: &str| {
        created.iter().find(|task| task["key"] == key).unwrap()["id"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let first = h.call(MAIN, "get_task", json!({"id": id_of("yes")})).await;
    let second = h.call(MAIN, "get_task", json!({"id": id_of("no")})).await;
    assert_eq!(first["feature"], true, "{first}");
    assert!(second.get("feature").is_none(), "{second}");
}

#[tokio::test]
async fn update_task_sets_and_clears_the_feature_mark_and_a_repeat_changes_nothing() {
    let h = project(&[]).await;
    let task = h
        .call(MAIN, "create_task", json!({"title": "Plain task"}))
        .await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    h.call(MAIN, "update_task", json!({"id": task, "feature": true}))
        .await;
    assert_eq!(
        h.call(MAIN, "get_task", json!({"id": task})).await["feature"],
        true
    );
    h.call(MAIN, "update_task", json!({"id": task, "feature": true}))
        .await;
    assert_eq!(task_updates(&h).await.len(), 1, "a repeat writes no event");
    h.call(MAIN, "update_task", json!({"id": task, "feature": false}))
        .await;
    let view = h.call(MAIN, "get_task", json!({"id": task})).await;
    assert!(view.get("feature").is_none(), "{view}");
    let events = task_updates(&h).await;
    assert_eq!(events.len(), 2);
    assert_eq!(events[0]["fields"], json!(["feature"]));
}

const WEB_LEAD: &str = "web-lead";
const API_LEAD: &str = "api-lead";
const WORKER: &str = "web-worker";

/// [`project`] with the lead of area `web` over label `web`, the lead of area `api` over label `api` and a task worker of `web`.
async fn project_with_areas() -> Harness {
    let mut h = project(&[]).await;
    give_role(&h.handle.store, WEB_LEAD, Role::AreaLead, Some("web")).await;
    give_role(&h.handle.store, API_LEAD, Role::AreaLead, Some("api")).await;
    give_role(&h.handle.store, WORKER, Role::TaskWorker, Some("web")).await;
    for agent in [WEB_LEAD, API_LEAD, WORKER] {
        h.connect(agent).await;
    }
    h
}

async fn plain_task(h: &Harness, label: &str) -> String {
    let created = h
        .call(
            MAIN,
            "create_task",
            json!({"title": "A task", "labels": [label]}),
        )
        .await;
    created["id"].as_str().unwrap().to_owned()
}

fn hint(error: &Value) -> &str {
    error["hint"].as_str().unwrap()
}

#[tokio::test]
async fn only_the_main_agent_or_a_human_takes_the_feature_mark_off() {
    let h = project_with_areas().await;
    let task = h
        .call(
            MAIN,
            "create_task",
            json!({"title": "Whole flow", "labels": ["web"], "feature": true}),
        )
        .await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let off = json!({"id": task, "feature": false});
    for agent in [WORKER, REVIEWER, WEB_LEAD, API_LEAD] {
        let refused = h.refused(agent, "update_task", off.clone()).await;
        assert_eq!(
            refused["code"],
            codes::MAIN_AGENT_REQUIRED,
            "{agent}: {refused}"
        );
        assert!(
            hint(&refused).contains("send_message"),
            "{agent}: {refused}"
        );
    }
    let refused = h.refused(LONER, "update_task", off.clone()).await;
    assert_eq!(refused["code"], codes::ORCHESTRATOR_REQUIRED, "{refused}");
    assert!(
        hint(&refused).contains("take the feature mark off"),
        "{refused}"
    );
    assert!(hint(&h.refused(WORKER, "update_task", off.clone()).await).contains("area lead"));
    assert!(hint(&h.refused(WEB_LEAD, "update_task", off.clone()).await).contains("main agent"));
    let view = h.call(MAIN, "get_task", json!({"id": task})).await;
    assert_eq!(view["feature"], true, "every refusal left the mark: {view}");

    h.call(MAIN, "update_task", off).await;
    let view = h.call(MAIN, "get_task", json!({"id": task})).await;
    assert!(view.get("feature").is_none(), "{view}");
}

#[tokio::test]
async fn the_feature_mark_goes_on_by_the_main_agent_or_the_lead_of_the_tasks_area_only() {
    let h = project_with_areas().await;
    let on = |task: &str| json!({"id": task, "feature": true});
    let create = |label: &str| json!({"title": "Whole flow", "labels": [label], "feature": true});

    let task = plain_task(&h, "web").await;
    for agent in [WORKER, REVIEWER, API_LEAD] {
        let refused = h.refused(agent, "update_task", on(&task)).await;
        assert_eq!(
            refused["code"],
            codes::MAIN_AGENT_REQUIRED,
            "{agent}: {refused}"
        );
        assert!(
            hint(&refused).contains("send_message"),
            "{agent}: {refused}"
        );
    }
    assert!(
        hint(&h.refused(API_LEAD, "update_task", on(&task)).await).contains("your area's label")
    );
    assert_eq!(
        h.refused(LONER, "update_task", on(&task)).await["code"],
        codes::ORCHESTRATOR_REQUIRED
    );
    for agent in [WORKER, REVIEWER, API_LEAD, LONER] {
        let refused = h.refused(agent, "create_task", create("web")).await;
        assert!(
            [codes::MAIN_AGENT_REQUIRED, codes::ORCHESTRATOR_REQUIRED]
                .contains(&refused["code"].as_str().unwrap()),
            "{agent}: {refused}"
        );
    }
    let view = h.call(MAIN, "get_task", json!({"id": task})).await;
    assert!(view.get("feature").is_none(), "nothing was marked: {view}");

    h.call(WEB_LEAD, "update_task", on(&task)).await;
    assert_eq!(
        h.call(MAIN, "get_task", json!({"id": task})).await["feature"],
        true
    );
    let made = h.call(WEB_LEAD, "create_task", create("web")).await;
    let view = h.call(MAIN, "get_task", json!({"id": made["id"]})).await;
    assert_eq!(view["feature"], true, "{view}");
    let by_main = plain_task(&h, "api").await;
    h.call(MAIN, "update_task", on(&by_main)).await;
    assert_eq!(
        h.call(MAIN, "get_task", json!({"id": by_main})).await["feature"],
        true
    );

    let tasks = |label: &str| json!({"tasks": [{"key": "f", "title": "Feature", "description": "Acceptance: whole flow", "labels": [label], "feature": true}]});
    let before = h.events().await.len();
    let refused = h.refused(WORKER, "create_task_plan", tasks("web")).await;
    assert!(refused["code"].is_string(), "{refused}");
    let refused = h.refused(API_LEAD, "create_task_plan", tasks("web")).await;
    assert!(refused["code"].is_string(), "{refused}");
    assert_eq!(
        h.events().await.len(),
        before,
        "a refused plan creates nothing"
    );
    let plan = h.call(API_LEAD, "create_task_plan", tasks("api")).await;
    let id = plan["tasks"][0]["id"].as_str().unwrap().to_owned();
    assert_eq!(
        h.call(MAIN, "get_task", json!({"id": id})).await["feature"],
        true
    );
}

fn card<'a>(board: &'a Value, task: &str) -> &'a Value {
    board["columns"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|column| column["cards"].as_array().unwrap())
        .find(|card| card["task"] == task)
        .unwrap_or_else(|| panic!("no card of {task}"))
}

/// The `flow_test_state` of `task` on its board card and in its task view, each `None` when the field is absent.
async fn states(h: &Harness, task: &str) -> (Option<String>, Option<String>) {
    let (status, board) = h
        .http(
            Method::GET,
            &format!("/api/v1/projects/{SLUG}/board"),
            None,
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{board}");
    let (status, view) = h
        .http(
            Method::GET,
            &format!("/api/v1/projects/{SLUG}/tasks/{task}"),
            None,
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{view}");
    let state = |value: &Value| {
        value
            .get("flow_test_state")
            .map(|state| state.as_str().expect("a string, never null").to_owned())
    };
    (state(card(&board, task)), state(&view))
}

async fn record(h: &Harness, task: &str, passed: bool) {
    h.project.clock().advance(Duration::from_secs(1)).unwrap();
    let (status, body) = h
        .http(
            Method::POST,
            &path(task),
            Some(&json!({"passed": passed, "evidence": "ran the flow"})),
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    h.project.clock().advance(Duration::from_secs(1)).unwrap();
}

#[tokio::test]
async fn the_board_card_and_the_task_view_show_the_flow_test_state_of_a_feature_parent() {
    let h = project(&[]).await;
    let plain = h
        .call(MAIN, "create_task", json!({"title": "Plain task"}))
        .await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let task = feature(&h, "Whole flow").await;
    let part = human_child(&h, &task).await;
    let empty = feature(&h, "No child").await;
    for id in [&plain, &task, &empty] {
        assert_eq!(states(&h, id).await, (None, None), "{id} has open work");
    }

    h.project.clock().advance(Duration::from_secs(1)).unwrap();
    complete(&h, &part).await;
    h.project.clock().advance(Duration::from_secs(1)).unwrap();
    let ready = Some("ready".to_owned());
    assert_eq!(states(&h, &task).await, (ready.clone(), ready.clone()));
    assert_eq!(states(&h, &plain).await, (None, None));

    record(&h, &task, false).await;
    let failed = Some("failed".to_owned());
    assert_eq!(states(&h, &task).await, (failed.clone(), failed));

    let fix = human_child(&h, &task).await;
    assert_eq!(
        states(&h, &task).await,
        (None, None),
        "a fix child that is not Done"
    );
    complete(&h, &fix).await;
    h.project.clock().advance(Duration::from_secs(1)).unwrap();
    assert_eq!(
        states(&h, &task).await,
        (ready.clone(), ready),
        "a fix child that is Done"
    );

    record(&h, &task, true).await;
    let passed = Some("passed".to_owned());
    assert_eq!(states(&h, &task).await, (passed.clone(), passed));
}
