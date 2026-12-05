use crate::actor::Actor;
use crate::agents::WorkerName;
use crate::error::codes;

use super::user_words::{UserWords, relayed_words};
use super::{AgentStanding, PolicyDenied, Starter};

/// Only a named human answers a worker's permission question: the question exists because Claude Code's auto mode would not decide the call, so no agent may decide it either.
pub fn can_answer_worker_permission(actor: &Actor) -> Result<(), PolicyDenied> {
    if actor.is_human() {
        return Ok(());
    }
    Err(PolicyDenied {
        code: codes::HUMAN_REQUIRED,
        message: "only a human answers a worker's permission question",
        hint: "a human answers it in fold's web interface",
    })
}

/// The starter of an ask gate, which tells apart only a human, the main agent and any other agent.
fn ask_starter(actor: &Actor, standing: AgentStanding) -> Starter {
    match actor {
        Actor::Human { .. } => Starter::Human,
        Actor::Agent(_) if standing.is_main_agent() => Starter::MainAgent,
        Actor::Agent(_) => Starter::Unsupervised,
        Actor::System => Starter::System,
    }
}

/// An agent's ask to a human stops waiting without a reply in its thread when the user answered it elsewhere, such as in the main agent's session. The asking agent knows that from the answer it got, and any named human may mark an ask answered; neither relays anyone's words, so both get `None`. The main agent closes another agent's ask only with the user's own words for it (`words`), which it relays and which the closure stores, so it gets `Some(words)`. `standing` is the acting agent's and `asker` the worker that sent the ask.
pub fn can_close_ask<'w>(
    actor: &Actor,
    standing: AgentStanding,
    asker: &WorkerName,
    words: Option<&'w UserWords>,
) -> Result<Option<&'w UserWords>, PolicyDenied> {
    if let Actor::Agent(agent) = actor
        && agent.agent == asker.agent()
    {
        return Ok(None);
    }
    relayed_words(
        &ask_starter(actor, standing),
        words,
        PolicyDenied {
            code: codes::ASK_CLOSE_DENIED,
            message: "only the asking agent, the main agent or a human closes an ask",
            hint: "send_message to the asking agent or the main agent when the user answered elsewhere",
        },
    )
}

/// A human answers an agent's ask with its answers; the main agent answers one with the answers the user gave it in its session, such as a worker's `AskUserQuestion` that waits for something the user did and told it, and only with the user's own words for them (`words`), which the answers store as relayed by it. No other agent knows the user's words, so none answers for the user. A human gets `None`, the main agent `Some(words)`.
pub fn can_answer_ask<'w>(
    actor: &Actor,
    standing: AgentStanding,
    words: Option<&'w UserWords>,
) -> Result<Option<&'w UserWords>, PolicyDenied> {
    relayed_words(
        &ask_starter(actor, standing),
        words,
        PolicyDenied {
            code: codes::MAIN_AGENT_REQUIRED,
            message: "only a human or the main agent answers an ask for the user",
            hint: "send_message to the main agent with the thread id; a human answers it in fold's web interface",
        },
    )
}

/// An ask that was answered or closed in error waits again after a reopen. The asking agent knows whether its answer arrived, and a human sees the answers in the thread, so they reopen it; the main agent and other agents do not undo an answer.
pub fn can_reopen_ask(actor: &Actor, asker: &WorkerName) -> Result<(), PolicyDenied> {
    match actor {
        Actor::Human { .. } => Ok(()),
        Actor::Agent(agent) if agent.agent == asker.agent() => Ok(()),
        Actor::Agent(_) | Actor::System => Err(PolicyDenied {
            code: codes::ASK_REOPEN_DENIED,
            message: "only the asking agent or a human reopens an ask",
            hint: "send_message to the asking agent, or ask a human to reopen the ask in fold's web interface",
        }),
    }
}

/// Only the main agent and a human list the open asks of every agent: the main agent hears from the user what others wait for, and finds there each ask a word of the user answers. Another agent reads its own asks in its threads.
pub fn can_list_open_asks(actor: &Actor, standing: AgentStanding) -> Result<(), PolicyDenied> {
    match actor {
        Actor::Human { .. } => Ok(()),
        Actor::Agent(_) if standing.is_main_agent() => Ok(()),
        Actor::Agent(_) | Actor::System => Err(PolicyDenied {
            code: codes::MAIN_AGENT_REQUIRED,
            message: "only the main agent lists the open asks of every agent",
            hint: "call get_thread with the thread of your own ask",
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::actor::AgentActor;
    use crate::agents::roles::Role;
    use crate::agents::{HumanName, WorkerName};

    #[test]
    fn only_a_human_answers() {
        let human = Actor::human(HumanName::parse("ana").unwrap());
        assert!(can_answer_worker_permission(&human).is_ok());
        let worker = WorkerName::parse("web-lead").unwrap();
        let agent = Actor::Agent(AgentActor {
            agent: worker.agent(),
            worker,
            tags: Vec::new(),
        });
        assert_eq!(
            can_answer_worker_permission(&agent).unwrap_err().code,
            codes::HUMAN_REQUIRED
        );
        assert!(can_answer_worker_permission(&Actor::System).is_err());
    }

    /// One caller of an ask gate: the actor and its standing.
    struct Caller {
        name: &'static str,
        actor: Actor,
        standing: AgentStanding,
    }

    fn agent_caller(name: &'static str, worker: &str, standing: AgentStanding) -> Caller {
        let worker = WorkerName::parse(worker).unwrap();
        Caller {
            name,
            actor: Actor::Agent(AgentActor {
                agent: worker.agent(),
                worker,
                tags: Vec::new(),
            }),
            standing,
        }
    }

    fn role(role: Role) -> AgentStanding {
        AgentStanding {
            holds_main: false,
            role: Some(role),
        }
    }

    const MAIN: AgentStanding = AgentStanding {
        holds_main: true,
        role: None,
    };

    /// The asker is `web-lead`; `main` is the main agent, which asked nothing, and `main-asker` the main agent's own worker when the main agent sent the ask.
    fn callers() -> Vec<Caller> {
        vec![
            Caller {
                name: "human",
                actor: Actor::human(HumanName::parse("ana").unwrap()),
                standing: AgentStanding::NO_RIGHTS,
            },
            agent_caller("asker", "web-lead/ui", role(Role::AreaLead)),
            agent_caller("main", "main", MAIN),
            agent_caller("other", "backend", AgentStanding::NO_RIGHTS),
            agent_caller("reviewer", "reviewer-3", role(Role::Reviewer)),
            agent_caller("lead", "core-lead", role(Role::AreaLead)),
            Caller {
                name: "system",
                actor: Actor::System,
                standing: AgentStanding::NO_RIGHTS,
            },
        ]
    }

    #[test]
    fn the_asking_agent_the_main_agent_with_words_or_a_human_closes_an_ask() {
        let asker = WorkerName::parse("web-lead").unwrap();
        let words = UserWords::parse("yes, it is done").unwrap();
        for caller in callers() {
            let with = can_close_ask(&caller.actor, caller.standing, &asker, Some(&words));
            let without = can_close_ask(&caller.actor, caller.standing, &asker, None);
            match caller.name {
                "human" | "asker" => {
                    assert_eq!(with, Ok(None), "{}", caller.name);
                    assert_eq!(without, Ok(None), "{}", caller.name);
                }
                "main" => {
                    assert_eq!(with, Ok(Some(&words)));
                    assert_eq!(without.unwrap_err().code, codes::USER_WORDS_REQUIRED);
                }
                _ => {
                    for refused in [with, without] {
                        let denied = refused.unwrap_err();
                        assert_eq!(denied.code, codes::ASK_CLOSE_DENIED, "{}", caller.name);
                        assert_eq!(
                            denied.message,
                            "only the asking agent, the main agent or a human closes an ask"
                        );
                    }
                }
            }
        }
        let main_asker = WorkerName::parse("main").unwrap();
        let main = agent_caller("main-asker", "main", MAIN);
        assert_eq!(
            can_close_ask(&main.actor, main.standing, &main_asker, None),
            Ok(None)
        );
        assert_eq!(
            can_close_ask(&main.actor, main.standing, &main_asker, Some(&words)),
            Ok(None)
        );
    }

    #[test]
    fn a_human_or_the_main_agent_with_words_answers_an_ask() {
        let words = UserWords::parse("the first choice").unwrap();
        for caller in callers() {
            let with = can_answer_ask(&caller.actor, caller.standing, Some(&words));
            let without = can_answer_ask(&caller.actor, caller.standing, None);
            match caller.name {
                "human" => {
                    assert_eq!(with, Ok(None));
                    assert_eq!(without, Ok(None));
                }
                "main" => {
                    assert_eq!(with, Ok(Some(&words)));
                    assert_eq!(without.unwrap_err().code, codes::USER_WORDS_REQUIRED);
                }
                _ => {
                    for refused in [with, without] {
                        let denied = refused.unwrap_err();
                        assert_eq!(denied.code, codes::MAIN_AGENT_REQUIRED, "{}", caller.name);
                        assert_eq!(
                            denied.message,
                            "only a human or the main agent answers an ask for the user"
                        );
                    }
                }
            }
        }
        let main = agent_caller("main-asker", "main", MAIN);
        assert_eq!(
            can_answer_ask(&main.actor, main.standing, None)
                .unwrap_err()
                .code,
            codes::USER_WORDS_REQUIRED
        );
    }

    #[test]
    fn the_asking_agent_or_a_human_reopens_an_ask() {
        let asker = WorkerName::parse("web-lead").unwrap();
        for caller in callers() {
            let reopened = can_reopen_ask(&caller.actor, &asker);
            match caller.name {
                "human" | "asker" => assert_eq!(reopened, Ok(()), "{}", caller.name),
                _ => {
                    let denied = reopened.unwrap_err();
                    assert_eq!(denied.code, codes::ASK_REOPEN_DENIED, "{}", caller.name);
                    assert!(denied.hint.contains("asking agent"));
                }
            }
        }
        let main = agent_caller("main-asker", "main", MAIN);
        assert_eq!(
            can_reopen_ask(&main.actor, &WorkerName::parse("main").unwrap()),
            Ok(())
        );
    }

    #[test]
    fn the_main_agent_or_a_human_lists_every_agents_open_asks() {
        let worker = WorkerName::parse("main").unwrap();
        let agent = Actor::Agent(AgentActor {
            agent: worker.agent(),
            worker,
            tags: Vec::new(),
        });
        let main = AgentStanding {
            holds_main: true,
            role: None,
        };
        let none = AgentStanding::NO_RIGHTS;
        assert!(can_list_open_asks(&agent, main).is_ok());
        let human = Actor::human(HumanName::parse("ana").unwrap());
        assert!(can_list_open_asks(&human, none).is_ok());
        assert_eq!(
            can_list_open_asks(&agent, none).unwrap_err().code,
            codes::MAIN_AGENT_REQUIRED
        );
        assert!(can_list_open_asks(&Actor::System, none).is_err());
    }
}
