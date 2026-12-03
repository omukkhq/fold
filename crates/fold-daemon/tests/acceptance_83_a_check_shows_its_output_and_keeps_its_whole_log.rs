#![cfg(test)]

use std::path::{Path, PathBuf};
use std::time::Duration;

use axum::http::{Method, StatusCode};
use fold_daemon::http::events::EventEnvelope;
use fold_daemon::services::projects::gc;
use fold_daemon::services::reviews::checks::{LOG_FILE_LIMIT, log_file, logs_dir};
use fold_store::testing::eventually;
use serde_json::{Value, json};

use crate::common::acceptance::{HUMAN, Harness, SLUG};
use crate::common::sse::Sse;

/// Long enough for a shell to write a few MiB on a slow machine.
const WAIT: Duration = Duration::from_secs(60);

/// The lines of filler between the first and the last error: 10 bytes each, 6 MB in all, so the output is larger than the log file keeps.
const FILLER_LINES: u64 = 600_000;

/// A checks file whose check `build` writes its first error, then the filler, then its last error, waits until `gate` exists and fails.
fn checks(gate: &Path) -> String {
    format!(
        "[[check]]\nname = \"build\"\nrun = \"echo 'error: first'; yes xxxxxxxxx | head -n {FILLER_LINES}; echo 'error: last'; until [ -e '{}' ]; do sleep 0.05; done; exit 1\"\n",
        gate.display()
    )
}

/// `agent`'s refusal of `tool` with `arguments`.
async fn refusal(harness: &Harness, tool: &str, arguments: Value) -> Value {
    harness.refused("backend", tool, arguments).await
}

/// The numbers of the lines of an MCP `log`.
fn numbers(log: &Value) -> Vec<u64> {
    log["lines"]
        .as_str()
        .unwrap()
        .lines()
        .map(|line| line.split_once(": ").unwrap().0.parse().unwrap())
        .collect()
}

fn log_folder(harness: &Harness, run: &str) -> PathBuf {
    logs_dir(Path::new(harness.root())).join(run)
}

/// Acceptance 83: while backend's check runs, `get_check_run` and its HTTP route show the end of its output so far, the event stream tells of new output without its text, and the whole log answers a line range and a search. The run's log file keeps the first error of an output larger than its limit, which the stored end lost; gc keeps the log folder of a running run and of a run that ended now, removes that of a run that ended long ago and of a run id without a row, and a read then falls back to the stored end.
#[tokio::test]
async fn acceptance_83_a_check_shows_its_output_and_keeps_its_whole_log() {
    let harness = Harness::start().await;
    let task = harness
        .create_task("backend", "Add the login endpoint")
        .await;
    let work = harness.start_work("backend", &task).await;
    let gates = tempfile::TempDir::new().unwrap();
    let gate = gates.path().join("go");
    work.write(&[
        ("fold-checks.toml", &checks(&gate)),
        ("src/login.txt", "GET /login\n"),
    ]);
    let mut stream = Sse::open(&harness.state, None).await;
    let started = harness
        .call("backend", "run_checks", json!({"task": task}))
        .await;
    assert_eq!(started["checks"], "running", "{started}");
    let run = started["run"].as_str().unwrap().to_owned();

    let output = stream
        .until("checks_output", |frame| match &frame.envelope {
            EventEnvelope::ChecksOutput(output) if output.run == run => Some(output.clone()),
            _ => None,
        })
        .await;
    assert_eq!((output.name.as_str(), output.position), ("build", 0));
    assert!(output.running);

    let running = eventually(WAIT, async || {
        let read = harness
            .call("backend", "get_check_run", json!({"run": run}))
            .await;
        match read["running"]["log_tail"].as_str() {
            Some(tail) if tail.ends_with("error: last") => Ok(read),
            _ => Err(read),
        }
    })
    .await;
    assert_eq!(running["state"], "running", "{running}");
    assert_eq!(running["running"]["name"], "build", "{running}");
    assert!(running["running"]["log_bytes"].as_u64().unwrap() > FILLER_LINES * 10);

    std::fs::create_dir_all(log_folder(&harness, &run)).unwrap();
    gc(&harness.handle, false).await.unwrap();
    assert!(
        log_folder(&harness, &run).exists(),
        "gc keeps the log folder of a running run"
    );

    let start = harness
        .call(
            "backend",
            "get_check_run",
            json!({"run": run, "check": "build", "from": 1, "to": 2}),
        )
        .await;
    assert_eq!(
        start["log"]["lines"], "1: error: first\n2: xxxxxxxxx",
        "{start}"
    );

    let (status, body) = harness
        .http(
            Method::GET,
            &format!("/api/v1/projects/{SLUG}/check-runs/{run}?check=build&pattern=error%3A"),
            None,
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["running"]["name"], "build", "{body}");
    assert!(
        body["running"]["log"]
            .as_str()
            .unwrap()
            .ends_with("error: last\n")
    );
    let lines = &body["log_lines"];
    assert_eq!(lines["matches"], 2, "{lines}");
    assert_eq!(lines["whole"], true, "{lines}");
    assert_eq!(
        lines["lines"][0],
        json!({"number": 1, "text": "error: first"})
    );
    assert_eq!(lines["lines"][1]["text"], "error: last", "{lines}");

    std::fs::write(&gate, "").unwrap();
    let ended = eventually(WAIT, async || {
        let read = harness
            .call("backend", "get_check_run", json!({"run": run}))
            .await;
        if read["state"] == "running" {
            Err(read)
        } else {
            Ok(read)
        }
    })
    .await;
    assert_eq!(ended["state"], "failed", "{ended}");
    assert!(ended.get("running").is_none(), "{ended}");
    let stored_end = ended["results"][0]["log_tail"].as_str().unwrap();
    assert!(
        !stored_end.contains("error: first"),
        "the stored end lost the first error"
    );

    let file = std::fs::read(log_file(
        &logs_dir(Path::new(harness.root())),
        run.parse().unwrap(),
        0,
    ))
    .unwrap();
    assert!(file.len() <= LOG_FILE_LIMIT + 100, "{}", file.len());
    let text = String::from_utf8(file).unwrap();
    assert!(text.starts_with("error: first\n"));
    assert!(text.contains("\n[fold cut "));
    assert!(text.ends_with("error: last\n"));

    let first = harness
        .call(
            "backend",
            "get_check_run",
            json!({"run": run, "check": "build", "from": 1, "to": 1}),
        )
        .await;
    assert_eq!(first["log"]["lines"], "1: error: first", "{first}");
    assert!(first["log"].get("whole").is_none(), "{first}");
    let found = harness
        .call(
            "backend",
            "get_check_run",
            json!({"run": run, "check": "build", "pattern": "error:"}),
        )
        .await;
    assert_eq!(found["log"]["matches"], 2, "{found}");
    let total = found["log"]["total_lines"].as_u64().unwrap();
    assert_eq!(numbers(&found["log"]), [1, total]);
    let range = harness
        .call(
            "backend",
            "get_check_run",
            json!({"run": run, "check": "build", "from": total - 1}),
        )
        .await;
    assert_eq!(numbers(&range["log"]), [total - 1, total], "{range}");
    assert!(range["log"].get("more").is_none(), "{range}");

    let error = refusal(
        &harness,
        "get_check_run",
        json!({"run": run, "pattern": "error"}),
    )
    .await;
    assert_eq!(error["code"], "invalid_request", "{error}");
    assert_eq!(error["details"]["field"], "check", "{error}");
    let error = refusal(
        &harness,
        "get_check_run",
        json!({"run": run, "check": "lint"}),
    )
    .await;
    assert_eq!(error["details"]["reason"], "unknown_check", "{error}");
    let error = refusal(
        &harness,
        "get_check_run",
        json!({"run": run, "check": "build", "from": 3, "to": 2}),
    )
    .await;
    assert_eq!(error["code"], "invalid_request", "{error}");
    let (status, body) = harness
        .http(
            Method::GET,
            &format!("/api/v1/projects/{SLUG}/check-runs/{run}?pattern=x"),
            None,
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    let orphan = log_folder(&harness, "cr-999");
    std::fs::create_dir_all(&orphan).unwrap();
    std::fs::write(orphan.join("0.log"), "old\n").unwrap();
    let other = logs_dir(Path::new(harness.root())).join("notes");
    std::fs::create_dir_all(&other).unwrap();
    gc(&harness.handle, true).await.unwrap();
    assert!(orphan.exists(), "a dry run removes nothing");
    gc(&harness.handle, false).await.unwrap();
    assert!(
        !orphan.exists(),
        "the folder of a run id without a row goes"
    );
    assert!(
        log_folder(&harness, &run).exists(),
        "a run that ended now keeps its log"
    );
    assert!(other.exists(), "a folder that names no run stays");

    harness
        .project
        .clock()
        .advance(Duration::from_secs(15 * 86_400))
        .unwrap();
    gc(&harness.handle, false).await.unwrap();
    assert!(
        !log_folder(&harness, &run).exists(),
        "the log of a run that ended long ago goes"
    );
    let fallback = harness
        .call(
            "backend",
            "get_check_run",
            json!({"run": run, "check": "build", "pattern": "error:"}),
        )
        .await;
    assert_eq!(fallback["log"]["whole"], false, "{fallback}");
    assert_eq!(fallback["log"]["matches"], 1, "{fallback}");
}
