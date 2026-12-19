use super::{PolicyDenied, Starter};
use crate::GoalId;
use crate::tasks::goal_control::Control;

/// A pause, resume or cancellation changes what the whole team may start for a goal, so only a person takes it, never an agent on anyone's words.
pub fn can_control_goal(starter: &Starter) -> Result<(), PolicyDenied> {
    super::delegation::human_only(
        starter,
        "only a human can pause, resume or cancel a goal",
        "ask a person to pause, resume or cancel the goal in Goals or with fld goal pause, resume or cancel",
    )
}

/// The step for an actor whose start, restart, claim or publication of goal work a paused or cancelled goal refused. Only a person resumes a goal ([`can_control_goal`]), so a person's step is the resume itself; the main agent asks a person; a lead queues the start or does other work; a worker tells its lead.
pub fn goal_hold_step(starter: &Starter, goal: GoalId, control: Control) -> String {
    let cancelled = control == Control::Cancelled;
    if can_control_goal(starter).is_ok() {
        return if cancelled {
            format!(
                "{goal} is cancelled, so its work starts no more; archive its remaining tasks on the board, or draft a new goal for the work that is still wanted"
            )
        } else {
            format!("resume {goal} in Goals or with fld goal resume {goal} to start its work")
        };
    }
    match (starter, cancelled) {
        (Starter::MainAgent, false) => format!(
            "ask a person to resume {goal}; until then plan and start the work of other goals"
        ),
        (Starter::MainAgent, true) => format!(
            "ask a person what to do with the remaining tasks and proposals of the cancelled {goal}"
        ),
        (Starter::AreaLead(_), false) => format!(
            "call start_worker with queue: true and the start waits until a person resumes {goal}; meanwhile start the work of other goals"
        ),
        (Starter::AreaLead(_) | Starter::ReviewLead | Starter::Unsupervised, _) => {
            format!("call send_message to tell the main agent; a person decides the work of {goal}")
        }
        (Starter::ShortLived, _) => format!(
            "stop work on this task and call send_message to tell your lead that {goal} holds it"
        ),
        (Starter::Human | Starter::System, _) => {
            format!("a person decides the work of {goal} in Goals")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::AreaName;
    use crate::error::codes;

    fn goal() -> GoalId {
        GoalId::try_from_db(4).unwrap()
    }

    fn every_starter() -> [Starter; 7] {
        [
            Starter::Human,
            Starter::MainAgent,
            Starter::Unsupervised,
            Starter::AreaLead(AreaName::parse("web").unwrap()),
            Starter::ReviewLead,
            Starter::ShortLived,
            Starter::System,
        ]
    }

    #[test]
    fn only_a_person_controls_a_goal_and_main_asks_one() {
        assert!(can_control_goal(&Starter::Human).is_ok());
        for starter in every_starter().into_iter().skip(1) {
            let denied = can_control_goal(&starter).unwrap_err();
            assert_eq!(denied.code, codes::HUMAN_REQUIRED, "{starter:?}");
        }
        let main = can_control_goal(&Starter::MainAgent).unwrap_err();
        assert!(main.hint.starts_with("ask a person"), "{}", main.hint);
        let worker = can_control_goal(&Starter::ShortLived).unwrap_err();
        assert!(worker.hint.contains("lead"), "{}", worker.hint);
    }

    #[test]
    fn each_actor_gets_a_step_it_can_take_for_a_held_goal() {
        let paused: Vec<String> = every_starter()
            .iter()
            .map(|starter| goal_hold_step(starter, goal(), Control::Paused))
            .collect();
        assert!(paused[0].starts_with("resume G-4"), "{}", paused[0]);
        assert!(
            paused[1].starts_with("ask a person to resume G-4"),
            "{}",
            paused[1]
        );
        assert!(paused[2].contains("tell the main agent"), "{}", paused[2]);
        assert!(paused[3].contains("queue: true"), "{}", paused[3]);
        assert!(paused[4].contains("tell the main agent"), "{}", paused[4]);
        assert!(paused[5].contains("tell your lead"), "{}", paused[5]);
        assert!(paused[6].starts_with("a person decides"), "{}", paused[6]);
        let cancelled: Vec<String> = every_starter()
            .iter()
            .map(|starter| goal_hold_step(starter, goal(), Control::Cancelled))
            .collect();
        assert!(
            cancelled[0].contains("archive its remaining tasks"),
            "{}",
            cancelled[0]
        );
        assert!(
            cancelled[1].starts_with("ask a person what to do"),
            "{}",
            cancelled[1]
        );
        assert!(
            cancelled[3].contains("tell the main agent"),
            "{}",
            cancelled[3]
        );
        assert!(!cancelled[3].contains("queue"), "{}", cancelled[3]);
        assert!(cancelled[5].contains("tell your lead"), "{}", cancelled[5]);
    }
}
