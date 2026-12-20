#![cfg(test)]

// The supervised main runs on omp through the real `fld omp-agent` adapter and the scripted omp of `mixed_review`. Once the user's interactive session ends, fold starts it on its own: it publishes a plan that a person approves, starts an area lead (`fld dev stub`) and brings a change of its main workspace onto main with `submit_main_change`. Its file tools write only in its main workspace and refuse the project folder with the reason Claude Code's hook gives a main agent; its shell runs in the project folder with its role's denied commands alone, as a Claude Code supervised main's Bash does; a person's own decision asked from its process tree is refused. The user's own main session never starts on omp: `fld claude` refuses a main role on omp without `supervised = true`.

use std::fs;

use fold_store::testing::eventually;
use hyper::Method;
use serde_json::{Value, json};

use crate::mixed_review::{fld, get, interactive_omp_main, supervising_main, worker};

/// The main agent's turn and the integration of its change run fold's commands on a loaded test host, so they get longer than one fold step.
const WAIT: std::time::Duration = std::time::Duration::from_secs(90);

#[tokio::test]
async fn acceptance_120_a_supervised_omp_main_plans_starts_a_lead_and_changes_main_directly() {
    let run = supervising_main().await;
    let log = eventually(WAIT, async || {
        let errors = run.errors();
        assert!(errors.is_empty(), "{errors}");
        let log: Value = fs::read_to_string(run.home.join("worker-log.json"))
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default();
        if log.get("after_submit").is_some() {
            Ok(log)
        } else {
            Err(log)
        }
    })
    .await;
    let view = get(&run.api, "/workers").await;
    let main = worker(&view, "main");
    assert_eq!(main["role"], "main", "{view}");
    assert_eq!(main["route"]["runtime"], "omp", "{view}");
    assert_eq!(main["route"]["account"], "checker", "{view}");
    let lead = worker(&view, "web-lead");
    assert_eq!(lead["route"]["runtime"], "claude", "{view}");
    assert_eq!(lead["started_by"], "main", "{view}");

    // Its file tools read the project folder and refuse to write there with the hook's reason for a main agent; its shell runs there, with only its role's denied commands refused.
    assert!(
        log["main_read"].as_str().unwrap().contains("[[check]]"),
        "{log}"
    );
    assert_eq!(
        log["main_write"],
        "the project folder is fold main and changes only through integration; edit the file in your own workspace under .fold/ws/"
    );
    assert_eq!(
        log["main_shell"],
        format!("exit status 0\n{}\n", run.root.display())
    );
    assert!(
        log["main_denied"]
            .as_str()
            .unwrap()
            .contains("Bash(psql:*)"),
        "{log}"
    );

    // The plan waits for a person: its own process tree can neither approve it nor make a web token.
    assert_eq!(log["plan"], "awaiting_approval");
    assert_eq!(log["human_plan"], "403 worker_peer_refused");
    assert_eq!(log["human_token"], "403 worker_peer_refused");
    let decided = run
        .api
        .request(
            Method::POST,
            "/api/v1/projects/app/main/plans/greet/versions/1/decision",
            Some(&json!({"action": "approve_and_publish", "expected_human": "dev"})),
        )
        .await
        .unwrap();
    assert!(decided.is_success(), "{decided:?}");
    let task = get(&run.api, "/tasks/T-2").await;
    assert_eq!(task["title"], "Greet the readers", "{task}");

    // It writes only in its main workspace, from the time open_main_workspace gives it until submit_main_change brings it onto main.
    let open_first = "write only inside your main workspace under .fold/ws/; call open_main_workspace to open it or to find its path";
    assert_eq!(log["before_open"], open_first);
    assert_eq!(log["main_ws_shell"], "exit status 0\nHello, fold!\n");
    assert_eq!(log["submitted"], "succeeded");
    assert_eq!(log["after_submit"], open_first);
    eventually(WAIT, async || {
        fs::read_to_string(run.root.join("greeting.txt"))
            .ok()
            .filter(|text| text == "Hello, fold!\n")
            .ok_or(())
    })
    .await;
    let errors = run.errors();
    assert!(errors.is_empty(), "{errors}");
}

#[tokio::test]
async fn acceptance_120_an_interactive_main_never_starts_on_omp() {
    let run = interactive_omp_main().await;
    let started = fld(&run.home)
        .current_dir(&run.root)
        .arg("claude")
        .output()
        .unwrap();
    assert!(!started.status.success(), "{started:?}");
    let stderr = String::from_utf8_lossy(&started.stderr);
    assert!(
        stderr.contains(
            "invalid_config: the main role runs on omp, which only a supervised main does"
        ),
        "{stderr}"
    );
    assert!(
        stderr.contains("hint: set supervised = true under [main] in .fold/config.toml to have fold run the main agent on omp, or set runtime = \"claude\" under [roles.main] to run it here"),
        "{stderr}"
    );
    // No main agent runs on omp, and the user's own session keeps the main role.
    let view = get(&run.api, "/workers").await;
    assert!(
        view["workers"]
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row["name"] != "main"),
        "{view}"
    );
}
