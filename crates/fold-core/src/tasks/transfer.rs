use serde_json::json;

use super::goal_control::{self, Control};
use crate::{FoldError, GoalId, MilestoneId, TaskId, codes};

/// The longest reason for a move of a task between milestones, in characters, as the database keeps it.
pub const MAX_TRANSFER_REASON_CHARS: usize = 1000;

/// What decides whether a person can move a task to another milestone now, read in the write that records the move.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TransferFacts {
    pub task: TaskId,
    /// The milestone that owns the task now; none for a task no milestone owns, or one a cancellation released.
    pub owner: Option<MilestoneId>,
    pub done: bool,
    pub archived: bool,
    pub to: MilestoneId,
    pub target_goal: GoalId,
    pub target_control: Control,
    /// The active approved version of the target's goal.
    pub target_active_version: Option<u32>,
    /// The target milestone is part of that version.
    pub target_in_version: bool,
    /// That version has an achievement record.
    pub target_achieved: bool,
}

pub fn check_reason(reason: &str) -> Result<(), FoldError> {
    if reason.trim().is_empty()
        || reason.contains('\0')
        || reason.chars().count() > MAX_TRANSFER_REASON_CHARS
    {
        return Err(FoldError::new(
            codes::INVALID_REQUEST,
            "invalid reason for the move of the task",
        )
        .with_details([
            ("field", json!("reason")),
            ("max_chars", json!(MAX_TRANSFER_REASON_CHARS)),
        ])
        .with_hint("say in 1 to 1000 characters why the task moves to the other milestone"));
    }
    Ok(())
}

/// The user's words with which personal main moves a task, as the database keeps them: the same bound as the words of a terminal plan approval.
pub fn check_approval(words: &str) -> Result<(), FoldError> {
    if words.trim().is_empty() || words.contains('\0') || words.chars().count() > 2000 {
        return Err(FoldError::new(
            codes::INVALID_REQUEST,
            "invalid approval for the move of the task",
        )
        .with_details([("field", json!("approval")), ("max_chars", json!(2000))])
        .with_hint("quote the user's words for this move in 1 to 2000 characters"));
    }
    Ok(())
}

/// A task moves only while it is open and a milestone owns it, and only to another milestone of the active, unachieved version of a goal that is not cancelled. Returns the milestone it leaves and the target goal's active version. The order of the milestones is checked against the task graph separately.
pub fn check_transfer(facts: &TransferFacts) -> Result<(MilestoneId, u32), FoldError> {
    let task = facts.task;
    if facts.archived {
        return Err(
            FoldError::new(codes::TASK_CLOSED, format!("{task} is archived"))
                .with_detail("task", json!(task))
                .with_hint(
                    "an archived task stays out of every milestone; create a new task for the work that is still wanted",
                ),
        );
    }
    if facts.done {
        return Err(FoldError::new(codes::TASK_CLOSED, format!("{task} is done"))
            .with_detail("task", json!(task))
            .with_hint(
                "a finished task stays with the milestone it finished in; reopen it first if it needs more work",
            ));
    }
    let Some(from) = facts.owner else {
        return Err(
            FoldError::new(codes::INVALID_REQUEST, format!("no milestone owns {task}"))
                .with_details([("task", json!(task)), ("reason", json!("not_owned"))])
                .with_hint(
                    "adopt the task into the milestone instead, with fld goal adopt or in Goals",
                ),
        );
    };
    if from == facts.to {
        return Err(FoldError::new(
            codes::INVALID_REQUEST,
            format!("{task} belongs to {from} already"),
        )
        .with_details([
            ("task", json!(task)),
            ("milestone", json!(from)),
            ("reason", json!("same_milestone")),
        ])
        .with_hint("name another milestone as the target"));
    }
    if facts.target_control == Control::Cancelled {
        return Err(goal_control::cancelled(facts.target_goal)
            .with_hint("move the task to a milestone of a goal that is not cancelled"));
    }
    let Some(version) = facts.target_active_version else {
        return Err(FoldError::new(
            codes::GOAL_NOT_APPROVED,
            "the target milestone's goal has no approved version",
        )
        .with_details([
            ("goal", json!(facts.target_goal)),
            ("active_version", json!(null)),
        ])
        .with_hint("move tasks only into a milestone of an approved goal version"));
    };
    if !facts.target_in_version {
        return Err(FoldError::new(
            codes::MILESTONE_BLOCKED,
            "the target milestone is outside its goal's active version",
        )
        .with_details([
            ("milestone", json!(facts.to)),
            ("reason", json!("outside_version")),
        ])
        .with_hint("choose a milestone from milestone_ids of the goal's active version"));
    }
    if facts.target_achieved {
        return Err(FoldError::new(
            codes::MILESTONE_BLOCKED,
            "the target goal version has already been achieved",
        )
        .with_details([("milestone", json!(facts.to)), ("reason", json!("goal_achieved"))])
        .with_hint(
            "draft a successor goal version in Goals, and move the task into its milestone once a person approves it",
        ));
    }
    Ok((from, version))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts() -> TransferFacts {
        TransferFacts {
            task: TaskId::from_number(4).unwrap(),
            owner: Some(MilestoneId::from_number(1).unwrap()),
            done: false,
            archived: false,
            to: MilestoneId::from_number(2).unwrap(),
            target_goal: GoalId::from_number(2).unwrap(),
            target_control: Control::Runs,
            target_active_version: Some(3),
            target_in_version: true,
            target_achieved: false,
        }
    }

    fn refusal(facts: &TransferFacts) -> (&'static str, Option<String>) {
        let error = check_transfer(facts).unwrap_err();
        let reason = error
            .details()
            .and_then(|details| details.get("reason"))
            .and_then(|reason| reason.as_str())
            .map(str::to_owned);
        (error.code(), reason)
    }

    #[test]
    fn an_open_owned_task_moves_to_a_milestone_of_an_active_version() {
        assert_eq!(
            check_transfer(&facts()),
            Ok((MilestoneId::from_number(1).unwrap(), 3))
        );
        let paused = TransferFacts {
            target_control: Control::Paused,
            ..facts()
        };
        assert!(
            check_transfer(&paused).is_ok(),
            "a paused goal still takes a task"
        );
    }

    #[test]
    fn the_users_words_for_a_move_show_text_within_the_bound() {
        assert!(check_approval("Move T-4 to MS-2").is_ok());
        assert!(check_approval(&"a".repeat(2000)).is_ok());
        for bad in ["", "   ", "a\0b", &"a".repeat(2001)] {
            let error = check_approval(bad).unwrap_err();
            assert_eq!(error.code(), codes::INVALID_REQUEST);
            assert_eq!(error.details().unwrap()["field"], "approval");
        }
    }

    /// fold has no restore for an archived task, so the step of a person and of main is a new task.
    #[test]
    fn an_archived_task_names_a_new_task_as_the_step() {
        let error = check_transfer(&TransferFacts {
            archived: true,
            ..facts()
        })
        .unwrap_err();
        assert_eq!(error.code(), codes::TASK_CLOSED);
        assert_eq!(
            error.hint(),
            Some(
                "an archived task stays out of every milestone; create a new task for the work that is still wanted"
            )
        );
    }

    #[test]
    fn each_refusal_names_its_cause() {
        let cases = [
            (
                TransferFacts {
                    archived: true,
                    ..facts()
                },
                (codes::TASK_CLOSED, None),
            ),
            (
                TransferFacts {
                    done: true,
                    ..facts()
                },
                (codes::TASK_CLOSED, None),
            ),
            (
                TransferFacts {
                    owner: None,
                    ..facts()
                },
                (codes::INVALID_REQUEST, Some("not_owned".to_owned())),
            ),
            (
                TransferFacts {
                    to: MilestoneId::from_number(1).unwrap(),
                    ..facts()
                },
                (codes::INVALID_REQUEST, Some("same_milestone".to_owned())),
            ),
            (
                TransferFacts {
                    target_control: Control::Cancelled,
                    ..facts()
                },
                (codes::GOAL_CANCELLED, None),
            ),
            (
                TransferFacts {
                    target_active_version: None,
                    ..facts()
                },
                (codes::GOAL_NOT_APPROVED, None),
            ),
            (
                TransferFacts {
                    target_in_version: false,
                    ..facts()
                },
                (codes::MILESTONE_BLOCKED, Some("outside_version".to_owned())),
            ),
            (
                TransferFacts {
                    target_achieved: true,
                    ..facts()
                },
                (codes::MILESTONE_BLOCKED, Some("goal_achieved".to_owned())),
            ),
        ];
        for (facts, expected) in cases {
            assert_eq!(refusal(&facts), expected, "{facts:?}");
            assert!(check_transfer(&facts).unwrap_err().hint().is_some());
        }
    }

    #[test]
    fn a_reason_has_one_to_a_thousand_characters() {
        assert!(check_reason("belongs to sync").is_ok());
        assert!(check_reason(" ").is_err());
        assert!(check_reason("a\0b").is_err());
        assert!(check_reason(&"x".repeat(1001)).is_err());
        assert!(check_reason(&"x".repeat(1000)).is_ok());
    }
}
