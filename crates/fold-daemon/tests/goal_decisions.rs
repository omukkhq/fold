#![cfg(test)]

use std::sync::Arc;

use fold_core::tasks::goals::GoalDecision::{Approve, Return};
use fold_core::tasks::goals::{CriterionDraft, GoalDraft, MilestoneDraft, ProofKind};
use fold_core::{
    Actor, AgentName, EventFilter, HumanName, ProjectConfig, Sender, Tag, codes, events::types,
};
use fold_daemon::services::agents::AgentService;
use fold_daemon::services::events::EventBus;
use fold_daemon::services::tasks::{TaskError, TaskService};
use fold_store::events;
use fold_store::messages::{self, ThreadFilter};
use fold_store::tasks::goals;
use fold_store::testing::{TestProject, execute};
use serde_json::json;
use tokio::sync::broadcast::error::TryRecvError;

fn service(project: &TestProject, bus: &EventBus) -> TaskService {
    TaskService::new(
        project.store().clone(),
        bus.clone(),
        Arc::new(project.clock().clone()),
        ProjectConfig::default().lease_minutes,
    )
}

fn human(name: &str) -> Actor {
    Actor::human(HumanName::parse(name).unwrap())
}

async fn register_main(project: &TestProject, bus: &EventBus) -> Actor {
    let agents = AgentService::new(
        project.store().clone(),
        bus.clone(),
        Arc::new(project.clock().clone()),
    );
    let mut session = agents.start_session(1).await.unwrap();
    agents
        .register_agent(
            &mut session,
            &AgentName::parse("planner").unwrap(),
            &[Tag::parse("main").unwrap()],
        )
        .await
        .unwrap();
    agents.actor(&session).await.unwrap()
}

fn draft() -> GoalDraft {
    GoalDraft {
        outcome: "Recover offline edits".into(),
        rationale: String::new(),
        constraints: vec![],
        exclusions: vec![],
        criteria: vec![CriterionDraft {
            key: "recovery".into(),
            required: true,
            proof: ProofKind::Human,
            expect: "A person can see the edits after restart".into(),
            target: "offline queue".into(),
        }],
        milestones: vec![MilestoneDraft {
            key: "storage".into(),
            outcome: "Store edits locally".into(),
            criteria: vec![],
            needs: vec![],
        }],
        delegation: None,
    }
}

#[tokio::test]
async fn a_returned_replacement_keeps_the_approved_version_until_a_new_human_approval() {
    let mut project = TestProject::plain().await;
    let bus = EventBus::new();
    let main = register_main(&project, &bus).await;
    let tasks = service(&project, &bus);
    let ana = human("ana");
    let bob = human("bob");
    let mut outline = draft();
    let first = tasks
        .draft_goal(&main, None, 0, "draft", &outline)
        .await
        .unwrap();
    let goal = first.summary.goal;
    let submitted = tasks.submit_goal(&main, goal, 1, "submit").await.unwrap();
    assert_eq!(
        submitted.summary.review.submitted_by.as_deref(),
        Some("planner")
    );
    assert_eq!(submitted.summary.review.submitted_at, Some(project.now()));
    assert_eq!(submitted.summary.review.active_version, None);
    let approved = tasks
        .decide_goal(&ana, goal, 1, "decide", Approve, None)
        .await
        .unwrap();
    assert_eq!(approved.summary.review.active_version, Some(1));
    assert_eq!(
        approved.summary.review.decided_by.as_deref(),
        Some("human:ana")
    );
    assert_eq!(approved.summary.review.decided_at, Some(project.now()));
    assert_eq!(
        tasks
            .decide_goal(&bob, goal, 1, "also", Approve, None)
            .await
            .unwrap(),
        approved
    );
    assert_eq!(
        tasks
            .decide_goal(&main, goal, 1, "replay", Approve, None)
            .await
            .unwrap_err()
            .code(),
        Some(codes::HUMAN_REQUIRED)
    );
    assert!(tasks.list(true).await.unwrap().is_empty());

    outline.outcome = "Recover and send offline edits".into();
    let replacement = tasks
        .draft_goal(&main, Some(goal), 1, "draft-2", &outline)
        .await
        .unwrap();
    assert_eq!(replacement.summary.review.active_version, Some(1));
    assert_eq!(replacement.summary.review.submitted_by, None);
    let pending = tasks.submit_goal(&main, goal, 2, "submit-2").await.unwrap();
    assert_eq!(pending.summary.review.active_version, Some(1));
    assert_eq!(
        tasks.goals(None, None).await.unwrap().goals,
        [pending.summary]
    );
    let reason = Some("Specify which server.\nDescribe retries.");
    let returned = tasks
        .decide_goal(&bob, goal, 2, "change", Return, reason)
        .await
        .unwrap();
    assert_eq!(returned.summary.review.decision, Some(Return));
    assert_eq!(returned.summary.review.reason.as_deref(), reason);
    assert_eq!(returned.summary.review.active_version, Some(1));
    assert_eq!(
        tasks
            .submit_goal(&main, goal, 2, "again")
            .await
            .unwrap_err()
            .code(),
        Some(codes::GOAL_NOT_PENDING)
    );
    assert_eq!(
        tasks
            .decide_goal(&ana, goal, 2, "override", Approve, None)
            .await
            .unwrap_err()
            .code(),
        Some(codes::GOAL_NOT_PENDING)
    );
    drop(tasks);
    project.reopen().await;

    let tasks = service(&project, &bus);
    assert_eq!(tasks.goal(goal, None).await.unwrap(), returned);
    assert_eq!(tasks.goal(goal, Some(1)).await.unwrap(), approved);
    assert_eq!(
        tasks
            .decide_goal(&ana, goal, 1, "decide", Approve, None)
            .await
            .unwrap(),
        approved
    );
    assert_eq!(
        tasks
            .decide_goal(&bob, goal, 1, "also", Approve, None)
            .await
            .unwrap(),
        approved
    );
    assert_eq!(
        tasks
            .decide_goal(&bob, goal, 2, "change", Return, reason)
            .await
            .unwrap(),
        returned
    );
    assert_eq!(
        tasks.submit_goal(&main, goal, 1, "submit").await.unwrap(),
        approved
    );
    let mut conn = project.store().read().acquire().await.unwrap();
    assert_eq!(
        goals::active_version(&mut conn, goal).await.unwrap(),
        Some(1)
    );
    let filter = ThreadFilter {
        agent: Some(AgentName::parse("planner").unwrap()),
        ..ThreadFilter::default()
    };
    let notices = messages::thread_page(&mut conn, &filter, 5).await.unwrap();
    assert_eq!(notices.len(), 2);
    for (notice, text) in notices
        .iter()
        .zip(["returned #G-1 version 2", "approved #G-1 version 1"])
    {
        let message = messages::get(&mut conn, notice.last)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(message.sender, Sender::Fold);
        assert!(message.body.contains(text), "{}", message.body);
    }
    outline
        .constraints
        .push("Retry only against the original server".into());
    tasks
        .draft_goal(&ana, Some(goal), 2, "draft-3", &outline)
        .await
        .unwrap();
    tasks.submit_goal(&ana, goal, 3, "submit-3").await.unwrap();
    let active = tasks
        .decide_goal(&bob, goal, 3, "approve-3", Approve, None)
        .await
        .unwrap();
    assert_eq!(active.summary.review.active_version, Some(3));
    assert_eq!(
        goals::active_version(&mut conn, goal).await.unwrap(),
        Some(3)
    );
    let historical = tasks.goal(goal, Some(1)).await.unwrap();
    assert_eq!(historical.summary.review.active_version, Some(3));
    assert_eq!(
        historical.summary.review.decided_by,
        approved.summary.review.decided_by
    );
    assert_eq!(historical.draft, first.draft);
    assert!(tasks.list(true).await.unwrap().is_empty());
}

#[tokio::test]
async fn competing_decisions_commit_one_actor_and_one_event() {
    let project = TestProject::plain().await;
    let bus = EventBus::new();
    let tasks = service(&project, &bus);
    let ana = human("ana");
    let bob = human("bob");
    let goal = tasks
        .draft_goal(&ana, None, 0, "draft", &draft())
        .await
        .unwrap()
        .summary
        .goal;
    let (a, b) = tokio::join!(
        tasks.submit_goal(&ana, goal, 1, "post"),
        tasks.submit_goal(&ana, goal, 1, "post"),
    );
    assert_eq!(a.unwrap(), b.unwrap());
    let (a, b) = tokio::join!(
        tasks.decide_goal(&ana, goal, 1, "yes", Approve, None),
        tasks.decide_goal(&bob, goal, 1, "no", Return, Some("Explain the boundary")),
    );
    let (saved, winner, action, refused) = match (a, b) {
        (Ok(v), Err(e)) => (v, &ana, Approve, e),
        (Err(e), Ok(v)) => (v, &bob, Return, e),
        other => panic!("expected one winning decision: {other:?}"),
    };
    assert_eq!(refused.code(), Some(codes::GOAL_NOT_PENDING));
    assert_eq!(saved.summary.review.decision, Some(action));
    assert_eq!(
        saved.summary.review.decided_by.as_deref(),
        Some(winner.event_actor().as_str())
    );
    assert_eq!(
        saved.summary.review.active_version,
        (action == Approve).then_some(1)
    );
    assert_eq!(tasks.goal(goal, None).await.unwrap(), saved);
    let stored = events::read_after(project.store().read(), 0, &EventFilter::default(), 10)
        .await
        .unwrap();
    assert_eq!(stored.len(), 3);
    assert_eq!(stored[1].event_type, types::GOAL_SUBMITTED);
    assert_eq!(stored[1].actor, ana.event_actor());
    assert_eq!(stored[1].data, json!({"goal":goal,"version":1}));
    assert_eq!(stored[2].event_type, types::GOAL_DECIDED);
    assert_eq!(stored[2].actor, winner.event_actor());
    assert_eq!(
        stored[2].data,
        json!({"goal":goal,"version":1,"action":action})
    );
    assert!(tasks.list(true).await.unwrap().is_empty());
}

#[tokio::test]
async fn stale_or_incomplete_drafts_cannot_be_submitted_or_decided_and_keys_bind_each_payload() {
    let project = TestProject::plain().await;
    let tasks = service(&project, &EventBus::new());
    let ana = human("ana");
    let mut outline = draft();
    outline.criteria[0].required = false;
    let goal = tasks
        .draft_goal(&ana, None, 0, "draft", &outline)
        .await
        .unwrap()
        .summary
        .goal;
    assert_eq!(
        tasks
            .submit_goal(&ana, goal, 1, "post")
            .await
            .unwrap_err()
            .code(),
        Some(codes::INVALID_REQUEST)
    );
    assert_eq!(
        tasks
            .decide_goal(&ana, goal, 1, "answer", Approve, None)
            .await
            .unwrap_err()
            .code(),
        Some(codes::GOAL_NOT_PENDING)
    );
    outline.criteria[0].required = true;
    tasks
        .draft_goal(&ana, Some(goal), 1, "revision", &outline)
        .await
        .unwrap();
    assert_eq!(
        tasks
            .submit_goal(&ana, goal, 1, "post")
            .await
            .unwrap_err()
            .code(),
        Some(codes::GOAL_VERSION_STALE)
    );
    assert_eq!(
        tasks
            .submit_goal(&ana, goal, 2, "revision")
            .await
            .unwrap_err()
            .code(),
        Some(codes::GOAL_REQUEST_CONFLICT)
    );
    tasks.submit_goal(&ana, goal, 2, "post").await.unwrap();
    assert_eq!(
        tasks
            .decide_goal(&ana, goal, 2, "post", Approve, None)
            .await
            .unwrap_err()
            .code(),
        Some(codes::GOAL_REQUEST_CONFLICT)
    );
    assert_eq!(
        tasks
            .draft_goal(&ana, Some(goal), 2, "post", &outline)
            .await
            .unwrap_err()
            .code(),
        Some(codes::GOAL_REQUEST_CONFLICT)
    );
    tasks
        .draft_goal(&ana, Some(goal), 2, "revision-3", &outline)
        .await
        .unwrap();
    let stale = tasks
        .decide_goal(&ana, goal, 2, "answer", Approve, None)
        .await
        .unwrap_err();
    let TaskError::Fold(stale) = stale else {
        panic!("expected stale version")
    };
    assert_eq!(stale.code(), codes::GOAL_VERSION_STALE);
    assert_eq!(stale.details().unwrap()["current_version"], 3);
    assert_eq!(
        tasks
            .submit_goal(&ana, goal, 3, "post")
            .await
            .unwrap_err()
            .code(),
        Some(codes::GOAL_REQUEST_CONFLICT)
    );
    tasks.submit_goal(&ana, goal, 3, "post-3").await.unwrap();
    assert_eq!(
        tasks
            .decide_goal(&ana, goal, 3, "answer", Return, Some("\n "))
            .await
            .unwrap_err()
            .code(),
        Some(codes::INVALID_REQUEST)
    );
    let returned = tasks
        .decide_goal(&ana, goal, 3, "answer", Return, Some("Revise"))
        .await
        .unwrap();
    for (action, reason) in [(Return, Some("New reason")), (Approve, None)] {
        assert_eq!(
            tasks
                .decide_goal(&ana, goal, 3, "answer", action, reason)
                .await
                .unwrap_err()
                .code(),
            Some(codes::GOAL_REQUEST_CONFLICT)
        );
    }
    assert_eq!(tasks.goal(goal, None).await.unwrap(), returned);
    assert_eq!(returned.summary.review.active_version, None);
}

#[tokio::test]
async fn a_failed_notice_rolls_back_the_decision_event_and_receipt() {
    let project = TestProject::plain().await;
    let bus = EventBus::new();
    let main = register_main(&project, &bus).await;
    let tasks = service(&project, &bus);
    let ana = human("ana");
    let goal = tasks
        .draft_goal(&main, None, 0, "draft", &draft())
        .await
        .unwrap()
        .summary
        .goal;
    let submitted = tasks.submit_goal(&main, goal, 1, "post").await.unwrap();
    let mut inbox = bus.subscribe();
    execute(project.store(), "CREATE TRIGGER reject_notice BEFORE INSERT ON messages BEGIN SELECT RAISE(ABORT, 'no notice'); END;").await;
    assert!(
        tasks
            .decide_goal(&ana, goal, 1, "answer", Approve, None)
            .await
            .is_err()
    );
    assert_eq!(tasks.goal(goal, None).await.unwrap(), submitted);
    assert!(matches!(inbox.try_recv(), Err(TryRecvError::Empty)));
    let mut conn = project.store().read().acquire().await.unwrap();
    assert_eq!(
        goals::receipt(&mut conn, "human:ana", "answer")
            .await
            .unwrap(),
        None
    );
    let stored = events::read_after(project.store().read(), 0, &EventFilter::default(), 20)
        .await
        .unwrap();
    assert!(!stored.iter().any(|e| e.event_type == types::GOAL_DECIDED));
    execute(project.store(), "DROP TRIGGER reject_notice").await;
    let corrected = tasks
        .decide_goal(&ana, goal, 1, "answer", Return, Some("Add a target"))
        .await
        .unwrap();
    assert_eq!(corrected.summary.review.decision, Some(Return));
}
