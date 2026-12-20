use std::collections::{BTreeMap, BTreeSet};

use serde_json::json;

use crate::{FoldError, GoalId, TaskId, Timestamp, codes};

/// The longest reason for a pause, resume or cancellation, in characters, as the database keeps it.
pub const MAX_CONTROL_REASON_CHARS: usize = 1000;

super::define_names!(
    #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
    pub enum ControlAction {
        Pause = "pause",
        Resume = "resume",
        Cancel = "cancel",
    }
);

/// What the latest control record of a goal leaves in force. A goal without one runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Control {
    Runs,
    Paused,
    Cancelled,
}

impl Control {
    pub fn after(latest: Option<ControlAction>) -> Self {
        match latest {
            None | Some(ControlAction::Resume) => Self::Runs,
            Some(ControlAction::Pause) => Self::Paused,
            Some(ControlAction::Cancel) => Self::Cancelled,
        }
    }

    /// A paused goal starts no new work, but its running checks, reviews and integrations go on. A cancelled goal holds nothing: its tasks are released ([`released_by_cancel`]).
    pub fn holds_starts(self) -> bool {
        self == Self::Paused
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Runs => "runs",
            Self::Paused => "paused",
            Self::Cancelled => "cancelled",
        }
    }
}

pub fn check_reason(reason: &str) -> Result<(), FoldError> {
    if reason.trim().is_empty()
        || reason.contains('\0')
        || reason.chars().count() > MAX_CONTROL_REASON_CHARS
    {
        return Err(FoldError::new(
            codes::INVALID_REQUEST,
            "invalid reason for the goal control",
        )
        .with_details([
            ("field", json!("reason")),
            ("max_chars", json!(MAX_CONTROL_REASON_CHARS)),
        ])
        .with_hint("say in 1 to 1000 characters why the goal pauses, resumes or ends"));
    }
    Ok(())
}

/// What decides whether a person can take a control action on a goal now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ControlFacts {
    pub control: Control,
    pub active_version: Option<u32>,
    /// The active version has an achievement record.
    pub achieved: bool,
}

/// A pause needs a goal that runs, a resume a paused goal, and a cancellation a goal that is not cancelled. Each needs an approved version that is not achieved: an achieved goal changes only through a regression and its follow-up.
pub fn check_action(
    goal: GoalId,
    action: ControlAction,
    facts: ControlFacts,
) -> Result<u32, FoldError> {
    if facts.control == Control::Cancelled {
        return Err(cancelled(goal).with_hint(
            "a cancellation is final; draft a new goal for the outcome that is still wanted",
        ));
    }
    let Some(version) = facts.active_version else {
        return Err(FoldError::new(
            codes::GOAL_NOT_APPROVED,
            format!("{goal} has no approved version"),
        )
        .with_details([("goal", json!(goal))])
        .with_hint("a goal starts work only after a person approves it, so there is nothing to pause or cancel"));
    };
    if facts.achieved && action != ControlAction::Resume {
        return Err(state_refused(
            goal,
            "achieved",
            "the goal is achieved; report a regression to start follow-up work",
        ));
    }
    match (action, facts.control) {
        (ControlAction::Pause, Control::Paused) => Err(state_refused(
            goal,
            "already_paused",
            "the goal is paused already; read its pause in Goals",
        )),
        (ControlAction::Resume, Control::Runs) => Err(state_refused(
            goal,
            "not_paused",
            "the goal is not paused; read it in Goals",
        )),
        _ => Ok(version),
    }
}

fn state_refused(goal: GoalId, reason: &'static str, hint: &'static str) -> FoldError {
    FoldError::new(
        codes::INVALID_REQUEST,
        format!("{goal} cannot take this control now"),
    )
    .with_details([("goal", json!(goal)), ("reason", json!(reason))])
    .with_hint(hint)
}

pub fn cancelled(goal: GoalId) -> FoldError {
    FoldError::new(codes::GOAL_CANCELLED, format!("{goal} is cancelled"))
        .with_details([("goal", json!(goal))])
}

/// The refusal of a new start, claim or autonomous publication of the work of a goal that `control` holds. The caller adds the hint for its actor.
pub fn held(goal: GoalId, control: Control, task: Option<TaskId>) -> FoldError {
    let mut error = match control {
        Control::Cancelled => cancelled(goal),
        Control::Paused | Control::Runs => {
            FoldError::new(codes::GOAL_PAUSED, format!("{goal} is paused"))
                .with_details([("goal", json!(goal))])
        }
    };
    if let Some(task) = task {
        error = error.with_detail("task", json!(task));
    }
    error
}

/// The `details.reason` of [`stopped_by_goal`].
pub const STOPPED_BY_GOAL: &str = "stopped_by_goal";

/// The refusal of a start that fold owes a task worker that the pause or cancellation of `goal` stopped, such as for requested changes, failed checks or a message: a worker a pause stopped runs again only through the start that the goal's resume queued for it, and one a cancellation stopped only when a person or its lead starts it. The work stays owed for that start, which tells it.
pub fn stopped_by_goal(goal: GoalId, action: ControlAction) -> FoldError {
    let (code, message, hint) = match action {
        ControlAction::Cancel => (
            codes::GOAL_CANCELLED,
            format!("a person cancelled {goal}, which stopped this worker"),
            "a person or the worker's lead starts it again with resume_worker or restart_worker",
        ),
        ControlAction::Pause | ControlAction::Resume => (
            codes::GOAL_PAUSED,
            format!("a person paused {goal}, which stopped this worker"),
            "the worker runs again through its queued start once a person resumes the goal",
        ),
    };
    FoldError::new(code, message)
        .with_details([("goal", json!(goal)), ("reason", json!(STOPPED_BY_GOAL))])
        .with_hint(hint)
}

/// Whether `error` is the refusal of [`stopped_by_goal`].
pub fn is_stopped_by_goal(error: &FoldError) -> bool {
    [codes::GOAL_PAUSED, codes::GOAL_CANCELLED].contains(&error.code())
        && error
            .details()
            .and_then(|details| details.get("reason"))
            .is_some_and(|reason| reason == STOPPED_BY_GOAL)
}

/// The goal that holds one task and how.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hold {
    pub goal: GoalId,
    pub control: Control,
}

/// Whether a goal under `control` released the tasks of its milestone receipts. A cancellation releases them back to normal tasks: the receipts stay as the goal's history, which progress, the board and cost read, but no hold, start gate or ownership of the goal applies to the tasks any more, so a person can finish, archive or adopt them into another goal.
pub fn released_by_cancel(control: Option<Control>) -> bool {
    control == Some(Control::Cancelled)
}

/// The tasks each goal owns: the tasks of its receipts in `owned` and their children through `children`, down to any depth, never through a task that another receipt of `owned` names, since that task belongs to its own goal.
fn reach(owned: &[(TaskId, GoalId)], children: &[(TaskId, TaskId)]) -> BTreeMap<TaskId, GoalId> {
    let direct: BTreeMap<TaskId, GoalId> = owned.iter().copied().collect();
    let mut below = BTreeMap::<TaskId, Vec<TaskId>>::new();
    for (parent, child) in children {
        below.entry(*parent).or_default().push(*child);
    }
    let mut reached = BTreeMap::new();
    for (task, goal) in &direct {
        let mut seen = BTreeSet::from([*task]);
        let mut next = vec![*task];
        while let Some(at) = next.pop() {
            reached.entry(at).or_insert(*goal);
            for child in below.get(&at).into_iter().flatten() {
                if direct.contains_key(child) || !seen.insert(*child) {
                    continue;
                }
                next.push(*child);
            }
        }
    }
    reached
}

/// The receipts of `owned` whose goal did not release them ([`released_by_cancel`]).
fn live<'a>(
    owned: &'a [(TaskId, GoalId)],
    controls: &'a BTreeMap<GoalId, Control>,
) -> impl Iterator<Item = (TaskId, GoalId)> + 'a {
    owned
        .iter()
        .copied()
        .filter(|(_, goal)| !released_by_cancel(controls.get(goal).copied()))
}

/// The tasks whose new starts a paused goal holds: the tasks on its milestone receipts, `owned`, and the children of those tasks, through `children` as `(parent, child)` pairs, down to any depth. A task that a receipt names belongs only to the goal of that receipt, so a child that another goal owns directly is never held by its parent's goal, and a task needed by another goal's work stays that goal's own. A cancelled goal's receipts own nothing here, so its tasks are normal tasks, which the goal of a parent task can hold.
pub fn held_tasks(
    owned: &[(TaskId, GoalId)],
    children: &[(TaskId, TaskId)],
    controls: &BTreeMap<GoalId, Control>,
) -> BTreeMap<TaskId, Hold> {
    let owned: Vec<_> = live(owned, controls).collect();
    reach(&owned, children)
        .into_iter()
        .filter_map(|(task, goal)| {
            let control = *controls.get(&goal)?;
            control
                .holds_starts()
                .then_some((task, Hold { goal, control }))
        })
        .collect()
}

/// The tasks that a cancellation released ([`released_by_cancel`]): those a cancelled goal owned by its receipts and their children, less every task that a goal that was not cancelled owns, such as one adopted into another goal since.
pub fn released_tasks(
    owned: &[(TaskId, GoalId)],
    children: &[(TaskId, TaskId)],
    controls: &BTreeMap<GoalId, Control>,
) -> BTreeSet<TaskId> {
    let kept: Vec<_> = live(owned, controls).collect();
    let kept = reach(&kept, children);
    reach(owned, children)
        .into_iter()
        .filter(|(task, goal)| {
            released_by_cancel(controls.get(goal).copied()) && !kept.contains_key(task)
        })
        .map(|(task, _)| task)
        .collect()
}

/// The digest of a cancellation's impact preview: the goal, the version and each named list of public ids, in the order given. A cancellation names it, so the person cancels only the impact they read.
pub fn impact_digest(goal: GoalId, version: u32, parts: &[(&str, Vec<String>)]) -> String {
    let mut hash = blake3::Hasher::new_derive_key("fold goal cancel impact v1");
    hash.update(&goal.number().to_le_bytes());
    hash.update(&version.to_le_bytes());
    for (name, ids) in parts {
        hash.update(&(name.len() as u64).to_le_bytes());
        hash.update(name.as_bytes());
        hash.update(&(ids.len() as u64).to_le_bytes());
        for id in ids {
            hash.update(&(id.len() as u64).to_le_bytes());
            hash.update(id.as_bytes());
        }
    }
    hash.finalize().to_hex().to_string()
}

super::define_names!(
    /// Where a goal stands in its life, read from stored records only.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum GoalState {
        Draft = "draft",
        AwaitingApproval = "awaiting_approval",
        /// An approved version that a newer approved version replaced.
        Superseded = "superseded",
        Active = "active",
        /// No goal work runs and nothing can proceed until a person decides a milestone plan of the goal.
        Waiting = "waiting",
        Paused = "paused",
        /// Every milestone's work is complete and its proof is outstanding.
        Verifying = "verifying",
        Achieved = "achieved",
        /// The goal was achieved and failing proof came later: the achievement stays, and a linked request or successor carries the fix.
        FollowUp = "follow_up",
        Cancelled = "cancelled",
    }
);

super::define_names!(
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum NextActor {
        Person = "person",
        Main = "main",
        /// The leads and workers of the goal's tasks.
        Workers = "workers",
        Nobody = "nobody",
    }
);

/// The stored facts that place one version of a goal in its life.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LifecycleFacts {
    /// The latest control record of the goal and its time.
    pub control: Option<(ControlAction, Timestamp)>,
    /// The version is the goal's active approved version.
    pub active: bool,
    /// The version was approved, and a newer approval replaced it.
    pub superseded: bool,
    pub created_at: Timestamp,
    pub submitted_at: Option<Timestamp>,
    pub returned: bool,
    pub approved_at: Option<Timestamp>,
    pub achieved_at: Option<Timestamp>,
    /// The first failing proof recorded after the achievement.
    pub follow_up_at: Option<Timestamp>,
    /// When every milestone's work became complete: `None` while any milestone needs a plan or has work left.
    pub settled_at: Option<Timestamp>,
    /// A required criterion that only a person proves is ready and unproven.
    pub person_verifies: bool,
    /// Some milestone has published work that is not complete.
    pub working: bool,
    /// Some milestone of the active version has no plan yet.
    pub needs_plan: bool,
    /// The oldest milestone plan of the goal that waits for a person's decision.
    pub plan_waits_since: Option<Timestamp>,
    /// A cancelled goal still has open proposals or unreleased claims for a person to dispose of.
    pub open_work: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Lifecycle {
    pub state: GoalState,
    /// `None` when no stored record gives the time.
    pub since: Option<Timestamp>,
    pub next: NextActor,
}

/// A cancellation ends every version; a version that is not active is a draft, awaits a decision or was replaced; a pause outranks progress; then an achievement, complete work that waits for proof, a plan that waits for a person while no work runs, and otherwise active work.
pub fn lifecycle(facts: &LifecycleFacts) -> Lifecycle {
    let at = |state, since, next| Lifecycle { state, since, next };
    match facts.control {
        Some((ControlAction::Cancel, since)) => {
            let next = if facts.open_work {
                NextActor::Person
            } else {
                NextActor::Nobody
            };
            return at(GoalState::Cancelled, Some(since), next);
        }
        Some((ControlAction::Pause, since)) if facts.active => {
            return at(GoalState::Paused, Some(since), NextActor::Person);
        }
        _ => {}
    }
    if !facts.active {
        if facts.superseded {
            return at(GoalState::Superseded, facts.approved_at, NextActor::Nobody);
        }
        return match facts.submitted_at {
            Some(submitted) if !facts.returned => at(
                GoalState::AwaitingApproval,
                Some(submitted),
                NextActor::Person,
            ),
            _ => at(GoalState::Draft, Some(facts.created_at), NextActor::Main),
        };
    }
    if let Some(achieved) = facts.achieved_at {
        return match facts.follow_up_at {
            Some(since) => at(GoalState::FollowUp, Some(since), NextActor::Main),
            None => at(GoalState::Achieved, Some(achieved), NextActor::Nobody),
        };
    }
    if !facts.working && !facts.needs_plan {
        let next = if facts.person_verifies {
            NextActor::Person
        } else {
            NextActor::Main
        };
        return at(GoalState::Verifying, facts.settled_at, next);
    }
    if !facts.working
        && let Some(since) = facts.plan_waits_since
    {
        return at(GoalState::Waiting, Some(since), NextActor::Person);
    }
    let resumed = match facts.control {
        Some((ControlAction::Resume, at)) => Some(at),
        _ => None,
    };
    let since = facts.approved_at.max(resumed);
    let next = if facts.working {
        NextActor::Workers
    } else {
        NextActor::Main
    };
    at(GoalState::Active, since, next)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn goal(number: u32) -> GoalId {
        GoalId::try_from_db(i64::from(number)).unwrap()
    }

    fn task(number: u32) -> TaskId {
        TaskId::try_from_db(i64::from(number)).unwrap()
    }

    fn time(millis: i64) -> Timestamp {
        Timestamp::from_millis(millis).unwrap()
    }

    fn facts(control: Control) -> ControlFacts {
        ControlFacts {
            control,
            active_version: Some(2),
            achieved: false,
        }
    }

    fn reason_of(error: &FoldError) -> Option<&str> {
        error.details()?.get("reason")?.as_str()
    }

    #[test]
    fn a_goal_stop_refusal_names_its_control_and_differs_from_a_hold() {
        let paused = stopped_by_goal(goal(3), ControlAction::Pause);
        assert_eq!(paused.code(), codes::GOAL_PAUSED);
        assert!(is_stopped_by_goal(&paused));
        let ended = stopped_by_goal(goal(3), ControlAction::Cancel);
        assert_eq!(ended.code(), codes::GOAL_CANCELLED);
        assert!(is_stopped_by_goal(&ended));
        assert!(
            ended
                .hint()
                .is_some_and(|hint| hint.contains("resume_worker"))
        );
        assert!(!is_stopped_by_goal(&held(goal(3), Control::Paused, None)));
        assert!(!is_stopped_by_goal(&cancelled(goal(3))));
    }

    #[test]
    fn each_action_needs_its_own_control() {
        let g = goal(1);
        assert_eq!(
            check_action(g, ControlAction::Pause, facts(Control::Runs)),
            Ok(2)
        );
        assert_eq!(
            check_action(g, ControlAction::Resume, facts(Control::Paused)),
            Ok(2)
        );
        assert_eq!(
            check_action(g, ControlAction::Cancel, facts(Control::Runs)),
            Ok(2)
        );
        assert_eq!(
            check_action(g, ControlAction::Cancel, facts(Control::Paused)),
            Ok(2)
        );
        let twice = check_action(g, ControlAction::Pause, facts(Control::Paused)).unwrap_err();
        assert_eq!(reason_of(&twice), Some("already_paused"));
        let running = check_action(g, ControlAction::Resume, facts(Control::Runs)).unwrap_err();
        assert_eq!(reason_of(&running), Some("not_paused"));
        for action in ControlAction::ALL {
            let after = check_action(g, action, facts(Control::Cancelled)).unwrap_err();
            assert_eq!(after.code(), codes::GOAL_CANCELLED);
        }
    }

    #[test]
    fn only_an_approved_goal_that_is_not_achieved_is_controlled() {
        let g = goal(3);
        let draft = ControlFacts {
            active_version: None,
            ..facts(Control::Runs)
        };
        assert_eq!(
            check_action(g, ControlAction::Pause, draft)
                .unwrap_err()
                .code(),
            codes::GOAL_NOT_APPROVED
        );
        let achieved = ControlFacts {
            achieved: true,
            ..facts(Control::Runs)
        };
        for action in [ControlAction::Pause, ControlAction::Cancel] {
            let error = check_action(g, action, achieved).unwrap_err();
            assert_eq!(reason_of(&error), Some("achieved"));
        }
        let paused_then_achieved = ControlFacts {
            achieved: true,
            ..facts(Control::Paused)
        };
        assert_eq!(
            check_action(g, ControlAction::Resume, paused_then_achieved),
            Ok(2)
        );
    }

    #[test]
    fn a_reason_is_one_to_a_thousand_characters() {
        assert!(check_reason("waiting for the vendor").is_ok());
        assert!(check_reason(&"x".repeat(1000)).is_ok());
        for bad in ["", "  \n", "a\0b", &"x".repeat(1001)] {
            assert_eq!(
                check_reason(bad).unwrap_err().code(),
                codes::INVALID_REQUEST
            );
        }
    }

    #[test]
    fn a_hold_names_its_goal_and_task() {
        let error = held(goal(2), Control::Paused, Some(task(7)));
        assert_eq!(error.code(), codes::GOAL_PAUSED);
        let details = error.details().unwrap();
        assert_eq!(details["goal"], json!("G-2"));
        assert_eq!(details["task"], json!("T-7"));
        assert_eq!(
            held(goal(2), Control::Cancelled, None).code(),
            codes::GOAL_CANCELLED
        );
    }

    #[test]
    fn a_held_goal_holds_its_receipts_and_their_children_only() {
        let (paused, running) = (goal(1), goal(2));
        let owned = [(task(1), paused), (task(5), running), (task(9), paused)];
        // T-1 is a parent of T-2, T-2 of T-3, and T-1 also lists T-5, which another goal owns.
        let children = [
            (task(1), task(2)),
            (task(2), task(3)),
            (task(1), task(5)),
            (task(5), task(6)),
            (task(3), task(1)),
        ];
        let controls = BTreeMap::from([(paused, Control::Paused), (running, Control::Runs)]);
        let held = held_tasks(&owned, &children, &controls);
        let held_ids: Vec<_> = held.keys().copied().collect();
        assert_eq!(held_ids, [task(1), task(2), task(3), task(9)]);
        assert!(
            held.values()
                .all(|hold| hold.goal == paused && hold.control == Control::Paused)
        );
        let none = held_tasks(&owned, &children, &BTreeMap::new());
        assert!(none.is_empty());
        let cancelled = BTreeMap::from([(running, Control::Cancelled)]);
        assert!(held_tasks(&owned, &children, &cancelled).is_empty());
    }

    #[test]
    fn a_cancellation_releases_its_tasks_to_the_holds_of_other_goals() {
        let (paused, cancelled, adopting) = (goal(1), goal(2), goal(3));
        // T-1 of the paused goal is the parent of T-5, which the cancelled goal owns with its child T-6; the cancelled goal also owned T-7, which another goal adopted.
        let owned = [
            (task(1), paused),
            (task(5), cancelled),
            (task(7), cancelled),
            (task(7), adopting),
            (task(8), cancelled),
        ];
        let children = [(task(1), task(5)), (task(5), task(6)), (task(8), task(9))];
        let controls = BTreeMap::from([(paused, Control::Paused), (cancelled, Control::Cancelled)]);
        assert!(released_by_cancel(Some(Control::Cancelled)));
        assert!(!released_by_cancel(Some(Control::Paused)));
        assert!(!released_by_cancel(None));
        let held = held_tasks(&owned, &children, &controls);
        assert_eq!(
            held.keys().copied().collect::<Vec<_>>(),
            [task(1), task(5), task(6)],
            "the paused parent's goal holds the released children"
        );
        assert!(held.values().all(|hold| hold.goal == paused));
        let released = released_tasks(&owned, &children, &controls);
        assert_eq!(
            released.into_iter().collect::<Vec<_>>(),
            [task(8), task(9)],
            "a task that another goal still owns, by its receipt or its parent, is not released"
        );
        let running_parent = BTreeMap::from([(cancelled, Control::Cancelled)]);
        assert_eq!(
            released_tasks(&owned, &children, &running_parent)
                .into_iter()
                .collect::<Vec<_>>(),
            [task(8), task(9)]
        );
        assert!(released_tasks(&owned, &children, &BTreeMap::new()).is_empty());
    }

    #[test]
    fn the_impact_digest_names_every_list_and_its_order() {
        let base = impact_digest(goal(1), 1, &[("claims", vec!["T-1".into()])]);
        assert_eq!(base.len(), 64);
        assert_eq!(
            base,
            impact_digest(goal(1), 1, &[("claims", vec!["T-1".into()])])
        );
        assert_ne!(
            base,
            impact_digest(goal(1), 2, &[("claims", vec!["T-1".into()])])
        );
        assert_ne!(
            base,
            impact_digest(goal(2), 1, &[("claims", vec!["T-1".into()])])
        );
        assert_ne!(
            base,
            impact_digest(goal(1), 1, &[("starts", vec!["T-1".into()])])
        );
        assert_ne!(
            impact_digest(goal(1), 1, &[("a", vec!["T-1".into(), "T-2".into()])]),
            impact_digest(goal(1), 1, &[("a", vec!["T-1T-2".into()])])
        );
    }

    fn active() -> LifecycleFacts {
        LifecycleFacts {
            control: None,
            active: true,
            superseded: false,
            created_at: time(1),
            submitted_at: Some(time(2)),
            returned: false,
            approved_at: Some(time(3)),
            achieved_at: None,
            follow_up_at: None,
            settled_at: None,
            person_verifies: false,
            working: true,
            needs_plan: false,
            plan_waits_since: None,
            open_work: false,
        }
    }

    #[test]
    fn a_version_outside_approval_is_a_draft_awaits_a_person_or_was_replaced() {
        let draft = LifecycleFacts {
            active: false,
            submitted_at: None,
            approved_at: None,
            ..active()
        };
        let placed = lifecycle(&draft);
        assert_eq!(
            (placed.state, placed.since, placed.next),
            (GoalState::Draft, Some(time(1)), NextActor::Main)
        );
        let submitted = LifecycleFacts {
            submitted_at: Some(time(2)),
            ..draft
        };
        let placed = lifecycle(&submitted);
        assert_eq!(
            (placed.state, placed.since, placed.next),
            (
                GoalState::AwaitingApproval,
                Some(time(2)),
                NextActor::Person
            )
        );
        let returned = LifecycleFacts {
            returned: true,
            ..submitted
        };
        assert_eq!(lifecycle(&returned).state, GoalState::Draft);
        let replaced = LifecycleFacts {
            superseded: true,
            approved_at: Some(time(3)),
            ..submitted
        };
        assert_eq!(lifecycle(&replaced).state, GoalState::Superseded);
    }

    #[test]
    fn a_control_places_the_goal_before_its_progress() {
        let paused = LifecycleFacts {
            control: Some((ControlAction::Pause, time(10))),
            achieved_at: Some(time(9)),
            ..active()
        };
        let placed = lifecycle(&paused);
        assert_eq!(
            (placed.state, placed.since, placed.next),
            (GoalState::Paused, Some(time(10)), NextActor::Person)
        );
        let cancelled = LifecycleFacts {
            control: Some((ControlAction::Cancel, time(11))),
            open_work: true,
            ..active()
        };
        let placed = lifecycle(&cancelled);
        assert_eq!(
            (placed.state, placed.since, placed.next),
            (GoalState::Cancelled, Some(time(11)), NextActor::Person)
        );
        let settled = LifecycleFacts {
            open_work: false,
            active: false,
            ..cancelled
        };
        let placed = lifecycle(&settled);
        assert_eq!(
            (placed.state, placed.next),
            (GoalState::Cancelled, NextActor::Nobody)
        );
        let resumed = LifecycleFacts {
            control: Some((ControlAction::Resume, time(12))),
            ..active()
        };
        let placed = lifecycle(&resumed);
        assert_eq!(
            (placed.state, placed.since, placed.next),
            (GoalState::Active, Some(time(12)), NextActor::Workers)
        );
    }

    #[test]
    fn an_achievement_stays_and_later_failing_proof_is_follow_up() {
        let achieved = LifecycleFacts {
            achieved_at: Some(time(20)),
            working: false,
            ..active()
        };
        let placed = lifecycle(&achieved);
        assert_eq!(
            (placed.state, placed.since, placed.next),
            (GoalState::Achieved, Some(time(20)), NextActor::Nobody)
        );
        let regressed = LifecycleFacts {
            follow_up_at: Some(time(25)),
            ..achieved
        };
        let placed = lifecycle(&regressed);
        assert_eq!(
            (placed.state, placed.since, placed.next),
            (GoalState::FollowUp, Some(time(25)), NextActor::Main)
        );
    }

    #[test]
    fn complete_work_verifies_and_a_plan_for_a_person_waits() {
        let verifying = LifecycleFacts {
            working: false,
            settled_at: Some(time(30)),
            ..active()
        };
        let placed = lifecycle(&verifying);
        assert_eq!(
            (placed.state, placed.since, placed.next),
            (GoalState::Verifying, Some(time(30)), NextActor::Main)
        );
        let by_person = LifecycleFacts {
            person_verifies: true,
            ..verifying
        };
        assert_eq!(lifecycle(&by_person).next, NextActor::Person);
        let waiting = LifecycleFacts {
            working: false,
            needs_plan: true,
            plan_waits_since: Some(time(31)),
            ..active()
        };
        let placed = lifecycle(&waiting);
        assert_eq!(
            (placed.state, placed.since, placed.next),
            (GoalState::Waiting, Some(time(31)), NextActor::Person)
        );
        let owes_plan = LifecycleFacts {
            plan_waits_since: None,
            ..waiting
        };
        let placed = lifecycle(&owes_plan);
        assert_eq!(
            (placed.state, placed.since, placed.next),
            (GoalState::Active, Some(time(3)), NextActor::Main)
        );
        let busy = LifecycleFacts {
            plan_waits_since: Some(time(31)),
            ..active()
        };
        assert_eq!(lifecycle(&busy).state, GoalState::Active);
    }
}
