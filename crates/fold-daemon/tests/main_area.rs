#![cfg(test)]

use axum::http::{Method, StatusCode};
use fold_core::codes;
use fold_core::policy::MAIN_AREA_REASON;
use fold_core::roles::Role;
use serde_json::{Value, json};

use crate::common::acceptance::{HUMAN, Harness, SLUG, TOKEN};

const MAIN: &str = "frontend";
const LEAD: &str = "backend";

/// `frontend` is the main agent, `backend` leads its area of the work and `review` is the review lead.
async fn harness() -> Harness {
    let mut h = Harness::start_without_leads().await;
    h.make_main(MAIN).await;
    h.lead_area(LEAD).await;
    h
}

fn path(rest: &str) -> String {
    format!("/api/v1/projects/{SLUG}{rest}")
}

async fn create_main_task(h: &Harness, title: &str) -> String {
    let created = h
        .call(
            MAIN,
            "create_task",
            json!({"title": title, "labels": ["main"]}),
        )
        .await;
    created["id"].as_str().unwrap().to_owned()
}

async fn mark_of(h: &Harness, task: &str) -> Value {
    h.call(MAIN, "get_task", json!({"id": task})).await["human_review"].clone()
}

/// The main agent builds `task` and opens a proposal for it; returns the proposal id.
async fn build(h: &Harness, task: &str) -> String {
    let work = h.start_work(MAIN, task).await;
    work.write(&[("AGENTS.md", "# Notes\n")]);
    h.propose(MAIN, &work, "Write the agent notes").await
}

async fn human_approve(h: &Harness, proposal: &str) -> (StatusCode, Value) {
    let version = h.version_of(MAIN, proposal).await;
    h.http(
        Method::POST,
        &path(&format!("/proposals/{proposal}/reviews")),
        Some(&json!({"version": version, "verdict": "approve", "body": "Fine."})),
        HUMAN,
    )
    .await
}

#[tokio::test]
async fn a_task_of_main_belongs_to_the_main_agent_and_to_no_lead() {
    let h = harness().await;
    let task = create_main_task(&h, "Set up the checks").await;
    let mark = mark_of(&h, &task).await;
    assert_eq!(mark["reason"], MAIN_AREA_REASON, "{mark}");
    assert_eq!(mark["set_by"], "fold", "{mark}");

    let error = h.refused(LEAD, "claim_task", json!({"id": task})).await;
    assert_eq!(error["code"], codes::TASK_OUTSIDE_AREA, "{error}");
    let error = h
        .refused(
            MAIN,
            "start_worker",
            json!({"role": "area_lead", "area": "main"}),
        )
        .await;
    assert_eq!(error["code"], codes::MAIN_AREA, "{error}");
    let error = h
        .refused(
            MAIN,
            "update_area",
            json!({"name": "main", "model": "opus"}),
        )
        .await;
    assert_eq!(error["code"], codes::MAIN_AREA, "{error}");
    h.call(
        MAIN,
        "create_label",
        json!({"name": "docs", "color": "sage"}),
    )
    .await;
    for define in [
        json!({"name": "main", "label": "docs"}),
        json!({"name": "notes", "label": "main"}),
    ] {
        let error = h.refused(MAIN, "define_area", define).await;
        assert_eq!(error["code"], codes::AREA_EXISTS, "{error}");
    }
    let areas = h.call(MAIN, "list_workers", json!({})).await["areas"].clone();
    assert!(
        areas
            .as_array()
            .unwrap()
            .iter()
            .all(|area| area["name"] != "main"),
        "{areas}"
    );
    let (status, listed) = h.http(Method::GET, &path("/workers"), None, HUMAN).await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    assert_eq!(listed["main_label"], "main", "{listed}");

    let claimed = h.call(MAIN, "claim_task", json!({"id": task})).await;
    assert_eq!(claimed["holder"], MAIN, "{claimed}");
}

#[tokio::test]
async fn a_task_that_comes_into_main_gets_the_mark_and_a_planned_word_leaves_it_off() {
    let h = harness().await;
    let task = h.create_task_for(MAIN, LEAD, "Write the notes").await;
    assert_eq!(mark_of(&h, &task).await, Value::Null);
    h.call(MAIN, "update_task", json!({"id": task, "labels": ["main"]}))
        .await;
    assert_eq!(mark_of(&h, &task).await["reason"], MAIN_AREA_REASON);

    let planned = h
        .call(
            MAIN,
            "create_task_plan",
            json!({"tasks": [
                {"key": "own", "title": "Ignore build output", "description": "Acceptance: .gitignore lists target", "labels": ["main"], "main_approves": true},
                {"key": "marked", "title": "Write AGENTS.md", "description": "Acceptance: the notes exist", "labels": ["main"]},
                {"key": "named", "title": "Add the checks", "description": "Acceptance: fold-checks.toml exists", "labels": ["main"], "human_review": {"reason": "the user reads the checks"}},
            ]}),
        )
        .await;
    let id = |key: &str| {
        planned["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|task| task["key"] == key)
            .unwrap()["id"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    assert_eq!(mark_of(&h, &id("own")).await, Value::Null);
    assert_eq!(mark_of(&h, &id("marked")).await["reason"], MAIN_AREA_REASON);
    assert_eq!(
        mark_of(&h, &id("named")).await["reason"],
        "the user reads the checks"
    );
    let error = h
        .refused(
            MAIN,
            "create_task_plan",
            json!({"tasks": [{"key": "x", "title": "X", "description": "Acceptance: x", "main_approves": true}]}),
        )
        .await;
    assert_eq!(error["details"]["reason"], "main_approves", "{error}");
}

#[tokio::test]
async fn a_ready_task_of_main_reaches_the_main_agent() {
    let h = harness().await;
    let mut inbox = h.register_inbox(MAIN).await;
    let task = create_main_task(&h, "Set up the checks").await;
    let text = format!("fold: {task} is ready in area main, for you to build. Call claim_task.");
    let posted = inbox.next().await;
    assert!(posted.contains(&text), "{posted}");
    assert!(posted.contains(TOKEN), "{posted}");
}

#[tokio::test]
async fn no_review_agent_reviews_a_task_of_main_and_a_human_approves_it_alone() {
    let h = harness().await;
    let task = create_main_task(&h, "Write the agent notes").await;
    let proposal = build(&h, &task).await;
    let version = h.version_of(MAIN, &proposal).await;

    let error = h
        .refused("review", "claim_review", json!({"id": proposal}))
        .await;
    assert_eq!(error["code"], codes::WORKER_CLAIM_DENIED, "{error}");
    for (agent, code) in [
        ("review", codes::MAIN_AREA),
        (MAIN, codes::AUTHOR_CANNOT_REVIEW),
    ] {
        let error = h
            .refused(
                agent,
                "submit_review",
                json!({"id": proposal, "version": version, "verdict": "approve", "body": "Looks right."}),
            )
            .await;
        assert_eq!(error["code"], code, "{agent}: {error}");
    }
    let waiting = fold_daemon::services::reviews::awaiting_human_review(&h.handle.store)
        .await
        .unwrap();
    assert_eq!(
        waiting
            .iter()
            .map(|item| item.proposal.to_string())
            .collect::<Vec<_>>(),
        std::slice::from_ref(&proposal)
    );

    let (status, detail) = h
        .http(
            Method::GET,
            &path(&format!("/proposals/{proposal}")),
            None,
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    assert_eq!(detail["main_task"], true, "{detail}");
    let (status, reviewed) = human_approve(&h, &proposal).await;
    assert_eq!(status, StatusCode::CREATED, "{reviewed}");
    let (status, integrated) = h
        .http(
            Method::POST,
            &path(&format!("/proposals/{proposal}/integrate")),
            Some(&json!({"expected_version": version})),
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{integrated}");
    assert_eq!(h.completions(&task).await, 1);
}

#[tokio::test]
async fn the_main_agent_approves_its_own_proposal_only_once_a_human_cleared_the_mark() {
    let h = harness().await;
    let task = create_main_task(&h, "Write the agent notes").await;
    let proposal = build(&h, &task).await;
    let version = h.version_of(MAIN, &proposal).await;
    let approve =
        json!({"id": proposal, "version": version, "verdict": "approve", "body": "Checked."});
    let error = h.refused(MAIN, "submit_review", approve.clone()).await;
    assert_eq!(error["code"], codes::AUTHOR_CANNOT_REVIEW, "{error}");

    let (status, cleared) = h
        .http(
            Method::DELETE,
            &path(&format!("/tasks/{task}/human-review")),
            None,
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{cleared}");
    let submitted = h.call(MAIN, "submit_review", approve).await;
    assert_eq!(submitted["verdict"], "approve", "{submitted}");
    let error = h
        .refused(
            MAIN,
            "integrate_proposal",
            json!({"id": proposal, "expected_version": version}),
        )
        .await;
    assert_eq!(error["code"], codes::AUTHOR_CANNOT_INTEGRATE, "{error}");

    let (status, detail) = h
        .http(
            Method::GET,
            &path(&format!("/proposals/{proposal}")),
            None,
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    let approval = detail["gates"]
        .as_array()
        .unwrap()
        .iter()
        .find(|gate| gate["gate"] == "approval")
        .unwrap()
        .clone();
    assert_eq!(approval["status"], "met", "{detail}");
}

#[tokio::test]
async fn the_review_lead_starts_no_reviewer_and_makes_no_batch_for_a_task_of_main() {
    let mut h = harness().await;
    h.connect("review-lead").await;
    crate::common::roles::give_role(&h.handle.store, "review-lead", Role::ReviewLead, None).await;
    let task = create_main_task(&h, "Write the agent notes").await;
    let main_proposal = build(&h, &task).await;
    let mut others = Vec::new();
    for title in ["Fix the parser", "Fix the lexer"] {
        let task = h.call(MAIN, "create_task", json!({"title": title})).await["id"]
            .as_str()
            .unwrap()
            .to_owned();
        others.push((task.clone(), build(&h, &task).await));
    }

    let error = h
        .refused(
            "review-lead",
            "start_worker",
            json!({"role": "reviewer", "proposals": [main_proposal]}),
        )
        .await;
    assert_eq!(error["code"], codes::MAIN_AREA, "{error}");
    let error = h
        .refused(
            "review-lead",
            "start_worker",
            json!({"role": "reviewer", "proposals": [main_proposal, others[0].1]}),
        )
        .await;
    assert_eq!(error["code"], codes::MAIN_AREA, "{error}");

    let batch = h.give_batch("review", &[&others[0].1, &others[1].1]).await;
    h.call(
        MAIN,
        "update_task",
        json!({"id": others[0].0, "labels": ["main"]}),
    )
    .await;
    let error = h
        .refused(
            "review",
            "submit_batch_review",
            json!({"id": batch, "verdicts": [{"proposal": others[0].1, "verdict": "approve", "body": "Fine."}]}),
        )
        .await;
    assert_eq!(error["code"], codes::MAIN_AREA, "{error}");

    let mut both = Harness::work_labels_of(LEAD);
    both.as_array_mut().unwrap().push(json!("main"));
    let error = h
        .refused(MAIN, "update_task", json!({"id": task, "labels": both}))
        .await;
    assert_eq!(error["details"]["reason"], "two_areas", "{error}");
}

#[tokio::test]
async fn a_task_that_leaves_main_loses_folds_mark_and_keeps_a_humans() {
    let h = harness().await;
    let task = create_main_task(&h, "Write the agent notes").await;
    assert_eq!(mark_of(&h, &task).await["reason"], MAIN_AREA_REASON);
    h.call(
        MAIN,
        "update_task",
        json!({"id": task, "labels": Harness::work_labels_of(LEAD)}),
    )
    .await;
    assert_eq!(mark_of(&h, &task).await, Value::Null);
    let events = h
        .call(MAIN, "get_events", json!({"task": task}))
        .await
        .to_string();
    assert!(events.contains("task.human_review_cleared"), "{events}");

    let kept = h.create_task_for(MAIN, LEAD, "Change the billing").await;
    let (status, marked) = h
        .http(
            Method::PUT,
            &path(&format!("/tasks/{kept}/human-review")),
            Some(&json!({"reason": "billing"})),
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{marked}");
    for labels in [json!(["main"]), Harness::work_labels_of(LEAD)] {
        h.call(MAIN, "update_task", json!({"id": kept, "labels": labels}))
            .await;
        assert_eq!(mark_of(&h, &kept).await["reason"], "billing");
    }
}

async fn clear_mark(h: &Harness, task: &str) {
    let (status, cleared) = h
        .http(
            Method::DELETE,
            &path(&format!("/tasks/{task}/human-review")),
            None,
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{cleared}");
}

fn cleared_notice(task: &str, proposal: &str) -> String {
    format!("{HUMAN} cleared the review mark of #{task}: approve #{proposal}")
}

/// The messages from fold to the main agent that tell it of a cleared mark.
async fn cleared_notices(h: &Harness) -> Vec<String> {
    h.fold_messages(MAIN)
        .await
        .into_iter()
        .filter(|body| body.contains("cleared the review mark"))
        .collect()
}

#[tokio::test]
async fn a_human_who_clears_the_mark_of_an_open_proposal_tells_the_main_agent_to_approve() {
    let h = harness().await;
    let task = create_main_task(&h, "Write the agent notes").await;
    let proposal = build(&h, &task).await;
    let read = h.call(MAIN, "get_proposal", json!({"id": proposal})).await;
    assert_eq!(read["human_approval"], "waiting", "{read}");
    assert!(cleared_notices(&h).await.is_empty());

    clear_mark(&h, &task).await;
    assert_eq!(
        cleared_notices(&h).await,
        [cleared_notice(&task, &proposal)]
    );
    let read = h.call(MAIN, "get_proposal", json!({"id": proposal})).await;
    assert_eq!(read["human_approval"], "not_required", "{read}");
    let gate = read["gates"]
        .as_array()
        .unwrap()
        .iter()
        .find(|gate| gate["gate"] == "human_review")
        .unwrap()
        .clone();
    assert_eq!(
        gate,
        json!({"gate": "human_review", "status": "not_required"})
    );
    let listed = h.call(MAIN, "list_proposals", json!({})).await;
    assert_eq!(
        listed["proposals"][0]["human_approval"], "not_required",
        "{listed}"
    );

    clear_mark(&h, &task).await;
    assert_eq!(
        cleared_notices(&h).await.len(),
        1,
        "a clear of a task without a mark tells nobody again"
    );
}

#[tokio::test]
async fn a_mark_cleared_before_the_proposal_tells_the_main_agent_when_the_proposal_opens() {
    let h = harness().await;
    let task = create_main_task(&h, "Write the agent notes").await;
    clear_mark(&h, &task).await;
    assert!(
        cleared_notices(&h).await.is_empty(),
        "no proposal to approve yet"
    );

    let proposal = build(&h, &task).await;
    assert_eq!(
        cleared_notices(&h).await,
        [cleared_notice(&task, &proposal)]
    );
    let version = h.version_of(MAIN, &proposal).await;
    let submitted = h
        .call(
            MAIN,
            "submit_review",
            json!({"id": proposal, "version": version, "verdict": "approve", "body": "Checked."}),
        )
        .await;
    assert_eq!(submitted["verdict"], "approve", "{submitted}");
}

#[tokio::test]
async fn a_clear_that_a_later_proposal_already_heard_of_sends_no_second_notice() {
    let h = harness().await;
    let task = create_main_task(&h, "Write the agent notes").await;
    clear_mark(&h, &task).await;
    let work = h.start_work(MAIN, &task).await;
    work.write(&[("AGENTS.md", "# Notes\n")]);
    let first = h.propose(MAIN, &work, "Write the agent notes").await;
    h.call(
        MAIN,
        "close_proposal",
        json!({"id": first, "reason": "start again"}),
    )
    .await;

    work.write(&[("AGENTS.md", "# Notes again\n")]);
    h.propose(MAIN, &work, "Write the agent notes").await;
    assert_eq!(cleared_notices(&h).await, [cleared_notice(&task, &first)]);
}

#[tokio::test]
async fn a_task_of_main_planned_without_the_mark_opens_its_proposal_without_a_notice() {
    let h = harness().await;
    let planned = h
        .call(
            MAIN,
            "create_task_plan",
            json!({"tasks": [
                {"key": "own", "title": "Ignore build output", "description": "Acceptance: .gitignore lists target", "labels": ["main"], "main_approves": true},
            ]}),
        )
        .await;
    let task = planned["tasks"][0]["id"].as_str().unwrap().to_owned();
    build(&h, &task).await;
    assert!(cleared_notices(&h).await.is_empty());
}

#[tokio::test]
async fn needs_you_shows_an_unmarked_proposal_of_main_only_after_ten_minutes_without_an_approval() {
    use fold_daemon::services::agents::{MAIN_APPROVAL_REASON, NeedsYouKind, needs_you};
    let h = harness().await;
    let task = create_main_task(&h, "Write the agent notes").await;
    clear_mark(&h, &task).await;
    let proposal = build(&h, &task).await;
    let waiting = async || {
        needs_you(&h.handle.store, h.project.now())
            .await
            .unwrap()
            .into_iter()
            .filter(|item| item.kind == NeedsYouKind::HumanReview)
            .map(|item| (item.proposal.unwrap().to_string(), item.human, item.reason))
            .collect::<Vec<_>>()
    };
    assert!(waiting().await.is_empty());
    h.project
        .clock()
        .advance(std::time::Duration::from_secs(9 * 60))
        .unwrap();
    assert!(waiting().await.is_empty(), "the main agent still has time");
    h.project
        .clock()
        .advance(std::time::Duration::from_secs(60))
        .unwrap();
    assert_eq!(
        waiting().await,
        [(
            proposal.clone(),
            None,
            Some(MAIN_APPROVAL_REASON.to_owned())
        )]
    );

    for flag in ["conflicted", "checks_failed"] {
        fold_store::testing::execute(&h.handle.store, &format!("UPDATE proposals SET {flag} = 1"))
            .await;
        assert!(
            waiting().await.is_empty(),
            "a version with {flag} waits for its fix, not for main's approval"
        );
        fold_store::testing::execute(&h.handle.store, &format!("UPDATE proposals SET {flag} = 0"))
            .await;
        assert_eq!(waiting().await.len(), 1, "{flag} cleared");
    }

    let version = h.version_of(MAIN, &proposal).await;
    h.call(
        MAIN,
        "submit_review",
        json!({"id": proposal, "version": version, "verdict": "approve", "body": "Checked."}),
    )
    .await;
    assert!(waiting().await.is_empty(), "the main agent approved it");
}

#[tokio::test]
async fn a_proposal_that_adds_the_checks_file_after_a_clear_gets_the_mark_again_and_no_notice() {
    use fold_core::policy::CHECKS_FILE_REASON;
    let h = harness().await;
    let task = create_main_task(&h, "Add the project checks").await;
    clear_mark(&h, &task).await;
    let work = h.start_work(MAIN, &task).await;
    work.write(&[(
        "fold-checks.toml",
        "[[check]]\nname = \"build\"\nrun = \"true\"\n",
    )]);
    let created = h
        .call(
            MAIN,
            "create_proposal",
            json!({"intent": "Make the change the task asks for.", "task": task, "title": "Add the project checks", "evidence": "fold runs the checks"}),
        )
        .await;
    assert_eq!(created["checks"], "running", "{created}");
    fold_store::testing::eventually(std::time::Duration::from_secs(30), async || {
        let listed = h
            .call(MAIN, "list_proposals", json!({"state": "open"}))
            .await;
        match listed["proposals"].as_array() {
            Some(open) if !open.is_empty() => Ok(()),
            _ => Err(listed),
        }
    })
    .await;

    assert_eq!(mark_of(&h, &task).await["reason"], CHECKS_FILE_REASON);
    assert!(
        cleared_notices(&h).await.is_empty(),
        "the new version needs a human again"
    );
}

#[tokio::test]
async fn a_mark_that_an_agent_cleared_before_the_proposal_sends_no_notice() {
    use fold_core::events::{EventActor, types};
    use fold_core::{NewEvent, TaskId};
    let h = harness().await;
    let task = create_main_task(&h, "Write the agent notes").await;
    let id: TaskId = task.parse().unwrap();
    let now = h.handle.clock.now();
    h.handle
        .store
        .write(async |tx| {
            fold_store::tasks::clear_human_review(tx, id, now).await?;
            let event = NewEvent::new(
                types::TASK_HUMAN_REVIEW_CLEARED,
                EventActor::parse(MAIN).unwrap(),
            )
            .unwrap()
            .task(id)
            .data(json!({"reviewer": null, "reason": MAIN_AREA_REASON}))
            .unwrap();
            fold_store::events::append(tx, &event, now).await?;
            Ok::<_, fold_store::StoreError>(())
        })
        .await
        .unwrap();
    assert_eq!(mark_of(&h, &task).await, Value::Null);

    build(&h, &task).await;
    assert!(
        cleared_notices(&h).await.is_empty(),
        "only a human's clear tells the main agent"
    );
}

#[tokio::test]
async fn the_main_agent_that_clears_its_own_mark_gets_no_notice() {
    let h = harness().await;
    let task = create_main_task(&h, "Write the agent notes").await;
    let proposal = build(&h, &task).await;
    h.call(
        MAIN,
        "clear_human_review",
        json!({"tasks": [task], "user_words": "you may approve the notes yourself"}),
    )
    .await;
    assert_eq!(mark_of(&h, &task).await, Value::Null);
    let read = h.call(MAIN, "get_proposal", json!({"id": proposal})).await;
    assert_eq!(read["human_approval"], "not_required", "{read}");
    assert!(
        cleared_notices(&h).await.is_empty(),
        "only a human's clear tells the main agent"
    );
}

/// No agent approves a proposal of a marked task of Main, so a conflict-only version that keeps the human approval of `v1` for the human review gate still needs a human to approve it, and Needs you lists it for the human.
#[tokio::test]
async fn needs_you_lists_a_conflict_only_version_of_main_that_keeps_the_human_approval() {
    let h = harness().await;
    let screen = create_main_task(&h, "Name the login screen").await;
    let endpoint = create_main_task(&h, "Name the login endpoint").await;
    let first = h.start_work(MAIN, &screen).await;
    let second = h.start_work(MAIN, &endpoint).await;
    first.write(&[("README.md", "# demo: the login screen\n")]);
    second.write(&[("README.md", "# demo: the login endpoint\n")]);
    let first_proposal = h.propose(MAIN, &first, "Name the login screen").await;
    let second_proposal = h.propose(MAIN, &second, "Name the login endpoint").await;
    for proposal in [&first_proposal, &second_proposal] {
        let (status, reviewed) = human_approve(&h, proposal).await;
        assert_eq!(status, StatusCode::CREATED, "{reviewed}");
    }
    let integrate = async |proposal: &str| {
        h.http(
            Method::POST,
            &path(&format!("/proposals/{proposal}/integrate")),
            Some(&json!({"expected_version": 1})),
            HUMAN,
        )
        .await
    };
    let (status, integrated) = integrate(&first_proposal).await;
    assert_eq!(status, StatusCode::OK, "{integrated}");
    let (status, conflicted) = integrate(&second_proposal).await;
    assert_ne!(status, StatusCode::OK, "{conflicted}");

    let synced = h
        .call(MAIN, "sync_workspace", json!({"ws": second.workspace}))
        .await;
    assert_eq!(synced["conflicted"], json!(["README.md"]), "{synced}");
    second.write(&[("README.md", "# demo: the login screen and endpoint\n")]);
    h.call(
        MAIN,
        "record_changes",
        json!({"ws": second.workspace, "message": "Keep both names"}),
    )
    .await;
    let updated = h
        .call(
            MAIN,
            "update_proposal",
            json!({"id": second_proposal, "intent": "Make the change the task asks for."}),
        )
        .await;
    assert_eq!(updated["version"], "v2", "{updated}");
    let view = h
        .call(MAIN, "get_proposal", json!({"id": second_proposal}))
        .await;
    assert_eq!(view["human_approval_kept"], "conflict only", "{view}");

    let waiting = fold_daemon::services::reviews::awaiting_human_review(&h.handle.store)
        .await
        .unwrap();
    assert_eq!(
        waiting
            .iter()
            .map(|item| item.proposal.to_string())
            .collect::<Vec<_>>(),
        std::slice::from_ref(&second_proposal)
    );
}

/// No reviewer holds the review claim of a proposal of a task of main, so its conflict reaches the main agent with a step that works: the main agent fixes its own proposal as the author, and sends a proposal another worker built back with `request_changes`.
#[tokio::test]
async fn the_conflict_notice_of_a_task_of_main_names_a_step_the_main_agent_can_take() {
    let h = harness().await;
    let screen = create_main_task(&h, "Name the login screen").await;
    let endpoint = create_main_task(&h, "Name the login endpoint").await;
    let page = h.create_task_for(MAIN, LEAD, "Name the login page").await;
    let first = h.start_work(MAIN, &screen).await;
    let own = h.start_work(MAIN, &endpoint).await;
    let other = h.start_work(LEAD, &page).await;
    first.write(&[("README.md", "# demo: the login screen\n")]);
    own.write(&[("README.md", "# demo: the login endpoint\n")]);
    other.write(&[("README.md", "# demo: the login page\n")]);
    let first_proposal = h.propose(MAIN, &first, "Name the login screen").await;
    let own_proposal = h.propose(MAIN, &own, "Name the login endpoint").await;
    let other_proposal = h.propose(LEAD, &other, "Name the login page").await;
    h.call(MAIN, "update_task", json!({"id": page, "labels": ["main"]}))
        .await;
    for proposal in [&first_proposal, &own_proposal, &other_proposal] {
        let (status, reviewed) = human_approve(&h, proposal).await;
        assert_eq!(status, StatusCode::CREATED, "{reviewed}");
    }
    for proposal in [&first_proposal, &own_proposal, &other_proposal] {
        h.http(
            Method::POST,
            &path(&format!("/proposals/{proposal}/integrate")),
            Some(&json!({"expected_version": 1})),
            HUMAN,
        )
        .await;
    }

    let notices = h.fold_messages(MAIN).await;
    let notice_of = |proposal: &str| {
        notices
            .iter()
            .find(|body| body.starts_with(&format!("{proposal} v1 for ")))
            .unwrap_or_else(|| panic!("no notice of {proposal}: {notices:?}"))
            .clone()
    };
    let own_notice = notice_of(&own_proposal);
    for wanted in [
        format!("{endpoint} is a task of main, so no reviewer takes the conflict"),
        format!("You built {own_proposal}, so you fix the conflict as its author"),
        format!("Call sync_workspace for the task workspace of {endpoint}"),
        format!("update_proposal for {own_proposal}"),
        format!(
            "fold integrates the new version only after an approval of that version: a human approves it, or you approve it with submit_review only when the user said so for {endpoint}"
        ),
    ] {
        assert!(own_notice.contains(&wanted), "{wanted}: {own_notice}");
    }
    let other_notice = notice_of(&other_proposal);
    for wanted in [
        format!("{page} is a task of main, so no reviewer takes the conflict"),
        format!("{LEAD} built {other_proposal}, so the author fixes it"),
        format!("submit_review for {other_proposal} with the verdict request_changes"),
    ] {
        assert!(other_notice.contains(&wanted), "{wanted}: {other_notice}");
    }
    for notice in [&own_notice, &other_notice] {
        for refused in ["claim_review", "create_review_checkout", "start_worker"] {
            assert!(!notice.contains(refused), "{refused}: {notice}");
        }
    }

    let synced = h
        .call(MAIN, "sync_workspace", json!({"ws": own.workspace}))
        .await;
    assert_eq!(synced["conflicted"], json!(["README.md"]), "{synced}");
    own.write(&[("README.md", "# demo: the login screen and endpoint\n")]);
    h.call(
        MAIN,
        "record_changes",
        json!({"ws": own.workspace, "message": "Keep both names"}),
    )
    .await;
    let updated = h
        .call(
            MAIN,
            "update_proposal",
            json!({"id": own_proposal, "intent": "Make the change the task asks for."}),
        )
        .await;
    assert_eq!(updated["version"], "v2", "{updated}");
    let sent_back = h
        .call(
            MAIN,
            "submit_review",
            json!({"id": other_proposal, "version": 1, "verdict": "request_changes", "body": "README.md conflicts with main."}),
        )
        .await;
    assert_eq!(sent_back["verdict"], "request_changes", "{sent_back}");
}
