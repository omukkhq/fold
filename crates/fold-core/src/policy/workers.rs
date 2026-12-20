use crate::actor::Actor;
use crate::agents::roles::Role;
use crate::agents::{AreaName, Tag};
use crate::error::codes;
use crate::reviews::Verdict;

use super::PolicyDenied;
use super::user_words::{UserWords, human_or_main_with_words};

/// Who asks to define an area or to start or stop a worker. The services work it out from the actor and the actor's own worker process, if fold supervises it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Starter {
    Human,
    /// The main worker of the agent with the `main` tag: the user's own interactive session, which `fld claude` starts, or the supervised worker of role `main` that fold runs in its place. Without that agent there is no main agent.
    MainAgent,
    /// The main worker of an agent that fold does not supervise and that lacks the `main` tag, such as a session opened by hand.
    Unsupervised,
    AreaLead(AreaName),
    ReviewLead,
    /// A task worker or a reviewer.
    ShortLived,
    System,
}

impl Starter {
    /// `supervised` is the role and area of the acting agent's worker process, `None` when fold does not supervise the agent.
    pub fn of(actor: &Actor, supervised: Option<(Role, Option<AreaName>)>) -> Starter {
        match actor {
            Actor::Human { .. } => Starter::Human,
            Actor::System => Starter::System,
            Actor::Agent(agent) => match supervised {
                None if agent.tags.iter().any(Tag::is_main) => Starter::MainAgent,
                None => Starter::Unsupervised,
                Some((Role::AreaLead, Some(area))) => Starter::AreaLead(area),
                Some((Role::ReviewLead, _)) => Starter::ReviewLead,
                Some((Role::Main, _)) => Starter::MainAgent,
                Some((Role::AreaLead, None) | (Role::TaskWorker | Role::Reviewer, _)) => {
                    Starter::ShortLived
                }
            },
        }
    }
}

/// The areas are the plan of the whole project, so the main agent or a named human defines them.
pub fn can_define_area(starter: &Starter) -> Result<(), PolicyDenied> {
    match starter {
        Starter::Human | Starter::MainAgent => Ok(()),
        Starter::Unsupervised => Err(not_the_main_agent("ask the main agent to call define_area")),
        _ => Err(PolicyDenied {
            code: codes::MAIN_AGENT_REQUIRED,
            message: "only the main agent or a human can define an area",
            hint: "ask the main agent to call define_area",
        }),
    }
}

/// An area's profile is part of the plan of the whole project, so whoever defines the areas changes it.
pub fn can_update_area(starter: &Starter) -> Result<(), PolicyDenied> {
    match starter {
        Starter::Human | Starter::MainAgent => Ok(()),
        Starter::Unsupervised => Err(not_the_main_agent("ask the main agent to call update_area")),
        _ => Err(PolicyDenied {
            code: codes::MAIN_AGENT_REQUIRED,
            message: "only the main agent or a human can change an area",
            hint: "ask the main agent to call update_area",
        }),
    }
}

/// A pause stops every worker of the project, so only the main agent, on the user's word, or a named human pauses or resumes.
pub fn can_pause_project(starter: &Starter) -> Result<(), PolicyDenied> {
    match starter {
        Starter::Human | Starter::MainAgent => Ok(()),
        Starter::Unsupervised => Err(not_the_main_agent(
            "ask the main agent to call pause_project or resume_project",
        )),
        _ => Err(PolicyDenied {
            code: codes::MAIN_AGENT_REQUIRED,
            message: "only the main agent or a human can pause or resume the agents",
            hint: "ask the user; the main agent calls pause_project or resume_project",
        }),
    }
}

/// The worker limits bound the whole project's processes, so the main agent or a named human changes them.
pub fn can_set_worker_limits(starter: &Starter) -> Result<(), PolicyDenied> {
    match starter {
        Starter::Human | Starter::MainAgent => Ok(()),
        Starter::Unsupervised => Err(not_the_main_agent(
            "ask the main agent to call set_worker_limits",
        )),
        _ => Err(PolicyDenied {
            code: codes::MAIN_AGENT_REQUIRED,
            message: "only the main agent or a human can change the worker limits",
            hint: "ask the main agent to call set_worker_limits",
        }),
    }
}

/// The account is the user's own Claude subscription, which the project's workers spend, so only a named human chooses it.
pub fn can_set_account(starter: &Starter) -> Result<(), PolicyDenied> {
    match starter {
        Starter::Human => Ok(()),
        _ => Err(PolicyDenied {
            code: codes::HUMAN_REQUIRED,
            message: "only a human chooses the Claude account of the project",
            hint: "ask the user to run `fld account use <name>` in the project folder or to choose the account in the project's Settings",
        }),
    }
}

/// The step that fixes a refusal of the project's logins, `step` itself, such as "select default in Settings → Accounts": only a named human chooses them (see [`can_set_account`]), so anyone else asks a human to take it.
pub fn account_step(starter: &Starter, step: &str) -> String {
    match can_set_account(starter) {
        Ok(()) => step.to_owned(),
        Err(_) => format!("ask a human to {step}"),
    }
}

/// Who starts the task workers of the project, which a named human chooses for the whole project. Standard, the default and the mode of a project that never chose, leaves every task worker to an area lead. Compact lets the main agent also start the task worker of a task whose area has no lead, so a small, isolated task needs no lead of its own; review stays with the review lead and its reviewers, and every other gate stays as it is.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum TeamMode {
    #[default]
    Standard,
    Compact,
}

impl TeamMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            TeamMode::Standard => "standard",
            TeamMode::Compact => "compact",
        }
    }

    pub fn parse(text: &str) -> Option<TeamMode> {
        match text {
            "standard" => Some(TeamMode::Standard),
            "compact" => Some(TeamMode::Compact),
            _ => None,
        }
    }
}

/// The main agent or a named human starts the leads; an area lead starts the task workers of its own area, and in the compact team mode the main agent also starts a task worker; the review lead starts the reviewers. A short-lived worker and a lead of another kind start nothing, and nobody starts the supervised main: fold runs it when the project's setting says so.
pub fn can_start_worker(starter: &Starter, role: Role, mode: TeamMode) -> Result<(), PolicyDenied> {
    match (role, starter) {
        (Role::AreaLead | Role::ReviewLead, Starter::Human | Starter::MainAgent)
        | (Role::TaskWorker, Starter::AreaLead(_))
        | (Role::Reviewer, Starter::ReviewLead) => Ok(()),
        (Role::TaskWorker, Starter::MainAgent) if mode == TeamMode::Compact => Ok(()),
        (Role::AreaLead | Role::ReviewLead, Starter::Unsupervised) => Err(not_the_main_agent(
            "ask the main agent to call start_worker",
        )),
        (Role::AreaLead | Role::ReviewLead, _) => Err(PolicyDenied {
            code: codes::MAIN_AGENT_REQUIRED,
            message: "only the main agent or a human can start a lead",
            hint: "ask the main agent to call start_worker",
        }),
        (Role::TaskWorker, _) => Err(task_worker_start_denied(starter, mode)),
        (Role::Reviewer, _) => Err(PolicyDenied {
            code: codes::WORKER_START_DENIED,
            message: "only the review lead can start a reviewer",
            hint: "ask the review lead to call start_worker",
        }),
        (Role::Main, _) => Err(PolicyDenied {
            code: codes::WORKER_START_DENIED,
            message: "fold starts the supervised main agent itself",
            hint: "set supervised = true under [main] in .fold/config.toml; fold then runs the main agent and starts it for its work",
        }),
    }
}

/// The refusal of a task worker start, with the step of the refused actor: the main agent in the standard team starts the area's lead, or asks the user for the compact team; a human starts the area's lead; every other actor asks the one who starts task workers.
fn task_worker_start_denied(starter: &Starter, mode: TeamMode) -> PolicyDenied {
    let message = match mode {
        TeamMode::Standard => "only an area lead can start a task worker",
        TeamMode::Compact => "only an area lead or the main agent can start a task worker",
    };
    let hint = match (starter, mode) {
        (Starter::MainAgent, _) => {
            "start the lead of the task's area with start_worker and let it start the task worker; for a small, isolated task, ask the user whether to turn on the compact team in Settings → Agents, which lets you start the task worker yourself"
        }
        (Starter::Human, _) => {
            "start the lead of the task's area in Agents, or ask the main agent; the lead starts the task worker"
        }
        (Starter::Unsupervised, _) => {
            "ask the main agent, which starts the lead of the task's area"
        }
        (Starter::ShortLived, _) => "call send_message to ask your lead to start the task worker",
        (Starter::AreaLead(_) | Starter::ReviewLead, TeamMode::Standard) => {
            "call send_message to ask the lead of the task's area to call start_worker"
        }
        (Starter::AreaLead(_) | Starter::ReviewLead, TeamMode::Compact) => {
            "call send_message to ask the lead of the task's area, or the main agent when the area has no lead, to call start_worker"
        }
        (Starter::System, _) => "a lead or the main agent starts the task worker",
    };
    PolicyDenied {
        code: codes::WORKER_START_DENIED,
        message,
        hint,
    }
}

/// The agent that started a task worker coordinates its work, as the main agent does in the compact team, so its approval or rejection of that worker's proposal would be no independent look: it comments or asks for changes, and a reviewer or a human decides. `started_it` is whether the acting agent started the author's task worker.
pub fn can_decide_started_work(verdict: Verdict, started_it: bool) -> Result<(), PolicyDenied> {
    match verdict {
        Verdict::Approve | Verdict::Reject if started_it => Err(PolicyDenied {
            code: codes::AUTHOR_CANNOT_REVIEW,
            message: "the agent that started the author's task worker cannot approve or reject its proposal",
            hint: "call send_message to the review lead so a reviewer reviews it, or ask a human to decide it; comment and request_changes stay open to you",
        }),
        _ => Ok(()),
    }
}

/// A review claim lets its holder fix and decide the proposal, and a proposal has one claim at a time, so the agent that started the author's task worker never claims its review: it could not decide it ([`can_decide_started_work`]), and its claim would keep the review lead from giving the proposal to a reviewer. `started_it` is whether the acting agent started the author's task worker.
pub fn can_claim_started_work(started_it: bool) -> Result<(), PolicyDenied> {
    if started_it {
        return Err(PolicyDenied {
            code: codes::AUTHOR_CANNOT_REVIEW,
            message: "the agent that started the author's task worker cannot claim the review of its proposal",
            hint: "call send_message to the review lead so it gives the proposal to a reviewer; comment and request_changes with submit_review stay open to you",
        });
    }
    Ok(())
}

/// The team mode decides who starts the task workers of the whole project, so only a named human chooses it; the main agent asks the user, and every other agent asks through the main agent.
pub fn can_set_team_mode(starter: &Starter) -> Result<(), PolicyDenied> {
    let hint = match starter {
        Starter::Human => return Ok(()),
        Starter::MainAgent | Starter::Unsupervised => {
            "ask the user to choose the team mode in Settings → Agents"
        }
        Starter::AreaLead(_) | Starter::ReviewLead => {
            "call send_message to the main agent with the reason; the user chooses the team mode in Settings → Agents"
        }
        Starter::ShortLived => THROUGH_YOUR_LEAD,
        Starter::System => "a person chooses the team mode in Settings → Agents",
    };
    Err(PolicyDenied {
        code: codes::HUMAN_REQUIRED,
        message: "only a human chooses the team mode of the project",
        hint,
    })
}

/// Whoever may start a worker may stop it: the main agent, a named human or the daemon stops any worker, an area lead the task workers of its area, the review lead the reviewers. `area` is the target worker's area.
pub fn can_stop_worker(
    starter: &Starter,
    role: Role,
    area: Option<&AreaName>,
) -> Result<(), PolicyDenied> {
    let allowed = match starter {
        Starter::Human | Starter::MainAgent | Starter::System => true,
        Starter::AreaLead(own) => role == Role::TaskWorker && area == Some(own),
        Starter::ReviewLead => role == Role::Reviewer,
        Starter::Unsupervised | Starter::ShortLived => false,
    };
    if allowed {
        Ok(())
    } else {
        Err(PolicyDenied {
            code: codes::WORKER_STOP_DENIED,
            message: "only the worker's starter, the main agent or a human can stop it",
            hint: "call list_workers to see who leads the worker",
        })
    }
}

/// A goal describes the outcome for the whole project. An area lead's right to split work does not extend to drafting or revising that outcome.
pub fn can_draft_goal(starter: &Starter) -> Result<(), PolicyDenied> {
    let hint = match starter {
        Starter::Human | Starter::MainAgent => return Ok(()),
        Starter::Unsupervised => {
            return Err(not_the_main_agent("ask the main agent to call draft_goal"));
        }
        Starter::ShortLived => THROUGH_YOUR_LEAD,
        Starter::AreaLead(_) | Starter::ReviewLead => {
            "call send_message to ask the main agent to call draft_goal"
        }
        Starter::System => "a person drafts the goal in Goals or through the main agent",
    };
    Err(PolicyDenied {
        code: codes::MAIN_AGENT_REQUIRED,
        message: "only a human or the main agent can draft or revise a goal",
        hint,
    })
}

/// Asking for review is not an approval, even when a human submits the draft.
pub fn can_submit_goal(starter: &Starter) -> Result<(), PolicyDenied> {
    let hint = match starter {
        Starter::Human | Starter::MainAgent => return Ok(()),
        Starter::Unsupervised => {
            return Err(not_the_main_agent("ask the main agent to call submit_goal"));
        }
        Starter::ShortLived => THROUGH_YOUR_LEAD,
        Starter::AreaLead(_) | Starter::ReviewLead => {
            "call send_message to ask the main agent to call submit_goal"
        }
        Starter::System => "a person submits the goal in Goals or through the main agent",
    };
    Err(PolicyDenied {
        code: codes::MAIN_AGENT_REQUIRED,
        message: "only a human or the main agent can submit a goal for review",
        hint,
    })
}

/// An automated result needs an explicit association. Recommending a result in a message
/// does not make the sender an approver of the criterion.
pub fn can_link_goal_evidence(
    starter: &Starter,
    human_criterion: bool,
) -> Result<(), PolicyDenied> {
    let hint = match starter {
        Starter::Human => return Ok(()),
        Starter::MainAgent if !human_criterion => return Ok(()),
        Starter::MainAgent => {
            return Err(PolicyDenied {
                code: codes::HUMAN_REQUIRED,
                message: "only a signed-in human can attest to a human criterion",
                hint: "ask a person to inspect the criterion in Goals and record their decision",
            });
        }
        Starter::Unsupervised => {
            return Err(not_the_main_agent(
                "ask main to review the evidence with get_goal_progress",
            ));
        }
        Starter::ShortLived => THROUGH_YOUR_LEAD,
        Starter::AreaLead(_) | Starter::ReviewLead => {
            "use send_message to recommend the result to main for review"
        }
        Starter::System => "a person or main must link the result to a criterion",
    };
    Err(PolicyDenied {
        code: codes::MAIN_AGENT_REQUIRED,
        message: "only a human or main can link evidence to a goal",
        hint,
    })
}

pub fn can_decide_goal(starter: &Starter) -> Result<(), PolicyDenied> {
    match starter {
        Starter::Human => Ok(()),
        _ => Err(PolicyDenied {
            code: codes::HUMAN_REQUIRED,
            message: "only a human can approve or return a goal",
            hint: "a person reviews the submitted version in Goals and approves or returns it",
        }),
    }
}

/// An area lead may split existing work, but cannot prepare new scope as the main agent.
pub fn can_prepare_plan(starter: &Starter) -> Result<(), PolicyDenied> {
    let hint = match starter {
        Starter::MainAgent => return Ok(()),
        Starter::Unsupervised => {
            return Err(not_the_main_agent(
                "ask the main agent to prepare or inspect the plan",
            ));
        }
        Starter::AreaLead(_) | Starter::ReviewLead => {
            "call send_message to ask the main agent to prepare or inspect the plan"
        }
        Starter::ShortLived => THROUGH_YOUR_LEAD,
        Starter::Human => "ask the main agent to prepare the plan, then review that version",
        Starter::System => "the main agent prepares the plan for a person to review",
    };
    Err(PolicyDenied {
        code: codes::MAIN_AGENT_REQUIRED,
        message: "only the main agent can act as the author of a plan candidate",
        hint,
    })
}

pub fn can_decide_plan(starter: &Starter) -> Result<(), PolicyDenied> {
    let hint = match starter {
        Starter::Human => return Ok(()),
        Starter::MainAgent => {
            "ask a person to review this exact plan version and approve it or request changes"
        }
        Starter::Unsupervised => "ask the main agent to present the plan to a person for review",
        Starter::AreaLead(_) | Starter::ReviewLead => {
            "call send_message to ask the main agent to present the plan to a person for review"
        }
        Starter::ShortLived => THROUGH_YOUR_LEAD,
        Starter::System => "a person reviews the plan and approves it or requests changes",
    };
    Err(PolicyDenied {
        code: codes::HUMAN_REQUIRED,
        message: "only a human can decide a submitted plan",
        hint,
    })
}

/// The main agent or a human publishes a whole plan; an area lead can split only the tasks and parents of its own area.
pub fn can_publish_task_plan(
    starter: &Starter,
    task_areas: &[AreaName],
) -> Result<(), PolicyDenied> {
    match starter {
        Starter::Human | Starter::MainAgent => Ok(()),
        Starter::AreaLead(own) if task_areas.contains(own) => Ok(()),
        Starter::AreaLead(_) => Err(PolicyDenied {
            code: codes::TASK_OUTSIDE_AREA,
            message: "an area lead publishes tasks and parent links only in its own area",
            hint: "give each new task your area's label and choose parents of that area, then call create_task_plan",
        }),
        Starter::Unsupervised => Err(not_the_main_agent(
            "ask the main agent to call create_task_plan",
        )),
        _ => Err(PolicyDenied {
            code: codes::MAIN_AGENT_REQUIRED,
            message: "only the main agent, a human or an area lead can publish a task plan",
            hint: "ask the main agent or the area's lead to call create_task_plan",
        }),
    }
}

/// A worker that starts again in a new session forgets what its old session knew, so only a named human, the main agent and the lead that started the worker (`started_it`) ask for it. The main agent restarts a worker of any role, a stalled one on fold's notice and any other on the user's word; an area lead restarts the task workers it started, which are the workers fold tells it of when they stall, and the review lead the reviewers it started.
pub fn can_restart_worker(starter: &Starter, started_it: bool) -> Result<(), PolicyDenied> {
    match starter {
        Starter::Human | Starter::MainAgent => Ok(()),
        Starter::AreaLead(_) | Starter::ReviewLead if started_it => Ok(()),
        Starter::Unsupervised => Err(not_the_main_agent(
            "ask the main agent to call restart_worker",
        )),
        _ => Err(PolicyDenied {
            code: codes::MAIN_AGENT_REQUIRED,
            message: "only the main agent, a human or the lead that started the worker can start it again in a new session",
            hint: "ask the user; the main agent calls restart_worker",
        }),
    }
}

/// A worker that stopped at a spend limit continues in its own session only once a person has raised the limit or seen its period end, which no agent can know, so only a named human continues it. Every other actor tells a person, who continues it in Needs you or with `fld worker continue`.
pub fn can_continue_worker(starter: &Starter) -> Result<(), PolicyDenied> {
    let hint = match starter {
        Starter::Human => return Ok(()),
        Starter::MainAgent | Starter::Unsupervised => {
            "tell the user that the worker stopped at a spend limit; the user raises the limit, then continues it in Needs you or with fld worker continue"
        }
        Starter::AreaLead(_) | Starter::ReviewLead => {
            "call send_message to the main agent with the worker's name; a person raises the limit and continues the worker"
        }
        Starter::ShortLived => THROUGH_YOUR_LEAD,
        Starter::System => "a person raises the limit, then continues the worker in Needs you",
    };
    Err(PolicyDenied {
        code: codes::HUMAN_REQUIRED,
        message: "only a human continues a worker that stopped at a spend limit",
        hint,
    })
}

/// A task without a proposal is done when a lead check or a person says so, so whoever plans the work decides at creation that it needs no proposal, for a `no_proposal` task and a `human` task alike: the main agent, a named human, or the lead of an area whose label the task carries. `task_areas` are the areas whose label the task carries.
pub fn can_choose_no_proposal(
    starter: &Starter,
    task_areas: &[AreaName],
) -> Result<(), PolicyDenied> {
    match starter {
        Starter::Human | Starter::MainAgent => Ok(()),
        Starter::AreaLead(own) if task_areas.contains(own) => Ok(()),
        Starter::Unsupervised => Err(not_the_main_agent(
            "create the task with the default kind, or ask the main agent",
        )),
        _ => Err(PolicyDenied {
            code: codes::TASK_KIND_DENIED,
            message: "only the main agent, a human or the lead of the task's area creates a task without a proposal",
            hint: "create the task with the default kind, or give it your area's label",
        }),
    }
}

/// The lead check of a task without a proposal stands in for the review of a proposal, so neither the task worker that did the work nor a review agent makes it: the main agent, a named human or the lead of an area whose label the task carries completes the task or sends it back. `task_areas` are the areas whose label the task carries.
pub fn can_check_task(starter: &Starter, task_areas: &[AreaName]) -> Result<(), PolicyDenied> {
    match starter {
        Starter::Human | Starter::MainAgent => Ok(()),
        Starter::AreaLead(own) if task_areas.contains(own) => Ok(()),
        Starter::Unsupervised => Err(not_the_main_agent(
            "ask the main agent or the lead of the task's area to check the task",
        )),
        _ => Err(PolicyDenied {
            code: codes::TASK_CHECK_DENIED,
            message: "only the lead of the task's area, the main agent or a human completes or sends back a task without a proposal",
            hint: "ask the lead of the task's area; get_task shows the task's labels",
        }),
    }
}

/// A check run holds a machine-wide permit and its commands write into a workspace, so whoever asked for it, or plans its task, stops it: the worker that asked for the run (`own_run`), the lead of an area whose label the task carries, the main agent or a named human. `task_areas` are the areas whose label the run's task carries.
pub fn can_cancel_check_run(
    starter: &Starter,
    own_run: bool,
    task_areas: &[AreaName],
) -> Result<(), PolicyDenied> {
    match starter {
        Starter::Human | Starter::MainAgent => Ok(()),
        _ if own_run => Ok(()),
        Starter::AreaLead(own) if task_areas.contains(own) => Ok(()),
        _ => Err(PolicyDenied {
            code: codes::CHECK_CANCEL_DENIED,
            message: "only the worker that asked for the run, the lead of its task's area, the main agent or a human cancels a check run",
            hint: "call get_check_run to see the run's task, and ask the lead of its area",
        }),
    }
}

/// A hold keeps every agent off a task until a person says the work can start, so whoever plans the work sets it or changes its reason: a named human, the main agent, or the lead of an area whose label the task carries. `task_areas` are the areas whose label the task carries.
pub fn can_set_hold(starter: &Starter, task_areas: &[AreaName]) -> Result<(), PolicyDenied> {
    match starter {
        Starter::Human | Starter::MainAgent => Ok(()),
        Starter::AreaLead(own) if task_areas.contains(own) => Ok(()),
        Starter::Unsupervised => Err(not_the_main_agent(
            "ask the main agent or the lead of the task's area to call set_hold",
        )),
        _ => Err(PolicyDenied {
            code: codes::TASK_HOLD_DENIED,
            message: "only a human, the main agent or the lead of the task's area puts a task on hold",
            hint: "ask the lead of the task's area or the main agent to call set_hold",
        }),
    }
}

/// Only a person knows that the reason of a hold is settled, so a named human clears it, or the main agent, the user's own session, once the user says so.
pub fn can_clear_hold(starter: &Starter) -> Result<(), PolicyDenied> {
    match starter {
        Starter::Human | Starter::MainAgent => Ok(()),
        Starter::Unsupervised => Err(not_the_main_agent(
            "ask the user to take the task off hold in the web interface",
        )),
        _ => Err(PolicyDenied {
            code: codes::MAIN_AGENT_REQUIRED,
            message: "only a human or the main agent takes a task off hold",
            hint: "call send_message to ask a human to take the task off hold",
        }),
    }
}

/// A person does the work of a human task outside fold, so a named human marks it Done, or the main agent once the user says the work is done.
pub fn can_complete_human_task(starter: &Starter) -> Result<(), PolicyDenied> {
    match starter {
        Starter::Human | Starter::MainAgent => Ok(()),
        Starter::Unsupervised => Err(not_the_main_agent(
            "ask the user to mark the task Done in the web interface",
        )),
        _ => Err(PolicyDenied {
            code: codes::MAIN_AGENT_REQUIRED,
            message: "only a human or the main agent marks a human task Done",
            hint: "call send_message to ask a human to mark the task Done",
        }),
    }
}

/// A flow test runs the whole user flow of a feature on the local preview stack, which the main agent manages for the user, so the main agent or a named human records its result. A lead that tested the flow sends the result to the main agent; a task worker or a reviewer sends it to its lead, because it never messages the main agent.
pub fn can_record_flow_test(starter: &Starter) -> Result<(), PolicyDenied> {
    match starter {
        Starter::Human | Starter::MainAgent => Ok(()),
        Starter::Unsupervised => Err(not_the_main_agent(
            "ask the main agent to call record_flow_test",
        )),
        Starter::ShortLived => Err(PolicyDenied {
            code: codes::MAIN_AGENT_REQUIRED,
            message: "only the main agent or a human records a flow test",
            hint: "call send_message to give the test result to your area lead, or to the review lead if you are a reviewer",
        }),
        _ => Err(PolicyDenied {
            code: codes::MAIN_AGENT_REQUIRED,
            message: "only the main agent or a human records a flow test",
            hint: "call send_message to give the main agent the test result; the main agent calls record_flow_test",
        }),
    }
}

/// The feature mark makes a parent wait for a flow test before it is Done, so taking it off skips that gate: only the main agent or a named human takes it off (`on` false). Putting it on is part of planning the work, so the main agent, a named human or the lead of an area whose label the task carries puts it on (`on` true). `task_areas` are the areas whose label the task carries. The hint names the step of the refused actor.
pub fn can_change_feature_mark(
    starter: &Starter,
    on: bool,
    task_areas: &[AreaName],
) -> Result<(), PolicyDenied> {
    match starter {
        Starter::Human | Starter::MainAgent => return Ok(()),
        Starter::AreaLead(own) if on && task_areas.contains(own) => return Ok(()),
        _ => {}
    }
    let (message, hint) = match (starter, on) {
        (Starter::Unsupervised, true) => {
            return Err(not_the_main_agent(
                "ask the main agent to mark the task as a feature parent",
            ));
        }
        (Starter::Unsupervised, false) => {
            return Err(not_the_main_agent(
                "ask the main agent to take the feature mark off the task",
            ));
        }
        (Starter::ShortLived, _) => (
            "only the main agent, a human or the lead of the task's area changes the feature mark",
            THROUGH_YOUR_LEAD,
        ),
        (Starter::AreaLead(_), true) => (
            "only the main agent, a human or the lead of the task's area marks a task as a feature parent",
            "give the task your area's label, or call send_message to ask the main agent",
        ),
        (_, true) => (
            "only the main agent, a human or the lead of the task's area marks a task as a feature parent",
            "call send_message to ask the main agent or the lead of the task's area",
        ),
        (_, false) => (
            "only the main agent or a human takes the feature mark off a task",
            "call send_message to ask the main agent to take the mark off",
        ),
    };
    Err(PolicyDenied {
        code: codes::MAIN_AGENT_REQUIRED,
        message,
        hint,
    })
}

/// A reopen reverses a completion that a person or an integration made: a human task a person marked Done by mistake, or a code task whose integrated work has a defect. It makes the task open again, so its dependents wait for it again. It undoes a settled result, so a human reopens the task, or the main agent when the call carries the user's own words for it. The hint of a refusal names the step of the refused actor: a lead or a worker asks a human, a session without a role asks the user, and the system has no step of its own.
pub fn can_reopen_task(starter: &Starter, words: Option<&UserWords>) -> Result<(), PolicyDenied> {
    let hint = match starter {
        Starter::Unsupervised => "ask the user to reopen the task in the web interface",
        Starter::System => {
            "a person reopens the task in the web interface or through the main agent"
        }
        _ => "call send_message with asks_human to ask a human to reopen the task",
    };
    human_or_main_with_words(
        starter,
        words,
        PolicyDenied {
            code: codes::MAIN_AGENT_REQUIRED,
            message: "only a human, or the main agent with the user's words, reopens a Done task",
            hint,
        },
    )
}

/// Sending a task back to To-do releases its implementation claim and marks its task workspace for abandon without a turn of the worker that holds it. The claim's lease and a paused project do not stop it, so it is the user's correction alone: a human does it, or the main agent when the call carries the user's own words for it.
pub fn can_return_task_to_todo(
    starter: &Starter,
    words: Option<&UserWords>,
) -> Result<(), PolicyDenied> {
    human_or_main_with_words(
        starter,
        words,
        PolicyDenied {
            code: codes::MAIN_AGENT_REQUIRED,
            message: "only a human, or the main agent with the user's words, sends a claimed task back to To-do",
            hint: "call send_message to the task's area lead, which releases the claim with its worker",
        },
    )
}

/// A direct change reaches main without a task, a proposal or a review: the user's word in the conversation is its approval. Only the main agent talks with the user, so it alone opens the main workspace and submits a direct change. A lead, a worker and the daemon are refused, and so is a human, who changes the files of the project folder and records them with `fld record`.
pub fn can_change_main_directly(starter: &Starter) -> Result<(), PolicyDenied> {
    match starter {
        Starter::MainAgent => Ok(()),
        Starter::Unsupervised => Err(not_the_main_agent(
            "plan the change as a task, or ask the user to make it through the main agent",
        )),
        Starter::Human => Err(PolicyDenied {
            code: codes::MAIN_AGENT_REQUIRED,
            message: "only the main agent makes a direct change to main",
            hint: "change the files in the project folder and run `fld record`, or ask the main agent",
        }),
        _ => Err(PolicyDenied {
            code: codes::MAIN_AGENT_REQUIRED,
            message: "only the main agent makes a direct change to main",
            hint: "record the work in a task workspace and open a proposal",
        }),
    }
}

/// A copy of main is a throwaway folder outside the project in which the main agent's flow-test subagent runs the `[preview]` commands, so the main agent, which runs the flow test for the user, alone makes and removes one. Every other actor asks the main agent; a task worker or a reviewer asks through its lead, because it never messages the main agent.
pub fn can_make_main_copy(starter: &Starter) -> Result<(), PolicyDenied> {
    const MESSAGE: &str = "only the main agent makes or removes a copy of main";
    match starter {
        Starter::MainAgent => Ok(()),
        Starter::Unsupervised => Err(not_the_main_agent(ASK_FOR_MAIN_COPIES)),
        Starter::ShortLived => Err(PolicyDenied {
            code: codes::MAIN_AGENT_REQUIRED,
            message: MESSAGE,
            hint: THROUGH_YOUR_LEAD,
        }),
        Starter::Human | Starter::AreaLead(_) | Starter::ReviewLead | Starter::System => {
            Err(PolicyDenied {
                code: codes::MAIN_AGENT_REQUIRED,
                message: MESSAGE,
                hint: ASK_FOR_MAIN_COPIES,
            })
        }
    }
}

/// fold's check directory holds the ignored files that the integration checks of every proposal share, such as installed dependencies, so only a named human or the main agent, which asks the human, removes them. A worker that removed them could change the result of another proposal's integration.
pub fn can_clean_check_dir(starter: &Starter) -> Result<(), PolicyDenied> {
    match starter {
        Starter::Human | Starter::MainAgent => Ok(()),
        Starter::Unsupervised
        | Starter::AreaLead(_)
        | Starter::ReviewLead
        | Starter::ShortLived
        | Starter::System => Err(PolicyDenied {
            code: codes::MAIN_AGENT_REQUIRED,
            message: "only the main agent or a human removes the ignored files of fold's check directory",
            hint: "ask the main agent, which asks the user",
        }),
    }
}

/// The step of a task worker or a reviewer for a call only the main agent makes: it never messages the main agent, so its lead passes the request on.
pub(super) const THROUGH_YOUR_LEAD: &str = "call send_message to ask your area lead, or the review lead if you are a reviewer, to pass the request to the main agent";

const ASK_FOR_MAIN_COPIES: &str = "ask the main agent, which makes and removes the copies of main";

/// An agent that fold does not supervise leaves the plan of the whole project to the main agent, which `fld claude` starts, whether or not it runs now. `hint` names the call the main agent makes instead.
fn not_the_main_agent(hint: &'static str) -> PolicyDenied {
    PolicyDenied {
        code: codes::ORCHESTRATOR_REQUIRED,
        message: "only the main agent, the agent with the main tag, can do this",
        hint,
    }
}

/// A lead, the supervised main and the interactive main agent store a hand-off note, which the next session of the same agent reads. A short-lived worker stops when its work is done, so it has no next session.
pub fn can_write_handoff(starter: &Starter) -> Result<(), PolicyDenied> {
    match starter {
        Starter::AreaLead(_) | Starter::ReviewLead | Starter::MainAgent => Ok(()),
        Starter::ShortLived => Err(PolicyDenied {
            code: codes::HANDOFF_DENIED,
            message: "a task worker or a reviewer writes no hand-off note",
            hint: "keep working; fold stops a short-lived worker when its work is done, so put what the next worker needs in the task or a message",
        }),
        Starter::Human | Starter::Unsupervised | Starter::System => Err(PolicyDenied {
            code: codes::HANDOFF_DENIED,
            message: "only an area lead, the review lead or the main agent writes a hand-off note",
            hint: "ask the main agent or a lead to write it with write_handoff",
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::actor::AgentActor;
    use crate::agents::{HumanName, WorkerName};

    #[test]
    fn only_a_human_continues_a_capped_worker_and_each_other_actor_gets_its_own_step() {
        assert!(can_continue_worker(&Starter::Human).is_ok());
        for (starter, step) in [
            (Starter::MainAgent, "tell the user"),
            (Starter::Unsupervised, "tell the user"),
            (
                Starter::AreaLead(AreaName::parse("web").unwrap()),
                "send_message to the main agent",
            ),
            (Starter::ReviewLead, "send_message to the main agent"),
            (Starter::ShortLived, "your area lead"),
            (Starter::System, "a person raises the limit"),
        ] {
            let denied = can_continue_worker(&starter).unwrap_err();
            assert_eq!(denied.code(), codes::HUMAN_REQUIRED, "{starter:?}");
            assert!(
                denied.hint().contains(step),
                "{starter:?}: {}",
                denied.hint()
            );
        }
    }

    fn agent(worker: &str) -> Actor {
        let worker = WorkerName::parse(worker).unwrap();
        Actor::Agent(AgentActor {
            agent: worker.agent(),
            worker,
            tags: Vec::new(),
        })
    }

    fn area(name: &str) -> AreaName {
        AreaName::parse(name).unwrap()
    }

    #[test]
    fn only_a_human_takes_a_login_step_and_everyone_else_asks_one() {
        let step = "select default in Settings → Accounts";
        assert_eq!(account_step(&Starter::Human, step), step);
        for starter in [
            Starter::MainAgent,
            Starter::Unsupervised,
            Starter::AreaLead(area("web")),
            Starter::ReviewLead,
            Starter::ShortLived,
            Starter::System,
        ] {
            assert_eq!(
                account_step(&starter, step),
                format!("ask a human to {step}")
            );
        }
    }

    #[test]
    fn only_a_human_or_the_main_agent_drafts_a_goal() {
        for starter in [Starter::Human, Starter::MainAgent] {
            assert_eq!(can_draft_goal(&starter), Ok(()));
        }
        let denied = can_draft_goal(&Starter::Unsupervised).unwrap_err();
        assert_eq!(denied.code(), codes::ORCHESTRATOR_REQUIRED);
        assert!(
            denied
                .hint()
                .contains("ask the main agent to call draft_goal")
        );
        for starter in [Starter::AreaLead(area("web")), Starter::ReviewLead] {
            let denied = can_draft_goal(&starter).unwrap_err();
            assert_eq!(denied.code(), codes::MAIN_AGENT_REQUIRED);
            assert!(denied.hint().contains("send_message"));
            assert!(denied.hint().contains("main agent to call draft_goal"));
        }
        let denied = can_draft_goal(&Starter::ShortLived).unwrap_err();
        assert_eq!(denied.code(), codes::MAIN_AGENT_REQUIRED);
        assert!(denied.hint().contains("send_message"));
        assert!(denied.hint().contains("your area lead"));
        assert!(denied.hint().contains("review lead"));
        let denied = can_draft_goal(&Starter::System).unwrap_err();
        assert_eq!(denied.code(), codes::MAIN_AGENT_REQUIRED);
        assert!(denied.hint().contains("a person"));
    }

    #[test]
    fn evidence_recommendations_never_certify_a_criterion() {
        for human in [true, false] {
            assert_eq!(can_link_goal_evidence(&Starter::Human, human), Ok(()));
            for (starter, hint) in [
                (Starter::ShortLived, "your area lead"),
                (Starter::ReviewLead, "send_message"),
                (Starter::AreaLead(area("web")), "send_message"),
                (Starter::Unsupervised, "get_goal_progress"),
                (Starter::System, "a person"),
            ] {
                assert!(
                    can_link_goal_evidence(&starter, human)
                        .unwrap_err()
                        .hint()
                        .contains(hint)
                );
            }
        }
        assert_eq!(can_link_goal_evidence(&Starter::MainAgent, false), Ok(()));
        let denied = can_link_goal_evidence(&Starter::MainAgent, true).unwrap_err();
        assert_eq!(denied.code(), codes::HUMAN_REQUIRED);
        assert!(denied.hint().contains("Goals"));
    }

    #[test]
    fn main_can_submit_but_only_a_person_decides_a_goal() {
        assert_eq!(can_submit_goal(&Starter::Human), Ok(()));
        assert_eq!(can_submit_goal(&Starter::MainAgent), Ok(()));
        assert_eq!(can_decide_goal(&Starter::Human), Ok(()));
        for (starter, code, hint) in [
            (
                Starter::Unsupervised,
                codes::ORCHESTRATOR_REQUIRED,
                "submit_goal",
            ),
            (
                Starter::AreaLead(area("web")),
                codes::MAIN_AGENT_REQUIRED,
                "submit_goal",
            ),
            (
                Starter::ReviewLead,
                codes::MAIN_AGENT_REQUIRED,
                "submit_goal",
            ),
            (
                Starter::ShortLived,
                codes::MAIN_AGENT_REQUIRED,
                "your area lead",
            ),
            (Starter::System, codes::MAIN_AGENT_REQUIRED, "a person"),
        ] {
            let denied = can_submit_goal(&starter).unwrap_err();
            assert_eq!(denied.code(), code);
            assert!(denied.hint().contains(hint));
            assert_eq!(
                can_decide_goal(&starter).unwrap_err().code(),
                codes::HUMAN_REQUIRED
            );
        }
        assert_eq!(
            can_decide_goal(&Starter::MainAgent).unwrap_err().code(),
            codes::HUMAN_REQUIRED
        );
    }

    #[test]
    fn preparing_a_plan_never_gives_its_author_the_decision() {
        assert_eq!(can_prepare_plan(&Starter::MainAgent), Ok(()));
        assert_eq!(can_decide_plan(&Starter::Human), Ok(()));
        let denied = can_prepare_plan(&Starter::Human).unwrap_err();
        assert_eq!(denied.code(), codes::MAIN_AGENT_REQUIRED);
        assert!(denied.hint().contains("ask the main agent"));
        let denied = can_decide_plan(&Starter::MainAgent).unwrap_err();
        assert_eq!(denied.code(), codes::HUMAN_REQUIRED);
        assert!(denied.hint().contains("ask a person"));
        for (starter, code, hint) in [
            (
                Starter::Unsupervised,
                codes::ORCHESTRATOR_REQUIRED,
                "ask the main agent",
            ),
            (
                Starter::AreaLead(area("web")),
                codes::MAIN_AGENT_REQUIRED,
                "send_message",
            ),
            (
                Starter::ReviewLead,
                codes::MAIN_AGENT_REQUIRED,
                "send_message",
            ),
            (
                Starter::ShortLived,
                codes::MAIN_AGENT_REQUIRED,
                "your area lead",
            ),
            (Starter::System, codes::MAIN_AGENT_REQUIRED, "a person"),
        ] {
            let denied = can_prepare_plan(&starter).unwrap_err();
            assert_eq!(denied.code(), code);
            assert!(denied.hint().contains(hint));
            let denied = can_decide_plan(&starter).unwrap_err();
            assert_eq!(denied.code(), codes::HUMAN_REQUIRED);
            assert!(denied.hint().contains(hint));
        }
    }

    #[test]
    fn the_runs_worker_its_area_lead_the_main_agent_and_a_human_cancel_a_check_run() {
        let areas = [area("daemon")];
        for (starter, own_run) in [
            (Starter::Human, false),
            (Starter::MainAgent, false),
            (Starter::AreaLead(area("daemon")), false),
            (Starter::ShortLived, true),
            (Starter::Unsupervised, true),
        ] {
            assert!(
                can_cancel_check_run(&starter, own_run, &areas).is_ok(),
                "{starter:?}"
            );
        }
        for starter in [
            Starter::ShortLived,
            Starter::AreaLead(area("web")),
            Starter::ReviewLead,
            Starter::Unsupervised,
            Starter::System,
        ] {
            let refused = can_cancel_check_run(&starter, false, &areas).unwrap_err();
            assert_eq!(refused.code(), codes::CHECK_CANCEL_DENIED, "{starter:?}");
        }
        assert!(can_cancel_check_run(&Starter::AreaLead(area("daemon")), false, &[]).is_err());
    }

    #[test]
    fn only_a_human_and_the_main_agent_clean_the_check_directory() {
        for starter in [Starter::Human, Starter::MainAgent] {
            assert!(can_clean_check_dir(&starter).is_ok(), "{starter:?}");
        }
        for starter in [
            Starter::Unsupervised,
            Starter::AreaLead(area("daemon")),
            Starter::ReviewLead,
            Starter::ShortLived,
            Starter::System,
        ] {
            let refused = can_clean_check_dir(&starter).unwrap_err();
            assert_eq!(refused.code(), codes::MAIN_AGENT_REQUIRED, "{starter:?}");
        }
    }

    #[test]
    fn the_supervised_main_acts_as_the_main_agent_and_nobody_starts_it() {
        assert_eq!(
            Starter::of(&agent("main"), Some((Role::Main, None))),
            Starter::MainAgent
        );
        for starter in [
            Starter::Human,
            Starter::MainAgent,
            Starter::AreaLead(area("web")),
            Starter::ReviewLead,
            Starter::System,
        ] {
            let refused = can_start_worker(&starter, Role::Main, TeamMode::Standard).unwrap_err();
            assert_eq!(refused.code(), codes::WORKER_START_DENIED);
            assert!(refused.hint().contains("[main]"));
        }
        assert!(can_stop_worker(&Starter::Human, Role::Main, None).is_ok());
        assert!(can_stop_worker(&Starter::ReviewLead, Role::Main, None).is_err());
    }

    #[test]
    fn only_a_human_chooses_the_account() {
        assert!(can_set_account(&Starter::Human).is_ok());
        for starter in [
            Starter::MainAgent,
            Starter::Unsupervised,
            Starter::AreaLead(area("web")),
            Starter::ReviewLead,
            Starter::ShortLived,
            Starter::System,
        ] {
            let refused = can_set_account(&starter).unwrap_err();
            assert_eq!(refused.code(), codes::HUMAN_REQUIRED);
            assert!(refused.hint().contains("fld account use"));
        }
    }

    #[test]
    fn publishing_a_plan_requires_the_main_agent_or_the_owning_area_lead() {
        let web = area("web");
        for starter in [
            Starter::Human,
            Starter::MainAgent,
            Starter::AreaLead(web.clone()),
        ] {
            assert!(can_publish_task_plan(&starter, std::slice::from_ref(&web)).is_ok());
        }
        assert_eq!(
            can_publish_task_plan(&Starter::AreaLead(area("api")), &[web])
                .unwrap_err()
                .code(),
            codes::TASK_OUTSIDE_AREA
        );
        assert_eq!(
            can_publish_task_plan(&Starter::Unsupervised, &[])
                .unwrap_err()
                .code(),
            codes::ORCHESTRATOR_REQUIRED
        );
        for starter in [Starter::ReviewLead, Starter::ShortLived, Starter::System] {
            assert_eq!(
                can_publish_task_plan(&starter, &[]).unwrap_err().code(),
                codes::MAIN_AGENT_REQUIRED
            );
        }
    }

    #[test]
    fn a_human_the_main_agent_or_the_lead_that_started_it_restarts_a_worker_in_a_new_session() {
        for starter in [Starter::Human, Starter::MainAgent] {
            assert!(can_restart_worker(&starter, false).is_ok());
            assert!(can_restart_worker(&starter, true).is_ok());
        }
        for lead in [Starter::AreaLead(area("web")), Starter::ReviewLead] {
            assert!(
                can_restart_worker(&lead, true).is_ok(),
                "{lead:?} started it"
            );
            assert_eq!(
                can_restart_worker(&lead, false).unwrap_err().code(),
                codes::MAIN_AGENT_REQUIRED,
                "{lead:?} of another area or another lead's worker"
            );
        }
        assert_eq!(
            can_restart_worker(&Starter::Unsupervised, false)
                .unwrap_err()
                .code(),
            codes::ORCHESTRATOR_REQUIRED
        );
        for starter in [Starter::ShortLived, Starter::System] {
            for started_it in [false, true] {
                assert_eq!(
                    can_restart_worker(&starter, started_it).unwrap_err().code(),
                    codes::MAIN_AGENT_REQUIRED,
                    "a task worker or a reviewer never restarts one"
                );
            }
        }
    }

    #[test]
    fn only_the_main_agent_changes_main_directly() {
        assert!(can_change_main_directly(&Starter::MainAgent).is_ok());
        assert_eq!(
            can_change_main_directly(&Starter::Unsupervised)
                .unwrap_err()
                .code(),
            codes::ORCHESTRATOR_REQUIRED
        );
        let human = can_change_main_directly(&Starter::Human).unwrap_err();
        assert_eq!(human.code(), codes::MAIN_AGENT_REQUIRED);
        assert!(human.hint().contains("fld record"));
        for starter in [
            Starter::AreaLead(area("web")),
            Starter::ReviewLead,
            Starter::ShortLived,
            Starter::System,
        ] {
            let denied = can_change_main_directly(&starter).unwrap_err();
            assert_eq!(denied.code(), codes::MAIN_AGENT_REQUIRED);
            assert!(denied.hint().contains("proposal"));
        }
    }

    fn tagged(worker: &str, tag: &str) -> Actor {
        let Actor::Agent(mut agent) = agent(worker) else {
            unreachable!()
        };
        agent.tags.push(Tag::parse(tag).unwrap());
        Actor::Agent(agent)
    }

    #[test]
    fn the_starter_follows_the_actor_and_its_supervised_role() {
        let human = Actor::human(HumanName::parse("ana").unwrap());
        let of = |actor: &Actor, supervised| Starter::of(actor, supervised);
        assert_eq!(of(&human, None), Starter::Human);
        assert_eq!(of(&Actor::System, None), Starter::System);
        assert_eq!(of(&tagged("main", "main"), None), Starter::MainAgent);
        assert_eq!(
            of(
                &agent("web-lead"),
                Some((Role::AreaLead, Some(area("web"))))
            ),
            Starter::AreaLead(area("web"))
        );
        assert_eq!(
            of(&agent("review-lead"), Some((Role::ReviewLead, None))),
            Starter::ReviewLead
        );
        for role in [Role::TaskWorker, Role::Reviewer] {
            assert_eq!(of(&agent("w"), Some((role, None))), Starter::ShortLived);
        }
        assert_eq!(
            of(&agent("w"), Some((Role::AreaLead, None))),
            Starter::ShortLived
        );
    }

    #[test]
    fn only_the_agent_with_the_main_tag_is_the_main_agent() {
        assert_eq!(
            Starter::of(&tagged("lead", "main"), None),
            Starter::MainAgent
        );
        for untagged in [agent("frontend"), tagged("frontend", "review")] {
            assert_eq!(Starter::of(&untagged, None), Starter::Unsupervised);
        }
        assert_eq!(
            Starter::of(&agent("web-lead"), Some((Role::ReviewLead, None))),
            Starter::ReviewLead
        );
        // A session opened by hand is no main agent even while no agent has the tag, so the main agent's work and the lead check stay closed to it.
        let solo = Starter::of(&agent("solo"), None);
        let areas = [area("web")];
        assert_eq!(
            can_check_task(&solo, &areas).unwrap_err().code(),
            codes::ORCHESTRATOR_REQUIRED
        );
        assert_eq!(
            can_choose_no_proposal(&solo, &areas).unwrap_err().code(),
            codes::ORCHESTRATOR_REQUIRED
        );
        assert_eq!(
            can_update_area(&solo).unwrap_err().code(),
            codes::ORCHESTRATOR_REQUIRED
        );
        let denied = can_define_area(&Starter::Unsupervised).unwrap_err();
        assert_eq!(denied.code(), codes::ORCHESTRATOR_REQUIRED);
        assert!(denied.hint().contains("define_area"));
        let denied = can_set_worker_limits(&Starter::Unsupervised).unwrap_err();
        assert_eq!(denied.code(), codes::ORCHESTRATOR_REQUIRED);
        assert!(denied.hint().contains("set_worker_limits"));
        let denied = can_pause_project(&Starter::Unsupervised).unwrap_err();
        assert_eq!(denied.code(), codes::ORCHESTRATOR_REQUIRED);
        assert!(denied.hint().contains("pause_project"));
        let denied = can_update_area(&Starter::Unsupervised).unwrap_err();
        assert_eq!(denied.code(), codes::ORCHESTRATOR_REQUIRED);
        assert!(denied.hint().contains("update_area"));
        for role in [Role::AreaLead, Role::ReviewLead] {
            let denied =
                can_start_worker(&Starter::Unsupervised, role, TeamMode::Standard).unwrap_err();
            assert_eq!(denied.code(), codes::ORCHESTRATOR_REQUIRED);
            assert!(denied.hint().contains("start_worker"));
        }
        assert_eq!(
            can_start_worker(&Starter::Unsupervised, Role::TaskWorker, TeamMode::Standard)
                .unwrap_err()
                .code(),
            codes::WORKER_START_DENIED
        );
        assert!(can_stop_worker(&Starter::Unsupervised, Role::TaskWorker, None).is_err());
        assert_eq!(
            can_write_handoff(&Starter::Unsupervised)
                .unwrap_err()
                .code(),
            codes::HANDOFF_DENIED
        );
    }

    #[test]
    fn only_the_main_agent_or_a_human_defines_areas_and_starts_leads() {
        for starter in [Starter::Human, Starter::MainAgent] {
            assert!(can_define_area(&starter).is_ok());
            assert!(can_update_area(&starter).is_ok());
            assert!(can_set_worker_limits(&starter).is_ok());
            assert!(can_pause_project(&starter).is_ok());
            assert!(can_start_worker(&starter, Role::AreaLead, TeamMode::Standard).is_ok());
            assert!(can_start_worker(&starter, Role::ReviewLead, TeamMode::Standard).is_ok());
            assert!(can_start_worker(&starter, Role::TaskWorker, TeamMode::Standard).is_err());
        }
        for starter in [
            Starter::AreaLead(area("web")),
            Starter::ReviewLead,
            Starter::ShortLived,
            Starter::System,
        ] {
            assert_eq!(
                can_define_area(&starter).unwrap_err().code(),
                codes::MAIN_AGENT_REQUIRED
            );
            assert_eq!(
                can_update_area(&starter).unwrap_err().code(),
                codes::MAIN_AGENT_REQUIRED
            );
            assert_eq!(
                can_set_worker_limits(&starter).unwrap_err().code(),
                codes::MAIN_AGENT_REQUIRED
            );
            assert_eq!(
                can_pause_project(&starter).unwrap_err().code(),
                codes::MAIN_AGENT_REQUIRED
            );
            assert_eq!(
                can_start_worker(&starter, Role::AreaLead, TeamMode::Standard)
                    .unwrap_err()
                    .code(),
                codes::MAIN_AGENT_REQUIRED
            );
        }
    }

    #[test]
    fn task_workers_come_from_area_leads_and_reviewers_from_the_review_lead() {
        assert!(
            can_start_worker(
                &Starter::AreaLead(area("web")),
                Role::TaskWorker,
                TeamMode::Standard
            )
            .is_ok()
        );
        assert!(can_start_worker(&Starter::ReviewLead, Role::Reviewer, TeamMode::Standard).is_ok());
        for starter in [Starter::ReviewLead, Starter::ShortLived] {
            assert_eq!(
                can_start_worker(&starter, Role::TaskWorker, TeamMode::Standard)
                    .unwrap_err()
                    .code(),
                codes::WORKER_START_DENIED
            );
        }
        assert_eq!(
            can_start_worker(
                &Starter::AreaLead(area("web")),
                Role::Reviewer,
                TeamMode::Standard
            )
            .unwrap_err()
            .code(),
            codes::WORKER_START_DENIED
        );
    }

    #[test]
    fn a_lead_stops_only_its_own_short_lived_workers() {
        let web = area("web");
        let api = area("api");
        let lead = Starter::AreaLead(web.clone());
        assert!(can_stop_worker(&lead, Role::TaskWorker, Some(&web)).is_ok());
        assert!(can_stop_worker(&lead, Role::TaskWorker, Some(&api)).is_err());
        assert!(can_stop_worker(&lead, Role::AreaLead, Some(&web)).is_err());
        assert!(can_stop_worker(&Starter::ReviewLead, Role::Reviewer, None).is_ok());
        assert!(can_stop_worker(&Starter::ReviewLead, Role::TaskWorker, Some(&web)).is_err());
        for starter in [Starter::Human, Starter::MainAgent, Starter::System] {
            assert!(can_stop_worker(&starter, Role::AreaLead, Some(&web)).is_ok());
        }
        assert_eq!(
            can_stop_worker(&Starter::ShortLived, Role::TaskWorker, Some(&web))
                .unwrap_err()
                .code(),
            codes::WORKER_STOP_DENIED
        );
    }

    #[test]
    fn only_the_tasks_area_lead_the_main_agent_or_a_human_checks_a_task() {
        let web = area("web");
        let areas = [web.clone()];
        for starter in [
            Starter::Human,
            Starter::MainAgent,
            Starter::AreaLead(web.clone()),
        ] {
            assert!(can_check_task(&starter, &areas).is_ok());
            assert!(can_choose_no_proposal(&starter, &areas).is_ok());
        }
        for starter in [
            Starter::AreaLead(area("api")),
            Starter::ReviewLead,
            Starter::ShortLived,
            Starter::System,
        ] {
            assert_eq!(
                can_check_task(&starter, &areas).unwrap_err().code(),
                codes::TASK_CHECK_DENIED
            );
            assert_eq!(
                can_choose_no_proposal(&starter, &areas).unwrap_err().code(),
                codes::TASK_KIND_DENIED
            );
        }
        assert!(can_check_task(&Starter::AreaLead(web), &[]).is_err());
        assert_eq!(
            can_check_task(&Starter::Unsupervised, &areas)
                .unwrap_err()
                .code(),
            codes::ORCHESTRATOR_REQUIRED
        );
        assert_eq!(
            can_choose_no_proposal(&Starter::Unsupervised, &areas)
                .unwrap_err()
                .code(),
            codes::ORCHESTRATOR_REQUIRED
        );
    }

    #[test]
    fn a_human_the_main_agent_or_the_tasks_area_lead_sets_a_hold() {
        let web = area("web");
        let areas = [web.clone()];
        for starter in [
            Starter::Human,
            Starter::MainAgent,
            Starter::AreaLead(web.clone()),
        ] {
            assert!(can_set_hold(&starter, &areas).is_ok(), "{starter:?}");
        }
        assert!(can_set_hold(&Starter::Human, &[]).is_ok());
        for starter in [
            Starter::AreaLead(area("api")),
            Starter::ReviewLead,
            Starter::ShortLived,
            Starter::System,
        ] {
            let denied = can_set_hold(&starter, &areas).unwrap_err();
            assert_eq!(denied.code(), codes::TASK_HOLD_DENIED, "{starter:?}");
            assert!(denied.hint().contains("set_hold"));
        }
        assert_eq!(
            can_set_hold(&Starter::Unsupervised, &areas)
                .unwrap_err()
                .code(),
            codes::ORCHESTRATOR_REQUIRED
        );
    }

    #[test]
    fn only_a_human_or_the_main_agent_records_a_flow_test() {
        for starter in [Starter::Human, Starter::MainAgent] {
            assert!(can_record_flow_test(&starter).is_ok(), "{starter:?}");
        }
        for starter in [
            Starter::AreaLead(area("web")),
            Starter::ReviewLead,
            Starter::ShortLived,
            Starter::System,
        ] {
            let denied = can_record_flow_test(&starter).unwrap_err();
            assert_eq!(denied.code(), codes::MAIN_AGENT_REQUIRED, "{starter:?}");
            assert!(denied.hint().contains("send_message"), "{starter:?}");
            assert!(denied.to_string().contains("flow test"), "{starter:?}");
            let to_main = denied.hint().contains("main agent");
            assert_eq!(to_main, starter != Starter::ShortLived, "{starter:?}");
        }
        let worker = can_record_flow_test(&Starter::ShortLived).unwrap_err();
        assert!(worker.hint().contains("lead"));
        let denied = can_record_flow_test(&Starter::Unsupervised).unwrap_err();
        assert_eq!(denied.code(), codes::ORCHESTRATOR_REQUIRED);
        assert!(denied.hint().contains("record_flow_test"));
    }

    #[test]
    fn only_the_main_agent_makes_a_copy_of_main() {
        assert!(can_make_main_copy(&Starter::MainAgent).is_ok());
        let unsupervised = can_make_main_copy(&Starter::Unsupervised).unwrap_err();
        assert_eq!(unsupervised.code(), codes::ORCHESTRATOR_REQUIRED);
        assert_eq!(
            unsupervised.hint(),
            "ask the main agent, which makes and removes the copies of main"
        );
        let worker = can_make_main_copy(&Starter::ShortLived).unwrap_err();
        assert_eq!(worker.code(), codes::MAIN_AGENT_REQUIRED);
        assert!(worker.hint().contains("your area lead"));
        assert!(worker.hint().contains("review lead"));
        for starter in [
            Starter::Human,
            Starter::AreaLead(area("web")),
            Starter::ReviewLead,
            Starter::System,
        ] {
            let denied = can_make_main_copy(&starter).unwrap_err();
            assert_eq!(denied.code(), codes::MAIN_AGENT_REQUIRED, "{starter:?}");
            assert_eq!(
                denied.hint(),
                "ask the main agent, which makes and removes the copies of main",
                "{starter:?}"
            );
            assert!(denied.to_string().contains("copy of main"), "{starter:?}");
        }
    }

    #[test]
    fn the_feature_mark_comes_off_only_by_the_main_agent_or_a_human() {
        let web = [area("web")];
        for starter in [Starter::Human, Starter::MainAgent] {
            assert!(can_change_feature_mark(&starter, false, &web).is_ok());
            assert!(can_change_feature_mark(&starter, true, &[]).is_ok());
        }
        for starter in [
            Starter::AreaLead(area("web")),
            Starter::ReviewLead,
            Starter::ShortLived,
            Starter::System,
        ] {
            let denied = can_change_feature_mark(&starter, false, &web).unwrap_err();
            assert_eq!(denied.code(), codes::MAIN_AGENT_REQUIRED, "{starter:?}");
            assert!(denied.hint().contains("send_message"), "{starter:?}");
        }
        let worker = can_change_feature_mark(&Starter::ShortLived, false, &web).unwrap_err();
        assert!(worker.hint().contains("area lead") && worker.hint().contains("review lead"));
        let lead =
            can_change_feature_mark(&Starter::AreaLead(area("web")), false, &web).unwrap_err();
        assert!(lead.hint().contains("main agent"));
        let loner = can_change_feature_mark(&Starter::Unsupervised, false, &web).unwrap_err();
        assert_eq!(loner.code(), codes::ORCHESTRATOR_REQUIRED);
        assert!(loner.hint().contains("take the feature mark off"));
    }

    #[test]
    fn the_feature_mark_goes_on_by_the_main_agent_a_human_or_the_lead_of_the_tasks_area() {
        let web = [area("web")];
        assert!(can_change_feature_mark(&Starter::AreaLead(area("web")), true, &web).is_ok());
        let other =
            can_change_feature_mark(&Starter::AreaLead(area("api")), true, &web).unwrap_err();
        assert_eq!(other.code(), codes::MAIN_AGENT_REQUIRED);
        assert!(other.hint().contains("your area's label"));
        let nolabel =
            can_change_feature_mark(&Starter::AreaLead(area("web")), true, &[]).unwrap_err();
        assert!(nolabel.hint().contains("your area's label"));
        for starter in [Starter::ReviewLead, Starter::ShortLived, Starter::System] {
            let denied = can_change_feature_mark(&starter, true, &web).unwrap_err();
            assert_eq!(denied.code(), codes::MAIN_AGENT_REQUIRED, "{starter:?}");
            assert!(denied.hint().contains("send_message"), "{starter:?}");
        }
        let review = can_change_feature_mark(&Starter::ReviewLead, true, &web).unwrap_err();
        assert!(review.hint().contains("lead of the task's area"));
        let loner = can_change_feature_mark(&Starter::Unsupervised, true, &web).unwrap_err();
        assert_eq!(loner.code(), codes::ORCHESTRATOR_REQUIRED);
        assert!(loner.hint().contains("mark the task as a feature parent"));
    }

    #[test]
    fn only_a_human_or_the_main_agent_clears_a_hold_or_completes_a_human_task() {
        for starter in [Starter::Human, Starter::MainAgent] {
            assert!(can_clear_hold(&starter).is_ok());
            assert!(can_complete_human_task(&starter).is_ok());
        }
        for starter in [
            Starter::AreaLead(area("web")),
            Starter::ReviewLead,
            Starter::ShortLived,
            Starter::System,
        ] {
            let clear = can_clear_hold(&starter).unwrap_err();
            let complete = can_complete_human_task(&starter).unwrap_err();
            assert_eq!(clear.code(), codes::MAIN_AGENT_REQUIRED, "{starter:?}");
            assert_eq!(complete.code(), codes::MAIN_AGENT_REQUIRED, "{starter:?}");
            assert!(clear.hint().contains("send_message"));
            assert!(complete.to_string().contains("human task"));
        }
        for denied in [
            can_clear_hold(&Starter::Unsupervised).unwrap_err(),
            can_complete_human_task(&Starter::Unsupervised).unwrap_err(),
        ] {
            assert_eq!(denied.code(), codes::ORCHESTRATOR_REQUIRED);
            assert!(denied.hint().contains("web interface"));
        }
    }

    #[test]
    fn a_human_or_the_main_agent_with_the_users_words_reopens_and_returns_to_todo() {
        type Gate = fn(&Starter, Option<&UserWords>) -> Result<(), PolicyDenied>;
        let words = UserWords::parse("T-7 is not done, open it again").unwrap();
        let gates: [(Gate, &str); 2] = [
            (can_reopen_task, "reopens"),
            (can_return_task_to_todo, "back to To-do"),
        ];
        for (gate, action) in gates {
            assert!(gate(&Starter::Human, None).is_ok(), "{action}");
            assert!(gate(&Starter::Human, Some(&words)).is_ok(), "{action}");
            assert!(gate(&Starter::MainAgent, Some(&words)).is_ok(), "{action}");
            let without = gate(&Starter::MainAgent, None).unwrap_err();
            assert_eq!(without.code(), codes::USER_WORDS_REQUIRED, "{action}");
            for starter in [
                Starter::Unsupervised,
                Starter::AreaLead(area("web")),
                Starter::ReviewLead,
                Starter::ShortLived,
                Starter::System,
            ] {
                for words in [None, Some(&words)] {
                    let denied = gate(&starter, words).unwrap_err();
                    assert_eq!(denied.code(), codes::MAIN_AGENT_REQUIRED, "{starter:?}");
                    assert!(denied.to_string().contains(action), "{starter:?}");
                    if action == "back to To-do" {
                        assert!(denied.hint().contains("send_message"));
                    }
                }
            }
        }
    }

    #[test]
    fn a_refused_reopen_names_the_step_of_each_kind_of_actor() {
        let words = UserWords::parse("T-7 is not done, open it again").unwrap();
        for (starter, step) in [
            (Starter::Unsupervised, "web interface"),
            (Starter::AreaLead(area("web")), "asks_human"),
            (Starter::ReviewLead, "asks_human"),
            (Starter::ShortLived, "asks_human"),
            (Starter::System, "through the main agent"),
        ] {
            for words in [None, Some(&words)] {
                let denied = can_reopen_task(&starter, words).unwrap_err();
                assert_eq!(denied.code(), codes::MAIN_AGENT_REQUIRED, "{starter:?}");
                assert!(denied.hint().contains(step), "{starter:?}");
            }
        }
        let without = can_reopen_task(&Starter::MainAgent, None).unwrap_err();
        assert!(without.hint().contains("user_words"));
    }

    #[test]
    fn a_lead_and_the_main_agent_write_a_hand_off_note_and_a_short_lived_worker_does_not() {
        assert!(can_write_handoff(&Starter::AreaLead(area("web"))).is_ok());
        assert!(can_write_handoff(&Starter::ReviewLead).is_ok());
        assert!(can_write_handoff(&Starter::MainAgent).is_ok());
        let short = can_write_handoff(&Starter::ShortLived).unwrap_err();
        assert_eq!(short.code(), codes::HANDOFF_DENIED);
        assert!(short.hint().contains("fold stops a short-lived worker"));
        for starter in [Starter::Human, Starter::Unsupervised, Starter::System] {
            let denied = can_write_handoff(&starter).unwrap_err();
            assert_eq!(denied.code(), codes::HANDOFF_DENIED, "{starter:?}");
            assert!(denied.hint().contains("write_handoff"), "{starter:?}");
            assert_ne!(denied.hint(), short.hint(), "{starter:?}");
        }
    }

    #[test]
    fn only_the_compact_team_lets_the_main_agent_start_a_task_worker() {
        assert!(can_start_worker(&Starter::MainAgent, Role::TaskWorker, TeamMode::Compact).is_ok());
        for mode in [TeamMode::Standard, TeamMode::Compact] {
            assert!(
                can_start_worker(&Starter::AreaLead(area("web")), Role::TaskWorker, mode).is_ok()
            );
            for role in [Role::AreaLead, Role::ReviewLead] {
                assert!(can_start_worker(&Starter::MainAgent, role, mode).is_ok());
            }
            assert!(can_start_worker(&Starter::ReviewLead, Role::Reviewer, mode).is_ok());
            for starter in [
                Starter::MainAgent,
                Starter::Human,
                Starter::AreaLead(area("web")),
            ] {
                assert_eq!(
                    can_start_worker(&starter, Role::Reviewer, mode)
                        .unwrap_err()
                        .code(),
                    codes::WORKER_START_DENIED,
                    "{starter:?} never starts a reviewer, so review stays independent"
                );
            }
        }
        let standard = can_start_worker(&Starter::MainAgent, Role::TaskWorker, TeamMode::Standard)
            .unwrap_err();
        assert_eq!(standard.code(), codes::WORKER_START_DENIED);
        assert!(standard.hint().contains("Settings → Agents"));
        assert!(standard.hint().contains("ask the user"));
    }

    #[test]
    fn a_refused_task_worker_start_names_the_step_of_each_kind_of_actor() {
        for mode in [TeamMode::Standard, TeamMode::Compact] {
            for (starter, step) in [
                (Starter::Human, "in Agents"),
                (Starter::Unsupervised, "ask the main agent"),
                (Starter::ShortLived, "ask your lead"),
                (Starter::ReviewLead, "lead of the task's area"),
                (Starter::System, "a lead or the main agent"),
            ] {
                let denied = can_start_worker(&starter, Role::TaskWorker, mode).unwrap_err();
                assert_eq!(denied.code(), codes::WORKER_START_DENIED, "{starter:?}");
                assert!(
                    denied.hint().contains(step),
                    "{starter:?}: {}",
                    denied.hint()
                );
            }
        }
        let compact = can_start_worker(&Starter::ReviewLead, Role::TaskWorker, TeamMode::Compact)
            .unwrap_err();
        assert!(
            compact
                .hint()
                .contains("main agent when the area has no lead")
        );
        assert!(compact.to_string().contains("or the main agent"));
    }

    #[test]
    fn only_a_human_chooses_the_team_mode_and_each_other_actor_gets_its_own_step() {
        assert!(can_set_team_mode(&Starter::Human).is_ok());
        for (starter, step) in [
            (Starter::MainAgent, "ask the user"),
            (Starter::Unsupervised, "ask the user"),
            (
                Starter::AreaLead(area("web")),
                "send_message to the main agent",
            ),
            (Starter::ReviewLead, "send_message to the main agent"),
            (Starter::ShortLived, "your area lead"),
            (Starter::System, "a person"),
        ] {
            let denied = can_set_team_mode(&starter).unwrap_err();
            assert_eq!(denied.code(), codes::HUMAN_REQUIRED, "{starter:?}");
            assert!(
                denied.hint().contains(step),
                "{starter:?}: {}",
                denied.hint()
            );
        }
    }

    #[test]
    fn the_starter_of_a_task_worker_comments_but_never_decides_its_proposal() {
        for verdict in [Verdict::Approve, Verdict::Reject] {
            let denied = can_decide_started_work(verdict, true).unwrap_err();
            assert_eq!(denied.code(), codes::AUTHOR_CANNOT_REVIEW);
            assert!(denied.hint().contains("review lead"));
            assert!(can_decide_started_work(verdict, false).is_ok());
        }
        for verdict in [Verdict::Comment, Verdict::RequestChanges] {
            assert!(can_decide_started_work(verdict, true).is_ok());
        }
    }

    #[test]
    fn the_starter_of_a_task_worker_leaves_the_review_claim_to_the_review_lead() {
        assert!(can_claim_started_work(false).is_ok());
        let denied = can_claim_started_work(true).unwrap_err();
        assert_eq!(denied.code(), codes::AUTHOR_CANNOT_REVIEW);
        assert!(denied.hint().contains("send_message to the review lead"));
    }

    #[test]
    fn a_team_mode_reads_back_from_its_name() {
        for mode in [TeamMode::Standard, TeamMode::Compact] {
            assert_eq!(TeamMode::parse(mode.as_str()), Some(mode));
        }
        assert_eq!(TeamMode::parse("solo"), None);
        assert_eq!(TeamMode::default(), TeamMode::Standard);
    }
}
