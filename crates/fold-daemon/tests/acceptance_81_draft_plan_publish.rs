#![cfg(test)]

use axum::http::{Method, StatusCode};
use serde_json::{Value, json};

use crate::common::acceptance::{HUMAN, Harness};

const MAIN: &str = "frontend";

/// Three parts of 50, 40 and 20 tasks: in each part every task needs the next one, the last task of a part needs the first task of the part after it, and the first task of a later part needs a task of the part before it, so the needs cross the parts both ways. Each task of the last part is a child of `p0-0`.
fn part(index: usize, size: usize, sizes: &[usize]) -> Value {
    let tasks: Vec<Value> = (0..size)
        .map(|n| {
            let mut needs = Vec::new();
            if n + 1 < size {
                needs.push(format!("p{index}-{}", n + 1));
            } else if index + 1 < sizes.len() {
                needs.push(format!("p{}-0", index + 1));
            }
            let mut task = json!({
                "key": format!("p{index}-{n}"),
                "title": format!("Step {n} of part {index}"),
                "description": "Acceptance: check it",
                "needs": needs,
            });
            if index == 2 {
                task["parent"] = json!("p0-0");
            }
            task
        })
        .collect();
    Value::Array(tasks)
}

/// Acceptance 81, a draft plan publishes in one step: the main agent writes a plan of 110 tasks as a draft in three parts whose needs and parents name each other's keys, more than one `create_task_plan` call may hold. No task shows in the graph while it is a draft. A dry run finds no problem and creates nothing. The publication creates all 110 tasks with their edges and parent links at once, and the plan record names the approval and links every task, in `get_task_plan` and over HTTP.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn acceptance_81_a_draft_of_parts_that_name_each_other_publishes_at_once() {
    let h = Harness::start_without_leads().await;
    h.make_main(MAIN).await;
    let sizes = [50, 40, 20];
    for (index, size) in sizes.iter().enumerate() {
        let added = h
            .call(
                MAIN,
                "create_task_plan",
                json!({"draft": "release", "tasks": part(index, *size, &sizes)}),
            )
            .await;
        assert_eq!(added["added"], *size);
    }
    let graph = h.call(MAIN, "get_task_graph", json!({})).await;
    assert!(graph["tasks"].as_array().unwrap().is_empty(), "{graph}");
    let dry = h
        .call(
            MAIN,
            "publish_task_plan",
            json!({"draft": "release", "dry_run": true}),
        )
        .await;
    assert_eq!(dry["tasks"], 110);
    assert_eq!(dry["ready"], true, "{dry}");
    let graph = h.call(MAIN, "get_task_graph", json!({})).await;
    assert!(graph["tasks"].as_array().unwrap().is_empty(), "{graph}");

    let published = h
        .call(
            MAIN,
            "publish_task_plan",
            json!({"draft": "release", "summary": "The release in 110 steps", "approval": "Yes, publish it"}),
        )
        .await;
    let created = published["tasks"].as_array().unwrap();
    assert_eq!(created.len(), 110);
    let id_of = |key: &str| {
        created
            .iter()
            .find(|task| task["key"] == key)
            .unwrap_or_else(|| panic!("no task for {key}"))["id"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let graph = h.call(MAIN, "get_task_graph", json!({})).await;
    assert_eq!(graph["tasks"].as_array().unwrap().len(), 110);
    let last_of_first = h
        .call(MAIN, "get_task", json!({"id": id_of("p0-49")}))
        .await;
    assert_eq!(last_of_first["needs"][0]["id"], id_of("p1-0"));
    let root = h.call(MAIN, "get_task", json!({"id": id_of("p0-0")})).await;
    let needed: Vec<&str> = root["needs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|edge| edge["id"].as_str().unwrap())
        .collect();
    assert!(needed.contains(&id_of("p0-1").as_str()), "{root}");
    assert!(needed.contains(&id_of("p2-19").as_str()), "{root}");
    assert_eq!(root["progress"]["total"], 20);
    let leaf = h
        .call(MAIN, "get_task", json!({"id": id_of("p2-19")}))
        .await;
    assert_eq!(leaf["status"], "todo");

    let record = h
        .call(MAIN, "get_task_plan", json!({"name": "release"}))
        .await;
    assert_eq!(record["state"], "published");
    assert_eq!(record["approval"], "Yes, publish it");
    assert_eq!(record["tasks"].as_array().unwrap().len(), 110);
    let (status, body) = h
        .http(
            Method::GET,
            &format!("/api/v1/projects/demo/tasks/{}/plan", id_of("p1-7")),
            None,
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["plan"]["name"], "release");
    assert_eq!(body["plan"]["summary"], "The release in 110 steps");
    assert_eq!(body["plan"]["tasks"].as_array().unwrap().len(), 110);
}
