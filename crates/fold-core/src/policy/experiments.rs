use crate::actor::Actor;
use crate::agents::Tag;
use crate::error::codes;

use super::PolicyDenied;

/// An experiment changes how a role's workers launch and decides a project default, so only a named human starts, shows or decides one. An agent would otherwise choose the conditions it is measured under.
pub fn can_run_experiments(actor: &Actor) -> Result<(), PolicyDenied> {
    match actor {
        Actor::Human { .. } => Ok(()),
        Actor::Agent(agent) if agent.tags.iter().any(Tag::is_main) => Err(PolicyDenied {
            code: codes::HUMAN_REQUIRED,
            message: "only a human runs experiments on the agents' launch settings",
            hint: "ask the user to run `fld experiment` in the project folder",
        }),
        Actor::Agent(_) => Err(PolicyDenied {
            code: codes::HUMAN_REQUIRED,
            message: "only a human runs experiments on the agents' launch settings",
            hint: "tell your lead what you want measured; a human runs `fld experiment`",
        }),
        Actor::System => Err(PolicyDenied {
            code: codes::HUMAN_REQUIRED,
            message: "only a human runs experiments on the agents' launch settings",
            hint: "run `fld experiment` as a human in the project folder",
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::actor::AgentActor;
    use crate::agents::{AgentName, HumanName, WorkerName};

    fn agent(tags: &[&str]) -> Actor {
        Actor::Agent(AgentActor {
            agent: AgentName::parse("web-lead").unwrap(),
            worker: WorkerName::parse("web-lead").unwrap(),
            tags: tags.iter().map(|tag| Tag::parse(tag).unwrap()).collect(),
        })
    }

    #[test]
    fn only_a_human_runs_an_experiment_and_each_other_actor_gets_its_own_step() {
        assert!(can_run_experiments(&Actor::human(HumanName::parse("ana").unwrap())).is_ok());
        let main = can_run_experiments(&agent(&["main"])).unwrap_err();
        assert_eq!(main.code(), codes::HUMAN_REQUIRED);
        assert!(main.hint().contains("ask the user"), "{}", main.hint());
        let lead = can_run_experiments(&agent(&[])).unwrap_err();
        assert!(lead.hint().contains("tell your lead"), "{}", lead.hint());
        let system = can_run_experiments(&Actor::System).unwrap_err();
        assert!(system.hint().contains("as a human"), "{}", system.hint());
    }
}
