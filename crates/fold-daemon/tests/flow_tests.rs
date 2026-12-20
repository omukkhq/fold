#![cfg(test)]

use std::time::Duration;

use axum::http::{Method, StatusCode};
use fold_core::roles::Role;
use fold_core::{HumanName, codes};
use fold_daemon::services::projects::ensure_human;
use fold_store::testing::execute;
use serde_json::{Value, json};

use crate::common::acceptance::{HUMAN, Harness, SLUG, main_copies_dir};
use crate::common::roles::{give_claim, give_role};

const MAIN: &str = "frontend";
const LEAD: &str = "backend";
const REVIEWER: &str = "review";
const LONER: &str = "loner";
const WAIT: Duration = Duration::from_secs(20);

fn path(task: &str) -> String {
    format!("/api/v1/projects/{SLUG}/tasks/{task}/flow-tests")
}

fn starts(task: &str) -> String {
    format!("/api/v1/projects/{SLUG}/tasks/{task}/flow-test-starts")
}

pub(crate) async fn human_start(h: &Harness, task: &str) -> Value {
    let (status, start) = h.http(Method::POST, &starts(task), None, HUMAN).await;
    assert_eq!(status, StatusCode::CREATED, "{start}");
    assert!(start["origin"].as_str().is_some_and(|s| !s.is_empty()));
    assert_eq!(
        start,
        json!({"origin": start["origin"], "revision": start["revision"]}),
        "a human start returns no checkout path or private identifiers"
    );
    start
}

pub(crate) fn copy_report(task: &str, copy: &Value, passed: bool, evidence: &str) -> Value {
    json!({
        "task": task, "copy": copy["copy"], "origin": copy["origin"],
        "passed": passed, "evidence": evidence
    })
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

pub(crate) async fn ready_feature(h: &Harness, title: &str) -> String {
    let task = feature(h, title).await;
    let part = human_child(h, &task).await;
    complete(h, &part).await;
    task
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
    let h = project_with_areas().await;
    let task = ready_feature(&h, "Whole flow").await;
    let copy = h.call(MAIN, "create_main_copy", json!({})).await;
    let arguments = copy_report(&task, &copy, true, "ran it");
    let lead = h.refused(LEAD, "record_flow_test", arguments.clone()).await;
    assert_eq!(lead["code"], codes::MAIN_AGENT_REQUIRED, "{lead}");
    let lead_hint = lead["hint"].as_str().unwrap();
    assert!(
        lead_hint.contains("send_message") && lead_hint.contains("record_flow_test"),
        "{lead_hint}"
    );
    let reviewer = h
        .refused(REVIEWER, "record_flow_test", arguments.clone())
        .await;
    assert_eq!(reviewer["code"], codes::MAIN_AGENT_REQUIRED, "{reviewer}");
    let reviewer_hint = reviewer["hint"].as_str().unwrap();
    assert!(
        reviewer_hint.contains("area lead") && reviewer_hint.contains("review lead"),
        "{reviewer_hint}"
    );
    let worker = h
        .refused(WORKER, "record_flow_test", arguments.clone())
        .await;
    assert_eq!(worker["code"], codes::MAIN_AGENT_REQUIRED, "{worker}");
    assert!(hint(&worker).contains("area lead"), "{worker}");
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
    let copy = h.call(MAIN, "create_main_copy", json!({})).await;
    let args = |task: &str| copy_report(task, &copy, true, "ran it");

    let not_feature = h.refused(MAIN, "record_flow_test", args(&plain)).await;
    assert_eq!(
        not_feature["code"],
        codes::TASK_NOT_FEATURE_PARENT,
        "{not_feature}"
    );
    assert!(not_feature["hint"].as_str().unwrap().contains("get_task"));
    let (status, body) = h.http(Method::POST, &starts(&plain), None, HUMAN).await;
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
        let (status, body) = h.http(Method::POST, &starts(task), None, HUMAN).await;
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
    let start = human_start(&h, &open).await;
    for evidence in ["   ", &"x".repeat(20_001)] {
        let (status, body) = h
            .http(
                Method::POST,
                &path(&open),
                Some(&json!({"origin": start["origin"], "passed": true, "evidence": evidence})),
                HUMAN,
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(body["error"]["code"], codes::INVALID_REQUEST);
    }
    let view = h.call(MAIN, "get_task", json!({"id": open})).await;
    assert_eq!(view["flow_tests"], json!([]), "{view}");

    h.call(MAIN, "archive_task", json!({"id": open})).await;
    let report = json!({"origin": start["origin"], "passed": true, "evidence": "ran it"});
    for (url, body) in [(starts(&open), None), (path(&open), Some(&report))] {
        let (status, error) = h.http(Method::POST, &url, body, HUMAN).await;
        assert_eq!(status, StatusCode::CONFLICT, "{error}");
        assert_eq!(error["error"]["code"], codes::TASK_CLOSED, "{error}");
    }
}

#[tokio::test]
async fn a_changed_web_session_cannot_start_a_test_for_the_previous_person() {
    let h = project(&[]).await;
    let task = ready_feature(&h, "Sign in").await;
    let url = starts(&task);
    let request = json!({"expected_human": HUMAN});
    let (status, error) = h.http(Method::POST, &url, Some(&request), "bea").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{error}");
    assert_eq!(error["error"]["code"], codes::AUTH_REQUIRED, "{error}");
    let origins: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM flow_test_origins")
        .fetch_one(h.handle.store.read())
        .await
        .unwrap();
    assert_eq!(origins, 0, "a refused start issues no test reference");

    let (status, start) = h.http(Method::POST, &url, Some(&request), HUMAN).await;
    assert_eq!(status, StatusCode::CREATED, "{start}");
    assert_eq!(start["revision"], "r1");
    assert!(start["origin"].as_str().is_some_and(|s| !s.is_empty()));
}

#[tokio::test]
async fn clearing_the_feature_mark_keeps_history_but_not_a_current_flow_verdict() {
    let h = project(&[]).await;
    let task = ready_feature(&h, "Sign in").await;
    let copy = h.call(MAIN, "create_main_copy", json!({})).await;
    let evidence = "A valid invitation failed to start a session";
    let report = copy_report(&task, &copy, false, evidence);
    h.call(MAIN, "record_flow_test", report).await;
    let before = h.call(MAIN, "get_task", json!({"id": task})).await;
    assert_eq!(before["flow_tests"][0]["current"], true, "{before}");

    h.call(MAIN, "update_task", json!({"id": task, "feature": false}))
        .await;
    let mcp = h.call(MAIN, "get_task", json!({"id": task})).await;
    let (status, http) = h
        .http(
            Method::GET,
            &format!("/api/v1/projects/{SLUG}/tasks/{task}"),
            None,
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{http}");
    for view in [&http, &mcp] {
        assert!(view.get("flow_test_state").is_none(), "{view}");
        let history = view["flow_tests"].as_array().unwrap();
        assert_eq!(history.len(), 1, "{view}");
        let test = &history[0];
        assert_eq!(test["origin"], copy["origin"]);
        assert_eq!(test["revision"], "r1");
        assert_eq!(test["evidence"], evidence);
        assert_eq!(test["result"], "failed");
        assert_eq!(test["current"], false);
    }
}

#[tokio::test]
async fn a_human_records_a_flow_test_through_the_route_and_the_view_lists_it() {
    let mut h = project(&[]).await;
    let task = ready_feature(&h, "Whole flow").await;
    let start = human_start(&h, &task).await;
    assert_eq!(start["revision"], "r1");
    assert!(!main_copies_dir(&h.project).join(SLUG).join("r1-1").exists());

    let report = json!({"origin": start["origin"], "passed": true, "evidence": "Signed in"});
    let (status, view) = h
        .http(Method::POST, &path(&task), Some(&report), HUMAN)
        .await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(view["status"], "done", "{view}");
    assert_eq!(view["feature"], true);
    assert_eq!(
        view["flow_tests"],
        json!([{
            "result": "passed", "evidence": "Signed in", "by": format!("human:{HUMAN}"),
            "at": view["flow_tests"][0]["at"], "origin": start["origin"], "revision": "r1",
            "current": true
        }])
    );

    h.restart().await;
    let (status, retry) = h
        .http(Method::POST, &path(&task), Some(&report), HUMAN)
        .await;
    assert_eq!(status, StatusCode::OK, "{retry}");
    assert_eq!(retry["flow_tests"], view["flow_tests"]);
    for (field, changed) in [
        ("passed", json!(false)),
        ("evidence", json!("different run")),
    ] {
        let mut conflict = report.clone();
        conflict[field] = changed;
        let (status, error) = h
            .http(Method::POST, &path(&task), Some(&conflict), HUMAN)
            .await;
        assert_eq!(status, StatusCode::CONFLICT, "{error}");
        assert_eq!(error["error"]["code"], "flow_origin_conflict", "{error}");
    }
    assert_eq!(h.completions(&task).await, 1);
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
async fn an_origin_cannot_cross_projects_people_tasks_or_the_copy_and_human_boundary() {
    let h = project(&[]).await;
    let other = project(&[]).await;
    let task = ready_feature(&h, "Sign in").await;
    let elsewhere = ready_feature(&other, "Sign in").await;
    assert_eq!(task, elsewhere);
    let second = ready_feature(&h, "Sign out").await;
    ensure_human(
        h.project.registry(),
        h.project.clock(),
        &HumanName::parse("bob").unwrap(),
    )
    .await
    .unwrap();

    let start = human_start(&h, &task).await;
    let foreign = human_start(&other, &elsewhere).await;
    let copy = h.call(MAIN, "create_main_copy", json!({})).await;
    let foreign_copy = other.call(MAIN, "create_main_copy", json!({})).await;
    assert_eq!(copy["copy"], foreign_copy["copy"]);
    let next = h.call(MAIN, "create_main_copy", json!({})).await;

    let report = |source: &Value| {
        json!({
            "origin": source["origin"], "passed": true, "evidence": "r1: signed in"
        })
    };
    for (target, who, body) in [
        (
            &task,
            HUMAN,
            json!({"passed": true, "evidence": "r1: signed in"}),
        ),
        (&task, HUMAN, report(&foreign)),
        (&task, HUMAN, report(&copy)),
        (&task, "bob", report(&start)),
        (&second, HUMAN, report(&start)),
    ] {
        let (status, error) = h.http(Method::POST, &path(target), Some(&body), who).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{who} {target}: {error}");
        assert_eq!(error["error"]["code"], "flow_origin_invalid", "{error}");
    }
    for (name, origin) in [
        (&copy["copy"], &start["origin"]),
        (&copy["copy"], &foreign_copy["origin"]),
        (&copy["copy"], &next["origin"]),
        (&copy["path"], &copy["origin"]),
        (&copy["copy"], &copy["copy"]),
    ] {
        let error = h.refused(MAIN, "record_flow_test", json!({
            "task": task, "copy": name, "origin": origin, "passed": true, "evidence": "r1: signed in"
        })).await;
        assert_eq!(error["code"], "flow_origin_invalid", "{error}");
    }
    assert!(
        !h.events()
            .await
            .iter()
            .any(|e| e.kind == "flow_test.recorded")
    );
    let (status, accepted) = h
        .http(Method::POST, &path(&task), Some(&report(&start)), HUMAN)
        .await;
    assert_eq!(status, StatusCode::OK, "{accepted}");
    assert_eq!(accepted["status"], "done");
}

#[tokio::test]
async fn late_reports_never_overwrite_a_newer_verdict_even_at_the_same_revision_and_time() {
    let h = project(&[]).await;
    let task = ready_feature(&h, "Sign in").await;
    let old = h.call(MAIN, "create_main_copy", json!({})).await;
    record(&h, &task, false).await;
    let late = h
        .refused(
            MAIN,
            "record_flow_test",
            copy_report(&task, &old, true, "Signed in"),
        )
        .await;
    assert_eq!(late["code"], "flow_origin_stale", "{late}");
    assert_eq!(
        states(&h, &task).await,
        (Some("failed".into()), Some("failed".into()))
    );
    assert_eq!(h.completions(&task).await, 0);

    let slow = human_start(&h, &task).await;
    let fresh = h.call(MAIN, "create_main_copy", json!({})).await;
    let pass = copy_report(&task, &fresh, true, "Signed in");
    h.call(MAIN, "record_flow_test", pass).await;
    let (status, error) = h
        .http(
            Method::POST,
            &path(&task),
            Some(
                &json!({"origin": slow["origin"], "passed": false, "evidence": "Session expired"}),
            ),
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    assert_eq!(error["error"]["code"], "flow_origin_stale", "{error}");
    assert_eq!(
        states(&h, &task).await,
        (Some("passed".into()), Some("passed".into()))
    );
    let view = h.call(MAIN, "get_task", json!({"id": task})).await;
    let tests = view["flow_tests"].as_array().unwrap();
    assert_eq!(tests.len(), 2, "{view}");
    assert_eq!(tests[0]["at"], tests[1]["at"]);
    assert_eq!(tests[0]["origin"], fresh["origin"]);
    assert_eq!(tests[0]["current"], true);
    assert_eq!(tests[1]["current"], false);
    assert_eq!(tests[1]["result"], "failed");
}

#[tokio::test]
async fn a_failed_completion_rolls_back_the_verdict_event_and_receipt_together() {
    let h = project(&[]).await;
    let task = ready_feature(&h, "Sign in").await;
    let start = human_start(&h, &task).await;
    let report = json!({"origin": start["origin"], "passed": true, "evidence": "Signed in"});
    execute(&h.handle.store, "CREATE TRIGGER reject_completion BEFORE INSERT ON events WHEN NEW.type = 'task.completed' BEGIN SELECT RAISE(ABORT, 'no event'); END;").await;
    let (status, error) = h
        .http(Method::POST, &path(&task), Some(&report), HUMAN)
        .await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{error}");
    assert_eq!(h.completions(&task).await, 0);
    assert!(
        !h.events()
            .await
            .iter()
            .any(|e| e.kind == "flow_test.recorded")
    );
    let view = h.call(MAIN, "get_task", json!({"id": task})).await;
    assert_eq!(view["flow_tests"], json!([]), "{view}");

    execute(&h.handle.store, "DROP TRIGGER reject_completion").await;
    let (status, retry) = h
        .http(Method::POST, &path(&task), Some(&report), HUMAN)
        .await;
    assert_eq!(status, StatusCode::OK, "{retry}");
    assert_eq!(retry["status"], "done");
    assert_eq!(retry["flow_tests"][0]["current"], true);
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
            notice.ends_with(
                "then call record_flow_test with its copy and origin, the result and the evidence."
            ),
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
    let start = human_start(h, task).await;
    let (status, body) = h
        .http(
            Method::POST,
            &path(task),
            Some(&json!({"origin": start["origin"], "passed": passed, "evidence": "ran the flow"})),
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

#[tokio::test]
async fn recomputation_does_not_reuse_a_pass_after_a_human_child_reopens_and_finishes_again() {
    let h = project(&[]).await;
    let task = feature(&h, "Sign in").await;
    let part = human_child(&h, &task).await;
    let step = h
        .call(
            MAIN,
            "add_checklist_item",
            json!({"task": task, "text": "Release notes"}),
        )
        .await;
    complete(&h, &part).await;
    // The unticked plain step keeps the parent open despite its passing flow test.
    record(&h, &task, true).await;
    assert_eq!(
        states(&h, &task).await,
        (Some("passed".into()), Some("passed".into()))
    );
    assert_eq!(h.completions(&task).await, 0);
    let pending = human_start(&h, &task).await;
    let report = json!({"origin": pending["origin"], "passed": true, "evidence": "Signed in"});

    let (status, reopened) = h
        .http(
            Method::POST,
            &format!("/api/v1/projects/{SLUG}/tasks/{part}/reopen"),
            None,
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reopened}");
    assert_eq!(states(&h, &task).await, (None, None));
    let (status, open) = h
        .http(Method::POST, &path(&task), Some(&report), HUMAN)
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{open}");
    assert_eq!(open["error"]["code"], codes::FEATURE_CHILDREN_NOT_DONE);
    complete(&h, &part).await;
    h.call(
        MAIN,
        "update_checklist_item",
        json!({"id": step["item"], "done": true}),
    )
    .await;
    let (status, stale) = h
        .http(Method::POST, &path(&task), Some(&report), HUMAN)
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{stale}");
    assert_eq!(stale["error"]["code"], "flow_origin_stale");
    assert_eq!(
        states(&h, &task).await,
        (Some("ready".into()), Some("ready".into()))
    );
    let view = h.call(MAIN, "get_task", json!({"id": task})).await;
    assert_eq!(view["flow_tests"][0]["current"], false, "{view}");
    assert_eq!(view["waits_for"]["kind"], "flow_test", "{view}");
    assert_eq!(h.completions(&task).await, 0);
    record(&h, &task, true).await;
    assert_eq!(h.completions(&task).await, 1);
}

#[tokio::test]
async fn a_lead_check_and_a_nested_feature_completion_each_require_a_fresh_copy() {
    let h = project_with_areas().await;
    let outer = feature(&h, "Launch the store").await;
    let inner = h
        .call(
            MAIN,
            "create_task",
            json!({
                "title": "Checkout", "parent": outer, "labels": ["web"], "feature": true
            }),
        )
        .await;
    let inner = inner["id"].as_str().unwrap();
    let design = h.call(MAIN, "create_task", json!({
        "title": "Draw the receipt", "kind": "no_proposal", "parent": inner, "labels": ["web"]
    })).await;
    let task = design["id"].as_str().unwrap();
    give_claim(
        &h.handle.store,
        WORKER,
        task.parse().unwrap(),
        h.project.now(),
    )
    .await;
    h.call(
        WORKER,
        "report_task",
        json!({"id": task, "note": "Drew the receipt"}),
    )
    .await;

    let before_check = h.call(MAIN, "create_main_copy", json!({})).await;
    h.call(WEB_LEAD, "complete_task", json!({"id": task})).await;
    let stale = h
        .refused(
            MAIN,
            "record_flow_test",
            copy_report(inner, &before_check, true, "Checked out"),
        )
        .await;
    assert_eq!(stale["code"], "flow_origin_stale", "{stale}");
    let before_inner = h.call(MAIN, "create_main_copy", json!({})).await;
    record(&h, inner, true).await;
    assert_eq!(h.completions(inner).await, 1);
    let stale = h
        .refused(
            MAIN,
            "record_flow_test",
            copy_report(&outer, &before_inner, true, "Placed an order"),
        )
        .await;
    assert_eq!(stale["code"], "flow_origin_stale", "{stale}");
    assert_eq!(h.completions(&outer).await, 0);
    record(&h, &outer, true).await;
    assert_eq!(h.completions(&outer).await, 1);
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

    complete(&h, &part).await;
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
    assert_eq!(
        states(&h, &task).await,
        (ready.clone(), ready),
        "a fix child that is Done"
    );

    record(&h, &task, true).await;
    let passed = Some("passed".to_owned());
    assert_eq!(states(&h, &task).await, (passed.clone(), passed));
}
