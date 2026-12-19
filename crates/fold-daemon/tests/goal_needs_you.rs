#![cfg(test)]

use std::sync::Arc;

use fold_core::tasks::goal_control::ControlAction;
use fold_core::tasks::goals::GoalDecision::{Approve, Return};
use fold_core::tasks::goals::{CriterionDraft, GoalDraft, MilestoneDraft, ProofKind};
use fold_core::{Actor, AgentName, GoalId, HumanName, ProjectConfig, Tag};
use fold_daemon::services::agents::{
    AgentService, NeedsYouGroup, NeedsYouItem, NeedsYouKind, by_person, needs_you,
};
use fold_daemon::services::events::EventBus;
use fold_daemon::services::tasks::{ControlCommand, TaskService};
use fold_store::tasks::goals::GoalFilter;
use fold_store::testing::TestProject;

fn service(project: &TestProject, bus: &EventBus) -> TaskService {
    TaskService::new(
        project.store().clone(),
        bus.clone(),
        Arc::new(project.clock().clone()),
        ProjectConfig::default().lease_minutes,
    )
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

fn draft(outcome: &str) -> GoalDraft {
    GoalDraft {
        outcome: outcome.into(),
        rationale: String::new(),
        constraints: vec![],
        exclusions: vec![],
        criteria: vec![CriterionDraft {
            key: "works".into(),
            required: true,
            proof: ProofKind::Human,
            expect: "A person sees it work".into(),
            target: "the app".into(),
        }],
        milestones: vec![MilestoneDraft {
            key: "build".into(),
            outcome: "Build it".into(),
            criteria: vec![],
            needs: vec![],
        }],
        delegation: None,
    }
}

/// The goal items of Needs you, as (kind, goal, version, since).
async fn goal_items(project: &TestProject) -> Vec<(NeedsYouKind, String, Option<u32>, i64)> {
    needs_you(project.store(), project.now())
        .await
        .unwrap()
        .into_iter()
        .filter(|item| item.goal.is_some())
        .map(|item: NeedsYouItem| {
            (
                item.kind,
                item.goal.unwrap().to_string(),
                item.version,
                item.since.as_millis(),
            )
        })
        .collect()
}

async fn listed(tasks: &TaskService, filter: GoalFilter) -> Vec<String> {
    tasks
        .goals(None, None, filter)
        .await
        .unwrap()
        .goals
        .into_iter()
        .map(|summary| summary.goal.to_string())
        .collect()
}

async fn control(tasks: &TaskService, goal: GoalId, action: ControlAction, key: &str) {
    let digest = match action {
        ControlAction::Cancel => tasks.goal_impact(goal).await.unwrap().digest,
        ControlAction::Pause | ControlAction::Resume => None,
    };
    let ana = Actor::human(HumanName::parse("ana").unwrap());
    tasks
        .control_goal(
            &ana,
            goal,
            ControlCommand {
                action,
                request_key: key,
                reason: "Wait for the storage review.",
                preview_digest: digest.as_deref(),
            },
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn a_submitted_version_waits_for_approval_and_a_paused_goal_waits_for_its_resume() {
    let project = TestProject::plain().await;
    let bus = EventBus::new();
    let main = register_main(&project, &bus).await;
    let tasks = service(&project, &bus);
    let ana = Actor::human(HumanName::parse("ana").unwrap());

    let first = tasks
        .draft_goal(&main, None, 0, "draft-1", &draft("Save drafts offline"))
        .await
        .unwrap();
    let goal = first.summary.goal;
    let other = tasks
        .draft_goal(&main, None, 0, "draft-o", &draft("Search the notes"))
        .await
        .unwrap()
        .summary
        .goal;
    assert!(
        goal_items(&project).await.is_empty(),
        "a draft waits for main"
    );
    assert_eq!(listed(&tasks, GoalFilter::All).await.len(), 2);
    assert!(listed(&tasks, GoalFilter::Approved).await.is_empty());

    let submitted_at = project.now().as_millis();
    tasks.submit_goal(&main, goal, 1, "submit-1").await.unwrap();
    project
        .clock()
        .advance(std::time::Duration::from_secs(1))
        .unwrap();
    tasks
        .submit_goal(&main, other, 1, "submit-o")
        .await
        .unwrap();
    let items = goal_items(&project).await;
    assert_eq!(
        items,
        [
            (
                NeedsYouKind::GoalApproval,
                goal.to_string(),
                Some(1),
                submitted_at
            ),
            (
                NeedsYouKind::GoalApproval,
                other.to_string(),
                Some(1),
                submitted_at + 1_000
            ),
        ],
        "each goal is its own item, oldest first"
    );
    assert_eq!(
        listed(&tasks, GoalFilter::Awaiting).await,
        [goal.to_string(), other.to_string()]
    );
    let all = needs_you(project.store(), project.now()).await.unwrap();
    let approval = all
        .iter()
        .find(|item| item.kind == NeedsYouKind::GoalApproval)
        .unwrap();
    assert_eq!(approval.title.as_deref(), Some("Save drafts offline"));
    assert_eq!(approval.reason, None, "a first approval replaces nothing");
    assert_eq!(approval.kind.group(), NeedsYouGroup::Waiting);
    let people = by_person(&all, project.now());
    assert_eq!(people.len(), 1);
    assert_eq!((people[0].human.clone(), people[0].items), (None, 2));

    tasks
        .decide_goal(&ana, goal, 1, "approve-1", Approve, None)
        .await
        .unwrap();
    tasks
        .decide_goal(&ana, other, 1, "return-o", Return, Some("Name the index."))
        .await
        .unwrap();
    assert!(goal_items(&project).await.is_empty(), "a decision ends it");
    assert_eq!(
        listed(&tasks, GoalFilter::Approved).await,
        [goal.to_string()]
    );
    assert_eq!(listed(&tasks, GoalFilter::Active).await, [goal.to_string()]);
    assert!(listed(&tasks, GoalFilter::Achieved).await.is_empty());

    // A replacement waits beside the active version, which still runs.
    tasks
        .draft_goal(
            &main,
            Some(goal),
            1,
            "draft-2",
            &draft("Save and sync drafts"),
        )
        .await
        .unwrap();
    tasks.submit_goal(&main, goal, 2, "submit-2").await.unwrap();
    let all = needs_you(project.store(), project.now()).await.unwrap();
    let replacement = all
        .iter()
        .find(|item| item.kind == NeedsYouKind::GoalApproval)
        .unwrap();
    assert_eq!(replacement.version, Some(2));
    assert_eq!(
        replacement.reason.as_deref(),
        Some("it replaces the active v1")
    );
    assert_eq!(
        listed(&tasks, GoalFilter::Awaiting).await,
        [goal.to_string()]
    );
    assert_eq!(listed(&tasks, GoalFilter::Active).await, [goal.to_string()]);

    project
        .clock()
        .advance(std::time::Duration::from_secs(5))
        .unwrap();
    let paused_at = project.now().as_millis();
    control(&tasks, goal, ControlAction::Pause, "pause-1").await;
    let all = needs_you(project.store(), project.now()).await.unwrap();
    let paused = all
        .iter()
        .find(|item| item.kind == NeedsYouKind::GoalPaused)
        .unwrap();
    assert_eq!(paused.since.as_millis(), paused_at);
    assert_eq!(paused.version, Some(1), "the paused active version");
    assert_eq!(paused.title.as_deref(), Some("Save drafts offline"));
    assert_eq!(
        paused.reason.as_deref(),
        Some("Wait for the storage review.")
    );
    assert_eq!(paused.kind.group(), NeedsYouGroup::Held);
    assert_eq!(listed(&tasks, GoalFilter::Active).await, [goal.to_string()]);

    control(&tasks, goal, ControlAction::Resume, "resume-1").await;
    assert_eq!(
        goal_items(&project)
            .await
            .into_iter()
            .map(|(kind, ..)| kind)
            .collect::<Vec<_>>(),
        [NeedsYouKind::GoalApproval],
        "a resume ends the pause's item"
    );

    // A cancelled goal without open work leaves nothing to decide, not even its submitted version.
    control(&tasks, goal, ControlAction::Cancel, "cancel-1").await;
    assert!(goal_items(&project).await.is_empty());
    assert!(listed(&tasks, GoalFilter::Active).await.is_empty());
    assert!(listed(&tasks, GoalFilter::Awaiting).await.is_empty());
    assert_eq!(
        listed(&tasks, GoalFilter::Approved).await,
        [goal.to_string()]
    );
}
