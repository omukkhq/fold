#![cfg(test)]

// The whole correction cycle of a supervised omp reviewer through every failure it must survive, on the real `fld omp-agent` adapter and the scripted omp of `mixed_review`. Leads and the author are `fld dev stub` workers on Claude Code's route.
//
// Narrower tests hold the details: `mixed_review::a_reviewer_waiting_for_omps_own_login_starts_again_on_a_new_omp_login` (a store without a login keeps the wait), the RPC tests in `omp_agent/rpc/tests.rs` (`duplicate_or_substituted_calls_never_reach_a_second_dispatch`, `replaying_a_finished_call_does_not_inflate_partial_usage`, `abort_waits_for_matching_settlement_and_does_not_issue_a_late_tool_reply`, `expiry_during_inspection_settles_without_a_reply_and_requires_verified_reopen`), and `login_waits::identical_account_names_keep_provider_waits_and_switches_separate`.

use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::Stdio;

use fold_cli::daemon_client::DaemonClient;
use fold_store::testing::eventually;
use hyper::Method;
use serde_json::{Value, json};
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::{ConnectOptions, Connection, SqliteConnection};

use crate::common::Session;
use crate::mixed_review::{Login, WAIT, assigned_on, fld, get, omp_login, serve, worker};

const REVIEWER: &str = "inspector";
const AUTHOR: &str = "builder";

/// The contents of `name` in the fake omp's home once it exists: the session a marker names.
async fn marker(home: &Path, name: &str) -> String {
    let path = home.join(name);
    eventually(WAIT, async || {
        let errors = fs::read_to_string(home.join("rpc.errors")).unwrap_or_default();
        assert!(errors.is_empty(), "{errors}");
        fs::read_to_string(&path).map_err(|error| error.kind())
    })
    .await
}

/// Each review turn omp received, as `P-n version session fresh|resumed`.
fn prompts(home: &Path) -> Vec<String> {
    fs::read_to_string(home.join("prompts"))
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect()
}

async fn send(api: &DaemonClient, method: Method, path: &str, body: Value) -> Value {
    let response = api
        .request(method, &format!("/api/v1/projects/app{path}"), Some(&body))
        .await
        .unwrap();
    assert!(response.is_success(), "{path}: {response:?}");
    response.body
}

async fn workers_until(api: &DaemonClient, done: impl Fn(&Value) -> bool) -> Value {
    eventually(WAIT, async || {
        let view = get(api, "/workers").await;
        if done(&view) { Ok(view) } else { Err(view) }
    })
    .await
}

/// A second Claude Code setup token on the host, which the fake claude accepts.
fn add_claude_account(home: &Path, name: &str) {
    let mut add = fld(home)
        .args(["account", "add", name])
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    add.stdin
        .take()
        .unwrap()
        .write_all(b"sk-ant-oat01-bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb\n")
        .unwrap();
    assert!(add.wait().unwrap().success());
}

async fn db(home: &Path) -> SqliteConnection {
    SqliteConnectOptions::new()
        .filename(home.join("app/.fold/fold.db"))
        .read_only(true)
        .connect()
        .await
        .unwrap()
}

/// The rows a duplicate would add, read from the project database itself.
#[derive(Debug, PartialEq, Eq)]
struct Ledger {
    /// Every review claim of the proposal: id, holder, acquired_at, released.
    claims: Vec<(i64, String, i64, bool)>,
    /// Every review: version, reviewer, verdict.
    reviews: Vec<(i64, String, String)>,
    integrations: i64,
    completions: i64,
    submitted_events: i64,
    integrated_events: i64,
}

async fn count(conn: &mut SqliteConnection, number: i64, sql: &'static str) -> i64 {
    sqlx::query_scalar(sql)
        .bind(number)
        .fetch_one(conn)
        .await
        .unwrap()
}

async fn ledger(home: &Path, proposal: &str) -> Ledger {
    let number: i64 = proposal.trim_start_matches("P-").parse().unwrap();
    let mut conn = db(home).await;
    let claims = sqlx::query_as(
        "SELECT c.id, w.name, c.acquired_at, c.released_at IS NOT NULL FROM claims c
         JOIN workers w ON w.id = c.worker_id JOIN proposals p ON p.id = c.proposal_id
         WHERE c.kind = 'review' AND p.number = ?1 ORDER BY c.id",
    )
    .bind(number)
    .fetch_all(&mut conn)
    .await
    .unwrap();
    let reviews = sqlx::query_as(
        "SELECT v.version, w.name, r.verdict FROM reviews r
         JOIN proposal_versions v ON v.id = r.version_id JOIN proposals p ON p.id = v.proposal_id
         JOIN workers w ON w.id = r.reviewer_worker_id WHERE p.number = ?1 ORDER BY r.id",
    )
    .bind(number)
    .fetch_all(&mut conn)
    .await
    .unwrap();
    let integrations = count(
        &mut conn,
        number,
        "SELECT COUNT(*) FROM integrations i JOIN proposals p ON p.id = i.proposal_id WHERE p.number = ?1",
    )
    .await;
    let completions = count(
        &mut conn,
        number,
        "SELECT COUNT(*) FROM completions c JOIN proposals p ON p.task_id = c.task_id WHERE p.number = ?1",
    )
    .await;
    let submitted_events = count(
        &mut conn,
        number,
        "SELECT COUNT(*) FROM events e JOIN proposals p ON p.id = e.proposal_id WHERE e.type = 'review.submitted' AND p.number = ?1",
    )
    .await;
    let integrated_events = count(
        &mut conn,
        number,
        "SELECT COUNT(*) FROM events e JOIN proposals p ON p.id = e.proposal_id WHERE e.type = 'proposal.integrated' AND p.number = ?1",
    )
    .await;
    conn.close().await.unwrap();
    Ledger {
        claims,
        reviews,
        integrations,
        completions,
        submitted_events,
        integrated_events,
    }
}

/// Each launch of `agent`, as `worker.route_bound` records it: the account and whether the session was new.
async fn launches(home: &Path, agent: &str) -> Vec<(String, bool)> {
    let mut conn = db(home).await;
    let rows = sqlx::query_as(
        "SELECT json_extract(data, '$.account'), json_extract(data, '$.fresh_session') FROM events
         WHERE type = 'worker.route_bound' AND json_extract(data, '$.agent') = ?1 ORDER BY seq",
    )
    .bind(agent)
    .fetch_all(&mut conn)
    .await
    .unwrap();
    conn.close().await.unwrap();
    rows
}

/// Every message row of the author and the reviewer, oldest first: recipient, body, delivered, and read or forwarded.
async fn inbox(home: &Path) -> Vec<(String, String, bool, bool)> {
    let mut conn = db(home).await;
    let rows = sqlx::query_as(
        "SELECT w.name, m.body, r.delivered_at IS NOT NULL, r.acked_at IS NOT NULL OR r.forwarded_at IS NOT NULL
         FROM message_recipients r JOIN messages m ON m.id = r.message_id JOIN workers w ON w.id = r.worker_id
         WHERE w.name IN (?1, ?2) ORDER BY m.number, w.name",
    )
    .bind(AUTHOR)
    .bind(REVIEWER)
    .fetch_all(&mut conn)
    .await
    .unwrap();
    conn.close().await.unwrap();
    rows
}

/// The Claude Code workers whose process runs now, by name, with their session.
fn running_claude(view: &Value) -> Vec<(String, String)> {
    view["workers"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|w| w["route"]["runtime"] == "claude" && w["route"]["running"] == true)
        .map(|w| {
            (
                w["name"].as_str().unwrap().to_owned(),
                w["session_id"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

#[tokio::test]
async fn acceptance_108_an_omp_reviewer_survives_failures_without_a_second_verdict() {
    // The reviewer runs on omp's own login, which the provider refuses as expired, and a named omp login `checker` waits on the host for the last step.
    let mut run = assigned_on("omp/19.8.2", Login::Own).await;
    let home = run.home.clone();
    let proposal = run.proposal.clone();
    let path = format!("/proposals/{proposal}");
    add_claude_account(&home, "writer2");

    // (c) An expired login: the reviewer waits for a login, sends omp no turn and holds its one claim.
    let view = workers_until(&run.api, |view| {
        view["workers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w["name"] == REVIEWER && w["waits_for"] == "login")
    })
    .await;
    assert_eq!(worker(&view, REVIEWER)["route"]["account"], "default");
    assert!(prompts(&home).is_empty());
    let waiting = ledger(&home, &proposal).await;
    let [(claim, holder, claimed_at, false)] = waiting.claims.as_slice() else {
        panic!("one live review claim: {waiting:?}");
    };
    let (claim, claimed_at) = (*claim, *claimed_at);
    assert_eq!(holder, REVIEWER);
    assert!(waiting.reviews.is_empty());
    // The login returns: the same assignment starts afresh in its session, which no omp process had opened.
    omp_login(&home, "2");

    // (e) An interrupted review: a pause aborts the turn after the reads and decides nothing.
    let session = marker(&home, "ready-interrupt").await;
    assert_eq!(prompts(&home), [format!("{proposal} 1 {session} fresh")]);
    send(&run.api, Method::POST, "/pause", json!({})).await;
    assert_eq!(fs::read_to_string(home.join("aborted")).unwrap(), session);
    assert!(ledger(&home, &proposal).await.reviews.is_empty());
    send(&run.api, Method::POST, "/resume", json!({})).await;
    assert_eq!(marker(&home, "ready-1").await, session);

    // (f) A switch of the Anthropic account moves the idle Claude Code workers and leaves the working omp reviewer alone.
    let before = get(&run.api, "/workers").await;
    let reviewing = worker(&before, REVIEWER).clone();
    assert_eq!(reviewing["state"], "working");
    assert_eq!(reviewing["route"]["running"], true);
    let claude = running_claude(&before);
    assert!(!claude.is_empty(), "{before}");
    let reviewer_launches = launches(&home, REVIEWER).await;
    let switched = send(
        &run.api,
        Method::PUT,
        "/account",
        json!({"provider": "anthropic", "account": "writer2"}),
    )
    .await;
    assert_eq!(switched["account"], "writer2");
    workers_until(&run.api, |view| {
        claude
            .iter()
            .all(|(name, _)| worker(view, name)["route"]["account"] == "writer2")
    })
    .await;
    let after = get(&run.api, "/workers").await;
    let still = worker(&after, REVIEWER);
    for field in ["session_id", "started_at", "route", "state"] {
        assert_eq!(still[field], reviewing[field], "{field}: {after}");
    }
    assert_eq!(launches(&home, REVIEWER).await, reviewer_launches);

    // (b) A daemon restart in the middle of the review resumes the same assignment in the same omp session.
    fs::remove_file(home.join("ready-1")).unwrap();
    run.daemon = None;
    run.daemon = Some(serve(&home).await);
    assert_eq!(marker(&home, "ready-1").await, session);
    let restarted = get(&run.api, "/workers").await;
    assert_eq!(worker(&restarted, REVIEWER)["session_id"], session);
    let relaunched = launches(&home, REVIEWER).await;
    assert_eq!(relaunched[..reviewer_launches.len()], reviewer_launches[..]);
    assert_eq!(
        relaunched[reviewer_launches.len()..],
        [("default".to_owned(), false)]
    );
    // The fake omp settles v1's turn only once v2 exists, so v2 reaches fold while it stops the reviewer after its verdict.
    fs::write(home.join("settle-after-1"), []).unwrap();
    fs::write(home.join("go-1"), []).unwrap();
    let detail = eventually(WAIT, async || {
        let detail = get(&run.api, &path).await;
        if detail["summary"]["current_version"] == 2 {
            Ok(detail)
        } else {
            Err(detail)
        }
    })
    .await;
    assert_eq!(detail["reviews"][0]["verdict"], "request_changes");
    fs::write(home.join("added-2"), []).unwrap();

    // (a) The stopping reviewer takes no turn for v2: v2 goes back to the same reviewer and claim in one more launch after the stop, and the fake omp's verdict for v1 is refused before it reviews v2.
    fs::write(home.join("hold-2"), []).unwrap();
    assert_eq!(marker(&home, "ready-2").await, session);
    let pending = ledger(&home, &proposal).await;
    assert_eq!(
        pending.claims,
        [(claim, REVIEWER.to_owned(), claimed_at, false)]
    );
    assert_eq!(
        pending.reviews,
        [(1, REVIEWER.to_owned(), "request_changes".to_owned())]
    );
    fs::write(home.join("go-2"), []).unwrap();

    // (d) Duplicate delivery. After each verdict the fake omp submits it again, which is refused. Here the verdict commits and the daemon ends before omp's turn settles: the next daemon start sends omp no second turn and keeps the one verdict.
    assert_eq!(marker(&home, "submitted-2").await, session);
    let decided = launches(&home, REVIEWER).await;
    run.daemon = None;
    run.daemon = Some(serve(&home).await);
    let detail = eventually(WAIT, async || {
        let detail = get(&run.api, &path).await;
        if detail["summary"]["state"] == "integrated" {
            Ok(detail)
        } else {
            Err(detail)
        }
    })
    .await;
    assert_eq!(detail["task_status"], "done");
    workers_until(&run.api, |view| {
        worker(view, REVIEWER)["state"] == "stopped"
    })
    .await;
    assert_eq!(launches(&home, REVIEWER).await, decided);

    // (f) The reverse: a switch of the reviewer provider's account leaves every Claude Code worker in its process and session. A daemon start leaves idle leads without a process, so a message from main starts them first.
    let main =
        Session::connect_main(&home.join("run/fold/fold.sock"), &home.join("app"), "main").await;
    main.ok(
        "send_message",
        json!({"to": ["build-lead", "review-lead"], "body": "Read your inbox"}),
    )
    .await;
    let before = workers_until(&run.api, |view| {
        ["build-lead", "review-lead"].iter().all(|name| {
            let lead = worker(view, name);
            lead["state"] == "idle" && lead["route"]["running"] == true
        })
    })
    .await;
    let claude = running_claude(&before);
    assert_eq!(claude.len(), 2, "{before}");
    let mut bound = Vec::new();
    for (name, _) in &claude {
        bound.push(launches(&home, name).await);
    }
    let switched = send(
        &run.api,
        Method::PUT,
        "/account",
        json!({"provider": "openai-codex", "account": "checker"}),
    )
    .await;
    assert_eq!(switched["account"], "checker");
    // A later switch of Anthropic does move them, so each one's launches since show only that one.
    send(
        &run.api,
        Method::PUT,
        "/account",
        json!({"provider": "anthropic", "account": "writer"}),
    )
    .await;
    workers_until(&run.api, |view| {
        claude
            .iter()
            .all(|(name, _)| worker(view, name)["route"]["account"] == "writer")
    })
    .await;
    let after = get(&run.api, "/workers").await;
    for ((name, session), before) in claude.iter().zip(&bound) {
        let now = launches(&home, name).await;
        assert_eq!(now[..before.len()], before[..], "{name}");
        assert_eq!(
            now[before.len()..],
            [("writer".to_owned(), false)],
            "{name}"
        );
        assert_eq!(worker(&after, name)["session_id"], *session, "{name}");
    }

    // Across all of it: one claim, one verdict per version, one integration and completion, and one review turn per delivery that omp settled.
    let done = ledger(&home, &proposal).await;
    assert_eq!(done.claims.len(), 1, "{done:?}");
    assert_eq!(done.claims[0].0, claim);
    assert_eq!(
        done.reviews,
        [
            (1, REVIEWER.to_owned(), "request_changes".to_owned()),
            (2, REVIEWER.to_owned(), "approve".to_owned()),
        ]
    );
    assert_eq!(
        (
            done.submitted_events,
            done.integrations,
            done.completions,
            done.integrated_events
        ),
        (2, 1, 1, 1)
    );
    assert_eq!(
        prompts(&home),
        [
            format!("{proposal} 1 {session} fresh"),
            format!("{proposal} 1 {session} resumed"),
            format!("{proposal} 1 {session} resumed"),
            format!("{proposal} 2 {session} resumed"),
        ]
    );
    // Five launches, all on omp's own login: the login wait's and the start after the login came back, which opened the session afresh, then the resume after the pause, the one after the first daemon stop, and v2's after the stop that followed v1's verdict.
    let fresh: Vec<_> = launches(&home, REVIEWER)
        .await
        .into_iter()
        .map(|(account, fresh)| {
            assert_eq!(account, "default");
            fresh
        })
        .collect();
    assert_eq!(fresh, [true, true, false, false, false]);
    // Each native assistant message costs a synthetic $0.001 of the session's running total. The pause's interrupt reported 3 messages; the process the first daemon stop ended reported the 3 messages of its turn without a settled total, and the resumed session counted on from that total, 3 more to v1's verdict; v2 added 5 before the second daemon stop. Their sum is the session's final total, so no resumed total counted twice.
    let cost = get(&run.api, "/cost").await;
    let rows: Vec<_> = cost["measurements"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["worker"] == REVIEWER)
        .map(|row| {
            (
                row["proposal_version"].as_u64(),
                row["phase"].as_str().unwrap(),
                row["turns"].as_u64().unwrap(),
                row["interrupted"].as_u64().unwrap(),
                row["cost_reports"].as_u64().unwrap(),
                row["cost_micro_usd"].as_u64().unwrap(),
            )
        })
        .collect();
    // v1's two turns are the refused login's and the verdict's; its three cost reports are the two interrupted turns' and the verdict's. The process stopping after v1's verdict got no turn for v2, so no row lacks a version.
    assert_eq!(
        rows,
        [
            (Some(1), "review", 2, 2, 3, 9000),
            (Some(2), "review", 0, 1, 1, 5000)
        ],
        "{cost}"
    );
    let errors = fs::read_to_string(home.join("rpc.errors")).unwrap();
    assert!(errors.is_empty(), "{errors}");

    // No lost messages: each message to the author and the reviewer is stored once, whatever the pause, the restarts and the switches did. A notice whose turn never reached the model goes back to the inbox, so a check notice to the author is either delivered and read, or, when the author stopped before its turn reached the model, undelivered, unread and still in its inbox. fold does not forward its own notices to a stopped worker, so the integration notice stays unread in the inbox of both, which stopped before it.
    workers_until(&run.api, |view| {
        [AUTHOR, REVIEWER]
            .iter()
            .all(|name| worker(view, name)["state"] == "stopped")
    })
    .await;
    let task = &run.task;
    let integrated = format!("{proposal} for {task} is integrated into main as r2.");
    let rows = inbox(&home).await;
    let stored: Vec<(&str, &str)> = rows
        .iter()
        .map(|(name, body, _, _)| (name.as_str(), body.as_str()))
        .collect();
    let checked = [1, 2]
        .map(|n| format!("fold made {proposal} v{n} for {task}: its checks passed (cr-{n})."));
    assert_eq!(
        stored,
        [
            (AUTHOR, checked[0].as_str()),
            (AUTHOR, checked[1].as_str()),
            (AUTHOR, integrated.as_str()),
            (REVIEWER, integrated.as_str()),
        ]
    );
    for (_, body, delivered, read) in &rows[..2] {
        assert_eq!(delivered, read, "{body}: {rows:?}");
    }
    for (_, body, delivered, read) in &rows[2..] {
        assert!(!delivered && !read, "{body}: {rows:?}");
    }
}
