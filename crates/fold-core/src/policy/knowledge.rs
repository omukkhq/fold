use crate::error::codes;
use crate::tasks::knowledge::{KnowledgeKind, KnowledgeStatus};

use super::workers::THROUGH_YOUR_LEAD;
use super::{PolicyDenied, Starter};

/// A verified entry is what agents rely on, and a verified rule binds them, so only a named human verifies, rejects, retires or supersedes an entry. An agent that writes a memory never creates an approval, a grant or a standing instruction by it.
pub fn can_decide_knowledge(starter: &Starter) -> Result<(), PolicyDenied> {
    let hint = match starter {
        Starter::Human => return Ok(()),
        Starter::MainAgent | Starter::Unsupervised => {
            "show the user the entry; the user decides it in Requests → Knowledge"
        }
        Starter::AreaLead(_) | Starter::ReviewLead => {
            "call send_message to the main agent with the entry's id and your evidence; a person decides it"
        }
        Starter::ShortLived => THROUGH_YOUR_LEAD,
        Starter::System => "a person decides the entry in Requests → Knowledge",
    };
    Err(PolicyDenied {
        code: codes::HUMAN_REQUIRED,
        message: "only a human verifies, rejects, retires or supersedes a knowledge entry",
        hint,
    })
}

/// An agent's newer observation may supersede an older observation that nobody verified yet, of the same scope: it corrects an assumption no person relied on. A verified entry or a rule ends only by a person's decision.
pub fn can_supersede_as_agent(
    kind: KnowledgeKind,
    status: KnowledgeStatus,
    same_scope: bool,
) -> Result<(), PolicyDenied> {
    if kind == KnowledgeKind::Observation && status == KnowledgeStatus::Unverified && same_scope {
        return Ok(());
    }
    Err(PolicyDenied {
        code: codes::HUMAN_REQUIRED,
        message: "an agent supersedes only an unverified observation of the same scope",
        hint: "record the observation without supersedes, then ask a person to supersede the older entry in Requests → Knowledge",
    })
}

/// Knowledge changes what every agent reads and records, so it stays off until a named human turns it on for the project; the main agent asks the user, and every other agent asks through the main agent.
pub fn can_set_knowledge(starter: &Starter) -> Result<(), PolicyDenied> {
    let hint = match starter {
        Starter::Human => return Ok(()),
        Starter::MainAgent | Starter::Unsupervised => {
            "ask the user to turn Knowledge on or off in Settings → Agents"
        }
        Starter::AreaLead(_) | Starter::ReviewLead => {
            "call send_message to the main agent with the reason; the user turns Knowledge on in Settings → Agents"
        }
        Starter::ShortLived => THROUGH_YOUR_LEAD,
        Starter::System => "a person turns Knowledge on or off in Settings → Agents",
    };
    Err(PolicyDenied {
        code: codes::HUMAN_REQUIRED,
        message: "only a human turns knowledge on or off for the project",
        hint,
    })
}

/// While the project has knowledge off, no agent searches or records an entry. The refusal names what each actor does instead: the main agent asks the user, and every other agent works on without it.
pub fn can_use_knowledge(starter: &Starter, enabled: bool) -> Result<(), PolicyDenied> {
    if enabled {
        return Ok(());
    }
    let hint = match starter {
        Starter::MainAgent | Starter::Unsupervised => {
            "work without it, or ask the user whether to turn Knowledge on in Settings → Agents"
        }
        Starter::AreaLead(_) | Starter::ReviewLead | Starter::ShortLived => {
            "work without it: read the task, its Decisions and list_decisions instead"
        }
        Starter::Human | Starter::System => "turn Knowledge on in Settings → Agents",
    };
    Err(PolicyDenied {
        code: codes::KNOWLEDGE_OFF,
        message: "knowledge is off in this project",
        hint,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::AreaName;

    #[test]
    fn only_a_human_decides_an_entry_and_each_other_actor_gets_its_own_step() {
        assert!(can_decide_knowledge(&Starter::Human).is_ok());
        for (starter, step) in [
            (Starter::MainAgent, "show the user"),
            (Starter::Unsupervised, "show the user"),
            (
                Starter::AreaLead(AreaName::parse("web").unwrap()),
                "send_message to the main agent",
            ),
            (Starter::ReviewLead, "send_message to the main agent"),
            (Starter::ShortLived, "your area lead"),
            (Starter::System, "a person decides"),
        ] {
            let denied = can_decide_knowledge(&starter).unwrap_err();
            assert_eq!(denied.code(), codes::HUMAN_REQUIRED, "{starter:?}");
            assert!(
                denied.hint().contains(step),
                "{starter:?}: {}",
                denied.hint()
            );
        }
    }

    #[test]
    fn only_a_human_turns_knowledge_on_and_each_other_actor_gets_its_own_step() {
        assert!(can_set_knowledge(&Starter::Human).is_ok());
        for (starter, step) in [
            (Starter::MainAgent, "ask the user"),
            (Starter::Unsupervised, "ask the user"),
            (
                Starter::AreaLead(AreaName::parse("web").unwrap()),
                "send_message to the main agent",
            ),
            (Starter::ReviewLead, "send_message to the main agent"),
            (Starter::ShortLived, "your area lead"),
            (Starter::System, "a person"),
        ] {
            let denied = can_set_knowledge(&starter).unwrap_err();
            assert_eq!(denied.code(), codes::HUMAN_REQUIRED, "{starter:?}");
            assert!(
                denied.hint().contains(step),
                "{starter:?}: {}",
                denied.hint()
            );
        }
    }

    #[test]
    fn while_knowledge_is_off_each_actor_learns_what_to_do_instead() {
        for (starter, step) in [
            (Starter::MainAgent, "ask the user"),
            (Starter::Unsupervised, "ask the user"),
            (
                Starter::AreaLead(AreaName::parse("web").unwrap()),
                "list_decisions",
            ),
            (Starter::ReviewLead, "list_decisions"),
            (Starter::ShortLived, "list_decisions"),
            (Starter::Human, "turn Knowledge on"),
            (Starter::System, "turn Knowledge on"),
        ] {
            assert!(can_use_knowledge(&starter, true).is_ok(), "{starter:?}");
            let denied = can_use_knowledge(&starter, false).unwrap_err();
            assert_eq!(denied.code(), codes::KNOWLEDGE_OFF, "{starter:?}");
            assert!(
                denied.hint().contains(step),
                "{starter:?}: {}",
                denied.hint()
            );
        }
    }

    #[test]
    fn an_agent_supersedes_only_an_unverified_observation_of_its_scope() {
        assert!(
            can_supersede_as_agent(
                KnowledgeKind::Observation,
                KnowledgeStatus::Unverified,
                true
            )
            .is_ok()
        );
        for (kind, status, same) in [
            (
                KnowledgeKind::Observation,
                KnowledgeStatus::Unverified,
                false,
            ),
            (KnowledgeKind::Observation, KnowledgeStatus::Verified, true),
            (KnowledgeKind::Rule, KnowledgeStatus::Unverified, true),
            (KnowledgeKind::Rule, KnowledgeStatus::Verified, true),
        ] {
            let denied = can_supersede_as_agent(kind, status, same).unwrap_err();
            assert_eq!(denied.code(), codes::HUMAN_REQUIRED, "{kind:?} {status:?}");
            assert!(denied.hint().contains("ask a person"));
        }
    }
}
