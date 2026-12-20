#![cfg(test)]

use serde_json::json;

use crate::common::{DaemonGuard, Host, daemons, feed};

#[tokio::test]
async fn fld_cost_prints_a_new_projects_empty_totals_and_refuses_an_unknown_task() {
    let host = Host::new().await;
    let root = host.dir.path().join("site");
    std::fs::create_dir_all(&root).unwrap();
    let init = host
        .fold(&["init"], &root)
        .env("FOLD_HUMAN", "ana")
        .output()
        .await
        .unwrap();
    assert!(init.status.success(), "{init:?}");

    let cost = host
        .fold(&["cost"], &root)
        .env("FOLD_HUMAN", "ana")
        .output()
        .await
        .unwrap();
    let guard = DaemonGuard(daemons(&host.default_socket()));
    assert!(cost.status.success(), "{cost:?}");
    let text = String::from_utf8(cost.stdout).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(
        lines[..5],
        [
            "COST  $0.00 all time · $0.00 today · $0.00 last 7 days",
            "0 workers · 0 turns",
            "TOKENS  0 · 0 cache read · 0 cache write · 0 output · 0 input",
            "",
            "BY ROLE"
        ],
        "{text}"
    );
    assert!(text.contains("\nBY AREA\n  no turns\n"), "{text}");
    assert!(text.contains("  no task has a turn yet\n"), "{text}");
    assert!(
        text.contains("The main agent runs in your own Claude Code session"),
        "{text}"
    );

    let json = host
        .fold(&["cost", "--since", "7d", "--json"], &root)
        .env("FOLD_HUMAN", "ana")
        .output()
        .await
        .unwrap();
    assert!(json.status.success(), "{json:?}");
    let body: serde_json::Value = serde_json::from_slice(&json.stdout).unwrap();
    assert_eq!(body["total"]["cost_micro_usd"], 0);
    assert_eq!(body["total"]["tokens"]["total"], 0);
    assert!(body["since"].is_i64(), "{body}");

    let missing = host
        .fold(&["cost", "--task", "T-9"], &root)
        .env("FOLD_HUMAN", "ana")
        .output()
        .await
        .unwrap();
    assert!(!missing.status.success());
    let error = String::from_utf8_lossy(&missing.stderr);
    assert!(error.contains("task_not_found"), "{error}");

    let mut new = host
        .fold(&["goal", "new"], &root)
        .env("FOLD_HUMAN", "ana")
        .spawn()
        .unwrap();
    let draft = json!({
        "request_key": "draft", "expected_goal_version": 0,
        "draft": {
            "outcome": "Recover edits", "rationale": "", "constraints": [], "exclusions": [],
            "criteria": [{"key":"C1", "required":true, "proof":"check", "expect":"Edits survive restart", "target":"disk"}],
            "milestones": [{"key":"save", "outcome":"Save edits", "criteria":["C1"], "needs":[]}]
        }
    });
    feed(&mut new, &draft.to_string()).await;
    let new = new.wait_with_output().await.unwrap();
    assert!(new.status.success(), "{new:?}");
    let goal = host
        .fold(&["cost", "--goal", "G-1", "--json"], &root)
        .env("FOLD_HUMAN", "ana")
        .output()
        .await
        .unwrap();
    assert!(goal.status.success(), "{goal:?}");
    let body: serde_json::Value = serde_json::from_slice(&goal.stdout).unwrap();
    assert_eq!(body["goal"], "G-1");
    assert_eq!(body["total"]["cost_micro_usd"], 0);
    assert_eq!(body["owned"], json!([]));
    assert_eq!(body["rework"]["reviewer_fix_versions"], 0);
    let text = host
        .fold(&["cost", "--goal", "G-1"], &root)
        .env("FOLD_HUMAN", "ana")
        .output()
        .await
        .unwrap();
    let text = String::from_utf8(text.stdout).unwrap();
    assert!(
        text.starts_with("G-1  $0.00  owned $0.00 · unattributed $0.00 · 0 turns\n"),
        "{text}"
    );
    let unknown = host
        .fold(&["cost", "--goal", "G-9"], &root)
        .env("FOLD_HUMAN", "ana")
        .output()
        .await
        .unwrap();
    assert!(!unknown.status.success());
    let error = String::from_utf8_lossy(&unknown.stderr);
    assert!(error.contains("not_found"), "{error}");
    let context = host
        .fold(&["cost", "--context", "--since", "7d"], &root)
        .env("FOLD_HUMAN", "ana")
        .output()
        .await
        .unwrap();
    assert!(context.status.success(), "{context:?}");
    let text = String::from_utf8(context.stdout).unwrap();
    assert!(text.starts_with("CONTEXT since "), "{text}");
    assert_eq!(text.matches("\n  no turns\n").count(), 2, "{text}");
    let projects = host
        .fold(&["cost", "--projects"], &root)
        .env("FOLD_HUMAN", "ana")
        .output()
        .await
        .unwrap();
    assert!(projects.status.success(), "{projects:?}");
    let text = String::from_utf8(projects.stdout).unwrap();
    assert!(text.contains("\n  site "), "{text}");
    assert!(
        text.contains("TOTAL  $0.00 all time · $0.00 today · $0.00 last 7 days · 0 tokens"),
        "a project without turns is a known zero: {text}"
    );
    let advisor = host
        .fold(&["cost", "--by", "advisor"], &root)
        .env("FOLD_HUMAN", "ana")
        .output()
        .await
        .unwrap();
    let text = String::from_utf8(advisor.stdout).unwrap();
    assert!(
        text.contains("\n  no stored turn made an advisor call\n"),
        "{text}"
    );
    guard.stop().await;
}
