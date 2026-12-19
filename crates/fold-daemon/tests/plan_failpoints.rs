#![cfg(test)]

use std::collections::BTreeMap;
use std::time::Duration;

use axum::http::{Method, StatusCode};
use fold_core::WorkerState;
use fold_daemon::http::events::EventEnvelope;
use fold_daemon::services::projects::{list_web_tokens, revoke_web_token};
use serde_json::{Value, json};

use crate::common::acceptance::{HUMAN, Harness};
use crate::common::invariants::assert_consistent;
use crate::common::sse::{Frame, Sse};
use crate::delegation_support::{self as delegation, BASE, GOAL, MAIN};
use crate::supervised_main::{UNREAD_TURN, connect_main, supervised, until_told};
use crate::worker_resume::until_state;
use crate::workers_support::FakeClaude;

const PLANS: &str = "/api/v1/projects/demo/main/plans";

/// A second person of the project, in another browser.
const OTHER: &str = "bea";

/// The tables a plan command writes.
const TABLES: [&str; 10] = [
    "plan_candidates",
    "plan_decisions",
    "plan_candidate_tasks",
    "plan_operations",
    "milestone_adoptions",
    "tasks",
    "dependencies",
    "checklist_items",
    "messages",
    "message_recipients",
];

/// The event types a plan command stores, by prefix.
const KINDS: [&str; 5] = ["plan.", "task.", "milestone.", "dependency.", "message."];

/// Everything a plan command writes, counted: the rows of [`TABLES`], each named draft's state, and the stored events of [`KINDS`] by type.
async fn rows(h: &Harness) -> Value {
    let read = h.handle.store.read();
    let mut counts = serde_json::Map::new();
    for table in TABLES {
        let count: i64 =
            sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT COUNT(*) FROM {table}")))
                .fetch_one(read)
                .await
                .unwrap();
        counts.insert(table.to_owned(), json!(count));
    }
    let drafts: Vec<(String, String)> =
        sqlx::query_as("SELECT name, state FROM task_plans ORDER BY name")
            .fetch_all(read)
            .await
            .unwrap();
    counts.insert("drafts".to_owned(), json!(drafts));
    let mut events = BTreeMap::<String, u32>::new();
    for event in h.events().await {
        if KINDS.iter().any(|kind| event.kind.starts_with(kind)) {
            *events.entry(event.kind).or_default() += 1;
        }
    }
    counts.insert("events".to_owned(), json!(events));
    Value::Object(counts)
}

/// How many stored events of `kind` name the plan `name`.
async fn stored(h: &Harness, kind: &str, name: &str) -> usize {
    h.events()
        .await
        .iter()
        .filter(|event| event.kind == kind && event.data["plan"] == name)
        .count()
}

/// G-1 of [`delegation::outline`] without delegation terms, so each plan of its milestones waits for a person.
fn outline() -> Value {
    let mut outline = delegation::outline(Value::Null);
    outline.as_object_mut().unwrap().remove("delegation");
    outline
}

/// `main` drafts and submits G-1 v1 of [`outline`], and a person approves it.
async fn approved_goal(h: &Harness) {
    delegation::submit(h, MAIN, 1, outline()).await;
    delegation::approve(h, 1).await;
}

/// A supervised project with G-1 v1 approved and its main connected.
async fn goal_led(fake: &FakeClaude) -> Harness {
    let mut h = supervised(fake).await;
    connect_main(&mut h, fake).await;
    approved_goal(&h).await;
    h
}

/// A personal project, its main connected with the `main` tag, two tasks from before the goal, T-1 and T-2, and G-1 v1 approved.
async fn personal_with_tasks() -> Harness {
    let mut h = Harness::start().await;
    h.connect_tagged(MAIN, &["main"]).await;
    assert_eq!(h.create_task("frontend", "Write the export").await, "T-1");
    assert_eq!(h.create_task("frontend", "Write the import").await, "T-2");
    approved_goal(&h).await;
    h
}

/// The supervised main stops with the daemon, the daemon starts again, and main's session connects again from its newest run.
async fn restart_supervised(h: &mut Harness, fake: &FakeClaude) {
    h.disconnect(MAIN).await;
    h.restart().await;
    connect_main(h, fake).await;
}

/// The daemon stops and starts again, and the personal main's terminal session connects again.
async fn restart_personal(h: &mut Harness) {
    h.disconnect(MAIN).await;
    h.restart().await;
    h.connect_tagged(MAIN, &["main"]).await;
}

/// Two tasks of milestone MS-1 of G-1 v1, `replay` after `queue`, as version `previous + 1` of `name` on the milestone's `revision`.
fn plan(name: &str, previous: u32, revision: u32) -> Value {
    json!({
        "candidate": {
            "name": name, "summary": "Keep offline edits.", "request_key": format!("{name}-{previous}"),
            "expected_version": previous,
            "scope": {"goal": "G-1", "goal_version": 1, "milestone": "MS-1", "expected_plan_revision": revision}
        },
        "tasks": [
            {"key": "queue", "title": "Queue edits", "description": "Keep pending edits across restarts."},
            {"key": "replay", "title": "Replay edits", "description": "Send queued edits once.", "needs": ["queue"]}
        ]
    })
}

/// `main`'s adoption of `task` into MS-1 at `revision`.
fn adoption(name: &str, revision: u32, task: &str) -> Value {
    json!({
        "goal": "G-1", "expected_goal_version": 1, "milestone": "MS-1", "expected_plan_revision": revision,
        "name": name, "expected_version": 0, "request_key": name, "summary": format!("Adopt {task}"),
        "reason": "This work already serves the goal.", "operations": [{"op": "adopt", "task": task}]
    })
}

async fn approve(h: &Harness, name: &str, version: u32) -> (StatusCode, Value) {
    h.http(
        Method::POST,
        &format!("{PLANS}/{name}/versions/{version}/decision"),
        Some(&json!({"action": "approve_and_publish", "expected_human": HUMAN})),
        HUMAN,
    )
    .await
}

async fn return_plan(h: &Harness, name: &str, version: u32) -> (StatusCode, Value) {
    h.http(
        Method::POST,
        &format!("{PLANS}/{name}/versions/{version}/decision"),
        Some(&json!({
            "action": "request_changes", "reason": "Split the replay by server.", "expected_human": HUMAN
        })),
        HUMAN,
    )
    .await
}

/// The person's decision on `name` while `point` stops it: the answer is an error.
async fn stopped(
    h: &Harness,
    point: &str,
    decide: impl AsyncFnOnce(&Harness) -> (StatusCode, Value),
) {
    fail::cfg(point, "return").unwrap();
    let (status, error) = decide(h).await;
    fail::remove(point);
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{error}");
}

/// `main`'s call of `tool` while `point` stops it: the call fails.
async fn refused_at(h: &Harness, point: &str, tool: &str, input: Value) {
    fail::cfg(point, "return").unwrap();
    let error = h.refused(MAIN, tool, input).await;
    fail::remove(point);
    assert_eq!(error["code"], "failpoint", "{error}");
}

async fn history(h: &Harness) -> Value {
    let (status, history) = h
        .http(
            Method::GET,
            &format!("{BASE}/milestones/MS-1/plans"),
            None,
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{history}");
    history
}

async fn candidate(h: &Harness, name: &str, version: u32) -> Value {
    delegation::read_plan(h, name, version).await
}

/// A stop inside the write that stages a plan leaves nothing after a restart, and the same request key stages it once. A stop after the write leaves the staged candidate with its notice; the same key gives it back, and a person still decides it.
#[tokio::test]
async fn a_stop_inside_or_after_staging_keeps_none_or_all_of_the_candidate() {
    let scenario = fail::FailScenario::setup();
    let fake = FakeClaude::new("result");
    let mut h = goal_led(&fake).await;
    let before = rows(&h).await;
    refused_at(
        &h,
        "plan_prepare_in_transaction",
        "create_task_plan",
        plan("offline", 0, 0),
    )
    .await;
    restart_supervised(&mut h, &fake).await;
    assert_eq!(rows(&h).await, before);
    assert_eq!(history(&h).await, json!({"revision": 0, "plans": []}));

    refused_at(
        &h,
        "plan_prepare_after_commit",
        "create_task_plan",
        plan("offline", 0, 0),
    )
    .await;
    restart_supervised(&mut h, &fake).await;
    let staged = rows(&h).await;
    assert_eq!(staged["plan_candidates"], 1, "{staged}");
    assert_eq!(staged["tasks"], 0, "{staged}");
    assert_eq!(staged["events"]["plan.staged"], 1, "{staged}");
    let pending = candidate(&h, "offline", 1).await;
    assert!(pending["summary"]["decision"].is_null(), "{pending}");
    let retry = h
        .call(MAIN, "create_task_plan", plan("offline", 0, 0))
        .await;
    assert_eq!(retry["state"], "awaiting_approval", "{retry}");
    assert_eq!(retry["version"], 1);
    assert_eq!(rows(&h).await, staged);

    let (status, receipt) = approve(&h, "offline", 1).await;
    assert_eq!(status, StatusCode::OK, "{receipt}");
    assert_eq!(
        receipt["summary"]["decision"]["tasks"],
        json!([{"key": "queue", "id": "T-1"}, {"key": "replay", "id": "T-2"}])
    );
    assert_consistent(&h.project).await;
    scenario.teardown();
}

/// A stop inside a person's return leaves the plan undecided after a restart; a stop after it leaves the return, which the same request gives back, and main stages the next version.
#[tokio::test]
async fn a_stop_inside_or_after_a_return_keeps_none_or_all_of_the_decision() {
    let scenario = fail::FailScenario::setup();
    let fake = FakeClaude::new("result");
    let mut h = goal_led(&fake).await;
    h.call(MAIN, "create_task_plan", plan("offline", 0, 0))
        .await;
    let before = rows(&h).await;
    stopped(&h, "plan_decide_in_transaction", async |h| {
        return_plan(h, "offline", 1).await
    })
    .await;
    restart_supervised(&mut h, &fake).await;
    assert_eq!(rows(&h).await, before);
    assert!(candidate(&h, "offline", 1).await["summary"]["decision"].is_null());

    stopped(&h, "plan_decide_after_commit", async |h| {
        return_plan(h, "offline", 1).await
    })
    .await;
    restart_supervised(&mut h, &fake).await;
    let returned = candidate(&h, "offline", 1).await;
    let decision = &returned["summary"]["decision"];
    assert_eq!(decision["action"], "request_changes", "{returned}");
    assert_eq!(decision["reason"], "Split the replay by server.");
    assert_eq!(decision["tasks"], json!([]));
    let decided = rows(&h).await;
    assert_eq!(decided["plan_decisions"], 1, "{decided}");
    assert_eq!(decided["tasks"], 0, "{decided}");
    assert_eq!(stored(&h, "plan.decided", "offline").await, 1);
    let (status, again) = return_plan(&h, "offline", 1).await;
    assert_eq!(status, StatusCode::OK, "{again}");
    assert_eq!(again, returned);
    let (status, conflict) = approve(&h, "offline", 1).await;
    assert_eq!(status, StatusCode::CONFLICT, "{conflict}");
    assert_eq!(conflict["error"]["code"], "plan_decision_conflict");
    assert_eq!(rows(&h).await, decided);

    let next = h
        .call(MAIN, "create_task_plan", plan("offline", 1, 0))
        .await;
    assert_eq!(next["state"], "awaiting_approval", "{next}");
    assert_eq!(next["version"], 2);
    assert_consistent(&h.project).await;
    scenario.teardown();
}

/// A stop inside a person's approval of a milestone's first plan leaves no task, edge, decision or revision after a restart. A stop after it leaves the whole publication: revision 1, both tasks with their edge, one decision and one publication event, and main is told at its next run. Retries by the person and by main give the same receipt.
#[tokio::test]
async fn a_stop_inside_or_after_the_first_publication_of_a_milestone_keeps_none_or_all_of_it() {
    let scenario = fail::FailScenario::setup();
    let fake = FakeClaude::new("result");
    let mut h = goal_led(&fake).await;
    h.call(MAIN, "create_task_plan", plan("offline", 0, 0))
        .await;
    let before = rows(&h).await;
    stopped(&h, "plan_decide_in_transaction", async |h| {
        approve(h, "offline", 1).await
    })
    .await;
    restart_supervised(&mut h, &fake).await;
    assert_eq!(rows(&h).await, before);
    assert_eq!(history(&h).await["revision"], 0);
    assert_eq!(delegation::graph(&h, MAIN).await, json!([]));

    let runs = fake.runs_of(MAIN).len();
    stopped(&h, "plan_decide_after_commit", async |h| {
        approve(h, "offline", 1).await
    })
    .await;
    restart_supervised(&mut h, &fake).await;
    assert_eq!(history(&h).await["revision"], 1);
    let graph = delegation::graph(&h, MAIN).await;
    assert_eq!(graph.as_array().unwrap().len(), 2, "{graph}");
    let replay = h.call(MAIN, "get_task", json!({"id": "T-2"})).await;
    assert_eq!(replay["needs"][0]["id"], "T-1", "{replay}");
    let published = rows(&h).await;
    assert_eq!(published["tasks"], 2, "{published}");
    assert_eq!(published["plan_decisions"], 1, "{published}");
    assert_eq!(published["events"]["task.created"], 2, "{published}");
    let events: Vec<_> = h
        .events()
        .await
        .into_iter()
        .filter(|event| event.kind == "milestone.plan_published")
        .collect();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].data["revision"], 1);
    assert_eq!(events[0].data["route"], "human");
    // The stop kept the decision's notice from main's live wake; the start after the restart tells main of it.
    until_told(&fake, &format!("{UNREAD_TURN}: 1.")).await;
    assert!(fake.runs_of(MAIN).len() > runs);
    let notice: String = sqlx::query_scalar(
        "SELECT m.body FROM messages m JOIN message_recipients r ON r.message_id = m.id \
         WHERE r.worker_id IS NOT NULL ORDER BY m.id DESC LIMIT 1",
    )
    .fetch_one(h.handle.store.read())
    .await
    .unwrap();
    assert!(
        notice.starts_with("Plan offline v1 was approved and published by human:ana."),
        "{notice}"
    );

    let receipt = candidate(&h, "offline", 1).await;
    let (status, again) = approve(&h, "offline", 1).await;
    assert_eq!(status, StatusCode::OK, "{again}");
    assert_eq!(again, receipt);
    let retry = h
        .call(MAIN, "create_task_plan", plan("offline", 0, 0))
        .await;
    assert_eq!(retry["state"], "published", "{retry}");
    assert_eq!(retry["tasks"], receipt["summary"]["decision"]["tasks"]);
    assert_eq!(rows(&h).await, published);
    assert_consistent(&h.project).await;
    scenario.teardown();
}

/// Under a granted delegation, main publishes in the write that stages: a stop inside it leaves nothing after a restart, a stop after it leaves the whole publication, and the same request key returns its receipt without a second publication.
#[tokio::test]
async fn a_delegated_publication_keeps_none_or_all_of_its_work_across_a_stop() {
    let scenario = fail::FailScenario::setup();
    let fake = FakeClaude::new("result");
    let mut h = delegation::bounded(&fake).await;
    let mut first = delegation::plan("offline", 0, delegation::first_tasks());
    first["candidate"]["criteria"] = json!(["saved"]);
    let before = rows(&h).await;
    refused_at(
        &h,
        "plan_prepare_in_transaction",
        "create_task_plan",
        first.clone(),
    )
    .await;
    restart_supervised(&mut h, &fake).await;
    assert_eq!(rows(&h).await, before);
    assert_eq!(delegation::revision(&h).await, 0);

    refused_at(
        &h,
        "plan_prepare_after_commit",
        "create_task_plan",
        first.clone(),
    )
    .await;
    restart_supervised(&mut h, &fake).await;
    assert_eq!(delegation::revision(&h).await, 1);
    let published = rows(&h).await;
    assert_eq!(published["tasks"], 3, "{published}");
    assert_eq!(published["events"]["milestone.plan_published"], 1);
    let receipt = delegation::read_plan(&h, "offline", 1).await;
    let decision = &receipt["summary"]["decision"];
    assert_eq!(decision["action"], "delegated", "{receipt}");
    assert_eq!(
        decision["delegation_digest"],
        json!(delegation::digest(&h, 1).await)
    );

    let retry = h.call(MAIN, "create_task_plan", first).await;
    assert_eq!(retry["state"], "published", "{retry}");
    assert_eq!(
        retry["tasks"],
        json!([{"key": "store", "id": "T-1"}, {"key": "editor", "id": "T-2"}, {"key": "api", "id": "T-3"}])
    );
    assert_eq!(rows(&h).await, published);
    assert_consistent(&h.project).await;
    scenario.teardown();
}

/// A plan staged from a named draft survives a stop and a restart: the draft stays open after a stop inside the staging, its preview digest stays the same, the staging call with that digest gives back the staged version after a restart, a "yes" in another thread publishes nothing, and a person's approval publishes the draft once.
#[tokio::test]
async fn a_staged_draft_survives_a_restart_and_a_person_publishes_it_once() {
    let scenario = fail::FailScenario::setup();
    let fake = FakeClaude::new("result");
    let mut h = goal_led(&fake).await;
    let tasks = plan("offline", 0, 0)["tasks"].clone();
    h.call(
        MAIN,
        "create_task_plan",
        json!({"draft": "local", "tasks": tasks}),
    )
    .await;
    let candidate_input = plan("offline", 0, 0)["candidate"].clone();
    let dry = json!({"draft": "local", "dry_run": true, "candidate": candidate_input});
    let preview = h.call(MAIN, "publish_task_plan", dry.clone()).await;
    assert_eq!(preview["ready"], true, "{preview}");
    let digest = preview["draft_digest"].clone();
    assert!(digest.is_string(), "{preview}");
    let mut publish = json!({"draft": "local", "candidate": candidate_input});
    publish["candidate"]["draft_digest"] = digest.clone();

    let before = rows(&h).await;
    refused_at(
        &h,
        "plan_prepare_in_transaction",
        "publish_task_plan",
        publish.clone(),
    )
    .await;
    restart_supervised(&mut h, &fake).await;
    assert_eq!(rows(&h).await, before);
    let again = h.call(MAIN, "publish_task_plan", dry).await;
    assert_eq!(again["draft_digest"], digest, "{again}");
    let staged = h.call(MAIN, "publish_task_plan", publish.clone()).await;
    assert_eq!(staged["state"], "awaiting_approval", "{staged}");
    assert_eq!(staged["version"], 1);
    let frozen = candidate(&h, "offline", 1).await;
    assert_eq!(frozen["summary"]["source_draft"], "local");

    restart_supervised(&mut h, &fake).await;
    let replayed = h.call(MAIN, "publish_task_plan", publish.clone()).await;
    assert_eq!(replayed["state"], "awaiting_approval", "{replayed}");
    assert_eq!(replayed["version"], 1);
    assert_eq!(candidate(&h, "offline", 1).await, frozen);

    let (status, yes) = h
        .http(
            Method::POST,
            &format!("{BASE}/main/messages"),
            Some(&json!({"body": "Yes, publish it.", "submission_id": "yes"})),
            OTHER,
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{yes}");
    until_told(
        &fake,
        &format!("Direct message {} from", yes["id"].as_str().unwrap()),
    )
    .await;
    until_state(&h, MAIN, WorkerState::Idle).await;
    assert_eq!(candidate(&h, "offline", 1).await, frozen);
    assert_eq!(delegation::graph(&h, MAIN).await, json!([]));
    let waiting = rows(&h).await;
    assert_eq!(waiting["drafts"], json!([["local", "drafting"]]));

    let (status, receipt) = approve(&h, "offline", 1).await;
    assert_eq!(status, StatusCode::OK, "{receipt}");
    assert_eq!(receipt["tasks"], frozen["tasks"]);
    let published = rows(&h).await;
    assert_eq!(published["drafts"], json!([["local", "published"]]));
    assert_eq!(published["tasks"], 2, "{published}");
    let retry = h.call(MAIN, "publish_task_plan", publish).await;
    assert_eq!(retry["state"], "published", "{retry}");
    assert_eq!(retry["tasks"], receipt["summary"]["decision"]["tasks"]);
    assert_eq!(rows(&h).await, published);
    assert_eq!(stored(&h, "plan.decided", "offline").await, 1);
    assert_consistent(&h.project).await;
    scenario.teardown();
}

/// The adoption preview a person reads of `task` for MS-1.
async fn adoption_preview(h: &Harness, task: &str) -> Value {
    let (status, preview) = h
        .http(
            Method::GET,
            &format!("{GOAL}/adoption-preview?milestone=MS-1&tasks={task}"),
            None,
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    preview
}

/// A person adopts the tasks of `seen`, a preview, into MS-1 with `key`.
async fn adopt(h: &Harness, seen: &Value, key: &str) -> (StatusCode, Value) {
    let tasks: Vec<Value> = seen["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|task| task["id"].clone())
        .collect();
    h.http(
        Method::POST,
        &format!("{BASE}/milestones/MS-1/adoptions"),
        Some(&json!({
            "tasks": tasks, "expected_plan_revision": seen["revision"], "preview_digest": seen["digest"],
            "reason": "This work already serves the goal.", "request_key": key, "expected_human": HUMAN
        })),
        HUMAN,
    )
    .await
}

/// A person's decision on main's staged adoption, and a person's own adoption, each keep all or none of their adoption records across a stop and a restart; a preview digest from before a stop stays valid, and the retries give the same receipts.
#[tokio::test]
async fn adoption_decisions_keep_none_or_all_of_their_records_across_a_stop() {
    let scenario = fail::FailScenario::setup();
    let mut h = personal_with_tasks().await;
    let staged = h
        .call(MAIN, "propose_replan", adoption("adopt-export", 0, "T-1"))
        .await;
    assert_eq!(staged["state"], "awaiting_approval", "{staged}");
    let before = rows(&h).await;
    stopped(&h, "plan_decide_in_transaction", async |h| {
        approve(h, "adopt-export", 1).await
    })
    .await;
    restart_personal(&mut h).await;
    assert_eq!(rows(&h).await, before);
    assert_eq!(history(&h).await["revision"], 0);

    stopped(&h, "plan_decide_after_commit", async |h| {
        approve(h, "adopt-export", 1).await
    })
    .await;
    restart_personal(&mut h).await;
    assert_eq!(history(&h).await["revision"], 1);
    let decided = candidate(&h, "adopt-export", 1).await;
    assert_eq!(
        decided["summary"]["decision"]["tasks"],
        json!([{"key": "T-1", "id": "T-1"}]),
        "{decided}"
    );
    let adopted = rows(&h).await;
    assert_eq!(adopted["milestone_adoptions"], 1, "{adopted}");
    assert_eq!(adopted["tasks"], before["tasks"]);
    let (status, again) = approve(&h, "adopt-export", 1).await;
    assert_eq!(status, StatusCode::OK, "{again}");
    assert_eq!(again, decided);
    assert_eq!(rows(&h).await, adopted);

    let seen = adoption_preview(&h, "T-2").await;
    assert_eq!(seen["revision"], 1, "{seen}");
    fail::cfg("adoption_in_transaction", "return").unwrap();
    let (status, error) = adopt(&h, &seen, "adopt-import").await;
    fail::remove("adoption_in_transaction");
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{error}");
    restart_personal(&mut h).await;
    assert_eq!(rows(&h).await, adopted);
    assert_eq!(adoption_preview(&h, "T-2").await["digest"], seen["digest"]);

    fail::cfg("adoption_after_commit", "return").unwrap();
    let (status, error) = adopt(&h, &seen, "adopt-import").await;
    fail::remove("adoption_after_commit");
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{error}");
    restart_personal(&mut h).await;
    assert_eq!(history(&h).await["revision"], 2);
    let both = rows(&h).await;
    assert_eq!(both["milestone_adoptions"], 2, "{both}");
    let (status, receipt) = adopt(&h, &seen, "adopt-import").await;
    assert_eq!(status, StatusCode::OK, "{receipt}");
    assert_eq!(
        receipt["summary"]["decision"]["tasks"],
        json!([{"key": "T-2", "id": "T-2"}])
    );
    assert_eq!(rows(&h).await, both);
    assert_consistent(&h.project).await;
    scenario.teardown();
}

/// The durable event of a frame, if it is one.
fn durable(frame: &Frame) -> Option<(&str, &Value, u64)> {
    match &frame.envelope {
        EventEnvelope::Event(event) => Some((event.event_type.as_str(), &event.data, event.seq)),
        _ => None,
    }
}

/// Reads `stream` until the event `kind` of plan `plan` and returns its sequence number, with how many `plan.decided` events of `decided` came on the way, that one included.
async fn until_event(stream: &mut Sse, kind: &str, plan: &str, decided: &str) -> (u64, usize) {
    let mut seen = 0;
    let seq = stream
        .until(kind, |frame| {
            let (found, data, seq) = durable(frame)?;
            if found == "plan.decided" && data["plan"] == decided {
                seen += 1;
            }
            (found == kind && data["plan"] == plan).then_some(seq)
        })
        .await;
    (seq, seen)
}

/// Another person's revocation ends that person's event stream only: the first person's stream passes the same session check, stays open and carries the next publication once. A stop after a publication committed keeps its events from the open streams; after the restart, the browser's reconnect with its last event id replays them once, and a retry adds none.
#[tokio::test]
async fn one_persons_stream_stays_open_after_anothers_revocation_and_replays_a_lost_publication_once()
 {
    let scenario = fail::FailScenario::setup();
    let mut h = personal_with_tasks().await;
    let mut ana = Sse::open(&h.state, None).await;
    let mut bea = Sse::open_as(&h.state, OTHER, None).await;
    for stream in [&mut ana, &mut bea] {
        assert!(stream.next().await.snapshot().is_some());
    }
    h.call(MAIN, "propose_replan", adoption("adopt-export", 0, "T-1"))
        .await;
    until_event(&mut ana, "plan.staged", "adopt-export", "").await;

    for token in list_web_tokens(h.project.registry()).await.unwrap() {
        if token.human.as_str() == OTHER {
            revoke_web_token(h.project.registry(), token.id, h.project.now())
                .await
                .unwrap();
        }
    }
    tokio::time::pause();
    assert!(bea.ends_within(Duration::from_secs(10)).await);
    tokio::time::resume();

    let (status, decided) = approve(&h, "adopt-export", 1).await;
    assert_eq!(status, StatusCode::OK, "{decided}");
    let (_, seen) = until_event(
        &mut ana,
        "milestone.plan_published",
        "adopt-export",
        "adopt-export",
    )
    .await;
    assert_eq!(seen, 1);
    h.call(MAIN, "propose_replan", adoption("adopt-import", 1, "T-2"))
        .await;
    let (last, seen) = until_event(&mut ana, "plan.staged", "adopt-import", "adopt-export").await;
    assert_eq!(seen, 0, "the publication came once");

    stopped(&h, "plan_decide_after_commit", async |h| {
        approve(h, "adopt-import", 1).await
    })
    .await;
    drop(ana);
    restart_personal(&mut h).await;
    let mut ana = Sse::open(&h.state, Some(&last.to_string())).await;
    let mut replayed = Vec::new();
    ana.until("the snapshot after the replay", |frame| {
        if let Some((kind, data, _)) = durable(frame)
            && data["plan"] == "adopt-import"
        {
            replayed.push(kind.to_owned());
        }
        frame.snapshot().map(|_| ())
    })
    .await;
    assert_eq!(replayed, ["plan.decided", "milestone.plan_published"]);

    let (status, again) = approve(&h, "adopt-import", 1).await;
    assert_eq!(status, StatusCode::OK, "{again}");
    let report = h.create_task("frontend", "Write the report").await;
    let mut more = 0;
    ana.until("the next task", |frame| {
        let EventEnvelope::Event(event) = &frame.envelope else {
            return None;
        };
        if event.event_type.as_str() == "plan.decided" {
            more += 1;
        }
        (event.event_type.as_str() == "task.created"
            && event.task.is_some_and(|task| task.to_string() == report))
        .then_some(())
    })
    .await;
    assert_eq!(more, 0, "a retry publishes nothing again");
    assert_eq!(stored(&h, "plan.decided", "adopt-import").await, 1);
    assert_consistent(&h.project).await;
    scenario.teardown();
}
