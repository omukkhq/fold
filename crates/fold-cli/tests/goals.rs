#![cfg(test)]

use std::process::Output;

use serde_json::{Value, json};

use crate::common::{DaemonGuard, Host, daemons, feed};

async fn run(host: &Host, args: &[&str], input: Option<&Value>) -> Output {
    run_as(host, "ana", args, input).await
}

async fn run_as(host: &Host, human: &str, args: &[&str], input: Option<&Value>) -> Output {
    let mut child = host
        .fold(args, &host.root)
        .env("FOLD_HUMAN", human)
        .spawn()
        .unwrap();
    if let Some(request) = input {
        feed(&mut child, &request.to_string()).await;
    }
    child.wait_with_output().await.unwrap()
}

fn success(output: Output) -> String {
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout).unwrap()
}

#[tokio::test]
async fn goal_revisions_keep_the_original_and_its_milestone_readable() {
    let host = Host::new().await;
    let mut request = json!({
        "request_key": "offline",
        "expected_goal_version": 0,
        "draft": {
            "outcome": "Edit offline",
            "rationale": "Protect work",
            "constraints": ["Keep the API"],
            "exclusions": ["Hosted queue"],
            "criteria": [
                {"key": "C1", "required": true, "proof": "check", "expect": "Edits persist", "target": "storage"},
                {"key": "C2", "required": false, "proof": "flow", "expect": "Sync\nexactly once", "target": "editor"}
            ],
            "milestones": [
                {"key": "save", "outcome": "Recover pending edits", "criteria": ["C1"], "needs": []},
                {"key": "sync", "outcome": "Sync on reconnect", "criteria": ["C2"], "needs": ["save"]}
            ]
        }
    });
    std::fs::write(host.root.join("goal.json"), request.to_string()).unwrap();
    let new = run(&host, &["goal", "new", "--file", "goal.json"], None).await;
    let guard = DaemonGuard(daemons(&host.default_socket()));
    let original = success(new);
    assert!(original.contains("G-1 v1  Edit offline"), "{original}");
    assert!(original.contains("draft by @ana"), "{original}");
    assert!(original.contains("MS-2 (sync)"), "{original}");
    assert!(original.contains("needs MS-1 (save)"), "{original}");
    assert!(original.contains("Sync\\nexactly once"), "{original}");

    request["request_key"] = json!("local-only");
    request["expected_goal_version"] = json!(1);
    request["draft"]["outcome"] = json!("Keep edits local");
    request["draft"]["milestones"].as_array_mut().unwrap().pop();
    let revise = ["goal", "revise", "G-1", "--json"];
    let revised = success(run(&host, &revise, Some(&request)).await);
    let body: Value = serde_json::from_str(&revised).unwrap();
    assert_eq!(body["summary"]["version"], 2);
    assert_eq!(body["draft"], request["draft"]);
    assert_eq!(body["milestone_ids"], json!({"save": "MS-1"}));
    assert_eq!(success(run(&host, &revise, Some(&request)).await), revised);

    request["request_key"] = json!("offline");
    let conflict = run(&host, &revise, Some(&request)).await;
    assert!(!conflict.status.success());
    let error = String::from_utf8_lossy(&conflict.stderr);
    assert!(
        error.contains("goal_request_conflict") && error.contains("G-1 version 1"),
        "{error}"
    );
    request["request_key"] = json!("stale");
    let stale = run(&host, &revise, Some(&request)).await;
    assert!(
        !stale.status.success() && stale.stdout.is_empty(),
        "{stale:?}"
    );
    assert!(
        String::from_utf8_lossy(&stale.stderr).contains("goal_version_stale"),
        "{stale:?}"
    );
    let latest = success(run(&host, &["goal", "show", "G-1"], None).await);
    assert!(latest.contains("G-1 v2  Keep edits local"), "{latest}");
    assert!(!latest.contains("MS-2"), "{latest}");
    let earlier = success(run(&host, &["goal", "show", "G-1", "--version", "1"], None).await);
    assert_eq!(earlier, original);

    let milestone = success(run(&host, &["milestone", "show", "MS-2"], None).await);
    assert!(milestone.contains("G-1 v1"), "{milestone}");
    assert!(
        milestone.contains("MS-2 (sync)  Sync on reconnect"),
        "{milestone}"
    );
    assert!(milestone.contains("needs MS-1"), "{milestone}");
    assert!(milestone.contains("C2 (optional, flow)"), "{milestone}");
    assert!(!milestone.contains("Edits persist"), "{milestone}");

    request["expected_goal_version"] = json!(0);
    request["request_key"] = json!("another");
    request["draft"]["outcome"] = json!("Second goal");
    success(run(&host, &["goal", "new"], Some(&request)).await);
    let first = success(
        run(
            &host,
            &[
                "goal",
                "list",
                "--limit",
                "1",
                "--project",
                ".",
                "--socket",
                host.default_socket().to_str().unwrap(),
            ],
            None,
        )
        .await,
    );
    assert!(
        first.contains("--project .") && first.contains("--socket "),
        "{first}"
    );
    assert!(first.contains("G-1 v2  Keep edits local"), "{first}");
    assert!(first.contains("fld goal list --after G-1"), "{first}");
    assert!(!first.contains("G-2"), "{first}");
    let last = success(run(&host, &["goal", "list", "--after", "G-1", "--json"], None).await);
    let page: Value = serde_json::from_str(&last).unwrap();
    assert_eq!(page["goals"][0]["goal"], "G-2");
    assert!(page["next"].is_null());
    guard.stop().await;
}

#[tokio::test]
async fn goal_review_uses_the_current_human_and_the_version_they_read() {
    let host = Host::new().await;
    let mut request = json!({
        "request_key": "draft", "expected_goal_version": 0,
        "draft": {
            "outcome": "Recover edits", "rationale": "", "constraints": [], "exclusions": [],
            "criteria": [{"key":"C1", "required":true, "proof":"check", "expect":"Edits survive restart", "target":"disk"}],
            "milestones": [{"key":"save", "outcome":"Save edits", "criteria":["C1"], "needs":[]}]
        }
    });
    let new = run(&host, &["goal", "new"], Some(&request)).await;
    let guard = DaemonGuard(daemons(&host.default_socket()));
    success(new);
    let submit = [
        "goal",
        "submit",
        "G-1",
        "--version",
        "1",
        "--request-key",
        "submit-first",
    ];
    let submitted = success(run(&host, &submit, None).await);
    assert!(submitted.contains("submitted by @ana"), "{submitted}");
    assert_eq!(success(run(&host, &submit, None).await), submitted);
    let returned = success(
        run_as(
            &host,
            "bea",
            &[
                "goal",
                "return",
                "G-1",
                "--version",
                "1",
                "--reason",
                "Cover\nreconnect",
            ],
            None,
        )
        .await,
    );
    assert!(returned.contains("returned by @bea"), "{returned}");
    assert!(returned.contains("reason: Cover\\nreconnect"), "{returned}");

    request["expected_goal_version"] = json!(1);
    request["request_key"] = json!("revised");
    request["draft"]["outcome"] = json!("Recover edits on reconnect");
    success(run(&host, &["goal", "revise", "G-1"], Some(&request)).await);
    success(run(&host, &["goal", "submit", "G-1", "--version", "2"], None).await);
    let approve = [
        "goal",
        "approve",
        "G-1",
        "--version",
        "2",
        "--reason",
        "Checked",
        "--json",
    ];
    let approved = success(run_as(&host, "bea", &approve, None).await);
    let answer: Value = serde_json::from_str(&approved).unwrap();
    let review = &answer["summary"]["review"];
    assert_eq!(review["decision"], "approve");
    assert_eq!(review["active_version"], 2);
    assert_eq!(review["submitted_by"], "human:ana");
    assert_eq!(review["decided_by"], "human:bea");
    assert_eq!(review["reason"], "Checked");
    assert_eq!(
        success(run_as(&host, "bea", &approve, None).await),
        approved
    );
    let shown = success(run(&host, &["goal", "show", "G-1"], None).await);
    assert!(shown.contains("approved by @bea"), "{shown}");
    let list = success(run(&host, &["goal", "list"], None).await);
    assert!(list.contains("active v2"), "{list}");
    guard.stop().await;
}

#[tokio::test]
async fn draft_input_rejects_an_attempt_to_choose_the_author() {
    let host = Host::new().await;
    let request = json!({
        "request_key": "one", "expected_goal_version": 0,
        "draft": {
            "outcome": "Review", "rationale": "", "constraints": [], "exclusions": [],
            "criteria": [], "milestones": [], "owner": "human:other"
        }
    });
    let result = run(&host, &["goal", "new", "--file", "-"], Some(&request)).await;
    assert!(
        !result.status.success() && result.stdout.is_empty(),
        "{result:?}"
    );
    let error = String::from_utf8_lossy(&result.stderr);
    assert!(
        error.contains("invalid_request") && error.contains("owner"),
        "{error}"
    );
    assert!(!host.default_socket().exists());
}
