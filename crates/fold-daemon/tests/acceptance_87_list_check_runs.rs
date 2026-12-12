#![cfg(test)]

use std::path::PathBuf;

use axum::http::{Method, StatusCode};
use fold_store::testing::eventually;
use serde_json::{Value, json};

use crate::common::acceptance::{HUMAN, Harness, WAIT};

const MAIN: &str = "main";

/// The gate file of main's integration check: the check waits while `hold` exists and fails while `fail` exists.
struct Gate {
    _dir: tempfile::TempDir,
    hold: PathBuf,
    fail: PathBuf,
}

/// A project whose main agent put the gate's integration check on main with a direct change.
async fn gated() -> (Harness, Gate) {
    let mut h = Harness::start().await;
    h.connect_tagged(MAIN, &["main"]).await;
    let dir = tempfile::tempdir().unwrap();
    let hold = dir.path().join("hold");
    let fail = dir.path().join("fail");
    let checks = format!(
        "[[check]]\nname = \"gate\"\nrun = \"while [ -e '{}' ]; do sleep 0.05; done; test ! -e '{}'\"\nstage = \"integration\"\n",
        hold.display(),
        fail.display()
    );
    let changeset = recorded(&h, &[("fold-checks.toml", &checks)], "Add the gate").await;
    assert_eq!(submit(&h, &changeset).await["result"], "succeeded");
    let gate = Gate {
        _dir: dir,
        hold,
        fail,
    };
    (h, gate)
}

/// The main agent writes `files` in its main workspace and records them; returns the changeset.
async fn recorded(h: &Harness, files: &[(&str, &str)], message: &str) -> String {
    let recorded = h.record_on_main(MAIN, files, message).await;
    recorded["changeset"].as_str().unwrap().to_owned()
}

async fn submit(h: &Harness, changeset: &str) -> Value {
    h.call(
        MAIN,
        "submit_main_change",
        json!({"changeset": changeset, "message": "The user's change"}),
    )
    .await
}

async fn listed(h: &Harness, arguments: Value) -> Value {
    h.call("review", "list_check_runs", arguments).await
}

async fn http(h: &Harness, path: &str) -> Value {
    let (status, body) = h
        .http(
            Method::GET,
            &format!("/api/v1/projects/demo{path}"),
            None,
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

/// `agent` builds a task titled `title` that writes `path` and sends it for review; returns the task and the proposal.
async fn proposed(h: &Harness, agent: &str, title: &str, path: &str) -> (String, String) {
    let task = h.create_task(agent, title).await;
    let work = h.start_work(agent, &task).await;
    work.write(&[(path, "content\n")]);
    let id = h.propose(agent, &work, title).await;
    (task, id)
}

async fn approved(h: &Harness, id: &str) {
    h.give_review("review", id).await;
    h.approve(id).await;
}

fn queued(list: &Value) -> Vec<Value> {
    list["queued"].as_array().unwrap().clone()
}

/// The queued rows without their estimated start, which follows the clock.
fn without_estimates(list: &Value) -> Vec<Value> {
    queued(list)
        .into_iter()
        .map(|mut row| {
            row.as_object_mut().unwrap().remove("estimated_start");
            row
        })
        .collect()
}

/// Acceptance 87: a person finds the integration run of a direct change by its changeset. `list_check_runs` with `changeset` gives that run with its title and starter, the HTTP list gives the same row, and the run read by its id names its changeset and no task.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn acceptance_87_the_run_of_a_direct_change_is_found_by_its_changeset() {
    let (h, gate) = gated().await;
    std::fs::write(&gate.fail, "").unwrap();
    let changeset = recorded(
        &h,
        &[("docs/notes.md", "notes\n")],
        "Add the notes\n\nThe notes of the release.",
    )
    .await;
    let failed = submit(&h, &changeset).await;
    assert_eq!(failed["result"], "checks_failed", "{failed}");
    let run = failed["run"].as_str().unwrap().to_owned();

    let list = listed(&h, json!({"changeset": changeset})).await;
    let runs = list["runs"].as_array().unwrap();
    assert_eq!(runs.len(), 1, "{list}");
    assert_eq!(runs[0]["run"], run);
    assert_eq!(runs[0]["title"], "Add the notes");
    assert_eq!(runs[0]["started_by"], MAIN);
    assert_eq!(runs[0]["purpose"], "integrate_direct");
    assert_eq!(runs[0]["state"], "failed");
    assert_eq!(runs[0]["failed"], json!(["gate"]));
    assert_eq!(runs[0]["changeset"], changeset);
    assert!(runs[0].get("task").is_none(), "{list}");
    assert!(queued(&list).is_empty(), "{list}");
    assert!(list.get("next_before").is_none(), "{list}");

    let page = http(&h, &format!("/check-runs?changeset={changeset}")).await;
    let row = &page["runs"][0];
    assert_eq!(row["id"], run, "{page}");
    assert_eq!(row["title"], "Add the notes");
    assert_eq!(row["started_by"], MAIN);
    assert_eq!(row["changeset"], changeset);
    assert_eq!(row["task"], Value::Null);
    assert_eq!(row["failed_checks"], json!(["gate"]));
    assert_eq!(page["next_before"], Value::Null);

    let read = http(&h, &format!("/check-runs/{run}")).await;
    assert_eq!(read["changeset"], changeset, "{read}");
    assert_eq!(read["task"], Value::Null, "a direct run has no empty task");
    assert_eq!(read["proposal"], Value::Null);
    let read = h.call("review", "get_check_run", json!({"run": run})).await;
    assert_eq!(read["changeset"], changeset, "{read}");
    assert_eq!(read["task"], Value::Null);

    let all = listed(&h, json!({"purpose": "integrate_direct", "limit": 1})).await;
    assert_eq!(all["runs"][0]["run"], run, "newest first: {all}");
    let next = all["next_before"].clone();
    assert_eq!(next, json!(run), "{all}");
    let older = listed(&h, json!({"purpose": "integrate_direct", "before": next})).await;
    assert_eq!(older["runs"][0]["title"], "Add the gate", "{older}");
    assert!(older.get("next_before").is_none(), "{older}");
}

/// Acceptance 87: a submit of a direct change that waits for its integration turn shows as a queued row of its changeset, with its title, before its run starts.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn acceptance_87_a_queued_direct_change_shows_as_a_queued_row() {
    let (h, _gate) = gated().await;
    let changeset = recorded(&h, &[("docs/notes.md", "notes\n")], "Add the notes").await;
    let turn = h.handle.integration.lock().await;

    let watch = async {
        let list = eventually(WAIT, async || {
            let list = listed(&h, json!({})).await;
            if queued(&list).is_empty() {
                Err(list)
            } else {
                Ok(list)
            }
        })
        .await;
        assert_eq!(
            queued(&list),
            [json!({
                "queue": "direct",
                "changeset": changeset,
                "title": "Add the notes",
                "started_by": MAIN,
                "position": 1,
                "wait": "next",
            })]
        );
        let page = http(&h, &format!("/check-runs?changeset={changeset}")).await;
        assert_eq!(page["runs"], json!([]), "{page}");
        let row = &page["queued"][0];
        assert_eq!(row["queue"], "direct", "{page}");
        assert_eq!(row["changeset"], changeset);
        assert_eq!(row["wait"], "next");
        assert_eq!(row["behind_run"], Value::Null);
        assert_eq!(row["requested_at"], Value::Null);
        let filtered = listed(&h, json!({"purpose": "integrate"})).await;
        assert!(queued(&filtered).is_empty(), "{filtered}");
        let filtered = listed(&h, json!({"changeset": "C-1"})).await;
        assert!(queued(&filtered).is_empty(), "{filtered}");
        drop(turn);
    };
    let (submitted, ()) = tokio::join!(submit(&h, &changeset), watch);
    assert_eq!(submitted["result"], "succeeded", "{submitted}");
    let list = listed(&h, json!({})).await;
    assert!(queued(&list).is_empty(), "the run took the place: {list}");
}

/// Acceptance 87: approved proposals that wait for their automatic turn show as queued rows with their title, position and wait; the proposal whose integration runs now has its run and no queued row; a proposal that also has a manual request shows once, with the place of the automatic queue and the caller of the request; with automatic integration off, that request keeps the place of the manual requests.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn acceptance_87_approved_proposals_show_their_automatic_turn_once() {
    let (h, gate) = gated().await;
    std::fs::write(&gate.hold, "").unwrap();
    let (first_task, first) = proposed(&h, "backend", "Add the login endpoint", "src/a.txt").await;
    let (_, second) = proposed(&h, "frontend", "Add the page footer", "src/b.txt").await;
    let (_, third) = proposed(&h, "backend", "Add the logout endpoint", "src/c.txt").await;
    for id in [&first, &second, &third] {
        approved(&h, id).await;
    }

    let list = listed(&h, json!({})).await;
    assert!(
        queued(&list)
            .iter()
            .all(|row| row["estimated_start"].is_i64()),
        "the run of the gate gives an average: {list}"
    );
    assert_eq!(
        without_estimates(&list),
        [
            json!({"queue": "automatic", "task": first_task, "proposal": first, "version": "v1", "title": "Add the login endpoint", "started_by": "fold", "position": 1, "wait": "next"}),
            json!({"queue": "automatic", "task": queued(&list)[1]["task"], "proposal": second, "version": "v1", "title": "Add the page footer", "started_by": "fold", "position": 2, "wait": "behind_queue", "ahead": first}),
            json!({"queue": "automatic", "task": queued(&list)[2]["task"], "proposal": third, "version": "v1", "title": "Add the logout endpoint", "started_by": "fold", "position": 3, "wait": "behind_queue", "ahead": second}),
        ],
        "{list}"
    );

    let asked = h
        .call("review", "integrate_proposal", json!({"id": first}))
        .await;
    assert_eq!(asked["result"], "queued", "{asked}");
    let run = eventually(WAIT, async || {
        let running = listed(&h, json!({"state": "running"})).await;
        match running["runs"].as_array().unwrap().first() {
            Some(run) if run["proposal"] == json!(first) => Ok(run["run"].clone()),
            _ => Err(running),
        }
    })
    .await;
    let asked = h
        .call("review", "integrate_proposal", json!({"id": third}))
        .await;
    assert_eq!(asked["result"], "queued", "{asked}");

    let list = listed(&h, json!({})).await;
    let rows = queued(&list);
    assert_eq!(
        rows.len(),
        2,
        "the integrating proposal has its run: {list}"
    );
    assert_eq!(rows[0]["proposal"], json!(second), "{list}");
    assert_eq!(rows[0]["position"], 2);
    assert_eq!(rows[0]["wait"], "behind_run");
    assert_eq!(rows[0]["run"], run);
    assert_eq!(
        rows[1]["proposal"],
        json!(third),
        "one row for both queues: {list}"
    );
    assert_eq!(rows[1]["queue"], "automatic");
    assert_eq!(rows[1]["position"], 3);
    assert_eq!(rows[1]["wait"], "behind_queue");
    assert_eq!(rows[1]["ahead"], json!(second));
    assert_eq!(rows[1]["started_by"], "review", "the caller of the request");

    let page = http(&h, "/check-runs").await;
    let row = page["queued"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["proposal"] == json!(third))
        .unwrap()
        .clone();
    assert_eq!(row["queue"], "automatic", "{page}");
    assert_eq!(row["position"], 3);
    assert_eq!(row["wait"], "behind_queue");
    assert_eq!(row["ahead"], json!(second));
    assert_eq!(row["started_by"], "review");
    assert!(row["requested_at"].is_i64(), "{row}");
    assert_eq!(row["title"], "Add the logout endpoint");
    assert_eq!(row["version"], 1);

    let by_fold = listed(&h, json!({"actor": "fold"})).await;
    let proposals: Vec<Value> = queued(&by_fold)
        .iter()
        .map(|row| row["proposal"].clone())
        .collect();
    assert_eq!(proposals, [json!(second)], "{by_fold}");
    let by_proposal = listed(&h, json!({"proposal": third})).await;
    assert_eq!(queued(&by_proposal).len(), 1, "{by_proposal}");
    let by_task = listed(&h, json!({"task": first_task})).await;
    assert!(queued(&by_task).is_empty(), "{by_task}");
    let by_state = listed(&h, json!({"state": "passed"})).await;
    assert!(queued(&by_state).is_empty(), "{by_state}");

    std::fs::write(
        h.project.paths().config(),
        "[integration]\nautomatic = false\n",
    )
    .unwrap();
    let list = listed(&h, json!({})).await;
    assert_eq!(
        queued(&list),
        [json!({
            "queue": "manual",
            "task": queued(&list)[0]["task"],
            "proposal": third,
            "version": "v1",
            "title": "Add the logout endpoint",
            "started_by": "review",
            "position": 1,
            "wait": "behind_run",
            "run": run,
        })],
        "the request keeps the wait of the stored queue: {list}"
    );

    std::fs::remove_file(&gate.hold).unwrap();
    eventually(WAIT, async || {
        let read = h.call("review", "get_proposal", json!({"id": third})).await;
        if read["state"] == "integrated" {
            Ok(())
        } else {
            Err(read)
        }
    })
    .await;
}

/// Acceptance 87: a limit of 0 and a name outside its values are refused with the field they name; a limit over 200 gives a page of at most 200, as the other lists of the project do.
#[tokio::test]
async fn acceptance_87_a_limit_of_0_or_a_name_outside_its_values_is_refused() {
    let h = Harness::start().await;
    let refused = h
        .refused("review", "list_check_runs", json!({"limit": 0}))
        .await;
    assert_eq!(refused["code"], "invalid_request", "{refused}");
    assert_eq!(refused["details"]["field"], "limit", "{refused}");
    let refused = h
        .refused("review", "list_check_runs", json!({"state": "done"}))
        .await;
    assert_eq!(refused["code"], "invalid_request", "{refused}");
    assert_eq!(refused["details"]["field"], "state", "{refused}");
    let (status, body) = h
        .http(
            Method::GET,
            "/api/v1/projects/demo/check-runs?limit=0",
            None,
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let page = http(&h, "/check-runs?limit=201").await;
    assert_eq!(page["runs"], json!([]), "{page}");
    let list = listed(&h, json!({"limit": 500})).await;
    assert_eq!(list["runs"], json!([]));
    assert_eq!(list["queued"], json!([]));
}
