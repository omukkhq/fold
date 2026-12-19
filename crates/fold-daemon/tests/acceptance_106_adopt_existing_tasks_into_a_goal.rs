#![cfg(test)]

use std::borrow::Cow;
use std::time::Duration;

use axum::http::{Method, StatusCode};
use fold_core::{Actor, AgentName, HumanName, ProjectPaths, WorkerState};
use fold_store::testing::{TestProject, eventually};
use serde_json::{Value, json};
use sqlx::Connection;
use sqlx::migrate::Migrator;
use sqlx::sqlite::{SqliteConnectOptions, SqliteConnection};

use crate::common::acceptance::{HUMAN, Harness, WAIT};
use crate::common::intents::WHOLE_CHANGE;
use crate::common::invariants::assert_consistent;
use crate::delegation_support::{
    self, BASE, GOAL, MAIN, approve_and_grant, digest, submit, supervised_with_areas,
};
use crate::workers_support::FakeClaude;

/// The first migration after the released schema that had no goals: the fixture is written before it, as a project of that release left it.
const GOALS_ARRIVE: &str = "goal drafts";

/// The clock's start, so the fixture's claim is as fresh as the harness's time.
const T0: i64 = 1_767_225_600_000;

/// A project of the earlier release: T-1 stands alone, T-3 is the linked child of the feature T-2 and is claimed by the working task worker `legacy`, whose turn on it cost $0.25, and the human task T-4 is Done. Every task is in the area `frontend-work`, which then had no lead.
fn fixture() -> String {
    format!(
        "
        INSERT INTO labels (id, name, color, created_at) VALUES (101, 'frontend-work', 'sage', {T0});
        INSERT INTO agents (id, name, created_at) VALUES (101, 'legacy', {T0});
        INSERT INTO workers (id, agent_id, name, created_at) VALUES (101, 101, 'legacy', {T0});
        INSERT INTO areas (id, name, label_id, created_by, created_at) VALUES (101, 'frontend-work', 101, 'human:ana', {T0});
        INSERT INTO worker_processes (id, agent_id, role, area_id, session_id, state, started_by, started_at)
        VALUES (101, 101, 'task_worker', 101, '00000000-0000-4000-9000-000000000999', 'working', 'main', {T0});
        INSERT INTO tasks (id, number, title, created_by, created_at, updated_at, status, blocked, kind, feature) VALUES
            (1, 1, 'Write the export', 'human:ana', {T0}, {T0}, 'todo', 0, 'proposal', 0),
            (2, 2, 'Edit offline', 'human:ana', {T0}, {T0}, 'todo', 1, 'proposal', 1),
            (3, 3, 'Keep drafts on the device', 'human:ana', {T0}, {T0}, 'in_progress', 0, 'proposal', 0),
            (4, 4, 'Turn on the export flag', 'human:ana', {T0}, {T0}, 'done', 0, 'human', 0);
        INSERT INTO task_labels (task_id, label_id) VALUES (1, 101), (2, 101), (3, 101), (4, 101);
        INSERT INTO checklists (id, task_id, name, position, created_at) VALUES (1, 2, 'Subtasks', 0, {T0});
        INSERT INTO checklist_items (number, checklist_id, linked_task_id, position, created_at) VALUES (1, 1, 3, 0, {T0});
        INSERT INTO dependencies (task_id, needs_task_id, origin, created_by, created_at) VALUES (2, 3, 'checklist', 'human:ana', {T0});
        INSERT INTO completions (task_id, kind, created_at) VALUES (4, 'human', {T0});
        INSERT INTO counters (kind, next) VALUES ('task', 5), ('checklist_item', 2);
        INSERT INTO claims (kind, task_id, worker_id, acquired_at, renewed_at) VALUES ('implementation', 3, 101, {T0}, {T0});
        INSERT INTO worker_turns (worker_process_id, role, area_id, task_id, model, cost_micro_usd, input_tokens,
                                  output_tokens, cache_read_tokens, cache_write_tokens, failed, interrupted, created_at)
        VALUES (101, 'task_worker', 101, 3, 'opus', 250000, 1000, 200, 0, 0, 0, 0, {T0});
        "
    )
}

const CHECKS: &str = r#"
[[check]]
name = "export-written"
run = "test -s export.txt"

[[check]]
name = "export-ready"
stage = "integration"
run = "grep -qx Ready export.txt"
"#;

/// The project of [`fixture`], opened by this daemon, which applies every later migration to it.
async fn upgraded() -> Harness {
    let project = TestProject::initialized(async |root, _, _| {
        let paths = ProjectPaths::new(root);
        std::fs::create_dir_all(paths.db().parent().unwrap()).unwrap();
        let options = SqliteConnectOptions::new()
            .filename(paths.db())
            .create_if_missing(true)
            .foreign_keys(true);
        let mut conn = SqliteConnection::connect_with(&options).await.unwrap();
        let mut before: Migrator = sqlx::migrate!("../fold-store/migrations/project");
        let added = before
            .migrations
            .iter()
            .position(|migration| migration.description == GOALS_ARRIVE)
            .unwrap();
        before.migrations = Cow::Owned(before.migrations[..added].to_vec());
        before.run(&mut conn).await.unwrap();
        sqlx::raw_sql(sqlx::AssertSqlSafe(fixture()))
            .execute(&mut conn)
            .await
            .unwrap();
        conn.close().await.unwrap();
    })
    .await;
    let mut h = Harness::start_upgraded(project, &[("fold-checks.toml", CHECKS)]).await;
    h.connect_tagged(MAIN, &["main"]).await;
    h
}

/// G-1: `export` (MS-1) is proven by an integration check, `sync` (MS-2) by a person; neither milestone needs the other. The version proposes delegation terms.
fn outline() -> Value {
    json!({
        "outcome": "Export the offline edits.", "rationale": "People leave with their work.",
        "constraints": [], "exclusions": [],
        "criteria": [
            {"key": "export", "required": true, "proof": "check", "expect": "The export file says Ready", "target": "export"},
            {"key": "sync", "required": true, "proof": "human", "expect": "The server gets the edit once", "target": "sync"}
        ],
        "milestones": [
            {"key": "export", "outcome": "Export", "criteria": ["export"], "needs": []},
            {"key": "sync", "outcome": "Sync", "criteria": ["sync"], "needs": []}
        ],
        "delegation": {
            "operations": ["publish", "split"], "areas": ["frontend-work"], "kinds": ["proposal", "human"],
            "limits": {"max_tasks_per_revision": 4, "max_revisions": 10, "max_retries": 1}
        }
    })
}

/// A person approves G-1 v1 plan by plan, which leaves its terms ungranted.
async fn approve_plan_by_plan(h: &Harness) {
    let (status, goal) = h
        .http(
            Method::POST,
            &format!("{GOAL}/versions/1/decision"),
            Some(&json!({"action": "approve_without_delegation", "request_key": "approve-1"})),
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{goal}");
    assert_eq!(goal["delegation"]["standing"], "proposed", "{goal}");
}

/// The preview a person reads in Goals of `tasks`, such as `T-1,T-2`, for `milestone`.
async fn preview(h: &Harness, milestone: &str, tasks: &str) -> Value {
    let (status, preview) = h
        .http(
            Method::GET,
            &format!("{GOAL}/adoption-preview?milestone={milestone}&tasks={tasks}"),
            None,
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    preview
}

/// A person adopts the tasks of `seen`, a preview, into `milestone` with `key`.
async fn adopt(h: &Harness, milestone: &str, seen: &Value, key: &str) -> (StatusCode, Value) {
    let tasks: Vec<Value> = seen["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|task| task["id"].clone())
        .collect();
    h.http(
        Method::POST,
        &format!("{BASE}/milestones/{milestone}/adoptions"),
        Some(&json!({
            "tasks": tasks, "expected_plan_revision": seen["revision"], "preview_digest": seen["digest"],
            "reason": "This work already serves the goal.", "request_key": key, "expected_human": HUMAN
        })),
        HUMAN,
    )
    .await
}

/// Each task's status, holder and blocked flag, with the completions, claims and workspaces of the project.
async fn work(h: &Harness) -> Value {
    let graph = h
        .call(
            MAIN,
            "get_task_graph",
            json!({"include_done": true, "detail": "full"}),
        )
        .await;
    let rows: Vec<(i64, i64, Option<i64>, i64)> = sqlx::query_as(
        "SELECT (SELECT COUNT(*) FROM completions), (SELECT COUNT(*) FROM claims),
                (SELECT MAX(released_at) FROM claims), (SELECT COUNT(*) FROM workspaces)",
    )
    .fetch_all(h.handle.store.read())
    .await
    .unwrap();
    json!({"tasks": graph["tasks"], "rows": format!("{rows:?}")})
}

/// The milestone receipt and the adoption each turn on a task named as its owner when it was recorded, with its cost.
async fn turns(h: &Harness) -> Vec<(Option<i64>, Option<i64>, i64)> {
    sqlx::query_as(
        "SELECT owner_task_number, owner_adoption_task_number, cost_micro_usd FROM worker_turns
         WHERE task_id IS NOT NULL ORDER BY id",
    )
    .fetch_all(h.handle.store.read())
    .await
    .unwrap()
}

/// Tasks from before goals join a milestone with a person's approval and keep their status, claim, completion and history; a retry returns the same receipt, an owned or changed task is refused, no delegation is granted, and a check on an adopted task proves the milestone's criterion.
#[tokio::test]
async fn acceptance_106_tasks_from_before_goals_join_a_milestone_and_keep_their_work() {
    let mut h = upgraded().await;
    submit(&h, MAIN, 1, outline()).await;
    approve_plan_by_plan(&h).await;
    // The task worker of the earlier release had no process when this daemon opened the project, so the daemon failed it and released its claim; the lead of the area takes T-3 up again.
    let legacy: Vec<(String, Option<String>)> = sqlx::query_as(
        "SELECT w.state, c.release_reason FROM worker_processes w JOIN agents a ON a.id = w.agent_id
         JOIN workers k ON k.agent_id = a.id JOIN claims c ON c.worker_id = k.id WHERE a.name = 'legacy'",
    )
    .fetch_all(h.handle.store.read())
    .await
    .unwrap();
    assert_eq!(
        legacy,
        [("failed".to_owned(), Some("worker_failed".to_owned()))]
    );
    h.start_work("frontend", "T-3").await;
    let before = work(&h).await;
    let history = turns(&h).await;
    assert_eq!(history, [(None, None, 250_000)]);

    let seen = h
        .call(
            MAIN,
            "get_adoption_preview",
            json!({"goal": "G-1", "milestone": "MS-1"}),
        )
        .await;
    assert_eq!(seen["revision"], 0, "{seen}");
    assert_eq!(
        seen["groups"],
        json!([
            {"anchor": null, "tasks": ["T-1"], "mixed_areas": false, "open_proposals": []},
            {"anchor": "T-2", "tasks": ["T-2", "T-3"], "mixed_areas": false, "open_proposals": []},
            {"anchor": null, "tasks": ["T-4"], "mixed_areas": false, "open_proposals": []}
        ])
    );
    let claimed = &seen["tasks"][2];
    assert_eq!(claimed["id"], "T-3", "{seen}");
    assert_eq!(claimed["live_claim"], true);
    assert_eq!(claimed["parent"], "T-2");
    assert_eq!(claimed["unowned_cost_micro_usd"], 250_000);
    assert_eq!(seen["tasks"][3]["status"], "done");
    let lead = h
        .refused(
            "frontend",
            "get_adoption_preview",
            json!({"goal": "G-1", "milestone": "MS-1"}),
        )
        .await;
    assert_eq!(lead["code"], "main_agent_required", "{lead}");

    // The stand-alone and the Done task join MS-1, the feature with its claimed child MS-2.
    let chosen = preview(&h, "MS-1", "T-1,T-4").await;
    let (status, adopted) = adopt(&h, "MS-1", &chosen, "adopt-export").await;
    assert_eq!(status, StatusCode::OK, "{adopted}");
    let summary = &adopted["summary"];
    assert_eq!(summary["kind"], "adoption");
    assert_eq!(summary["route"], "human");
    assert_eq!(summary["decision"]["action"], "approve_and_publish");
    assert_eq!(summary["decision"]["actor"], "human:ana");
    assert_eq!(
        summary["decision"]["tasks"],
        json!([{"key": "T-1", "id": "T-1"}, {"key": "T-4", "id": "T-4"}])
    );
    assert_eq!(adopted["tasks"], json!([]));
    let nested = preview(&h, "MS-2", "T-2,T-3").await;
    assert_eq!(nested["tasks"][1]["live_claim"], true, "{nested}");
    let (status, joined) = adopt(&h, "MS-2", &nested, "adopt-sync").await;
    assert_eq!(status, StatusCode::OK, "{joined}");

    // A retry after a lost answer returns the same receipt, though the revision and the preview moved on.
    let (status, again) = adopt(&h, "MS-1", &chosen, "adopt-export").await;
    assert_eq!(status, StatusCode::OK, "{again}");
    assert_eq!(again, adopted);
    let mut reversed = chosen.clone();
    reversed["tasks"].as_array_mut().unwrap().reverse();
    let (status, again) = adopt(&h, "MS-1", &reversed, "adopt-export").await;
    assert_eq!(status, StatusCode::OK, "{again}");
    assert_eq!(
        again, adopted,
        "the same tasks in another order are the same adoption"
    );
    let (status, stale) = adopt(&h, "MS-1", &chosen, "adopt-export-again").await;
    assert_eq!(status, StatusCode::CONFLICT, "{stale}");
    assert_eq!(stale["error"]["code"], "plan_version_stale");
    assert_eq!(
        stale["error"]["details"]["hint"],
        "open a new adoption preview; another change of the milestone was published"
    );
    let (status, history) = h
        .http(
            Method::GET,
            &format!("{BASE}/milestones/MS-1/plans"),
            None,
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{history}");
    assert_eq!(history["revision"], 1, "{history}");
    assert_eq!(history["plans"].as_array().unwrap().len(), 1, "{history}");

    // The adoption changed no status, claim, completion or workspace, granted nothing, and left the earlier turn without an owner.
    assert_eq!(work(&h).await, before);
    assert_eq!(turns(&h).await, [(None, None, 250_000)]);
    let goal = h.call(MAIN, "get_goal", json!({"id": "G-1"})).await;
    assert_eq!(goal["delegation"]["standing"], "proposed", "{goal}");
    let progress = h
        .call(MAIN, "get_goal_progress", json!({"goal": "G-1"}))
        .await;
    assert_eq!(
        progress["milestones"][0]["tasks"],
        json!(["T-1", "T-4"]),
        "{progress}"
    );
    assert_eq!(
        progress["milestones"][1]["tasks"],
        json!(["T-2", "T-3"]),
        "{progress}"
    );
    let events = h.events().await;
    let published: Vec<&Value> = events
        .iter()
        .filter(|event| event.kind == "milestone.plan_published")
        .map(|event| &event.data)
        .collect();
    assert_eq!(published.len(), 2, "{published:?}");
    assert!(
        published
            .iter()
            .all(|data| data["kind"] == "adoption" && data["route"] == "human"),
        "{published:?}"
    );

    // A task a milestone owns cannot join another one.
    let owned = preview(&h, "MS-2", "T-1").await;
    assert_eq!(owned["tasks"][0]["owned"], true, "{owned}");
    assert_eq!(owned["tasks"][0]["milestone"], "MS-1");
    let (status, refused) = adopt(&h, "MS-2", &owned, "adopt-owned").await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    assert_eq!(refused["error"]["code"], "adoption_conflict");
    assert_eq!(refused["error"]["details"]["task"], "T-1");
    assert_eq!(
        refused["error"]["details"]["hint"],
        "open a new adoption preview"
    );

    // A task that changed after the preview is refused, and the person opens a new preview.
    let later = h.create_task("frontend", "Write the import").await;
    let stale = preview(&h, "MS-2", &later).await;
    h.call("frontend", "claim_task", json!({"id": later})).await;
    let (status, refused) = adopt(&h, "MS-2", &stale, "adopt-stale").await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    assert_eq!(refused["error"]["code"], "adoption_conflict");
    assert_eq!(refused["error"]["details"]["reason"], "preview_changed");
    assert_eq!(
        refused["error"]["details"]["hint"],
        "open a new adoption preview"
    );
    let fresh = preview(&h, "MS-2", &later).await;
    assert_eq!(fresh["tasks"][0]["live_claim"], true, "{fresh}");
    let (status, joined) = adopt(&h, "MS-2", &fresh, "adopt-fresh").await;
    assert_eq!(status, StatusCode::OK, "{joined}");

    // The adopted T-1 is built, and the integration check on it proves the criterion of its milestone.
    let work = h.start_work("frontend", "T-1").await;
    work.write(&[("export.txt", "Ready\n")]);
    h.call(
        "frontend",
        "create_proposal",
        json!({"task": "T-1", "intent": WHOLE_CHANGE, "title": "Write the export", "evidence": "Check the export file."}),
    )
    .await;
    let proposal = eventually(WAIT, async || {
        let open = h
            .call("review", "list_proposals", json!({"state": "open"}))
            .await;
        match open["proposals"][0]["id"].as_str() {
            Some(id) => Ok(id.to_owned()),
            None => Err(open),
        }
    })
    .await;
    h.give_review("review", &proposal).await;
    h.approve(&proposal).await;
    h.call(
        "review",
        "integrate_proposal",
        json!({"id": proposal, "expected_version": 1}),
    )
    .await;
    eventually(WAIT, async || {
        let view = h
            .call("review", "get_proposal", json!({"id": proposal}))
            .await;
        if view["state"] == "integrated" {
            Ok(())
        } else {
            Err(view)
        }
    })
    .await;
    let runs = h
        .call(
            MAIN,
            "list_check_runs",
            json!({"task": "T-1", "state": "passed"}),
        )
        .await;
    let integration = runs["runs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|run| run["stage"] == "integration")
        .unwrap()["run"]
        .clone();
    let progress = h
        .call(MAIN, "get_goal_progress", json!({"goal": "G-1"}))
        .await;
    let linked = h
        .call(
            MAIN,
            "link_goal_evidence",
            json!({
                "goal": "G-1", "key": "export", "expected_goal_version": 1, "request_key": "export-check",
                "expected_scope": progress["criteria"][0]["scope"], "task": "T-1", "check": integration,
                "note": "The export-ready check reads Ready from the merged export file."
            }),
        )
        .await;
    assert_eq!(linked["criteria"][0]["state"], "passed", "{linked}");
    assert_eq!(linked["criteria"][0]["history"][0]["task"], "T-1");
    assert_consistent(&h.project).await;
    h.stop().await;
}

/// Main stages an adoption with propose_replan, which a person always decides, also under a granted delegation and with the user's words; an owned task is refused with main's step, and a task that another milestone took after staging is refused with the person's step.
#[tokio::test]
async fn acceptance_106_main_stages_an_adoption_and_a_person_decides_it() {
    let mut h = Harness::start().await;
    h.connect_tagged(MAIN, &["main"]).await;
    let first = h.create_task("frontend", "Write the export").await;
    let second = h.create_task("frontend", "Write the import").await;
    submit(&h, MAIN, 1, outline()).await;
    let granted = approve_and_grant(&h, 1).await;
    assert_eq!(granted, digest(&h, 1).await);

    let adoption = |name: &str, milestone: &str, revision: u32, task: &str| {
        json!({
            "goal": "G-1", "expected_goal_version": 1, "milestone": milestone, "expected_plan_revision": revision,
            "name": name, "expected_version": 0, "request_key": name, "summary": format!("Adopt {task}"),
            "reason": "This work already serves the goal.", "operations": [{"op": "adopt", "task": task}],
            "approval": "Yes, adopt it."
        })
    };
    let staged = h
        .call(
            MAIN,
            "propose_replan",
            adoption("adopt-export", "MS-1", 0, &first),
        )
        .await;
    assert_eq!(staged["state"], "awaiting_approval", "{staged}");
    assert_eq!(staged["route"], "human", "{staged}");
    let steps = staged["escalations"].as_array().unwrap();
    assert!(!steps.is_empty(), "{staged}");
    for step in steps {
        assert_eq!(
            step["hint"],
            "a person decides an adoption in Plan reviews or in Goals; the user's words do not publish it",
            "{staged}"
        );
    }
    let read = h
        .call(MAIN, "get_plan_candidate", json!({"name": "adopt-export"}))
        .await;
    assert_eq!(read["kind"], "adoption", "{read}");
    assert_eq!(read["operations"], json!([{"op": "adopt", "task": first}]));
    let (status, decided) = h
        .http(
            Method::POST,
            &format!("{BASE}/main/plans/adopt-export/versions/1/decision"),
            Some(&json!({"action": "approve_and_publish", "expected_human": HUMAN})),
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{decided}");
    assert_eq!(
        decided["summary"]["decision"]["tasks"],
        json!([{"key": first, "id": first}])
    );

    let refused = h
        .refused(
            MAIN,
            "propose_replan",
            adoption("adopt-again", "MS-2", 0, &first),
        )
        .await;
    assert_eq!(refused["code"], "adoption_conflict", "{refused}");
    assert_eq!(refused["hint"], "call get_adoption_preview again");

    // A person adopts the second task into MS-2 while main's adoption of it into MS-1 waits.
    let waiting = h
        .call(
            MAIN,
            "propose_replan",
            adoption("adopt-import", "MS-1", 1, &second),
        )
        .await;
    assert_eq!(waiting["state"], "awaiting_approval", "{waiting}");
    let seen = preview(&h, "MS-2", &second).await;
    let (status, adopted) = adopt(&h, "MS-2", &seen, "adopt-import-sync").await;
    assert_eq!(status, StatusCode::OK, "{adopted}");
    let (status, error) = h
        .http(
            Method::POST,
            &format!("{BASE}/main/plans/adopt-import/versions/1/decision"),
            Some(&json!({"action": "approve_and_publish", "expected_human": HUMAN})),
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    assert_eq!(error["error"]["code"], "adoption_conflict");
    assert_eq!(
        error["error"]["details"]["hint"],
        "open a new adoption preview"
    );

    // Another adoption moves MS-1 on before the person decides main's adoption, so the person asks main again or adopts in Goals.
    let report = h.create_task("frontend", "Write the report").await;
    let print = h.create_task("frontend", "Print the report").await;
    let staged = h
        .call(
            MAIN,
            "propose_replan",
            adoption("adopt-report", "MS-1", 1, &report),
        )
        .await;
    assert_eq!(staged["state"], "awaiting_approval", "{staged}");
    let seen = preview(&h, "MS-1", &print).await;
    let (status, adopted) = adopt(&h, "MS-1", &seen, "adopt-print").await;
    assert_eq!(status, StatusCode::OK, "{adopted}");
    let (status, error) = h
        .http(
            Method::POST,
            &format!("{BASE}/main/plans/adopt-report/versions/1/decision"),
            Some(&json!({"action": "approve_and_publish", "expected_human": HUMAN})),
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    assert_eq!(error["error"]["code"], "plan_version_stale");
    assert_eq!(
        error["error"]["details"]["hint"],
        "request changes so main prepares the adoption again for the milestone as it is now, or adopt the tasks in Goals"
    );
    assert_consistent(&h.project).await;
    h.stop().await;
}

/// The task worker `agent` once idle after `turns` turns, with the cost of all its turns.
async fn idle_after(h: &Harness, agent: &str, turns: u64) -> u64 {
    let name = AgentName::parse(agent).unwrap();
    eventually(WAIT, async || {
        let row = h.handle.agents().get_worker(&name).await.unwrap();
        if row.state == WorkerState::Idle && row.turns >= turns {
            Ok(row.cost_micro_usd)
        } else {
            Err((row.state, row.turns))
        }
    })
    .await
}

/// A task on the receipt of a stand-alone plan a person decided joins a milestone whose prerequisite is not verified, through main's staged adoption, and keeps that receipt; its turns before the adoption stay without an owner and the later ones belong to the milestone. A task joins no milestone whose order its needs contradict.
#[tokio::test]
async fn acceptance_106_a_planned_task_joins_a_later_milestone_and_order_still_holds() {
    let fake = FakeClaude::new("result").resuming_with("resumed");
    let h = supervised_with_areas(&fake).await;
    let staged = h
        .call(
            MAIN,
            "create_task",
            json!({
                "title": "Search everything", "description": "Match all fields.",
                "labels": Harness::work_labels_of("frontend"),
                "candidate": {"name": "search", "expected_version": 0, "request_key": "search", "summary": "Add a search box."}
            }),
        )
        .await;
    assert_eq!(staged["state"], "awaiting_approval", "{staged}");
    let (status, decided) = h
        .http(
            Method::POST,
            &format!("{BASE}/main/plans/search/versions/1/decision"),
            Some(&json!({"action": "approve_and_publish", "expected_human": HUMAN})),
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{decided}");
    let receipt = json!([{"key": "task", "id": "T-1"}]);
    assert_eq!(decided["summary"]["decision"]["tasks"], receipt);
    let started = h
        .call(
            "frontend",
            "start_worker",
            json!({"role": "task_worker", "tasks": ["T-1"]}),
        )
        .await;
    let worker = started["worker"]["name"].as_str().unwrap().to_owned();
    let before = idle_after(&h, &worker, 1).await;
    assert!(before > 0);
    let store = h
        .create_task_for("frontend", "frontend", "Keep the store")
        .await;
    let user = h
        .call(
            "frontend",
            "create_task",
            json!({"title": "Use the store", "labels": Harness::work_labels_of("frontend"), "needs": [store]}),
        )
        .await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    submit(
        &h,
        MAIN,
        1,
        delegation_support::outline(delegation_support::terms()),
    )
    .await;
    let (status, goal) = h
        .http(
            Method::POST,
            &format!("{GOAL}/versions/1/decision"),
            Some(&json!({"action": "approve_without_delegation", "request_key": "approve-1"})),
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{goal}");

    // The planned task is free to join, and its turn so far stays outside the goal.
    let planned = preview(&h, "MS-2", "T-1").await;
    assert_eq!(planned["tasks"][0]["owned"], false, "{planned}");
    assert_eq!(planned["tasks"][0]["milestone"], Value::Null);
    assert_eq!(planned["tasks"][0]["live_claim"], true);
    assert_eq!(planned["tasks"][0]["unowned_cost_micro_usd"], before);
    assert!(
        planned["groups"]
            .as_array()
            .unwrap()
            .iter()
            .any(|group| group["tasks"] == json!(["T-1"])),
        "{planned}"
    );

    // Main stages its adoption into MS-2, whose prerequisite MS-1 has no verified criterion, and a person approves it in Plan reviews.
    let proposed = h
        .call(
            MAIN,
            "propose_replan",
            json!({
                "goal": "G-1", "expected_goal_version": 1, "milestone": "MS-2", "expected_plan_revision": 0,
                "name": "adopt-search", "expected_version": 0, "request_key": "adopt-search",
                "summary": "Adopt the search", "reason": "Search serves the shared edits.",
                "operations": [{"op": "adopt", "task": "T-1"}]
            }),
        )
        .await;
    assert_eq!(proposed["state"], "awaiting_approval", "{proposed}");
    let unchanged = work(&h).await;
    let (status, adopted) = h
        .http(
            Method::POST,
            &format!("{BASE}/main/plans/adopt-search/versions/1/decision"),
            Some(&json!({"action": "approve_and_publish", "expected_human": HUMAN})),
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{adopted}");
    assert_eq!(
        adopted["summary"]["decision"]["tasks"],
        json!([{"key": "T-1", "id": "T-1"}])
    );
    assert_eq!(work(&h).await, unchanged);
    let (status, kept) = h
        .http(
            Method::GET,
            &format!("{BASE}/main/plans/search/versions/1"),
            None,
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{kept}");
    assert_eq!(kept["summary"]["decision"]["tasks"], receipt, "{kept}");
    let owned = preview(&h, "MS-1", "T-1").await;
    assert_eq!(owned["tasks"][0]["owned"], true, "{owned}");
    assert_eq!(owned["tasks"][0]["milestone"], "MS-2");
    let again = h
        .refused(
            MAIN,
            "propose_replan",
            json!({
                "goal": "G-1", "expected_goal_version": 1, "milestone": "MS-1", "expected_plan_revision": 0,
                "name": "adopt-search-again", "expected_version": 0, "request_key": "adopt-search-again",
                "summary": "Adopt the search", "reason": "Search serves the editor.",
                "operations": [{"op": "adopt", "task": "T-1"}]
            }),
        )
        .await;
    assert_eq!(again["code"], "adoption_conflict", "{again}");
    let progress = h
        .call(MAIN, "get_goal_progress", json!({"goal": "G-1"}))
        .await;
    assert_eq!(
        progress["milestones"][1]["tasks"],
        json!(["T-1"]),
        "{progress}"
    );
    let (status, board) = h
        .http(Method::GET, &format!("{BASE}/board"), None, HUMAN)
        .await;
    assert_eq!(status, StatusCode::OK, "{board}");
    let card = board["columns"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|column| column["cards"].as_array().unwrap().iter())
        .find(|card| card["task"] == "T-1")
        .unwrap();
    assert_eq!(
        (&card["goal"], &card["milestone"]),
        (&json!("G-1"), &json!("MS-2")),
        "{card}"
    );

    // The worker's next turn on T-1 names only the adoption and belongs to MS-2; the turn before the adoption keeps no owner, because a stand-alone receipt owns no turn.
    let clock = h.project.clock().clone();
    h.handle
        .workers
        .sweep_idle(clock.advance(Duration::from_secs(15 * 60)).unwrap())
        .await
        .unwrap();
    h.handle
        .agents()
        .resume_worker(
            &Actor::human(HumanName::parse(HUMAN).unwrap()),
            &AgentName::parse(&worker).unwrap(),
            "Go on.".to_owned(),
        )
        .await
        .unwrap();
    let after = idle_after(&h, &worker, 2).await;
    assert!(after > before);
    assert_eq!(
        turns(&h).await,
        [
            (None, None, before as i64),
            (None, Some(1), (after - before) as i64)
        ]
    );
    let (status, cost) = h
        .http(Method::GET, &format!("{GOAL}/cost"), None, HUMAN)
        .await;
    assert_eq!(status, StatusCode::OK, "{cost}");
    assert_eq!(
        cost["owned_total"]["cost_micro_usd"],
        after - before,
        "{cost}"
    );
    assert_eq!(cost["owned"][0]["milestone"], "MS-2", "{cost}");
    assert_eq!(
        cost["unattributed_total"]["cost_micro_usd"], before,
        "{cost}"
    );

    // The user of the store joins MS-1; the store cannot then join MS-2, which comes after MS-1, though existing work may join MS-2 before MS-1 is verified.
    let first = preview(&h, "MS-1", &user).await;
    let (status, joined) = adopt(&h, "MS-1", &first, "adopt-user").await;
    assert_eq!(status, StatusCode::OK, "{joined}");
    let later = preview(&h, "MS-2", &store).await;
    let (status, refused) = adopt(&h, "MS-2", &later, "adopt-store").await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    assert_eq!(refused["error"]["code"], "dependency_cycle");
    assert_eq!(
        refused["error"]["details"]["hint"],
        "adopt the task into a milestone whose order fits the milestones of the tasks it needs and that need it, or remove the dependency on the board"
    );
    let reversed = h
        .refused(
            MAIN,
            "propose_replan",
            json!({
                "goal": "G-1", "expected_goal_version": 1, "milestone": "MS-2", "expected_plan_revision": 1,
                "name": "adopt-store", "expected_version": 0, "request_key": "adopt-store",
                "summary": "Adopt the store", "reason": "The store serves the shared edits.",
                "operations": [{"op": "adopt", "task": store}]
            }),
        )
        .await;
    assert_eq!(reversed["code"], "dependency_cycle", "{reversed}");
    let free = h
        .create_task_for("frontend", "frontend", "Show the sync state")
        .await;
    let seen = preview(&h, "MS-2", &free).await;
    let (status, joined) = adopt(&h, "MS-2", &seen, "adopt-free").await;
    assert_eq!(status, StatusCode::OK, "{joined}");
    assert_consistent(&h.project).await;
}
