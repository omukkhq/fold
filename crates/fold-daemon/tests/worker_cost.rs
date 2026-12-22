#![cfg(test)]

use std::time::Duration;

use axum::http::{Method, StatusCode};
use fold_core::cost::Tokens;
use fold_core::{Actor, AgentName, Clock, HumanName, Role, WorkerState};
use fold_store::agents::{self, HelperUsage, TurnModel, TurnTotals, WorkerProcessRow};
use fold_store::testing::eventually;
use serde_json::{Value, json};

use crate::common::acceptance::{Harness, SLUG, WAIT};
use crate::common::roles::give_role;
use crate::workers_support::FakeClaude;

const MAIN: &str = "frontend";

fn name(text: &str) -> AgentName {
    AgentName::parse(text).unwrap()
}

async fn worker(harness: &Harness, agent: &str) -> WorkerProcessRow {
    harness
        .handle
        .agents()
        .get_worker(&name(agent))
        .await
        .unwrap()
}

async fn until_idle_after(harness: &Harness, agent: &str, turns: u64) -> WorkerProcessRow {
    eventually(WAIT, async || {
        let row = worker(harness, agent).await;
        if row.state == WorkerState::Idle && row.turns >= turns {
            Ok(row)
        } else {
            Err((row.state, row.turns))
        }
    })
    .await
}

async fn get(harness: &Harness, path: &str) -> Value {
    let (status, body) = harness.http(Method::GET, path, None, "ana").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

fn amount(list: &Value, key: &str, value: &str) -> u64 {
    list.as_array()
        .unwrap()
        .iter()
        .find(|entry| entry[key] == value)
        .unwrap_or_else(|| panic!("no {key} {value} in {list}"))["cost_micro_usd"]
        .as_u64()
        .unwrap()
}

/// The area `web` over label `ui`, with task `T-1` in it, and its lead `web-lead` running.
async fn web_area(harness: &mut Harness) {
    harness.make_main(MAIN).await;
    harness
        .call(MAIN, "create_label", json!({"name": "ui", "color": "sage"}))
        .await;
    harness
        .call(MAIN, "define_area", json!({"name": "web", "label": "ui"}))
        .await;
    harness
        .call(
            MAIN,
            "create_task",
            json!({"title": "Draw the page", "labels": ["ui"]}),
        )
        .await;
    harness
        .call(
            MAIN,
            "start_worker",
            json!({"role": "area_lead", "area": "web"}),
        )
        .await;
    harness.connect("web-lead").await;
}

#[tokio::test]
async fn a_stopped_and_resumed_task_worker_keeps_every_turn_in_the_project_and_task_cost() {
    let fake = FakeClaude::new("result").resuming_with("resumed");
    let mut harness = Harness::start_with_launcher(fake.launcher.clone()).await;
    web_area(&mut harness).await;
    until_idle_after(&harness, "web-lead", 1).await;
    harness
        .call(
            "web-lead",
            "start_worker",
            json!({"role": "task_worker", "tasks": ["T-1"]}),
        )
        .await;
    let first = until_idle_after(&harness, "web-worker", 1).await;
    assert!(first.cost_micro_usd > 0);

    let clock = harness.project.clock().clone();
    let stopped = harness
        .handle
        .workers
        .sweep_idle(clock.advance(Duration::from_secs(15 * 60)).unwrap())
        .await
        .unwrap();
    assert_eq!(stopped, [name("web-worker")]);
    let resumed_at = clock.now();
    harness
        .handle
        .agents()
        .resume_worker(
            &Actor::human(HumanName::parse("ana").unwrap()),
            &name("web-worker"),
            "Go on.".to_owned(),
        )
        .await
        .unwrap();
    let second = until_idle_after(&harness, "web-worker", 2).await;
    assert!(second.cost_micro_usd > first.cost_micro_usd);

    // The lead can take more turns meanwhile, so its own numbers are read from the answer.
    let all = get(&harness, &format!("/api/v1/projects/{SLUG}/cost")).await;
    let lead = amount(&all["workers"], "name", "web-lead");
    assert!(lead > 0);
    let total = lead + second.cost_micro_usd;
    assert_eq!(all["total"]["cost_micro_usd"], total);
    assert_eq!(all["total"]["workers"], 2);
    let measurements = all["measurements"].as_array().unwrap();
    assert_eq!(
        measurements
            .iter()
            .map(|m| m["cost_micro_usd"].as_u64().unwrap())
            .sum::<u64>(),
        total
    );
    let build = measurements.iter().find(|m| m["task"] == "T-1").unwrap();
    assert_eq!(build["runtime"], "claude");
    assert_eq!(
        build["launch_model"],
        fold_core::roles::DEFAULT_TASK_WORKER_MODEL,
        "both launches asked for the role's model"
    );
    assert_eq!(
        build["model"], "claude-haiku-5-5",
        "the turns report the model the runtime ran"
    );
    assert_eq!(build["phase"], "build");
    assert_eq!(build["part"], "build");
    assert_eq!(build["area"], "web");
    assert_eq!(build["cost_reports"], build["turns"]);
    assert_eq!(build["token_reports"], build["turns"]);
    // The first turn's result counts two requests of the model and the resumed turn's one.
    assert_eq!(build["call_reports"], build["turns"]);
    assert_eq!(build["model_calls"], 3);
    assert!(build["goal"].is_null());
    // Each launch turned the advisor tool off, so no turn has an advisor to count.
    assert_eq!(build["advisor"]["status"], "not_applicable");
    assert_eq!(build["advisor"]["reports"], 0);
    assert_eq!(build["turns"], 2);
    // Both recorded results count no subagent: each turn is a measured zero.
    assert_eq!(build["subagent"]["status"], "measured");
    assert_eq!(build["subagent"]["reports"], 2);
    assert_eq!(build["subagent"]["calls"], 0);
    assert_eq!(amount(&all["by_role"], "role", "area_lead"), lead);
    assert_eq!(
        amount(&all["by_role"], "role", "task_worker"),
        second.cost_micro_usd
    );
    assert_eq!(amount(&all["by_role"], "role", "reviewer"), 0);
    assert_eq!(amount(&all["by_area"], "area", "web"), total);
    assert_eq!(
        amount(&all["workers"], "name", "web-worker"),
        second.cost_micro_usd,
        "both processes of the worker count"
    );
    let task = &all["tasks"][0];
    assert_eq!(task["task"], "T-1");
    assert_eq!(task["title"], "Draw the page");
    assert_eq!(task["area"], "web");
    assert_eq!(task["build_micro_usd"], second.cost_micro_usd);
    assert_eq!(task["review_micro_usd"], 0);
    assert_eq!(all["slot_minutes"], 60, "all time has hour slots");
    let slots: u64 = all["slots"]
        .as_array()
        .unwrap()
        .iter()
        .map(|slot| slot["cost_micro_usd"].as_u64().unwrap())
        .sum();
    assert_eq!(slots, total);

    let recent = get(
        &harness,
        &format!(
            "/api/v1/projects/{SLUG}/cost?since={}",
            resumed_at.as_millis()
        ),
    )
    .await;
    let task_workers = recent["by_role"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["role"] == "task_worker")
        .unwrap();
    assert_eq!(
        (&task_workers["cost_micro_usd"], &task_workers["turns"]),
        (
            &json!(second.cost_micro_usd - first.cost_micro_usd),
            &json!(1)
        ),
        "only the turn after the resume ended since then"
    );
    assert_eq!(recent["since"], resumed_at.as_millis());
    assert_eq!(
        recent["slot_minutes"], 15,
        "a range of minutes has quarter hours"
    );

    let of_task = get(&harness, &format!("/api/v1/projects/{SLUG}/cost/tasks/T-1")).await;
    assert_eq!(of_task["build_micro_usd"], second.cost_micro_usd);
    assert_eq!(of_task["review_micro_usd"], 0);
    assert_eq!(of_task["total_micro_usd"], second.cost_micro_usd);
    assert_eq!(&of_task["measurements"][0], build);
    assert_eq!(
        of_task["workers"],
        json!([{
            "name": "web-worker",
            "role": "task_worker",
            "part": "build",
            "model": "claude-haiku-5-5",
            "proposals": [],
            "turns": 2,
            "cost_micro_usd": second.cost_micro_usd,
            "tokens": {
                "input": 4 + 2,
                "output": 86 + 134,
                "cache_read": 37675 + 26871,
                "cache_write": 12751 + 210,
                "total": 77733,
            },
        }])
    );

    let (status, missing) = harness
        .http(
            Method::GET,
            &format!("/api/v1/projects/{SLUG}/cost/tasks/T-9"),
            None,
            "ana",
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(missing["error"]["code"], "task_not_found");
    let (status, refused) = harness
        .http(
            Method::GET,
            &format!("/api/v1/projects/{SLUG}/cost?since=soon"),
            None,
            "ana",
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(refused["error"]["code"], "invalid_request");

    let listed = get(
        &harness,
        &format!("/api/v1/projects?today={}&week=0", resumed_at.as_millis()),
    )
    .await;
    let cost = &listed["projects"][0]["overview"]["cost"];
    let all_time = cost["all_time_micro_usd"].as_u64().unwrap();
    assert!(all_time >= total, "{cost}");
    assert_eq!(cost["week_micro_usd"].as_u64(), Some(all_time));
    let today = cost["today_micro_usd"].as_u64().unwrap();
    assert!(
        today >= second.cost_micro_usd - first.cost_micro_usd && today < all_time,
        "{cost}"
    );

    let shown = get(
        &harness,
        &format!(
            "/api/v1/projects/{SLUG}?today={}&week=0",
            resumed_at.as_millis()
        ),
    )
    .await;
    let cost = &shown["overview"]["cost"];
    assert_eq!(
        cost["week_micro_usd"], cost["all_time_micro_usd"],
        "the project shows the viewer's days as the list does"
    );
    assert!(
        cost["today_micro_usd"].as_u64().unwrap() < cost["all_time_micro_usd"].as_u64().unwrap()
    );
    let (status, refused) = harness
        .http(
            Method::GET,
            &format!("/api/v1/projects/{SLUG}?today=soon"),
            None,
            "ana",
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(refused["error"]["code"], "invalid_request");
}

#[tokio::test]
async fn missing_reports_are_not_measured_zero_and_helper_usage_is_not_added_twice() {
    let harness = Harness::start_without_roles().await;
    let now = harness.project.now();
    let store = &harness.handle.store;
    give_role(store, "review-lead", Role::ReviewLead, None).await;
    let id = worker(&harness, "review-lead").await.id;
    store
        .write(async |tx| agents::record_turn(tx, id, TurnTotals::default(), now).await)
        .await
        .unwrap();
    let path = format!("/api/v1/projects/{SLUG}/cost");
    let missing = get(&harness, &path).await;
    let row = &missing["measurements"][0];
    assert_eq!(row["phase"], "shared");
    assert!(row["runtime"].is_null());
    assert!(row["cost_micro_usd"].is_null());
    assert_eq!(row["cost_reports"], 0);
    assert_eq!(row["token_reports"], 0);

    let measured = TurnTotals {
        cost_reported: true,
        tokens_reported: true,
        input_tokens: 10,
        output_tokens: 6,
        subagent: Some(HelperUsage::default()),
        ..TurnTotals::default()
    };
    store
        .write(async |tx| agents::record_turn(tx, id, measured, now).await)
        .await
        .unwrap();
    let partial = get(&harness, &path).await;
    let row = &partial["measurements"][0];
    assert_eq!(row["turns"], 2);
    assert_eq!(row["cost_micro_usd"], 0);
    assert_eq!(row["cost_reports"], 1);
    assert_eq!(row["token_reports"], 1);
    assert_eq!(row["advisor"]["status"], "unavailable");
    assert_eq!(row["subagent"]["reports"], 1);
    assert_eq!(row["subagent"]["calls"], 0);
    assert_eq!(partial["total"]["tokens"]["total"], 16);
}

/// Claude Code's `--resume` goes on from the session's running total: the recorded session ends its interrupted turn at $0.00613623 and its resumed turn at $0.00651414, so the resumed turn cost only what the total grew by.
#[tokio::test]
async fn a_resumed_session_counts_only_what_its_running_total_grew_by() {
    let fake = FakeClaude::new("interrupt").resuming_with("resumed");
    let mut harness = Harness::start_with_launcher(fake.launcher.clone()).await;
    web_area(&mut harness).await;
    until_idle_after(&harness, "web-lead", 1).await;
    harness
        .call(
            "web-lead",
            "start_worker",
            json!({"role": "task_worker", "tasks": ["T-1"]}),
        )
        .await;
    let first = until_idle_after(&harness, "web-worker", 1).await;
    assert_eq!(first.cost_micro_usd, 6136);

    let clock = harness.project.clock().clone();
    harness
        .handle
        .workers
        .sweep_idle(clock.advance(Duration::from_secs(15 * 60)).unwrap())
        .await
        .unwrap();
    let resumed_at = clock.now();
    harness
        .handle
        .agents()
        .resume_worker(
            &Actor::human(HumanName::parse("ana").unwrap()),
            &name("web-worker"),
            "Go on.".to_owned(),
        )
        .await
        .unwrap();
    let second = until_idle_after(&harness, "web-worker", 2).await;
    assert_eq!(
        second.cost_micro_usd, 6514,
        "6136 and the 378 of the resumed turn"
    );

    let recent = get(
        &harness,
        &format!(
            "/api/v1/projects/{SLUG}/cost?since={}",
            resumed_at.as_millis()
        ),
    )
    .await;
    assert_eq!(amount(&recent["workers"], "name", "web-worker"), 378);
    assert_eq!(amount(&recent["measurements"], "worker", "web-worker"), 378);
    let of_task = get(&harness, &format!("/api/v1/projects/{SLUG}/cost/tasks/T-1")).await;
    assert_eq!(of_task["build_micro_usd"], 6514);
    // The resumed turn's own usage, not the session's running `modelUsage` of 321934 cache reads.
    let tokens = json!({
        "input": 2,
        "output": 134,
        "cache_read": 26871,
        "cache_write": 210,
        "total": 27217,
    });
    assert_eq!(of_task["tokens"], tokens);
    assert_eq!(of_task["workers"][0]["tokens"], tokens);
    let worker = recent["workers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["name"] == "web-worker")
        .unwrap();
    assert_eq!(worker["tokens"], tokens);
}

/// Goal `G-7`, approved, with milestone `MS-8` whose published plan holds `T-1`.
async fn goal_of_t1(harness: &Harness) {
    harness
        .handle
        .store
        .write(async |tx| {
            sqlx::raw_sql(
                r#"INSERT INTO goals(id,number,owner,created_at) VALUES(5,7,'human:ana',0);
                   INSERT INTO milestones(number,goal_id,key,created_at) VALUES(8,5,'first',0);
                   INSERT INTO goal_criteria(goal_id,version,key,position,required,proof,expect,target)
                     VALUES(5,1,'C1',1,1,'human','works','');
                   INSERT INTO milestone_versions VALUES(5,1,'first',1,'works');
                   INSERT INTO goal_versions(goal_id,version,outcome,rationale,created_by,created_at,request_key)
                     VALUES(5,1,'works','','human:ana',0,'v1');
                   INSERT INTO goal_submissions VALUES(5,1,'main',0);
                   INSERT INTO goal_decisions VALUES(5,1,'approve','human:ana',0,NULL);
                   INSERT INTO plan_candidates(name,version,summary,author,created_at,command,review_all,request_key,
                                               goal_id,goal_version,milestone_key,expected_plan_revision)
                     VALUES('one',1,'s','main',0,'[{"key":"draw"}]',0,'publish',5,1,'first',0);
                   INSERT INTO plan_candidate_tasks VALUES('one',1,1,'draw',1);
                   INSERT INTO plan_decisions(name,version,action,actor,created_at,milestone_number,expected_plan_revision)
                     VALUES('one',1,'approve_and_publish','human:ana',0,8,0);"#,
            )
            .execute(tx.conn())
            .await?;
            Ok::<_, fold_store::StoreError>(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn a_goals_cost_holds_its_tasks_turns_and_the_project_attributes_them() {
    let fake = FakeClaude::new("result");
    let mut harness = Harness::start_with_launcher(fake.launcher.clone()).await;
    web_area(&mut harness).await;
    goal_of_t1(&harness).await;
    until_idle_after(&harness, "web-lead", 1).await;
    harness
        .call(
            "web-lead",
            "start_worker",
            json!({"role": "task_worker", "tasks": ["T-1"]}),
        )
        .await;
    let built = until_idle_after(&harness, "web-worker", 1)
        .await
        .cost_micro_usd;
    assert!(built > 0);

    let goal = get(&harness, &format!("/api/v1/projects/{SLUG}/goals/G-7/cost")).await;
    assert_eq!(goal["goal"], "G-7");
    let (first, last) = (
        goal["first_turn_at"].as_i64().unwrap(),
        goal["last_turn_at"].as_i64().unwrap(),
    );
    assert!(first <= last, "{goal}");
    assert_eq!(goal["total"]["cost_micro_usd"], built);
    assert_eq!(goal["owned_total"]["cost_micro_usd"], built);
    assert_eq!(goal["unattributed_total"]["cost_micro_usd"], 0);
    let owned = &goal["owned"][0];
    assert_eq!(
        (&owned["goal_version"], &owned["milestone"], &owned["phase"]),
        (&json!(1), &json!("MS-8"), &json!("build"))
    );
    assert_eq!(goal["rework"]["build"]["cost_micro_usd"], built);
    let row = &goal["measurements"][0];
    assert_eq!(row["worker"], "web-worker");
    // The recorded result counts no subagent: a measured zero, not a missing report.
    assert_eq!(row["subagent"]["status"], "measured");
    assert_eq!(row["subagent"]["calls"], 0);
    assert!(row["subagent"]["tokens"].is_object());
    assert_eq!(row["advisor"]["status"], "not_applicable");
    assert!(
        row["advisor"]["cost_micro_usd"].is_null(),
        "a ruled-out advisor is never $0"
    );
    let compact = harness
        .call("web-lead", "get_goal_cost", json!({"goal": "G-7"}))
        .await;
    assert_eq!(
        compact,
        json!({
            "goal": "G-7", "total_micro_usd": built, "turns": 1, "turns_without_cost": 0,
            "owned_micro_usd": built,
            "owned": [{"version": 1, "milestone": "MS-8", "phase": "build", "cost_micro_usd": built}],
            "unattributed_micro_usd": 0, "unattributed": [], "rework_micro_usd": 0
        })
    );
    let unknown = harness
        .refused("web-lead", "get_goal_cost", json!({"goal": "G-99"}))
        .await;
    assert_eq!(unknown["code"], "not_found");
    assert_eq!(
        unknown["hint"],
        "call list_goals for the goal id and latest version, then get_goal for an existing version"
    );

    let project = get(&harness, &format!("/api/v1/projects/{SLUG}/cost")).await;
    let attribution = &project["attribution"];
    assert_eq!(attribution["owned"][0]["goal"], "G-7");
    assert_eq!(attribution["owned"][0]["amount"]["cost_micro_usd"], built);
    let parts = built
        + attribution["shared"]["cost_micro_usd"].as_u64().unwrap()
        + attribution["unattributed"]["cost_micro_usd"]
            .as_u64()
            .unwrap();
    assert_eq!(project["total"]["cost_micro_usd"], parts);
    assert_eq!(project["rework"]["build"]["cost_micro_usd"], built);

    let (status, missing) = harness
        .http(
            Method::GET,
            &format!("/api/v1/projects/{SLUG}/goals/G-99/cost"),
            None,
            "ana",
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(missing["error"]["code"], "not_found");
    let (status, invalid) = harness
        .http(
            Method::GET,
            &format!("/api/v1/projects/{SLUG}/goals/T-1/cost"),
            None,
            "ana",
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(invalid["error"]["code"], "invalid_id");
}

/// A stored turn with advisor calls, read as the project holds it: a session's total rose from $2.00 to $2.40 in a turn that consulted an advisor on its own model for $0.10. The turn cost $0.40, of which $0.10 is the advisor's, and the total is $2.40, never $2.50. New turns store no advisor counts, so only a direct insert makes such a turn.
#[tokio::test]
async fn a_stored_advisor_turn_of_40_cents_keeps_its_10_cents_of_advisor_inside_the_total() {
    let harness = Harness::start_without_roles().await;
    let store = &harness.handle.store;
    give_role(store, "review-lead", Role::ReviewLead, None).await;
    let id = worker(&harness, "review-lead").await.id;
    let caller = "claude-sonnet-5-5";
    let advisor = "claude-opus-5-5";
    store
        .write(async |tx| agents::set_worker_context(tx, id, Some(caller), None).await)
        .await
        .unwrap();
    let first = TurnTotals {
        reported_micro_usd: 2_000_000,
        cost_reported: true,
        tokens_reported: true,
        output_tokens: 10,
        subagent: Some(HelperUsage::default()),
        models: vec![TurnModel {
            model: caller.to_owned(),
            cost_micro_usd: 2_000_000,
            tokens: Tokens::default(),
            thinking_tokens: None,
        }],
        ..TurnTotals::default()
    };
    let clock = harness.project.clock().clone();
    store
        .write(async |tx| agents::record_turn(tx, id, first, clock.now()).await)
        .await
        .unwrap();
    let second_at = clock.advance(Duration::from_secs(60)).unwrap();
    let at = second_at.as_millis();
    store
        .write(async |tx| {
            let turn: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
                "INSERT INTO worker_turns (worker_process_id, role, model, cost_micro_usd, input_tokens, output_tokens,
                     cache_read_tokens, cache_write_tokens, failed, interrupted, created_at, phase, cost_reported,
                     tokens_reported, advisor_calls, advisor_input, advisor_output, advisor_read, advisor_write,
                     subagent_calls, subagent_input, subagent_output, subagent_read, subagent_write)
                 VALUES ({id}, 'review_lead', '{caller}', 400000, 0, 12, 0, 0, 0, 0, {at}, 'shared', 1, 1,
                     1, 900, 40, 0, 0, 0, 0, 0, 0, 0)
                 RETURNING id"
            )))
            .fetch_one(tx.conn())
            .await?;
            sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
                "INSERT INTO worker_turn_helper_models (turn_id, kind, model, calls, input_tokens, output_tokens, cache_read_tokens, cache_write_tokens)
                     VALUES ({turn}, 'advisor', '{advisor}', 1, 900, 40, 0, 0);
                 INSERT INTO worker_turn_models (turn_id, model, cost_micro_usd, input_tokens, output_tokens, cache_read_tokens, cache_write_tokens)
                     VALUES ({turn}, '{caller}', 300000, 0, 0, 0, 0), ({turn}, '{advisor}', 100000, 0, 0, 0, 0);"
            )))
            .execute(tx.conn())
            .await?;
            Ok::<_, fold_store::StoreError>(())
        })
        .await
        .unwrap();

    let all = get(&harness, &format!("/api/v1/projects/{SLUG}/cost")).await;
    assert_eq!(
        all["total"]["cost_micro_usd"], 2_400_000,
        "the advisor's $0.10 is part of the $2.40, not added to it"
    );
    let turn = get(
        &harness,
        &format!("/api/v1/projects/{SLUG}/cost?since={at}"),
    )
    .await;
    assert_eq!(turn["total"]["cost_micro_usd"], 400_000);
    assert_eq!(turn["total"]["turns"], 1);
    let row = &turn["measurements"][0];
    assert_eq!(row["cost_micro_usd"], 400_000);
    assert_eq!(row["advisor"]["status"], "measured");
    assert_eq!(row["advisor"]["calls"], 1);
    assert_eq!(row["advisor"]["cost_micro_usd"], 100_000);
    assert_eq!(row["advisor"]["models"][0]["model"], advisor);
    assert_eq!(row["advisor"]["tokens"]["total"], 940);
}

/// A pause lets go of a working worker's process and interrupts its turn. The result of that turn comes after fold let go of the process, but it still counts what the turn spent: once, as an interrupted turn, so the cost and the spend cap see it.
#[tokio::test]
async fn the_turn_a_pause_interrupts_counts_its_cost_once() {
    let fake = FakeClaude::new("init")
        .interrupted_at("0.25", 1_200)
        .late_with("late_frames");
    let mut harness = Harness::start_with_launcher(fake.launcher.clone()).await;
    web_area(&mut harness).await;
    eventually(WAIT, async || {
        let row = worker(&harness, "web-lead").await;
        if row.state == WorkerState::Working {
            Ok(())
        } else {
            Err(row.state)
        }
    })
    .await;
    let before = worker(&harness, "web-lead").await;
    assert_eq!((before.turns, before.cost_micro_usd), (0, 0));

    let ana = Actor::human(HumanName::parse("ana").unwrap());
    harness.handle.agents().pause_project(&ana).await.unwrap();
    let after = eventually(WAIT, async || {
        let row = worker(&harness, "web-lead").await;
        if row.pid.is_none() {
            Ok(row)
        } else {
            Err(row.pid)
        }
    })
    .await;
    assert!(
        fake.runs_of("web-lead")[0]
            .stdin
            .iter()
            .any(|line| line.contains(r#""subtype":"interrupt""#)),
        "the pause interrupts the turn"
    );
    assert_eq!(
        after.cost_micro_usd, 250_000,
        "the late frames' $5 adds nothing"
    );
    assert_eq!(after.turns, 0, "an interrupted turn is no finished turn");
    let report = get(&harness, &format!("/api/v1/projects/{SLUG}/cost")).await;
    let lead: Vec<&Value> = report["measurements"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["worker"] == "web-lead")
        .collect();
    assert_eq!(lead.len(), 1, "{report}");
    assert_eq!(lead[0]["interrupted"], 1);
    assert_eq!(lead[0]["cost_reports"], 1);
    assert_eq!(lead[0]["cost_micro_usd"], 250_000);
}

/// A pause lets go of each worker's process. What such a process writes after fold let it go, a new session start on another model, a request of 900k tokens, a permission request and a result whose session total is $5, comes from a process fold no longer follows: it adds no cost and no turn, opens no question, and leaves the row's state, model and context as they were.
#[tokio::test]
async fn a_late_result_and_permission_request_of_a_process_let_go_change_nothing() {
    let fake = FakeClaude::new("result").late_with("late_frames");
    let mut harness = Harness::start_with_launcher(fake.launcher.clone()).await;
    web_area(&mut harness).await;
    let before = until_idle_after(&harness, "web-lead", 1).await;
    assert!(before.cost_micro_usd > 0);
    let path = format!("/api/v1/projects/{SLUG}/cost");
    let total = get(&harness, &path).await["total"].clone();

    let ana = Actor::human(HumanName::parse("ana").unwrap());
    harness.handle.agents().pause_project(&ana).await.unwrap();
    eventually(WAIT, async || {
        let runs = fake.runs_of("web-lead");
        match runs.first() {
            Some(run)
                if fake.saw_eof(run) && !harness.handle.workers.is_running(&name("web-lead")) =>
            {
                Ok(())
            }
            _ => Err(runs.len()),
        }
    })
    .await;
    // The reader clears the pid of a process it let go of only once it has read every line the process wrote.
    let after = eventually(WAIT, async || {
        let row = worker(&harness, "web-lead").await;
        if row.pid.is_none() {
            Ok(row)
        } else {
            Err(row.pid)
        }
    })
    .await;

    assert_eq!(after.cost_micro_usd, before.cost_micro_usd);
    assert_eq!(after.turns, before.turns);
    assert_eq!(
        after.state,
        WorkerState::Idle,
        "a pause keeps the row's state"
    );
    assert_eq!(
        (after.model.as_deref(), after.context_tokens),
        (before.model.as_deref(), before.context_tokens),
        "the late session start and request change neither the model nor the context"
    );
    let after_cost = get(&harness, &path).await;
    assert_eq!(
        after_cost["total"], total,
        "the late result is no turn and no cost"
    );
    // Each turn replays the `result` fixture: caller requests of 25,120, 25,120 and 25,310 tokens, and 12,751 cache writes of a 1-hour lifetime.
    let lead = &after_cost["context"][0];
    assert_eq!(lead["role"], "area_lead");
    assert_eq!(lead["turns"], after.turns);
    assert_eq!(lead["context_reports"], after.turns);
    assert_eq!(
        (&lead["first"]["median"], &lead["peak"]["max"]),
        (&json!(25_120), &json!(25_310)),
        "the late request of 900k tokens is in no turn"
    );
    assert_eq!(lead["cache_reports"], after.turns);
    assert_eq!(lead["cache_write_5m"], 0);
    assert_eq!(lead["cache_write_1h"], 12_751 * after.turns);
    let questions = agents::questions_of_worker(harness.handle.store.read(), after.id)
        .await
        .unwrap();
    assert!(questions.is_empty(), "{questions:?}");
    let asked = harness
        .events()
        .await
        .into_iter()
        .filter(|event| event.kind == "worker.permission_asked")
        .count();
    assert_eq!(asked, 0, "the late permission request reaches no human");
    let replies = &fake.runs_of("web-lead")[0].stdin;
    assert!(
        replies
            .iter()
            .all(|line| !line.contains("00000000-0000-4000-8000-000000000901")),
        "fold answers no request of a process it let go of: {replies:?}"
    );
}
