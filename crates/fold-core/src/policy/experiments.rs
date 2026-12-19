use crate::error::codes;

use super::{PolicyDenied, Starter};

const MESSAGE: &str = "only a human runs experiments on the agents' launch settings";

/// An experiment changes how a role's workers launch and decides a project default, so only a named human starts, shows or decides one. An agent would otherwise choose the conditions it is measured under.
pub fn can_run_experiments(starter: &Starter) -> Result<(), PolicyDenied> {
    let hint = match starter {
        Starter::Human => return Ok(()),
        Starter::MainAgent => "ask the user to run `fld experiment` in the project folder",
        Starter::Unsupervised | Starter::AreaLead(_) | Starter::ReviewLead => {
            "send_message to the main agent with what you want measured; the user runs `fld experiment`"
        }
        Starter::ShortLived => {
            "tell your lead what you want measured; a human runs `fld experiment`"
        }
        Starter::System => "run `fld experiment` as a human in the project folder",
    };
    Err(PolicyDenied {
        code: codes::HUMAN_REQUIRED,
        message: MESSAGE,
        hint,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::AreaName;

    #[test]
    fn only_a_human_runs_an_experiment_and_each_other_actor_gets_its_own_step() {
        assert!(can_run_experiments(&Starter::Human).is_ok());
        for (starter, step) in [
            (Starter::MainAgent, "ask the user"),
            (Starter::Unsupervised, "send_message to the main agent"),
            (
                Starter::AreaLead(AreaName::parse("web").unwrap()),
                "send_message to the main agent",
            ),
            (Starter::ReviewLead, "send_message to the main agent"),
            (Starter::ShortLived, "tell your lead"),
            (Starter::System, "as a human"),
        ] {
            let denied = can_run_experiments(&starter).unwrap_err();
            assert_eq!(denied.code(), codes::HUMAN_REQUIRED, "{starter:?}");
            assert!(
                denied.hint().contains(step),
                "{starter:?}: {}",
                denied.hint()
            );
        }
    }
}
