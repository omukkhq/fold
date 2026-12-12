use crate::actor::{Actor, AgentActor};
use crate::agents::roles::Role;
use crate::agents::{Tag, WorkerName};
use crate::error::codes;
use crate::tasks::requests::Requester;

use super::{AgentStanding, PolicyDenied};

/// Anyone who acts for themselves creates a request: any worker of an agent, or a named human. The system never asks for work. It returns the requester to record.
pub fn can_create_request(actor: &Actor) -> Result<Requester, PolicyDenied> {
    Requester::of(actor).ok_or(PolicyDenied {
        code: codes::HUMAN_REQUIRED,
        message: "only an agent or a human can create a request",
        hint: "ask an agent or a human to call create_request",
    })
}

/// Every agent and every named human reads any request and its attachments; the system never does.
pub fn can_read_request(actor: &Actor) -> Result<(), PolicyDenied> {
    match actor {
        Actor::Agent(_) | Actor::Human { .. } => Ok(()),
        Actor::System => Err(PolicyDenied {
            code: codes::HUMAN_REQUIRED,
            message: "only an agent or a human can read a request",
            hint: "ask an agent or a human to call get_request",
        }),
    }
}

/// Turning a request into cards is an orchestrator's job, so the main agent claims one, or an area lead that judges the request relevant to its area; fold does not check the request against the area. A human answers the drafter instead. `role` is the role of the agent's worker process, `None` when fold does not supervise it. It returns the admitted agent, whose worker becomes the drafter.
pub fn can_claim_request(actor: &Actor, role: Option<Role>) -> Result<&AgentActor, PolicyDenied> {
    match actor {
        Actor::Agent(agent)
            if AgentStanding {
                holds_main: agent.tags.iter().any(Tag::is_main),
                role,
            }
            .claims_requests() =>
        {
            Ok(agent)
        }
        Actor::Agent(_) => Err(PolicyDenied {
            code: codes::ORCHESTRATOR_REQUIRED,
            message: "only the main agent or an area lead claims a request",
            hint: "ask the main agent or an area lead to call claim_request",
        }),
        Actor::Human { .. } | Actor::System => Err(PolicyDenied {
            code: codes::ORCHESTRATOR_REQUIRED,
            message: "only an agent's main worker can claim a request",
            hint: "ask an orchestrator to call claim_request",
        }),
    }
}

/// Whether fold still runs the worker of the agent that made a request, which decides who else may decide on its drafts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequesterStanding {
    /// The requester is a human, an agent that fold does not supervise, or an agent whose worker has a running process or an open session.
    Active,
    /// The requester is an agent that fold supervises, and its worker has stopped for good: no running process, no open session, not parked for its lead's go, and not failed for an outside cause that the next daemon start resumes. Nobody speaks for it any more.
    Ended,
}

/// The requester decides what the drafts become, so only they approve, ask for changes, edit or close: the same named human, or the requesting agent. `deputy` (see [`crate::tasks::requests::deputy`]) decides for a short-lived requester, which fold stops once its work is done. Once the requester's worker has [ended](RequesterStanding::Ended) nobody speaks for it, so the [main agent](AgentStanding::is_main_agent) and any named human decide too, whether or not the deputy still runs; a human requester never ends. `actor_standing` is the acting agent's.
pub fn can_decide_on_request(
    actor: &Actor,
    actor_standing: AgentStanding,
    requester: &Requester,
    deputy: Option<&Requester>,
    standing: RequesterStanding,
) -> Result<(), PolicyDenied> {
    let standing = match requester {
        Requester::Agent(_) => standing,
        Requester::Human(_) => RequesterStanding::Active,
    };
    let stand_in = standing == RequesterStanding::Ended
        && match actor {
            Actor::Agent(_) => actor_standing.is_main_agent(),
            Actor::Human { .. } => true,
            Actor::System => false,
        };
    if stand_in || requester.matches(actor) || deputy.is_some_and(|deputy| deputy.matches(actor)) {
        return Ok(());
    }
    Err(PolicyDenied {
        code: codes::REQUESTER_REQUIRED,
        message: "only the requester can decide on a request",
        hint: match standing {
            RequesterStanding::Active => {
                "call get_request to see the requester, or send_message to ask them"
            }
            RequesterStanding::Ended => {
                "the requester has stopped: call get_request to see it, then send_message to ask its starter, the main agent or a human to decide"
            }
        },
    })
}

/// The drafter's agent writes and gives up the draft. `drafter` is the request's drafter worker; a request nobody drafts is refused too.
pub fn is_drafter<'a>(
    actor: &'a Actor,
    drafter: Option<&WorkerName>,
) -> Result<&'a AgentActor, PolicyDenied> {
    match actor {
        Actor::Agent(agent) if drafter.is_some_and(|drafter| drafter.belongs_to(&agent.agent)) => {
            Ok(agent)
        }
        Actor::Agent(_) | Actor::Human { .. } | Actor::System => Err(PolicyDenied {
            code: codes::DRAFTER_REQUIRED,
            message: "only the drafter's agent can draft or release a request",
            hint: "call claim_request first, or get_request to see the drafter",
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::{HumanName, MAIN_TAG};

    fn agent(worker: &str) -> Actor {
        let worker = WorkerName::parse(worker).unwrap();
        Actor::Agent(AgentActor {
            agent: worker.agent(),
            worker,
            tags: Vec::new(),
        })
    }

    fn human(name: &str) -> Actor {
        Actor::human(HumanName::parse(name).unwrap())
    }

    fn code<T>(result: Result<T, PolicyDenied>) -> Option<&'static str> {
        result.err().map(|denied| denied.code())
    }

    /// The rule for a requester whose worker still runs, decided for an actor without a standing of its own.
    fn decides_while_active(
        actor: &Actor,
        requester: &Requester,
        deputy: Option<&Requester>,
    ) -> Option<&'static str> {
        code(can_decide_on_request(
            actor,
            AgentStanding::NO_RIGHTS,
            requester,
            deputy,
            RequesterStanding::Active,
        ))
    }

    #[test]
    fn agents_and_humans_create_and_the_system_does_not() {
        assert_eq!(
            can_create_request(&agent("backend")).unwrap().label(),
            "backend"
        );
        assert_eq!(
            can_create_request(&human("tanim")).unwrap().label(),
            "human:tanim"
        );
        assert_eq!(
            code(can_create_request(&Actor::System)),
            Some(codes::HUMAN_REQUIRED)
        );
    }

    #[test]
    fn agents_and_humans_read_a_request_and_the_system_does_not() {
        for actor in [agent("backend"), tagged("lead", MAIN_TAG), human("tanim")] {
            assert_eq!(code(can_read_request(&actor)), None, "{actor:?}");
        }
        assert_eq!(
            code(can_read_request(&Actor::System)),
            Some(codes::HUMAN_REQUIRED)
        );
    }

    fn tagged(worker: &str, tag: &str) -> Actor {
        let Actor::Agent(mut agent) = agent(worker) else {
            unreachable!()
        };
        agent.tags.push(Tag::parse(tag).unwrap());
        Actor::Agent(agent)
    }

    #[test]
    fn the_main_agent_or_an_area_lead_claims_a_request() {
        let main = tagged("lead", MAIN_TAG);
        assert_eq!(
            can_claim_request(&main, None).unwrap().worker.as_str(),
            "lead"
        );
        let area_lead = agent("web-lead");
        assert_eq!(
            can_claim_request(&area_lead, Some(Role::AreaLead))
                .unwrap()
                .worker
                .as_str(),
            "web-lead"
        );
        for (other, role) in [
            (agent("backend"), None),
            (tagged("backend", "review"), None),
            (agent("review-lead"), Some(Role::ReviewLead)),
            (agent("web-worker"), Some(Role::TaskWorker)),
            (agent("reviewer-1"), Some(Role::Reviewer)),
        ] {
            let denied = can_claim_request(&other, role).unwrap_err();
            assert_eq!(denied.code(), codes::ORCHESTRATOR_REQUIRED, "{other:?}");
            assert!(denied.hint().contains("main agent or an area lead"));
        }
        for actor in [human("tanim"), Actor::System] {
            let denied = can_claim_request(&actor, Some(Role::AreaLead)).unwrap_err();
            assert_eq!(denied.code(), codes::ORCHESTRATOR_REQUIRED);
            assert!(denied.hint().contains("claim_request"));
        }
    }

    #[test]
    fn only_the_requester_decides() {
        let backend = Requester::parse("backend").unwrap();
        assert_eq!(
            decides_while_active(&agent("backend"), &backend, None),
            None
        );
        for actor in [agent("frontend"), human("backend"), Actor::System] {
            assert_eq!(
                decides_while_active(&actor, &backend, None),
                Some(codes::REQUESTER_REQUIRED)
            );
        }
        let tanim = Requester::parse("human:tanim").unwrap();
        assert_eq!(decides_while_active(&human("tanim"), &tanim, None), None);
        assert_eq!(
            decides_while_active(&human("ana"), &tanim, None),
            Some(codes::REQUESTER_REQUIRED)
        );
    }

    #[test]
    fn the_deputy_decides_for_its_short_lived_requester() {
        let task_worker = Requester::parse("web-worker").unwrap();
        let lead = Requester::parse("web-lead").unwrap();
        for actor in [agent("web-worker"), agent("web-lead")] {
            assert_eq!(
                decides_while_active(&actor, &task_worker, Some(&lead)),
                None
            );
        }
        for actor in [agent("frontend"), human("ana"), Actor::System] {
            assert_eq!(
                decides_while_active(&actor, &task_worker, Some(&lead)),
                Some(codes::REQUESTER_REQUIRED)
            );
        }
    }

    fn supervised(worker: &str, role: Role) -> (Actor, AgentStanding) {
        (
            agent(worker),
            AgentStanding {
                holds_main: false,
                role: Some(role),
            },
        )
    }

    /// The user's own session with the `main` tag, and the supervised main.
    fn mains() -> [(Actor, AgentStanding); 2] {
        [
            (
                tagged("lead", MAIN_TAG),
                AgentStanding {
                    holds_main: true,
                    role: None,
                },
            ),
            supervised("main", Role::Main),
        ]
    }

    fn unsupervised(actor: Actor) -> (Actor, AgentStanding) {
        (actor, AgentStanding::NO_RIGHTS)
    }

    #[test]
    fn who_decides_by_the_standing_of_the_requester() {
        use RequesterStanding::{Active, Ended};
        let requester = Requester::parse("reviewer-1").unwrap();
        let deputy = Requester::parse("review-lead").unwrap();
        let [user_main, supervised_main] = mains();
        // (actor and its standing, decides while the requester is active, decides once it has ended)
        let table = [
            (supervised("reviewer-1", Role::Reviewer), true, true),
            (supervised("review-lead", Role::ReviewLead), true, true),
            (user_main, false, true),
            (supervised_main, false, true),
            (unsupervised(human("ana")), false, true),
            (supervised("web-lead", Role::AreaLead), false, false),
            (supervised("web-worker", Role::TaskWorker), false, false),
            (unsupervised(agent("frontend")), false, false),
            (unsupervised(Actor::System), false, false),
        ];
        // The rule never reads whether the deputy runs, so one deputy covers both cases.
        for ((actor, actor_standing), active, ended) in &table {
            for (standing, expected) in [(Active, *active), (Ended, *ended)] {
                assert_eq!(
                    can_decide_on_request(
                        actor,
                        *actor_standing,
                        &requester,
                        Some(&deputy),
                        standing
                    )
                    .is_ok(),
                    expected,
                    "{actor:?} {standing:?}"
                );
            }
        }
        // Without a deputy (a long-lived requester, or one fold did not start) main and humans still decide once it ended.
        for (actor, actor_standing) in mains().into_iter().chain([unsupervised(human("ana"))]) {
            assert!(can_decide_on_request(&actor, actor_standing, &requester, None, Ended).is_ok());
            assert!(
                can_decide_on_request(&actor, actor_standing, &requester, None, Active).is_err()
            );
        }
        let (lead, lead_standing) = supervised("review-lead", Role::ReviewLead);
        assert!(can_decide_on_request(&lead, lead_standing, &requester, None, Ended).is_err());
    }

    #[test]
    fn a_human_requester_and_an_active_requester_keep_the_requester_rule() {
        let tanim = Requester::parse("human:tanim").unwrap();
        for standing in [RequesterStanding::Active, RequesterStanding::Ended] {
            assert_eq!(
                code(can_decide_on_request(
                    &human("tanim"),
                    AgentStanding::NO_RIGHTS,
                    &tanim,
                    None,
                    standing
                )),
                None
            );
            for (actor, actor_standing) in mains().into_iter().chain([
                unsupervised(human("ana")),
                supervised("web-lead", Role::AreaLead),
            ]) {
                let denied = can_decide_on_request(&actor, actor_standing, &tanim, None, standing)
                    .unwrap_err();
                assert_eq!(
                    denied.code(),
                    codes::REQUESTER_REQUIRED,
                    "{actor:?} {standing:?}"
                );
                // A human requester never ends, so the hint sends every actor to the requester.
                assert!(denied.hint().contains("ask them"), "{actor:?} {standing:?}");
                assert!(!denied.hint().contains("stopped"), "{actor:?} {standing:?}");
            }
        }
        let backend = Requester::parse("backend").unwrap();
        assert_eq!(
            decides_while_active(&tagged("lead", MAIN_TAG), &backend, None),
            Some(codes::REQUESTER_REQUIRED)
        );
        assert_eq!(
            decides_while_active(&human("ana"), &backend, None),
            Some(codes::REQUESTER_REQUIRED)
        );
    }

    #[test]
    fn a_refusal_names_a_step_the_actor_can_take() {
        let requester = Requester::parse("reviewer-1").unwrap();
        // Main and a human reach the refusal only while the requester is active.
        let refused_once_ended = [
            supervised("web-lead", Role::AreaLead),
            supervised("web-worker", Role::TaskWorker),
            unsupervised(agent("frontend")),
            unsupervised(Actor::System),
        ];
        for (actor, actor_standing) in mains()
            .into_iter()
            .chain([unsupervised(human("ana"))])
            .chain(refused_once_ended.clone())
        {
            let active = can_decide_on_request(
                &actor,
                actor_standing,
                &requester,
                None,
                RequesterStanding::Active,
            )
            .unwrap_err();
            assert_eq!(active.code(), codes::REQUESTER_REQUIRED);
            assert!(active.hint().contains("ask them"), "{actor:?}");
            assert!(!active.hint().contains("stopped"), "{actor:?}");
        }
        for (actor, actor_standing) in refused_once_ended {
            let ended = can_decide_on_request(
                &actor,
                actor_standing,
                &requester,
                None,
                RequesterStanding::Ended,
            )
            .unwrap_err();
            assert_eq!(ended.code(), codes::REQUESTER_REQUIRED);
            assert!(
                ended.hint().contains("starter, the main agent or a human"),
                "{actor:?}"
            );
        }
    }

    #[test]
    fn the_drafters_agent_drafts() {
        let drafter = WorkerName::parse("review").unwrap();
        assert_eq!(code(is_drafter(&agent("review"), Some(&drafter))), None);
        for actor in [agent("frontend"), human("review"), Actor::System] {
            assert_eq!(
                code(is_drafter(&actor, Some(&drafter))),
                Some(codes::DRAFTER_REQUIRED)
            );
        }
        assert_eq!(
            code(is_drafter(&agent("review"), None)),
            Some(codes::DRAFTER_REQUIRED)
        );
    }
}
