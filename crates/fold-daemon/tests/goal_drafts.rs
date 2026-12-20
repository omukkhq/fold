#![cfg(test)]

use std::sync::Arc;

use fold_core::tasks::goals::{CriterionDraft, GoalDraft, MilestoneDraft, ProofKind};
use fold_core::{Actor, EventFilter, HumanName, ProjectConfig, codes, events::types};
use fold_daemon::services::events::{BusMessage, EventBus};
use fold_daemon::services::tasks::{TaskError, TaskService};
use fold_store::events;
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

fn author(name: &str) -> Actor {
    Actor::human(HumanName::parse(name).unwrap())
}

fn outline(outcome: &str) -> GoalDraft {
    GoalDraft {
        outcome: outcome.into(),
        rationale: "Work without a network".into(),
        constraints: vec!["Keep the API".into()],
        exclusions: vec!["Hosted queues".into()],
        criteria: vec![CriterionDraft {
            key: "C1".into(),
            required: true,
            proof: ProofKind::Check,
            expect: "Recover edits after a restart".into(),
            target: "local queue".into(),
        }],
        milestones: vec![MilestoneDraft {
            key: "recovery".into(),
            outcome: "Recover the queue".into(),
            criteria: vec!["C1".into()],
            needs: vec![],
        }],
        delegation: None,
    }
}

#[tokio::test]
async fn racing_successors_leave_one_version_and_retries_recover_the_original_receipts_after_restart()
 {
    let mut project = TestProject::plain().await;
    let bus = EventBus::new();
    let mut inbox = bus.subscribe();
    let tasks = service(&project, &bus);
    let ana = author("ana");
    let bob = author("bob");
    let original = outline("Create offline");
    let (a, b) = tokio::join!(
        tasks.draft_goal(&ana, None, 0, "first", &original),
        tasks.draft_goal(&ana, None, 0, "first", &original),
    );
    let first = a.unwrap();
    assert_eq!(b.unwrap(), first);
    let id = first.summary.goal;
    let left = outline("Create offline and sync once");
    let right = outline("Create offline and show pending issues");
    let (a, b) = tokio::join!(
        tasks.draft_goal(&ana, Some(id), 1, "edit", &left),
        tasks.draft_goal(&bob, Some(id), 1, "edit", &right),
    );
    let (second, winner, draft, refused) = match (a, b) {
        (Ok(v), Err(e)) => (v, &ana, &left, e),
        (Err(e), Ok(v)) => (v, &bob, &right, e),
        other => panic!("expected one winning draft: {other:?}"),
    };
    let TaskError::Fold(error) = refused else {
        panic!("expected stale version")
    };
    assert_eq!(error.code(), codes::GOAL_VERSION_STALE);
    assert_eq!(error.details().unwrap()["current_version"], 2);
    assert_eq!(second.summary.owner, "human:ana");
    assert_eq!(second.summary.created_by, winner.event_actor().as_str());
    assert_eq!(second.milestone_ids, first.milestone_ids);
    for (version, actor) in [(1, &ana), (2, winner)] {
        let BusMessage::Durable(event) = inbox.try_recv().unwrap() else {
            panic!("expected stored event")
        };
        assert_eq!(event.event_type, types::GOAL_DRAFTED);
        assert_eq!(event.actor, actor.event_actor());
        assert_eq!(event.data, json!({"goal":id, "version":version}));
    }
    assert!(matches!(inbox.try_recv(), Err(TryRecvError::Empty)));
    drop(tasks);
    project.reopen().await;
    let tasks = service(&project, &bus);
    assert_eq!(
        tasks
            .draft_goal(&ana, None, 0, "first", &original)
            .await
            .unwrap(),
        first
    );
    assert_eq!(
        tasks
            .draft_goal(winner, Some(id), 1, "edit", draft)
            .await
            .unwrap(),
        second
    );
    assert_eq!(tasks.goal(id, None).await.unwrap(), second);
    assert_eq!(tasks.goal(id, Some(1)).await.unwrap(), first);
    assert_eq!(
        tasks
            .milestone(first.milestone_ids["recovery"])
            .await
            .unwrap(),
        second
    );
    assert_eq!(
        tasks
            .draft_goal(&ana, None, 0, "first", &right)
            .await
            .unwrap_err()
            .code(),
        Some(codes::GOAL_REQUEST_CONFLICT)
    );
    assert!(matches!(inbox.try_recv(), Err(TryRecvError::Empty)));
    let stored = events::read_after(project.store().read(), 0, &EventFilter::default(), 10)
        .await
        .unwrap();
    assert_eq!(
        stored
            .iter()
            .filter(|e| e.event_type == types::GOAL_DRAFTED)
            .count(),
        2
    );
    assert!(tasks.list(true).await.unwrap().is_empty());
}

#[tokio::test]
async fn a_milestone_link_keeps_its_last_outline_when_a_revision_omits_it() {
    let project = TestProject::plain().await;
    let tasks = service(&project, &EventBus::new());
    let ana = author("ana");
    let draft = outline("Recover queued work");
    let first = tasks.draft_goal(&ana, None, 0, "v1", &draft).await.unwrap();
    let goal = first.summary.goal;
    let recovery = first.milestone_ids["recovery"];
    let mut successor = draft.clone();
    successor.milestones.clear();
    let second = tasks
        .draft_goal(&ana, Some(goal), 1, "v2", &successor)
        .await
        .unwrap();
    assert!(second.milestone_ids.is_empty());
    assert_eq!(tasks.milestone(recovery).await.unwrap(), first);
    assert_eq!(tasks.goal(goal, None).await.unwrap(), second);

    let mut restored = draft;
    restored.milestones[0].outcome = "Recover pending edits after interruption".into();
    let third = tasks
        .draft_goal(&ana, Some(goal), 2, "v3", &restored)
        .await
        .unwrap();
    assert_eq!(third.milestone_ids["recovery"], recovery);
    assert_eq!(tasks.milestone(recovery).await.unwrap(), third);
    assert_eq!(tasks.goal(goal, Some(1)).await.unwrap(), first);
    assert_eq!(tasks.goal(goal, Some(2)).await.unwrap(), second);
}

#[tokio::test]
async fn a_failed_event_write_leaves_no_draft_or_receipt_or_notification() {
    let project = TestProject::plain().await;
    let bus = EventBus::new();
    let mut inbox = bus.subscribe();
    let tasks = service(&project, &bus);
    let ana = author("ana");
    execute(project.store(), "CREATE TRIGGER reject_draft BEFORE INSERT ON events WHEN NEW.type = 'goal.drafted' BEGIN SELECT RAISE(ABORT, 'no event'); END;").await;
    let draft = outline("Create offline");
    assert!(matches!(
        tasks.draft_goal(&ana, None, 0, "save", &draft).await,
        Err(TaskError::Store(_))
    ));
    assert!(
        tasks
            .goals(None, None, Default::default())
            .await
            .unwrap()
            .goals
            .is_empty()
    );
    assert!(matches!(inbox.try_recv(), Err(TryRecvError::Empty)));
    execute(project.store(), "DROP TRIGGER reject_draft").await;
    let saved = tasks
        .draft_goal(&ana, None, 0, "save", &draft)
        .await
        .unwrap();
    assert_eq!(saved.summary.goal.number(), 1);
    assert_eq!(saved.milestone_ids["recovery"].number(), 1);
    let other = tasks
        .draft_goal(&author("bob"), None, 0, "save", &draft)
        .await
        .unwrap();
    assert_ne!(other.summary.goal, saved.summary.goal);
    assert_ne!(other.milestone_ids, saved.milestone_ids);
}

#[tokio::test]
async fn proposed_delegation_terms_name_areas_of_the_project_and_a_future_expiry() {
    use fold_core::Timestamp;
    use fold_core::tasks::delegation::{DelegatedOp, Delegation, Limits};
    let project = TestProject::plain().await;
    execute(
        project.store(),
        "INSERT INTO labels (id, name, color, created_at) VALUES (11, 'web', 'sage', 0);
         INSERT INTO areas (id, name, label_id, created_by, created_at) VALUES (21, 'web', 11, 'main', 0);",
    )
    .await;
    let tasks = service(&project, &EventBus::new());
    let ana = author("ana");
    let mut bounded = outline("Plan the queue within bounds");
    bounded.delegation = Some(Delegation {
        operations: [DelegatedOp::Publish].into_iter().collect(),
        areas: ["docs".to_owned()].into_iter().collect(),
        kinds: ["proposal".to_owned()].into_iter().collect(),
        models: Default::default(),
        human_review_areas: Default::default(),
        allow_main_approves: false,
        limits: Limits {
            max_tasks_per_revision: 5,
            max_revisions: 2,
            max_retries: 1,
        },
        expires_at: None,
        providers: Default::default(),
        payers: Default::default(),
        max_spend_micro_usd: None,
        external_resources: Default::default(),
    });
    let refusal = |result: Result<_, TaskError>| match result {
        Err(TaskError::Fold(error)) => error.details().unwrap()["reason"].clone(),
        other => panic!("expected a refusal: {other:?}"),
    };
    assert_eq!(
        refusal(tasks.draft_goal(&ana, None, 0, "bounded", &bounded).await),
        "unknown_area"
    );
    let terms = bounded.delegation.as_mut().unwrap();
    terms.areas = ["web".to_owned()].into_iter().collect();
    terms.expires_at = Some(project.now());
    assert_eq!(
        refusal(tasks.draft_goal(&ana, None, 0, "bounded", &bounded).await),
        "in_the_past"
    );
    bounded.delegation.as_mut().unwrap().expires_at =
        Some(Timestamp::from_millis(project.now().as_millis() + 1).unwrap());
    let saved = tasks
        .draft_goal(&ana, None, 0, "bounded", &bounded)
        .await
        .unwrap();
    assert_eq!(saved.draft, bounded);
    assert_eq!(
        tasks
            .draft_goal(&ana, None, 0, "bounded", &bounded)
            .await
            .unwrap(),
        saved,
        "a retry returns the saved terms"
    );
}
