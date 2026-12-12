#![cfg(test)]

use fold_core::policy::{HUMAN_REVIEW_ALL_REASON, MAIN_AREA_REASON};
use serde_json::{Value, json};

use fold_daemon::services::tasks::CONFIG_UNREAD_REASON;

use crate::common::acceptance::{Harness, StoredEvent};

const MAIN: &str = "frontend";
const LEAD: &str = "backend";

/// `frontend` is the main agent and `backend` leads its area of the work.
async fn harness() -> Harness {
    let mut h = Harness::start_without_leads().await;
    h.make_main(MAIN).await;
    h.lead_area(LEAD).await;
    h
}

const SECTION: &str = "\n[review]\n";

/// Writes `review.human_review_all` as the last section of the project's `.fold/config.toml`, keeping the rest of the file.
fn set_review_all(h: &Harness, on: bool) {
    let path = h.project.paths().config();
    let text = std::fs::read_to_string(&path).unwrap_or_default();
    let rest = text.split(SECTION).next().unwrap_or_default();
    std::fs::write(path, format!("{rest}{SECTION}human_review_all = {on}\n")).unwrap();
}

async fn mark_of(h: &Harness, task: &str) -> Value {
    h.call(MAIN, "get_task", json!({"id": task})).await["human_review"].clone()
}

/// The `task.human_review_set` events of `task`.
async fn marks_set(h: &Harness, task: &str) -> Vec<StoredEvent> {
    h.events()
        .await
        .into_iter()
        .filter(|event| {
            event.kind == "task.human_review_set" && event.task.as_deref() == Some(task)
        })
        .collect()
}

/// Panics unless `task` carries the setting's mark, set by fold with one `task.human_review_set`.
async fn assert_setting_mark(h: &Harness, task: &str) {
    let mark = mark_of(h, task).await;
    assert_eq!(mark["reason"], HUMAN_REVIEW_ALL_REASON, "{task}: {mark}");
    assert_eq!(mark["set_by"], "fold", "{task}: {mark}");
    let events = marks_set(h, task).await;
    assert_eq!(events.len(), 1, "{task}");
    assert_eq!(events[0].actor, "fold");
    assert_eq!(events[0].data["reason"], HUMAN_REVIEW_ALL_REASON);
    assert_eq!(events[0].data["set_by"], "fold");
}

fn planned_id(created: &Value, key: &str) -> String {
    created["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|task| task["key"] == key)
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[tokio::test]
async fn create_task_marks_a_new_proposal_task_only_while_the_setting_is_on() {
    let h = harness().await;
    let off = h.create_task_for(MAIN, LEAD, "Before the setting").await;
    assert_eq!(mark_of(&h, &off).await, Value::Null);

    set_review_all(&h, true);
    let by_main = h.create_task_for(MAIN, LEAD, "Serve the board").await;
    assert_setting_mark(&h, &by_main).await;
    let by_lead = h.create_task_for(LEAD, LEAD, "Store the board").await;
    assert_setting_mark(&h, &by_lead).await;
    // The setting marks new tasks only: the task made before it stays unmarked.
    assert_eq!(mark_of(&h, &off).await, Value::Null);
    let report = h
        .call(
            MAIN,
            "create_task",
            json!({"title": "Count the users", "labels": Harness::work_labels_of(LEAD), "kind": "no_proposal"}),
        )
        .await;
    let report = report["id"].as_str().unwrap();
    assert_eq!(mark_of(&h, report).await, Value::Null);
    assert!(marks_set(&h, report).await.is_empty());

    set_review_all(&h, false);
    let later = h.create_task_for(MAIN, LEAD, "After the setting").await;
    assert_eq!(mark_of(&h, &later).await, Value::Null);
    assert_setting_mark(&h, &by_main).await;
}

#[tokio::test]
async fn a_new_task_of_main_keeps_the_setting_mark_when_it_leaves_main() {
    let h = harness().await;
    set_review_all(&h, true);
    let created = h
        .call(
            MAIN,
            "create_task",
            json!({"title": "Write the notes", "labels": ["main"]}),
        )
        .await;
    let task = created["id"].as_str().unwrap().to_owned();
    assert_setting_mark(&h, &task).await;

    h.call(
        MAIN,
        "update_task",
        json!({"id": task, "labels": Harness::work_labels_of(LEAD)}),
    )
    .await;
    assert_setting_mark(&h, &task).await;
    assert!(
        h.events()
            .await
            .iter()
            .all(|event| !(event.kind == "task.human_review_cleared"
                && event.task.as_deref() == Some(task.as_str()))),
        "the setting's mark is not fold's mark of Main"
    );
}

#[tokio::test]
async fn a_task_that_comes_into_main_keeps_its_mark_of_main_with_the_setting_off() {
    let h = harness().await;
    let created = h
        .call(
            MAIN,
            "create_task",
            json!({"title": "Write the notes", "labels": ["main"]}),
        )
        .await;
    let task = created["id"].as_str().unwrap().to_owned();
    assert_eq!(mark_of(&h, &task).await["reason"], MAIN_AREA_REASON);
}

#[tokio::test]
async fn create_task_plan_marks_its_proposal_tasks_and_keeps_a_planned_mark() {
    let h = harness().await;
    let plan = |suffix: &str| {
        json!({"tasks": [
            {"key": "api", "title": format!("Serve it {suffix}"), "description": "Acceptance: it serves", "labels": Harness::work_labels_of(LEAD)},
            {"key": "named", "title": format!("Check it {suffix}"), "description": "Acceptance: it checks", "labels": Harness::work_labels_of(LEAD), "human_review": {"reason": "the user reads the checks"}},
            {"key": "notes", "title": format!("Write it {suffix}"), "description": "Acceptance: it is written", "labels": ["main"]},
            {"key": "count", "title": format!("Count it {suffix}"), "description": "Acceptance: it is counted", "labels": Harness::work_labels_of(LEAD), "kind": "no_proposal"},
        ]})
    };
    let off = h.call(MAIN, "create_task_plan", plan("off")).await;
    assert_eq!(mark_of(&h, &planned_id(&off, "api")).await, Value::Null);
    assert_eq!(
        mark_of(&h, &planned_id(&off, "notes")).await["reason"],
        MAIN_AREA_REASON
    );

    set_review_all(&h, true);
    let on = h.call(MAIN, "create_task_plan", plan("on")).await;
    assert_setting_mark(&h, &planned_id(&on, "api")).await;
    assert_setting_mark(&h, &planned_id(&on, "notes")).await;
    let named = planned_id(&on, "named");
    assert_eq!(
        mark_of(&h, &named).await["reason"],
        "the user reads the checks"
    );
    assert_eq!(marks_set(&h, &named).await.len(), 1);
    assert_eq!(mark_of(&h, &planned_id(&on, "count")).await, Value::Null);
}

#[tokio::test]
async fn the_setting_wins_over_main_approves_and_the_plan_is_not_refused() {
    let h = harness().await;
    let plan = |title: &str| {
        json!({"tasks": [
            {"key": "own", "title": title, "description": "Acceptance: .gitignore lists target", "labels": ["main"], "main_approves": true},
        ]})
    };
    let off = h
        .call(MAIN, "create_task_plan", plan("Ignore it off"))
        .await;
    let off = planned_id(&off, "own");
    assert_eq!(mark_of(&h, &off).await, Value::Null);
    assert!(marks_set(&h, &off).await.is_empty());

    set_review_all(&h, true);
    let on = h.call(MAIN, "create_task_plan", plan("Ignore it on")).await;
    assert_setting_mark(&h, &planned_id(&on, "own")).await;
}

#[tokio::test]
async fn a_published_draft_marks_its_proposal_tasks_while_the_setting_is_on() {
    let h = harness().await;
    for (draft, on) in [("off", false), ("on", true)] {
        set_review_all(&h, on);
        h.call(
            MAIN,
            "create_task_plan",
            json!({"draft": draft, "tasks": [
                {"key": "db", "title": format!("Store it {draft}"), "description": "Acceptance: it stores", "labels": Harness::work_labels_of(LEAD)},
            ]}),
        )
        .await;
        let published = h
            .call(
                MAIN,
                "publish_task_plan",
                json!({"draft": draft, "summary": "One task", "approval": "Go ahead"}),
            )
            .await;
        let task = published["tasks"][0]["id"].as_str().unwrap().to_owned();
        if on {
            assert_setting_mark(&h, &task).await;
        } else {
            assert_eq!(mark_of(&h, &task).await, Value::Null);
        }
    }
}

#[tokio::test]
async fn the_tasks_of_an_agent_request_get_the_setting_mark() {
    let h = Harness::start_without_roles().await;
    crate::common::roles::give_role(
        &h.handle.store,
        "review",
        fold_core::roles::Role::AreaLead,
        None,
    )
    .await;
    for (request, on) in [("RQ-1", false), ("RQ-2", true)] {
        set_review_all(&h, on);
        h.call(
            "backend",
            "create_request",
            json!({"body": format!("Saving a task with an empty title gives a 500 error ({request}).")}),
        )
        .await;
        h.call(
            "review",
            "claim_request",
            json!({"id": request, "kind": "bug", "title": "Empty task title fails"}),
        )
        .await;
        h.call(
            "review",
            "submit_request_draft",
            json!({"id": request, "cards": [
                {"key": "fix", "title": "Refuse an empty title", "description": "Acceptance: refused"}
            ]}),
        )
        .await;
        let approved = h
            .call(
                "backend",
                "approve_request_draft",
                json!({"id": request, "expected_version": 1}),
            )
            .await;
        let task = approved["tasks"][0].as_str().unwrap().to_owned();
        let mark = h.call("backend", "get_task", json!({"id": task})).await["human_review"].clone();
        if on {
            assert_eq!(mark["reason"], HUMAN_REVIEW_ALL_REASON, "{mark}");
            assert_eq!(mark["set_by"], "fold", "{mark}");
            assert_eq!(marks_set(&h, &task).await.len(), 1);
        } else {
            assert_eq!(mark, Value::Null);
        }
    }
}

#[tokio::test]
async fn a_config_fold_cannot_read_marks_a_new_proposal_task_and_the_creation_succeeds() {
    let h = harness().await;
    std::fs::write(
        h.project.paths().config(),
        "[review]\nhuman_review_all = \"yes\"\n",
    )
    .unwrap();
    let task = h.create_task_for(MAIN, LEAD, "Serve it").await;
    let planned = h
        .call(
            MAIN,
            "create_task_plan",
            json!({"tasks": [
                {"key": "notes", "title": "Write it", "description": "Acceptance: it is written", "labels": ["main"]},
                {"key": "count", "title": "Count it", "description": "Acceptance: it is counted", "labels": Harness::work_labels_of(LEAD), "kind": "no_proposal"},
            ]}),
        )
        .await;
    for task in [task, planned_id(&planned, "notes")] {
        let mark = mark_of(&h, &task).await;
        assert_eq!(mark["reason"], CONFIG_UNREAD_REASON, "{task}: {mark}");
        assert_eq!(mark["set_by"], "fold", "{task}: {mark}");
        let events = marks_set(&h, &task).await;
        assert_eq!(events.len(), 1, "{task}");
        assert_eq!(events[0].data["reason"], CONFIG_UNREAD_REASON);
    }
    assert_eq!(
        mark_of(&h, &planned_id(&planned, "count")).await,
        Value::Null
    );
}
