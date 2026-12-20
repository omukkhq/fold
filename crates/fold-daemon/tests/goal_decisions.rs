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
        tasks
            .goals(None, None, Default::default())
            .await
            .unwrap()
            .goals,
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

fn bounded(expires_at: Option<fold_core::Timestamp>) -> GoalDraft {
    use fold_core::tasks::delegation::{DelegatedOp, Delegation, Limits};
    GoalDraft {
        delegation: Some(Delegation {
            operations: [DelegatedOp::Publish, DelegatedOp::Split]
                .into_iter()
                .collect(),
            areas: ["web".to_owned()].into_iter().collect(),
            kinds: ["proposal".to_owned()].into_iter().collect(),
            models: Default::default(),
            human_review_areas: Default::default(),
            allow_main_approves: false,
            limits: Limits {
                max_tasks_per_revision: 5,
                max_revisions: 2,
                max_retries: 1,
            },
            expires_at,
            providers: Default::default(),
            payers: Default::default(),
            max_spend_micro_usd: None,
            external_resources: Default::default(),
        }),
        ..draft()
    }
}

async fn web_area(project: &TestProject) {
    execute(
        project.store(),
        "INSERT INTO labels (id, name, color, created_at) VALUES (11, 'web', 'sage', 0);
         INSERT INTO areas (id, name, label_id, created_by, created_at) VALUES (21, 'web', 11, 'main', 0);",
    )
    .await;
}

fn refusal(result: Result<goals::GoalVersion, TaskError>) -> (String, serde_json::Value) {
    match result {
        Err(TaskError::Fold(error)) => (
            error.code().to_owned(),
            error
                .details()
                .map(|d| serde_json::to_value(d).unwrap())
                .unwrap_or_default(),
        ),
        other => panic!("expected a refusal: {other:?}"),
    }
}

fn standing(version: &goals::GoalVersion, project: &TestProject) -> &'static str {
    fold_daemon::services::tasks::DelegationView::of(version, project.now())
        .map_or("none", |view| view.standing.as_str())
}

#[tokio::test]
async fn a_version_with_terms_takes_an_explicit_choice_and_its_grant_belongs_to_the_approval() {
    use fold_core::tasks::goals::GoalDecisionAction::{
        ApproveWithDelegation, ApproveWithoutDelegation,
    };
    let project = TestProject::plain().await;
    web_area(&project).await;
    let bus = EventBus::new();
    let main = register_main(&project, &bus).await;
    let tasks = service(&project, &bus);
    let (ana, bob) = (human("ana"), human("bob"));
    let drafted = tasks
        .draft_goal(&main, None, 0, "draft", &bounded(None))
        .await
        .unwrap();
    let goal = drafted.summary.goal;
    let digest = drafted.delegation.as_ref().unwrap().digest.clone();
    assert_eq!(standing(&drafted, &project), "proposed");
    tasks.submit_goal(&main, goal, 1, "submit").await.unwrap();
    let (code, details) = refusal(
        tasks
            .decide_goal(&ana, goal, 1, "plain", Approve, None)
            .await,
    );
    assert_eq!(code, codes::INVALID_REQUEST);
    assert_eq!(details["reason"], "delegation_choice_required");
    let stale = ApproveWithDelegation {
        digest: "0".repeat(64),
    };
    let (code, details) = refusal(tasks.decide_goal(&ana, goal, 1, "old", stale, None).await);
    assert_eq!(code, codes::GOAL_VERSION_STALE);
    assert_eq!(details["reason"], "delegation_changed");
    let with = ApproveWithDelegation {
        digest: digest.clone(),
    };
    let approved = tasks
        .decide_goal(&ana, goal, 1, "yes", with.clone(), None)
        .await
        .unwrap();
    assert_eq!(approved.summary.review.active_version, Some(1));
    let grant = approved.delegation.as_ref().unwrap().grant.clone().unwrap();
    assert_eq!(
        (grant.digest.as_str(), grant.granted_by.as_str()),
        (digest.as_str(), "human:ana")
    );
    assert_eq!(standing(&approved, &project), "granted");
    assert_eq!(tasks.goal(goal, None).await.unwrap(), approved);
    for (actor, key, action) in [(&ana, "yes", with.clone()), (&bob, "also", with.clone())] {
        assert_eq!(
            tasks
                .decide_goal(actor, goal, 1, key, action, None)
                .await
                .unwrap(),
            approved
        );
    }
    let (code, _) = refusal(
        tasks
            .decide_goal(&ana, goal, 1, "yes", ApproveWithoutDelegation, None)
            .await,
    );
    assert_eq!(
        code,
        codes::GOAL_REQUEST_CONFLICT,
        "a retry grants as it did"
    );
    let (code, _) = refusal(
        tasks
            .decide_goal(&bob, goal, 1, "plain", ApproveWithoutDelegation, None)
            .await,
    );
    assert_eq!(code, codes::GOAL_NOT_PENDING);

    for result in [
        tasks.grant_delegation(&main, goal, 1, &digest).await,
        tasks.revoke_delegation(&main, goal, 1, "Stop").await,
    ] {
        assert_eq!(refusal(result).0, codes::HUMAN_REQUIRED);
    }
    assert_eq!(
        tasks
            .grant_delegation(&ana, goal, 1, &digest)
            .await
            .unwrap(),
        approved
    );
    assert_eq!(
        refusal(tasks.grant_delegation(&bob, goal, 1, &digest).await).0,
        codes::GOAL_REQUEST_CONFLICT
    );
    let (code, details) = refusal(tasks.revoke_delegation(&bob, goal, 1, " ").await);
    assert_eq!(
        (code.as_str(), &details["field"]),
        (codes::INVALID_REQUEST, &json!("reason"))
    );
    let revoked = tasks
        .revoke_delegation(&bob, goal, 1, "The plan needs a review")
        .await
        .unwrap();
    assert_eq!(standing(&revoked, &project), "revoked");
    assert_eq!(revoked.summary, approved.summary);
    assert_eq!(
        tasks
            .revoke_delegation(&bob, goal, 1, "The plan needs a review")
            .await
            .unwrap(),
        revoked
    );
    assert_eq!(
        refusal(tasks.revoke_delegation(&ana, goal, 1, "Other").await).0,
        codes::GOAL_REQUEST_CONFLICT
    );
    let (code, details) = refusal(tasks.grant_delegation(&ana, goal, 1, &digest).await);
    assert_eq!(code, codes::DELEGATION_INACTIVE);
    assert_eq!(details["standing"], "revoked");
    assert!(tasks.list(true).await.unwrap().is_empty());

    let stored = events::read_after(project.store().read(), 0, &EventFilter::default(), 20)
        .await
        .unwrap();
    let kinds: Vec<_> = stored
        .iter()
        .filter(|event| event.event_type.as_str().starts_with("goal."))
        .map(|event| (event.event_type, event.actor.as_str().to_owned()))
        .collect();
    assert_eq!(
        kinds,
        [
            (types::GOAL_DRAFTED, "planner".to_owned()),
            (types::GOAL_SUBMITTED, "planner".to_owned()),
            (types::GOAL_DECIDED, "human:ana".to_owned()),
            (types::GOAL_DELEGATION_GRANTED, "human:ana".to_owned()),
            (types::GOAL_DELEGATION_REVOKED, "human:bob".to_owned()),
        ]
    );
    let granted = stored
        .iter()
        .find(|event| event.event_type == types::GOAL_DELEGATION_GRANTED)
        .unwrap();
    assert_eq!(
        granted.data,
        json!({"goal": goal, "version": 1, "digest": digest})
    );
    let mut conn = project.store().read().acquire().await.unwrap();
    let filter = ThreadFilter {
        agent: Some(AgentName::parse("planner").unwrap()),
        ..ThreadFilter::default()
    };
    let notices = messages::thread_page(&mut conn, &filter, 5).await.unwrap();
    let mut texts = Vec::new();
    for notice in &notices {
        texts.push(
            messages::get(&mut conn, notice.last)
                .await
                .unwrap()
                .unwrap()
                .body,
        );
    }
    assert_eq!(texts.len(), 2, "{texts:?}");
    assert!(
        texts[0].contains("withdrew the delegation of #G-1 version 1"),
        "{texts:?}"
    );
    assert!(
        texts[1].contains("approved #G-1 version 1 and granted its delegation"),
        "{texts:?}"
    );
}

#[tokio::test]
async fn a_delegation_approved_plan_by_plan_is_granted_later_and_ends_with_a_newer_approval() {
    use fold_core::tasks::goals::GoalDecisionAction::{
        ApproveWithDelegation, ApproveWithoutDelegation,
    };
    let project = TestProject::plain().await;
    web_area(&project).await;
    let bus = EventBus::new();
    let tasks = service(&project, &bus);
    let (ana, bob) = (human("ana"), human("bob"));
    let goal = tasks
        .draft_goal(&ana, None, 0, "draft", &bounded(None))
        .await
        .unwrap()
        .summary
        .goal;
    tasks.submit_goal(&ana, goal, 1, "submit").await.unwrap();
    let approved = tasks
        .decide_goal(&ana, goal, 1, "yes", ApproveWithoutDelegation, None)
        .await
        .unwrap();
    assert_eq!(standing(&approved, &project), "proposed");
    let digest = approved.delegation.as_ref().unwrap().digest.clone();
    let with = ApproveWithDelegation {
        digest: digest.clone(),
    };
    assert_eq!(
        refusal(tasks.decide_goal(&ana, goal, 1, "yes", with, None).await).0,
        codes::GOAL_REQUEST_CONFLICT
    );
    let Err(TaskError::Fold(late)) = tasks
        .decide_goal(
            &bob,
            goal,
            1,
            "late",
            ApproveWithDelegation {
                digest: digest.clone(),
            },
            None,
        )
        .await
    else {
        panic!("an approval that grants after an approval plan by plan is refused");
    };
    assert_eq!(late.code(), codes::GOAL_NOT_PENDING);
    assert!(
        late.hint()
            .is_some_and(|hint| hint.contains("fld goal delegation grant")),
        "{late:?}"
    );
    let (code, details) = refusal(tasks.revoke_delegation(&ana, goal, 1, "Stop").await);
    assert_eq!(
        (code.as_str(), &details["reason"]),
        (codes::INVALID_REQUEST, &json!("not_granted"))
    );
    let (code, details) = refusal(tasks.grant_delegation(&bob, goal, 1, &"f".repeat(64)).await);
    assert_eq!(
        (code.as_str(), &details["reason"]),
        (codes::GOAL_VERSION_STALE, &json!("delegation_changed"))
    );
    let granted = tasks
        .grant_delegation(&bob, goal, 1, &digest)
        .await
        .unwrap();
    assert_eq!(standing(&granted, &project), "granted");
    assert_eq!(
        granted
            .delegation
            .as_ref()
            .unwrap()
            .grant
            .as_ref()
            .unwrap()
            .granted_by,
        "human:bob"
    );
    assert_eq!(
        tasks
            .decide_goal(&bob, goal, 1, "again", ApproveWithoutDelegation, None)
            .await
            .unwrap(),
        granted,
        "the grant came after the approval, which granted nothing"
    );
    let Err(TaskError::Fold(granted_late)) = tasks
        .decide_goal(
            &ana,
            goal,
            1,
            "late-again",
            ApproveWithDelegation {
                digest: digest.clone(),
            },
            None,
        )
        .await
    else {
        panic!("the approval plan by plan stays as it was decided");
    };
    assert_eq!(granted_late.code(), codes::GOAL_NOT_PENDING);
    assert!(
        granted_late
            .hint()
            .is_some_and(|hint| !hint.contains("delegation grant")),
        "a granted delegation takes no second grant: {granted_late:?}"
    );

    tasks
        .draft_goal(&ana, Some(goal), 1, "plain", &draft())
        .await
        .unwrap();
    tasks.submit_goal(&ana, goal, 2, "submit-2").await.unwrap();
    let (code, details) = refusal(
        tasks
            .decide_goal(
                &ana,
                goal,
                2,
                "two",
                ApproveWithDelegation {
                    digest: digest.clone(),
                },
                None,
            )
            .await,
    );
    assert_eq!(
        (code.as_str(), &details["reason"]),
        (codes::INVALID_REQUEST, &json!("no_delegation"))
    );
    let second = tasks
        .decide_goal(&ana, goal, 2, "two", ApproveWithoutDelegation, None)
        .await
        .unwrap();
    assert_eq!(standing(&second, &project), "none");
    let first = tasks.goal(goal, Some(1)).await.unwrap();
    assert_eq!(standing(&first, &project), "superseded");
    for result in [
        tasks.grant_delegation(&bob, goal, 1, &digest).await,
        tasks.revoke_delegation(&bob, goal, 1, "Stop").await,
    ] {
        let (code, details) = refusal(result);
        assert_eq!(code, codes::DELEGATION_INACTIVE);
        assert_eq!(details["standing"], "superseded");
    }
    assert_eq!(
        refusal(tasks.grant_delegation(&bob, goal, 2, &digest).await).1["reason"],
        "no_delegation"
    );
}

#[tokio::test]
async fn expired_terms_are_neither_submitted_nor_granted() {
    use fold_core::tasks::goals::GoalDecisionAction::{
        ApproveWithDelegation, ApproveWithoutDelegation,
    };
    let project = TestProject::plain().await;
    web_area(&project).await;
    let tasks = service(&project, &EventBus::new());
    let ana = human("ana");
    let soon = fold_core::Timestamp::from_millis(project.now().as_millis() + 60_000).unwrap();
    let drafted = tasks
        .draft_goal(&ana, None, 0, "draft", &bounded(Some(soon)))
        .await
        .unwrap();
    let goal = drafted.summary.goal;
    let digest = drafted.delegation.unwrap().digest;
    let late = tasks
        .draft_goal(&ana, None, 0, "late", &bounded(Some(soon)))
        .await
        .unwrap()
        .summary
        .goal;
    tasks.submit_goal(&ana, goal, 1, "submit").await.unwrap();
    project
        .clock()
        .advance(std::time::Duration::from_secs(120))
        .unwrap();
    let (code, details) = refusal(tasks.submit_goal(&ana, late, 1, "submit-late").await);
    assert_eq!(
        (code.as_str(), &details["reason"]),
        (codes::INVALID_REQUEST, &json!("in_the_past"))
    );
    let with = ApproveWithDelegation {
        digest: digest.clone(),
    };
    let (code, details) = refusal(tasks.decide_goal(&ana, goal, 1, "yes", with, None).await);
    assert_eq!(
        (code.as_str(), &details["standing"]),
        (codes::DELEGATION_INACTIVE, &json!("expired"))
    );
    assert_eq!(
        tasks
            .goal(goal, None)
            .await
            .unwrap()
            .summary
            .review
            .decision,
        None
    );
    let approved = tasks
        .decide_goal(&ana, goal, 1, "plain", ApproveWithoutDelegation, None)
        .await
        .unwrap();
    assert_eq!(standing(&approved, &project), "expired");
    let (code, details) = refusal(tasks.grant_delegation(&ana, goal, 1, &digest).await);
    assert_eq!(
        (code.as_str(), &details["standing"]),
        (codes::DELEGATION_INACTIVE, &json!("expired"))
    );

    let later = fold_core::Timestamp::from_millis(project.now().as_millis() + 60_000).unwrap();
    let drafted = tasks
        .draft_goal(&ana, None, 0, "granted", &bounded(Some(later)))
        .await
        .unwrap();
    let granted = drafted.summary.goal;
    let digest = drafted.delegation.unwrap().digest;
    tasks
        .submit_goal(&ana, granted, 1, "submit-granted")
        .await
        .unwrap();
    tasks
        .decide_goal(
            &ana,
            granted,
            1,
            "grant",
            ApproveWithDelegation { digest },
            None,
        )
        .await
        .unwrap();
    project
        .clock()
        .advance(std::time::Duration::from_secs(120))
        .unwrap();
    let (code, details) = refusal(tasks.revoke_delegation(&ana, granted, 1, "Stop").await);
    assert_eq!(
        (code.as_str(), &details["standing"]),
        (codes::DELEGATION_INACTIVE, &json!("expired"))
    );
    assert_eq!(
        standing(&tasks.goal(granted, None).await.unwrap(), &project),
        "expired"
    );
}

/// Holds the database lock from another connection while `command` queues for the writer, moves the clock two minutes on once the command holds the writer, and releases the lock: the command's write runs after the move.
async fn past_the_expiry_in_the_queue<T>(
    project: &TestProject,
    command: impl std::future::Future<Output = T>,
) -> T {
    use sqlx::Connection;
    use sqlx::sqlite::{SqliteConnectOptions, SqliteConnection};
    use std::time::Duration;
    let options = SqliteConnectOptions::new()
        .filename(project.paths().db())
        .busy_timeout(Duration::from_secs(30));
    let mut holder = SqliteConnection::connect_with(&options).await.unwrap();
    sqlx::query("BEGIN IMMEDIATE")
        .execute(&mut holder)
        .await
        .unwrap();
    let expire = async {
        tokio::time::timeout(Duration::from_secs(30), async {
            while !project.store().writer_in_use() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the command reaches its write");
        project.clock().advance(Duration::from_secs(120)).unwrap();
        sqlx::query("COMMIT").execute(&mut holder).await.unwrap();
    };
    let (result, ()) = tokio::join!(command, expire);
    holder.close().await.unwrap();
    result
}

/// A grant or a withdrawal is judged at the time of its write: one that waited for the writer past the expiry finds the terms expired, though they held when the call arrived.
#[tokio::test]
async fn a_grant_or_withdrawal_that_waits_for_the_writer_past_the_expiry_finds_the_terms_expired() {
    use fold_core::tasks::goals::GoalDecisionAction::{
        ApproveWithDelegation, ApproveWithoutDelegation,
    };
    let project = TestProject::plain().await;
    web_area(&project).await;
    let tasks = service(&project, &EventBus::new());
    let ana = human("ana");
    let at =
        |millis| fold_core::Timestamp::from_millis(project.now().as_millis() + millis).unwrap();
    let mut goals = Vec::new();
    for (key, expiry) in [("plain", at(60_000)), ("granted", at(180_000))] {
        let drafted = tasks
            .draft_goal(&ana, None, 0, key, &bounded(Some(expiry)))
            .await
            .unwrap();
        let goal = drafted.summary.goal;
        tasks
            .submit_goal(&ana, goal, 1, &format!("submit-{key}"))
            .await
            .unwrap();
        goals.push((goal, drafted.delegation.unwrap().digest));
    }
    let (plain, digest) = goals[0].clone();
    tasks
        .decide_goal(
            &ana,
            plain,
            1,
            "approve-plain",
            ApproveWithoutDelegation,
            None,
        )
        .await
        .unwrap();
    let (granted, granted_digest) = goals[1].clone();
    tasks
        .decide_goal(
            &ana,
            granted,
            1,
            "approve-granted",
            ApproveWithDelegation {
                digest: granted_digest,
            },
            None,
        )
        .await
        .unwrap();

    let grant =
        past_the_expiry_in_the_queue(&project, tasks.grant_delegation(&ana, plain, 1, &digest))
            .await;
    let (code, details) = refusal(grant);
    assert_eq!(
        (code.as_str(), &details["standing"]),
        (codes::DELEGATION_INACTIVE, &json!("expired"))
    );
    let after_grant = tasks.goal(plain, None).await.unwrap();
    assert!(after_grant.delegation.unwrap().grant.is_none());

    let revoke =
        past_the_expiry_in_the_queue(&project, tasks.revoke_delegation(&ana, granted, 1, "Stop"))
            .await;
    let (code, details) = refusal(revoke);
    assert_eq!(
        (code.as_str(), &details["standing"]),
        (codes::DELEGATION_INACTIVE, &json!("expired"))
    );
    let after_revoke = tasks.goal(granted, None).await.unwrap();
    assert!(after_revoke.delegation.unwrap().revocation.is_none());
}
