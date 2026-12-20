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
    let mut host = Host::new().await;
    // The basic CLI host has no revision. Progress refers to the actual main head.
    let initialized = host
        .fold(&["init", "verified"], host.dir.path())
        .env("FOLD_HUMAN", "ana")
        .output()
        .await
        .unwrap();
    success(initialized);
    host.root = host.dir.path().join("verified");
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
    let progress = success(run(&host, &["goal", "progress", "G-1"], None).await);
    assert!(progress.contains("G-1 v2  active"), "{progress}");
    assert!(progress.contains("C1 (required, check)"), "{progress}");
    assert!(progress.contains("MS-1 (save)"), "{progress}");
    let historical = success(
        run(
            &host,
            &["goal", "progress", "G-1", "--version", "1", "--json"],
            None,
        )
        .await,
    );
    let earlier: Value = serde_json::from_str(&historical).unwrap();
    assert_eq!(earlier["version"], 1);
    assert_eq!(earlier["active"], false);
    assert_eq!(earlier["criteria"][0]["history"], json!([]));
    let current = success(run(&host, &["goal", "progress", "G-1", "--json"], None).await);
    let current: Value = serde_json::from_str(&current).unwrap();
    let scope = current["criteria"][0]["scope"].as_str().unwrap();
    assert!(
        !scope.is_empty() && progress.contains(&format!("scope: {scope}")),
        "{progress}"
    );
    let evidence = [
        "goal",
        "evidence",
        "G-1",
        "--criterion",
        "C1",
        "--expected-scope",
        scope,
        "--version",
        "2",
        "--request-key",
        "proof",
        "--note",
        "Edits survive restart",
        "--expected-human",
        "bea",
    ];
    for source in [
        &["--task", "T-1", "--check", "cr-1"][..],
        &["--task", "T-1", "--origin", "-test-origin"],
        &["--revision", "r1", "--passed", "false"],
        &["--revision", "r1", "--regression", "RQ-1"],
        &["--invalidate", "1"],
    ] {
        let refused = run(&host, &[&evidence[..], source].concat(), None).await;
        assert!(
            !refused.status.success() && refused.stdout.is_empty(),
            "{refused:?}"
        );
        assert!(
            String::from_utf8_lossy(&refused.stderr).contains("auth_required"),
            "{refused:?}"
        );
    }
    assert_eq!(
        success(run(&host, &["goal", "progress", "G-1"], None).await),
        progress
    );
    guard.stop().await;
}

#[tokio::test]
async fn invalid_evidence_sources_and_criterion_paths_are_refused_before_contacting_the_daemon() {
    let host = Host::new().await;
    let base = [
        "goal",
        "evidence",
        "G-1",
        "--version",
        "1",
        "--request-key",
        "proof",
        "--note",
        "Edits survive restart",
        "--expected-scope",
        "snapshot",
        "--criterion",
    ];
    for args in [
        &["C1", "--passed", "true"][..],
        &["C1", "--check", "cr-1"],
        &[
            "C1", "--task", "T-1", "--check", "cr-1", "--origin", "other",
        ],
        &["C1", "--invalidate", "1", "--revision", "r1"],
        &["../C1", "--invalidate", "1"],
    ] {
        let result = run(&host, &[&base[..], args].concat(), None).await;
        assert!(
            !result.status.success() && result.stdout.is_empty(),
            "{args:?}: {result:?}"
        );
    }
    assert!(!host.default_socket().exists());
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

#[tokio::test]
async fn a_grant_shows_the_terms_names_their_digest_and_needs_a_terminal_or_yes() {
    let host = Host::new().await;
    let request = json!({
        "request_key": "bounded", "expected_goal_version": 0,
        "draft": {
            "outcome": "Recover edits", "rationale": "", "constraints": [], "exclusions": [],
            "criteria": [{"key":"C1", "required":true, "proof":"check", "expect":"Edits survive restart", "target":"disk"}],
            "milestones": [{"key":"save", "outcome":"Save edits", "criteria":["C1"], "needs":[]}],
            "delegation": {
                "operations": ["publish", "split"], "areas": ["main"], "kinds": ["proposal"],
                "limits": {"max_tasks_per_revision": 5, "max_revisions": 2, "max_retries": 1}
            }
        }
    });
    let new = run(&host, &["goal", "new", "--json"], Some(&request)).await;
    let guard = DaemonGuard(daemons(&host.default_socket()));
    let saved: Value = serde_json::from_str(&success(new)).unwrap();
    let digest = saved["delegation"]["digest"].as_str().unwrap().to_owned();
    let shown = success(run(&host, &["goal", "show", "G-1"], None).await);
    assert!(
        shown.contains(&format!("delegation proposed · digest {digest}")),
        "{shown}"
    );
    assert!(shown.contains("operations: publish, split"), "{shown}");
    assert!(
        shown.contains("limits: 5 tasks per revision · 2 revisions · 1 retry per failure"),
        "{shown}"
    );
    success(run(&host, &["goal", "submit", "G-1", "--version", "1"], None).await);

    let refused = |output: Output, code: &str| {
        assert!(!output.status.success(), "{output:?}");
        let error = String::from_utf8_lossy(&output.stderr).into_owned();
        assert!(error.contains(code), "{error}");
        error
    };
    let approve = ["goal", "approve", "G-1", "--version", "1"];
    refused(run(&host, &approve, None).await, "--without-delegation");
    let mut stale = approve.to_vec();
    let other = "0".repeat(64);
    stale.extend(["--with-delegation", &other, "--yes"]);
    refused(run(&host, &stale, None).await, "goal_version_stale");
    let mut with = approve.to_vec();
    with.extend(["--with-delegation", &digest]);
    let error = refused(run(&host, &with, None).await, "no terminal can answer");
    assert!(error.contains("grants main authority"), "{error}");
    let shown = success(run(&host, &["goal", "show", "G-1"], None).await);
    assert!(
        shown.contains("delegation proposed"),
        "nothing was granted: {shown}"
    );
    with.push("--yes");
    let approved = success(run_as(&host, "bea", &with, None).await);
    assert!(approved.contains("delegation granted"), "{approved}");
    assert!(approved.contains("granted by @bea"), "{approved}");
    assert!(approved.contains("approved by @bea"), "{approved}");

    let revoke = [
        "goal",
        "delegation",
        "revoke",
        "G-1",
        "--version",
        "1",
        "--reason",
        "Plan by plan again",
    ];
    let revoked = success(run(&host, &revoke, None).await);
    assert!(revoked.contains("delegation revoked"), "{revoked}");
    assert!(revoked.contains("withdrawn by @ana"), "{revoked}");
    assert!(revoked.contains("Plan by plan again"), "{revoked}");
    let grant = [
        "goal",
        "delegation",
        "grant",
        "G-1",
        "--version",
        "1",
        "--digest",
        &digest,
        "--yes",
    ];
    refused(run(&host, &grant, None).await, "delegation_inactive");
    drop(guard);
}

#[tokio::test]
async fn a_person_pauses_resumes_and_cancels_a_goal_after_reading_the_impact() {
    let mut host = Host::new().await;
    let initialized = host
        .fold(&["init", "controlled"], host.dir.path())
        .env("FOLD_HUMAN", "ana")
        .output()
        .await
        .unwrap();
    success(initialized);
    host.root = host.dir.path().join("controlled");
    let request = json!({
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
    let pause = ["goal", "pause", "G-1", "--reason", "Wait for the review"];
    let refused = run(&host, &pause, None).await;
    assert!(!refused.status.success());
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("goal_not_approved"),
        "{refused:?}"
    );
    success(run(&host, &["goal", "submit", "G-1", "--version", "1"], None).await);
    success(run(&host, &["goal", "approve", "G-1", "--version", "1"], None).await);

    let paused = success(run(&host, &pause, None).await);
    assert!(paused.contains("G-1 paused"), "{paused}");
    assert!(paused.contains("paused by @ana"), "{paused}");
    assert!(paused.contains("reason: Wait for the review"), "{paused}");
    assert!(paused.contains("open proposals: none"), "{paused}");
    let progress = success(run(&host, &["goal", "progress", "G-1"], None).await);
    assert!(progress.contains("state: paused since"), "{progress}");
    assert!(progress.contains("next actor: person"), "{progress}");
    let resume = ["goal", "resume", "G-1", "--reason", "Reviewed"];
    let resumed = success(run_as(&host, "bea", &resume, None).await);
    assert!(resumed.contains("G-1 runs"), "{resumed}");
    assert!(resumed.contains("resumed by @bea"), "{resumed}");

    let cancel = ["goal", "cancel", "G-1", "--reason", "Dropped"];
    let unasked = run(&host, &cancel, None).await;
    assert!(!unasked.status.success());
    let error = String::from_utf8_lossy(&unasked.stderr);
    assert!(error.contains("no terminal can answer"), "{error}");
    assert!(error.contains("ends the goal for good"), "{error}");
    let mut confirmed = cancel.to_vec();
    confirmed.push("--yes");
    let cancelled = success(run(&host, &confirmed, None).await);
    assert!(cancelled.contains("tasks: none"), "{cancelled}");
    assert!(cancelled.contains("G-1 cancelled"), "{cancelled}");
    assert!(cancelled.contains("cancelled by @ana"), "{cancelled}");
    let again = run(&host, &confirmed, None).await;
    assert!(!again.status.success());
    assert!(
        String::from_utf8_lossy(&again.stderr).contains("cannot be cancelled now"),
        "{again:?}"
    );
    drop(guard);
}
