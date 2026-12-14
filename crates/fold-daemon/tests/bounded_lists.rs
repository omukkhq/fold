#![cfg(test)]

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Debug;
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use fold_core::ProposalId;
use fold_daemon::http::host::CLIENT_HEADER;
use fold_daemon::http::socket_router;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;
use tracing::field::{Field, Visit};
use tracing_subscriber::layer::{Context, SubscriberExt as _};
use tracing_subscriber::registry::LookupSpan;

use crate::common::acceptance::{Harness, SLUG};
use crate::proposal_tools_support::{Fixture, t};

const MAIN: &str = "frontend";
const BASE: &str = "/api/v1/projects/demo";

async fn get(router: axum::Router, path: &str) -> (StatusCode, Value) {
    let request = Request::builder()
        .header(CLIENT_HEADER, "test")
        .method(Method::GET)
        .uri(path)
        .header("x-fold-human", "tanim")
        .body(Body::empty())
        .unwrap();
    let response = router.oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

fn ids(page: &Value) -> Vec<String> {
    page["proposals"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["id"].as_str().unwrap().to_owned())
        .collect()
}

fn number(id: &str) -> u32 {
    id.trim_start_matches("P-").parse().unwrap()
}

/// `P-1` and `P-2` are open, on `T-1` and `T-2`; `P-3` to `P-72` are older work that ended, copied from `P-1`: even numbers integrated, odd ones closed. They ended in number order, except that `P-3` and `P-4` have no `closed_at` (they ended before the column existed, so they are the oldest) and `P-5` ended after all the others.
async fn with_history() -> Fixture {
    let fx = Fixture::new().await;
    let frontend = fx.agent("frontend").await;
    let backend = fx.agent("backend").await;
    fx.proposal(&frontend, 1, "pub fn y() {}\n").await;
    fx.proposal(&backend, 2, "pub fn z() {}\n").await;
    fold_store::testing::execute(
        fx.project.store(),
        "WITH RECURSIVE n(i) AS (SELECT 3 UNION ALL SELECT i + 1 FROM n WHERE i < 72)
         INSERT INTO proposals (number, task_id, author_worker_id, title, state, close_reason, created_at, updated_at, closed_at)
         SELECT i, p.task_id, p.author_worker_id, 'Old ' || i,
                CASE WHEN i % 2 = 0 THEN 'integrated' ELSE 'closed' END,
                CASE WHEN i % 2 = 0 THEN NULL ELSE 'redo' END,
                p.created_at, p.updated_at,
                CASE WHEN i IN (3, 4) THEN NULL
                     WHEN i = 5 THEN p.created_at + 1000000
                     ELSE p.created_at + i * 1000 END
         FROM n, proposals p WHERE p.number = 1;
         INSERT INTO proposal_versions (proposal_id, version, base_revision_id, tree_hash, head_changeset_id, evidence, created_by, created_at)
         SELECT q.id, v.version, v.base_revision_id, v.tree_hash, v.head_changeset_id, v.evidence, v.created_by, v.created_at
         FROM proposals q, proposal_versions v
         WHERE q.number >= 3 AND v.proposal_id = (SELECT id FROM proposals WHERE number = 1);",
    )
    .await;
    fx
}

#[tokio::test]
async fn proposals_without_parameters_give_every_open_one_and_the_50_newest_ended() {
    let fx = with_history().await;
    let (status, page) = get(
        socket_router(fx.state.clone()),
        &format!("{BASE}/proposals"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    let listed = ids(&page);
    assert_eq!(listed.len(), 52, "2 open and 50 ended");
    assert_eq!(
        &listed[..2],
        ["P-1", "P-2"],
        "open proposals older than the window come first"
    );
    assert_eq!(
        listed[2], "P-5",
        "the one that ended last is on the first page"
    );
    assert_eq!(listed[3], "P-24");
    assert_eq!(listed[51], "P-72");
    assert!(
        listed
            .windows(2)
            .all(|pair| number(&pair[0]) < number(&pair[1]))
    );
    assert_eq!(
        page["next_cursor"], "P-24",
        "the one of the page that ended first"
    );
    let states: BTreeSet<&str> = page["proposals"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["state"].as_str().unwrap())
        .collect();
    assert_eq!(states, BTreeSet::from(["closed", "integrated", "open"]));
}

#[tokio::test]
async fn the_cursor_reads_the_next_page_with_no_gap_and_no_duplicate() {
    let fx = with_history().await;
    let router = || socket_router(fx.state.clone());
    let (_, first) = get(router(), &format!("{BASE}/proposals")).await;
    assert_eq!(first["next_cursor"], "P-24");
    // P-1 is open on the first page and ends before the second is read.
    fx.project
        .clock()
        .advance(std::time::Duration::from_secs(3600))
        .unwrap();
    let frontend = fx.agent("frontend").await;
    fx.reviews()
        .close_proposal(&frontend, ProposalId::from_number(1).unwrap(), "redo")
        .await
        .unwrap();
    let (status, second) = get(router(), &format!("{BASE}/proposals?cursor=P-24")).await;
    assert_eq!(status, StatusCode::OK, "{second}");
    let older = ids(&second);
    assert_eq!(
        older.len(),
        20,
        "P-3, P-4 and P-6 to P-23, and no open proposal again"
    );
    assert_eq!((older[0].as_str(), older[1].as_str()), ("P-3", "P-4"));
    assert_eq!(older[2], "P-6");
    assert_eq!(older[19], "P-23");
    assert!(
        !older.contains(&"P-1".to_owned()),
        "P-1 ended after the first page"
    );
    assert_eq!(
        second.get("next_cursor"),
        None,
        "the last page names no next page"
    );
    let mut every = ids(&first);
    every.extend(older);
    let distinct: BTreeSet<_> = every.iter().cloned().collect();
    assert_eq!(every.len(), 72);
    assert_eq!(distinct.len(), 72, "each proposal once, P-1 included");

    // A page of 7 ended proposals at a time reads the same proposals.
    let mut walked = vec![];
    let mut path = format!("{BASE}/proposals?limit=7");
    loop {
        let (status, page) = get(router(), &path).await;
        assert_eq!(status, StatusCode::OK, "{page}");
        walked.extend(ids(&page).into_iter().filter(|id| number(id) > 2));
        match page["next_cursor"].as_str() {
            Some(cursor) => path = format!("{BASE}/proposals?limit=7&cursor={cursor}"),
            None => break,
        }
    }
    assert_eq!(walked.len(), 70);
    assert_eq!(walked.iter().collect::<BTreeSet<_>>().len(), 70);
}

#[tokio::test]
async fn a_state_filter_pages_only_that_state_and_open_has_one_page() {
    let fx = with_history().await;
    let router = || socket_router(fx.state.clone());
    let (_, open) = get(router(), &format!("{BASE}/proposals?state=open&limit=1")).await;
    assert_eq!(
        ids(&open),
        ["P-1", "P-2"],
        "every open proposal, whatever the limit"
    );
    assert_eq!(open.get("next_cursor"), None);
    let (_, integrated) = get(
        router(),
        &format!("{BASE}/proposals?state=integrated&limit=10"),
    )
    .await;
    let listed = ids(&integrated);
    assert_eq!(listed.len(), 10);
    assert!(listed.iter().all(|id| number(id).is_multiple_of(2)));
    assert_eq!(listed[0], "P-54");
    assert_eq!(integrated["next_cursor"], "P-54");
    let (_, behind) = get(
        router(),
        &format!("{BASE}/proposals?state=open&cursor=P-30"),
    )
    .await;
    assert_eq!(ids(&behind), Vec::<String>::new());
}

#[tokio::test]
async fn a_bad_limit_or_cursor_is_refused() {
    let fx = with_history().await;
    for query in [
        "limit=0",
        "limit=x",
        "cursor=nope",
        "cursor=T-3",
        "cursor=P-1",
        "cursor=P-999",
    ] {
        let (status, body) = get(
            socket_router(fx.state.clone()),
            &format!("{BASE}/proposals?{query}"),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{query}: {body}");
        let expected = match query {
            "cursor=nope" | "cursor=T-3" | "cursor=P-999" => "invalid_id",
            _ => "invalid_request",
        };
        assert_eq!(body["error"]["code"], expected, "{query}: {body}");
    }
    let (status, page) = get(
        socket_router(fx.state.clone()),
        &format!("{BASE}/proposals?limit=1000"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(ids(&page).len(), 72, "a limit above 200 is lowered to 200");
}

/// An open filter reads no ended proposal, but its cursor is refused like that of every other filter.
#[tokio::test]
async fn an_open_filter_still_refuses_a_bad_cursor() {
    let fx = with_history().await;
    for (cursor, code, why) in [
        ("P-999", "invalid_id", "cursor P-999 names no proposal"),
        (
            "P-1",
            "invalid_request",
            "cursor P-1 names an open proposal",
        ),
    ] {
        let (status, body) = get(
            socket_router(fx.state.clone()),
            &format!("{BASE}/proposals?state=open&cursor={cursor}"),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{cursor}: {body}");
        assert_eq!(body["error"]["code"], code, "{cursor}: {body}");
        assert_eq!(body["error"]["message"], why, "{cursor}: {body}");
        assert_eq!(body["error"]["details"]["field"], "cursor", "{body}");
    }
}

/// A closed filter pages the closed proposals only; the dated and the undated ones keep their order.
#[tokio::test]
async fn a_closed_filter_pages_the_closed_proposals_in_order() {
    let fx = with_history().await;
    let router = || socket_router(fx.state.clone());
    let (status, first) = get(router(), &format!("{BASE}/proposals?state=closed&limit=10")).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(
        ids(&first),
        [
            "P-5", "P-55", "P-57", "P-59", "P-61", "P-63", "P-65", "P-67", "P-69", "P-71"
        ]
    );
    assert_eq!(first["next_cursor"], "P-55");
    // Only P-7 and the undated P-3 ended before P-9, so the last page is short and has no cursor.
    let (_, last) = get(
        router(),
        &format!("{BASE}/proposals?state=closed&limit=50&cursor=P-9"),
    )
    .await;
    assert_eq!(ids(&last), ["P-3", "P-7"]);
    assert_eq!(last.get("next_cursor"), None);
}

/// Few closed proposals among many integrated ones page as they did when the route read pages of every ended proposal until it held enough of the state. Each request page is one store read of that state: `P-6`, an integrated proposal that no read can map, lies between the closed ones, and a read of the other state would fail on it.
#[tokio::test]
async fn few_closed_among_many_integrated_page_with_one_store_read_each() {
    let fx = with_history().await;
    fold_store::testing::execute(
        fx.project.store(),
        "UPDATE proposals SET state = 'integrated', close_reason = NULL
         WHERE number >= 3 AND state = 'closed' AND number NOT IN (3, 5, 7, 31, 61);
         UPDATE proposals SET updated_at = 9000000000000000000 WHERE number = 6",
    )
    .await;
    let router = || socket_router(fx.state.clone());
    let page = |query: &'static str| {
        let router = router();
        async move { get(router, &format!("{BASE}/proposals?state=closed&{query}")).await }
    };
    let (status, first) = page("limit=2").await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(ids(&first), ["P-5", "P-61"]);
    assert_eq!(first["next_cursor"], "P-61");
    let (status, second) = page("limit=2&cursor=P-61").await;
    assert_eq!(status, StatusCode::OK, "{second}");
    assert_eq!(ids(&second), ["P-7", "P-31"]);
    assert_eq!(second["next_cursor"], "P-7");
    let (status, third) = page("limit=2&cursor=P-7").await;
    assert_eq!(status, StatusCode::OK, "{third}");
    assert_eq!(ids(&third), ["P-3"], "the undated one comes last");
    assert_eq!(third.get("next_cursor"), None);
    let (status, whole) = page("limit=50").await;
    assert_eq!(status, StatusCode::OK, "{whole}");
    assert_eq!(ids(&whole), ["P-3", "P-5", "P-7", "P-31", "P-61"]);
    assert_eq!(whole.get("next_cursor"), None);
    for state in ["closed", "integrated"] {
        let (status, body) = get(
            router(),
            &format!("{BASE}/proposals?state={state}&cursor=P-1"),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{state}: {body}");
    }
}

/// A row outside the page that the full reads cannot map would fail them; the bounded reads never touch it.
#[tokio::test]
async fn the_proposals_route_reads_only_the_rows_of_its_page() {
    let fx = with_history().await;
    fold_store::testing::execute(
        fx.project.store(),
        "UPDATE proposals SET updated_at = 9000000000000000000 WHERE number = 6",
    )
    .await;
    let full = fold_store::reviews::list_proposals(
        fx.project.store().read(),
        Some(fold_store::reviews::ProposalState::Integrated),
        None,
    )
    .await;
    assert!(full.is_err(), "the full read fails on P-6");
    let router = || socket_router(fx.state.clone());
    let (status, page) = get(router(), &format!("{BASE}/proposals")).await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(page["next_cursor"], "P-24");
    let (status, page) = get(router(), &format!("{BASE}/proposals?cursor=P-24&limit=5")).await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(ids(&page), ["P-19", "P-20", "P-21", "P-22", "P-23"]);
    let (status, page) = get(
        router(),
        &format!("{BASE}/proposals?state=integrated&limit=5"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{page}");
}

/// The unmarked and the marked proposals of a page get the human approval as before: the batch reads give the same answer as the per-proposal ones.
#[tokio::test]
async fn a_page_reads_the_review_facts_of_its_marked_proposals() {
    let fx = with_history().await;
    fx.reviews()
        .require_human_review(&fx.agent("planner").await, t(1), None, "touches auth")
        .await
        .unwrap();
    let (_, page) = get(
        socket_router(fx.state.clone()),
        &format!("{BASE}/proposals"),
    )
    .await;
    let rows = page["proposals"].as_array().unwrap();
    assert_eq!(rows[0]["id"], "P-1");
    assert_eq!(rows[0]["human_approval"], "waiting");
    assert_eq!(rows[1]["human_approval"], "not_required");
}

/// Reads the fields of the `request` spans, with the ones recorded after the span opened.
#[derive(Clone, Default)]
struct RequestSpans(Arc<Mutex<Vec<BTreeMap<String, String>>>>);

struct Fields<'a>(&'a mut BTreeMap<String, String>);

impl Visit for Fields<'_> {
    fn record_str(&mut self, field: &Field, value: &str) {
        self.0.insert(field.name().to_owned(), value.to_owned());
    }

    fn record_debug(&mut self, field: &Field, value: &dyn Debug) {
        self.0.insert(field.name().to_owned(), format!("{value:?}"));
    }
}

struct SpanFields(BTreeMap<String, String>);

impl<S: tracing::Subscriber + for<'a> LookupSpan<'a>> tracing_subscriber::Layer<S>
    for RequestSpans
{
    fn on_new_span(
        &self,
        attributes: &tracing::span::Attributes<'_>,
        id: &tracing::span::Id,
        context: Context<'_, S>,
    ) {
        if attributes.metadata().name() != "request" {
            return;
        }
        let mut fields = BTreeMap::new();
        attributes.record(&mut Fields(&mut fields));
        if let Some(span) = context.span(id) {
            span.extensions_mut().insert(SpanFields(fields));
        }
    }

    fn on_record(
        &self,
        id: &tracing::span::Id,
        values: &tracing::span::Record<'_>,
        context: Context<'_, S>,
    ) {
        let Some(span) = context.span(id) else {
            return;
        };
        let mut extensions = span.extensions_mut();
        if let Some(SpanFields(fields)) = extensions.get_mut::<SpanFields>() {
            values.record(&mut Fields(fields));
            self.0.lock().unwrap().push(fields.clone());
        }
    }
}

#[tokio::test]
async fn the_request_span_carries_the_project_slug() {
    let fx = Fixture::new().await;
    let spans = RequestSpans::default();
    let _guard =
        tracing::subscriber::set_default(tracing_subscriber::registry().with(spans.clone()));
    let (status, _) = get(
        socket_router(fx.state.clone()),
        &format!("{BASE}/proposals"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let recorded = spans.0.lock().unwrap().clone();
    assert_eq!(recorded.len(), 1, "{recorded:?}");
    assert_eq!(recorded[0]["slug"], "demo");
    assert_eq!(recorded[0]["route"], "/api/v1/projects/{slug}/proposals");
    assert_eq!(recorded[0]["method"], "GET");

    // A project that does not exist adds no slug to its span.
    let (status, _) = get(
        socket_router(fx.state.clone()),
        "/api/v1/projects/nowhere/proposals",
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(spans.0.lock().unwrap().len(), 1);
}

/// Agents 101 to 103 work, idle and failed; agents 104 to 115 are stopped reviewers that stopped at 100, 200 and so on, so the five newest are `w-s8` to `w-s12`.
async fn with_ended_workers(harness: &Harness) {
    let mut sql = String::from(
        "INSERT INTO agents (id, name, created_at) VALUES
          (101, 'w-working', 0), (102, 'w-idle', 0), (103, 'w-failed', 0)",
    );
    for n in 1..=12 {
        sql += &format!(", ({}, 'w-s{n}', 0)", 103 + n);
    }
    sql += ";
        INSERT INTO worker_processes (id, agent_id, role, area_id, session_id, state, started_by, started_at, stopped_at, idle_since) VALUES
          (101, 101, 'reviewer', NULL, 's101', 'working', 'main', 2, NULL, NULL),
          (102, 102, 'reviewer', NULL, 's102', 'idle', 'main', 3, NULL, 9),
          (103, 103, 'reviewer', NULL, 's103', 'failed', 'main', 4, 1, NULL)";
    for n in 1..=12 {
        sql += &format!(
            ", ({}, {}, 'reviewer', NULL, 's{}', 'stopped', 'main', 10, {}, NULL)",
            103 + n,
            103 + n,
            103 + n,
            n * 100
        );
    }
    sql += ";";
    fold_store::testing::execute(harness.project.store(), &sql).await;
}

fn named<'a>(listed: &'a Value, key: &str) -> Vec<&'a str> {
    listed[key]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|row| row["name"].as_str())
        .filter(|name| name.starts_with("w-"))
        .collect()
}

const CURRENT: [&str; 8] = [
    "w-working",
    "w-idle",
    "w-failed",
    "w-s8",
    "w-s9",
    "w-s10",
    "w-s11",
    "w-s12",
];

#[tokio::test]
async fn agents_and_workers_list_the_unstopped_and_the_five_newest_ended() {
    let harness = Harness::start_without_leads().await;
    harness.make_main(MAIN).await;
    with_ended_workers(&harness).await;

    let (status, workers) = harness
        .socket(
            Method::GET,
            &format!("/api/v1/projects/{SLUG}/workers"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{workers}");
    assert_eq!(named(&workers, "workers"), CURRENT);

    let (status, agents) = harness
        .socket(
            Method::GET,
            &format!("/api/v1/projects/{SLUG}/agents"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{agents}");
    assert_eq!(named(&agents, "agents"), CURRENT);
    let every: Vec<&str> = agents["agents"]
        .as_array()
        .unwrap()
        .iter()
        .map(|agent| agent["name"].as_str().unwrap())
        .collect();
    assert!(
        every.contains(&MAIN),
        "an agent without a process stays: {every:?}"
    );
    assert_eq!(
        every.iter().filter(|name| name.starts_with("w-")).count(),
        8
    );
}

#[tokio::test]
async fn the_mcp_list_workers_keeps_every_stopped_worker() {
    let harness = Harness::start_without_leads().await;
    harness.make_main(MAIN).await;
    with_ended_workers(&harness).await;

    let listed = harness
        .call(MAIN, "list_workers", json!({"include_stopped": true}))
        .await;
    for worker in listed["workers"].as_array().unwrap() {
        if worker["name"].as_str().unwrap().starts_with("w-") {
            assert_eq!(worker["started_by"], "main", "{worker}");
        }
    }
    let mut all: Vec<&str> = named(&listed, "workers");
    all.sort_unstable();
    let mut expected: Vec<String> = (1..=12).map(|n| format!("w-s{n}")).collect();
    expected.extend(["w-working", "w-idle", "w-failed"].map(String::from));
    expected.sort_unstable();
    assert_eq!(all, expected);
}

/// `fld claude` and `fld doctor` read who is connected and who holds `main` from `/agents`, so an agent that ended long ago stays in it while it has a session.
#[tokio::test]
async fn an_old_ended_agent_with_a_connected_session_stays_in_the_agents_list() {
    let mut harness = Harness::start_without_leads().await;
    with_ended_workers(&harness).await;
    harness.connect("w-s1").await;

    let (status, agents) = harness
        .socket(
            Method::GET,
            &format!("/api/v1/projects/{SLUG}/agents"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{agents}");
    let kept: Vec<&str> = named(&agents, "agents");
    let mut expected = CURRENT.to_vec();
    expected.insert(3, "w-s1");
    assert_eq!(kept, expected, "in registration order");
    let row = agents["agents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|agent| agent["name"] == "w-s1")
        .unwrap();
    assert_eq!(row["sessions"], 1);
    assert_eq!(row["process"]["state"], "stopped", "its process is shown");
}

#[tokio::test]
async fn an_old_ended_agent_with_the_main_tag_stays_in_the_agents_list() {
    let harness = Harness::start_without_leads().await;
    with_ended_workers(&harness).await;
    fold_store::testing::execute(
        harness.project.store(),
        "INSERT INTO agent_tags (agent_id, tag, created_at) VALUES (105, 'main', 0)",
    )
    .await;

    let (_, agents) = harness
        .socket(
            Method::GET,
            &format!("/api/v1/projects/{SLUG}/agents"),
            None,
        )
        .await;
    let kept: Vec<&str> = named(&agents, "agents");
    let mut expected = CURRENT.to_vec();
    expected.insert(3, "w-s2");
    assert_eq!(kept, expected);
    let row = agents["agents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|agent| agent["name"] == "w-s2")
        .unwrap();
    assert_eq!(row["tags"], json!(["main"]));
}

/// A previous session outside the listed workers that the full read cannot map would fail it; the workers route reads only the sessions of the workers it lists.
#[tokio::test]
async fn the_workers_route_reads_only_the_previous_sessions_of_its_workers() {
    let harness = Harness::start_without_leads().await;
    with_ended_workers(&harness).await;
    fold_store::testing::execute(
        harness.project.store(),
        "INSERT INTO worker_previous_sessions (worker_process_id, session_id, reason, ended_at) VALUES
           (101, 'old-a', 'handoff', 5),
           (101, 'old-b', 'lost', 6),
           (104, 'far-away', 'requested', 9000000000000000000)",
    )
    .await;
    assert!(
        fold_store::agents::previous_sessions(harness.project.store().read())
            .await
            .is_err(),
        "the full read fails on the stopped worker w-s1"
    );
    let (status, workers) = harness
        .socket(
            Method::GET,
            &format!("/api/v1/projects/{SLUG}/workers"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{workers}");
    let listed = workers["workers"].as_array().unwrap();
    let working = listed.iter().find(|w| w["name"] == "w-working").unwrap();
    let sessions: Vec<(&str, &str)> = working["previous_sessions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| {
            (
                s["session_id"].as_str().unwrap(),
                s["reason"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(sessions, [("old-a", "handoff"), ("old-b", "lost")]);
    let idle = listed.iter().find(|w| w["name"] == "w-idle").unwrap();
    assert_eq!(idle["previous_sessions"], json!([]));
}
