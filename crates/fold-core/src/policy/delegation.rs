use serde_json::json;

use super::{PolicyDenied, Starter, can_prepare_plan};
use crate::error::{FoldError, codes};
use crate::tasks::amendments::{
    CandidateKind, ChangeFacts, DelegationUsage, Escalation, EscalationReason, check_amendment,
    covered,
};
use crate::tasks::delegation::{Delegation, DelegationStanding};

/// How the main agent runs. Personal main is the user's own session, where the user's words in the terminal can approve a plan; supervised main is the worker fold runs, whose plans a person decides unless a delegation covers them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MainMode {
    Personal,
    Supervised,
}

/// How a milestone revision reaches the board.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlanRoute {
    /// Main publishes it under the granted terms.
    Delegated,
    /// It is staged for a person, with each way it goes beyond the terms.
    Human { escalations: Vec<Escalation> },
    /// Personal main publishes it with the user's words for this exact plan.
    Terminal,
}

pub struct RouteInput<'a> {
    pub starter: &'a Starter,
    pub mode: MainMode,
    pub requested_version: u32,
    pub active_version: Option<u32>,
    pub achieved: bool,
    pub standing: DelegationStanding,
    pub terms: Option<&'a Delegation>,
    pub change: &'a ChangeFacts,
    pub usage: &'a DelegationUsage,
    pub terminal_words: bool,
    /// A person paused the goal: a change the delegation covers goes to a person instead of publishing.
    pub goal_paused: bool,
}

/// Chooses the route of a milestone revision, the most restrictive rule first: the actor, then the active goal version, then the rules every route keeps, then the exact approval or the delegation. The plan rules the daemon checks for every publication stay where they are.
///
/// A started target refuses on every route, so supervised main gets `amendment_target_started` and not a staged plan. An adoption takes the same route as an amendment: a granted delegation covers it whatever its terms permit, so main adopts directly under it, and otherwise personal main adopts with the user's words; without them either main stages it for a person. Without a granted delegation, personal main needs the user's words for the exact plan. A paused goal publishes nothing under its delegation: a change the delegation covers escalates with `goal_paused`, so supervised main stages it for a person and personal main needs the user's words.
pub fn plan_route(input: &RouteInput) -> Result<PlanRoute, FoldError> {
    let starter = input.starter;
    can_prepare_plan(starter)?;
    if input.active_version != Some(input.requested_version) {
        return Err(FoldError::new(
            codes::GOAL_NOT_APPROVED,
            "the milestone requires the active approved goal version",
        )
        .with_detail("active_version", json!(input.active_version))
        .with_hint(
            "read the goal's active version with get_goal; wait for a human decision before planning a new version",
        ));
    }
    if input.achieved {
        return Err(FoldError::new(
            codes::MILESTONE_BLOCKED,
            "the approved goal version has already been achieved",
        )
        .with_hint(
            "draft a successor goal version for corrective work after the goal is achieved",
        ));
    }
    if let Some(problem) = check_amendment(input.change).into_iter().next() {
        return Err(with_actor_hint(problem, starter));
    }
    let granted = match (input.standing, input.terms) {
        (DelegationStanding::Granted, Some(terms)) => Some(terms),
        _ => None,
    };
    let mut escalations =
        granted.map_or_else(Vec::new, |terms| covered(terms, input.change, input.usage));
    if granted.is_some() && escalations.is_empty() {
        if !input.goal_paused {
            return Ok(PlanRoute::Delegated);
        }
        escalations.push(Escalation {
            reason: EscalationReason::GoalPaused,
            operation: None,
            task: None,
        });
    }
    match input.mode {
        MainMode::Personal if input.terminal_words => Ok(PlanRoute::Terminal),
        MainMode::Supervised => Ok(PlanRoute::Human { escalations }),
        MainMode::Personal if input.change.kind == CandidateKind::Adoption => {
            Ok(PlanRoute::Human { escalations })
        }
        MainMode::Personal => Err(personal_refusal(input.standing, &escalations)),
    }
}

fn personal_refusal(standing: DelegationStanding, escalations: &[Escalation]) -> FoldError {
    let reasons: Vec<&str> = escalations.iter().map(|e| e.reason.as_str()).collect();
    match standing {
        DelegationStanding::Granted
            if escalations
                .iter()
                .all(|e| e.reason == EscalationReason::RetryLimit) =>
        {
            FoldError::new(
                codes::RETRY_LIMIT_REACHED,
                "the delegation allows no more retries of this failure",
            )
            .with_hint(
                "show the corrective plan to the user; the delegation allows no more retries",
            )
        }
        DelegationStanding::Granted
            if escalations
                .iter()
                .all(|e| e.reason == EscalationReason::GoalPaused) =>
        {
            FoldError::new(
                codes::GOAL_PAUSED,
                "a person paused the goal, so its delegation publishes nothing",
            )
            .with_hint(
                "show the plan to the user and pass their words as approval, or ask the user to resume the goal",
            )
        }
        DelegationStanding::Granted => FoldError::new(
            codes::DELEGATION_EXCEEDED,
            "the change goes beyond the granted delegation",
        )
        .with_detail("escalations", json!(reasons))
        .with_hint(
            "show the plan to the user and pass their words as approval, or ask for a new goal version",
        ),
        DelegationStanding::Revoked
        | DelegationStanding::Expired
        | DelegationStanding::Superseded => FoldError::new(
            codes::DELEGATION_INACTIVE,
            "the delegation of this goal version has ended",
        )
        .with_detail("standing", json!(standing.as_str()))
        .with_hint(
            "the delegation is withdrawn or expired; show the plan to the user and pass their words as approval, or ask for a new goal version with delegation terms",
        ),
        DelegationStanding::None => approval_required()
            .with_hint("give the user's terminal approval for this exact plan"),
        DelegationStanding::Proposed => approval_required().with_hint(
            "give the user's terminal approval for this exact plan, or ask the user to grant the goal's delegation with Grant delegation in Goals or with fld goal delegation grant",
        ),
    }
}

fn approval_required() -> FoldError {
    FoldError::new(codes::INVALID_REQUEST, "the plan needs the user's approval")
        .with_detail("reason", json!("approval_required"))
}

/// Puts the step for this actor on a refusal whose step depends on who acts.
pub fn with_actor_hint(error: FoldError, starter: &Starter) -> FoldError {
    match amendment_hint(starter, error.code()) {
        Some(hint) => error.with_hint(hint),
        None => error,
    }
}

/// The step after an amendment refusal, for the actors that reach it: main prepares a change and a person decides it. A person reaches every other refusal of a staged change only when the work changed after staging, and their step is then always to return it.
pub fn amendment_hint(starter: &Starter, code: &str) -> Option<&'static str> {
    let human = matches!(starter, Starter::Human);
    let main = matches!(starter, Starter::MainAgent);
    match code {
        codes::AMENDMENT_TARGET_STARTED if main => Some(
            "ask the area lead to finish or stop the work; use back_to_todo with the user's words; then prepare again",
        ),
        codes::AMENDMENT_TARGET_STARTED if human => {
            Some("request changes; the target task has started")
        }
        codes::ADOPTION_CONFLICT if main => Some("call get_adoption_preview again"),
        codes::ADOPTION_CONFLICT if human => Some("open a new adoption preview"),
        _ if human => {
            Some("request changes; the milestone's work changed after main staged this change")
        }
        _ => None,
    }
}

/// Only a person grants the delegation of a goal version: the grant is a typed human action, never an agent's.
pub fn can_grant_delegation(starter: &Starter) -> Result<(), PolicyDenied> {
    human_only(
        starter,
        "only a human can grant a delegation",
        "ask a person to grant the delegation with Grant delegation in Goals or with fld goal delegation grant",
    )
}

pub fn can_revoke_delegation(starter: &Starter) -> Result<(), PolicyDenied> {
    human_only(
        starter,
        "only a human can withdraw a delegation",
        "ask a person to withdraw the delegation in Goals or with fld goal",
    )
}

/// Main prepares an adoption; a person decides it.
pub fn can_decide_adoption(starter: &Starter) -> Result<(), PolicyDenied> {
    human_only(
        starter,
        "only a human can decide an adoption",
        "ask a person to decide the adoption in Goals or with fld goal adopt",
    )
}

/// A person or the main agent moves a task between milestones; a lead or a worker asks main, and main's own authority for the move is [`transfer_route`].
pub fn can_transfer_task(starter: &Starter) -> Result<(), PolicyDenied> {
    if *starter == Starter::MainAgent {
        return Ok(());
    }
    human_only(
        starter,
        "only a person or the main agent moves a task to another milestone",
        "",
    )
}

/// How a move of a task between milestones is authorized, as stored with the move.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransferRoute {
    /// A person moves it on their own authority.
    Human,
    /// Personal main moves it with the user's words for this move.
    Terminal,
    /// Main moves it under the granted delegation of the goal it joins.
    Delegated,
}

/// What decides whether main moves a task itself, read in the write that records the move.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TransferInput {
    pub mode: MainMode,
    /// The goal the task joins, and the goal it leaves, each have a granted delegation of their active version that is neither withdrawn nor expired.
    pub delegated: bool,
    /// A person paused one of those goals.
    pub paused: bool,
    /// The call carries the user's words for this move.
    pub words: bool,
}

/// A move follows the route of an adoption: a person moves a task on their own authority; main moves it under the standing delegation of every goal it touches while none of them is paused, and personal main also with the user's words. A move is never staged, so supervised main without a standing delegation asks a person, and a lead or worker asks main.
pub fn transfer_route(starter: &Starter, input: TransferInput) -> Result<TransferRoute, FoldError> {
    can_transfer_task(starter)?;
    if *starter == Starter::Human {
        return Ok(TransferRoute::Human);
    }
    if input.delegated && !input.paused {
        return Ok(TransferRoute::Delegated);
    }
    match (input.mode, input.paused) {
        (MainMode::Personal, _) if input.words => Ok(TransferRoute::Terminal),
        (MainMode::Personal, true) => Err(FoldError::new(
            codes::GOAL_PAUSED,
            "a person paused the goal, so its delegation moves no task",
        )
        .with_hint(
            "show the move to the user and pass their words as approval, or ask the user to resume the goal",
        )),
        (MainMode::Personal, false) => Err(approval_required()
            .with_hint("show the move to the user and pass their words as approval")),
        (MainMode::Supervised, true) => Err(FoldError::new(
            codes::GOAL_PAUSED,
            "a person paused the goal, so its delegation moves no task",
        )
        .with_hint(
            "ask a person to move the task in Goals or with fld goal transfer, or to resume the goal",
        )),
        (MainMode::Supervised, false) => Err(FoldError::new(
            codes::HUMAN_REQUIRED,
            "supervised main moves a task only under the granted delegation of each goal the move touches",
        )
        .with_hint(
            "ask a person to move the task in Goals or with fld goal transfer, or to grant the goal's delegation",
        )),
    }
}

pub(super) fn human_only(
    starter: &Starter,
    message: &'static str,
    main_hint: &'static str,
) -> Result<(), PolicyDenied> {
    let hint = match starter {
        Starter::Human => return Ok(()),
        Starter::MainAgent => main_hint,
        Starter::Unsupervised => "ask the main agent to ask a person in Goals",
        Starter::AreaLead(_) | Starter::ReviewLead => {
            "call send_message to ask the main agent to ask a person in Goals"
        }
        Starter::ShortLived => super::workers::THROUGH_YOUR_LEAD,
        Starter::System => "a person decides in Goals or with fld goal",
    };
    Err(PolicyDenied {
        code: codes::HUMAN_REQUIRED,
        message,
        hint,
    })
}

/// Supervised main changes the work of an active goal only through a plan a person decided or the goal's delegation covers. Removing a prerequisite, archiving or deleting a task of such a goal would change that work without either, so it is refused; the user's personal main and every other actor keep their own rules for these commands.
pub fn can_change_goal_work(
    starter: &Starter,
    mode: MainMode,
    owned_by_active_goal: bool,
) -> Result<(), PolicyDenied> {
    match (starter, mode) {
        (Starter::MainAgent, MainMode::Supervised) if owned_by_active_goal => Err(PolicyDenied {
            code: codes::PLAN_APPROVAL_REQUIRED,
            message: "supervised main changes the work of an active goal only through a decided plan",
            hint: "ask a person to make this change on the board or in the CLI",
        }),
        _ => Ok(()),
    }
}

/// A model in the omp form `provider/id` brings its provider into the work. On a task of an active goal an agent names one only when the goal's granted delegation lists the provider (`permitted`), as a delegated plan does; a person decides any other, and the user's personal main carries the user's words. Without this, a task update or a worker start would bring in a provider that no person authorized.
pub fn can_set_goal_model(
    starter: &Starter,
    mode: MainMode,
    permitted: bool,
) -> Result<(), PolicyDenied> {
    let hint = match (starter, mode) {
        _ if permitted => return Ok(()),
        (Starter::Human | Starter::System, _) | (Starter::MainAgent, MainMode::Personal) => {
            return Ok(());
        }
        (Starter::MainAgent, MainMode::Supervised) => {
            "ask a person to set this model on the task, or name a model whose provider the delegation lists"
        }
        (Starter::AreaLead(_), _) => {
            "leave out model so the task's own model runs, or call send_message to ask the main agent to have a person set the model"
        }
        (Starter::ReviewLead | Starter::Unsupervised, _) => {
            "call send_message to ask the main agent to have a person set the model"
        }
        (Starter::ShortLived, _) => super::workers::THROUGH_YOUR_LEAD,
    };
    Err(PolicyDenied {
        code: codes::DELEGATION_EXCEEDED,
        message: "the goal's delegation does not list the provider of this model",
        hint,
    })
}

/// What a change of an area, or a lead's start, would bring into the work of an active goal that the goal's granted delegation does not cover.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AreaReach {
    /// The area's omp model names a provider the delegation does not list.
    Provider,
    /// The area's workers gain an MCP server.
    Tool,
    /// The lead's start names an omp model of a provider the delegation does not list.
    LeadProvider,
}

impl AreaReach {
    /// The `details.reason` of the refusal.
    pub fn reason(self) -> &'static str {
        match self {
            Self::Provider => "area_provider",
            Self::Tool => "area_tool",
            Self::LeadProvider => "lead_provider",
        }
    }
}

/// An area's model and MCP servers run every task of the area, so a change of them reaches the open tasks of an active goal there as a task's model does (see [`can_set_goal_model`]): an omp provider the goal's granted delegation leaves out, or a new server, which no delegation grants, is a person's decision, made with `fld area set`, and the user's personal main carries the user's words. Without this, supervised main would widen a granted delegation through the area.
pub fn can_widen_goal_area(
    starter: &Starter,
    mode: MainMode,
    reach: AreaReach,
) -> Result<(), PolicyDenied> {
    let hint = match (starter, mode, reach) {
        (Starter::Human | Starter::System, _, _) | (Starter::MainAgent, MainMode::Personal, _) => {
            return Ok(());
        }
        (Starter::MainAgent, MainMode::Supervised, AreaReach::Provider) => {
            "ask a person to run `fld area set` with this model, or name a model whose provider the goal's delegation lists"
        }
        (Starter::MainAgent, MainMode::Supervised, AreaReach::Tool) => {
            "ask a person to run `fld area set` with this server, or leave out the servers the area does not have"
        }
        (Starter::MainAgent, MainMode::Supervised, AreaReach::LeadProvider) => {
            "leave out model so the area's model runs, or ask a person to run `fld area set` with this model"
        }
        (Starter::AreaLead(_) | Starter::ReviewLead | Starter::Unsupervised, _, _) => {
            "call send_message to ask the main agent to have a person make this change"
        }
        (Starter::ShortLived, _, _) => super::workers::THROUGH_YOUR_LEAD,
    };
    Err(PolicyDenied {
        code: codes::DELEGATION_EXCEEDED,
        message: match reach {
            AreaReach::Provider | AreaReach::LeadProvider => {
                "the delegation of an active goal with work in this area does not list the provider of this model"
            }
            AreaReach::Tool => {
                "a new MCP server reaches the work of an active goal in this area only through a person"
            }
        },
        hint,
    })
}

/// Puts main's own step on a refusal of a move whose step depends on who moves the task: a person adopts a task and draws a successor goal in Goals or with fld, and main does it with its tools. Every other refusal of a move, and every refusal for a person, keeps the step it was made with.
pub fn transfer_step(starter: &Starter, error: FoldError) -> FoldError {
    if *starter != Starter::MainAgent {
        return error;
    }
    let reason = error
        .details()
        .and_then(|details| details.get("reason"))
        .and_then(serde_json::Value::as_str);
    let hint = match (error.code(), reason) {
        (codes::INVALID_REQUEST, Some("not_owned")) => {
            "adopt the task instead: call get_adoption_preview, then propose_replan with only adopt operations"
        }
        (codes::MILESTONE_BLOCKED, Some("goal_achieved")) => {
            "draft a successor goal version with draft_goal, and move the task into its milestone once a person approves it"
        }
        (codes::DEPENDENCY_CYCLE, _) => {
            "move the task into a milestone whose order fits the milestones of the tasks it needs and that need it"
        }
        _ => return error,
    };
    error.with_hint(hint)
}

/// The step for a change the delegation does not cover: for supervised main a person decides the staged change, for personal main the user's words approve it, and for a person the decision is theirs. An adoption escalates the same way as a plan or an amendment.
pub fn escalation_hint(
    starter: &Starter,
    mode: MainMode,
    reason: EscalationReason,
) -> &'static str {
    use EscalationReason as R;
    macro_rules! main_hint {
        ($what:literal) => {
            match mode {
                MainMode::Supervised => {
                    concat!($what, "; a person decides the staged change in Plan reviews")
                }
                MainMode::Personal => concat!(
                    $what,
                    "; show the plan to the user and pass their words as approval, or ask for a new goal version"
                ),
            }
        };
    }
    match starter {
        Starter::MainAgent => match reason {
            R::OperationNotPermitted => main_hint!("the delegation does not permit this operation"),
            R::AdditionalPlan => {
                main_hint!("the delegation publishes only the first plan of a milestone")
            }
            R::AreaNotPermitted => main_hint!("the task is outside the delegated areas"),
            R::KindNotPermitted => main_hint!("the delegation does not permit this kind of task"),
            R::ModelNotPermitted => main_hint!("the delegation does not permit this model"),
            R::MainApprovesNotPermitted => {
                main_hint!("the delegation does not let main approve the task's proposal")
            }
            R::ReviewObligationMissing => {
                main_hint!("give the task a human review mark, as its area requires")
            }
            R::TaskLimit => main_hint!("the change has more tasks than the delegation allows"),
            R::RevisionLimit => main_hint!("the delegation allows no more revisions"),
            R::RetryLimit => main_hint!("the delegation allows no more retries of this failure"),
            R::CriterionOutsideMilestone => {
                main_hint!("the change serves a criterion outside this milestone")
            }
            R::TargetOutsideMilestone => {
                main_hint!("the change names a task outside this milestone")
            }
            R::StandalonePlan => main_hint!("a delegation covers only milestone work"),
            R::Unclassified => main_hint!("name each new task in one operation"),
            R::ParentNotPermitted => main_hint!(
                "a new task goes under an existing task only as a child of the split source or the failed feature"
            ),
            R::ProviderNotPermitted => main_hint!(
                "the delegation does not list this provider, and a fallback model never stands in for it"
            ),
            R::PayerNotPermitted => main_hint!("the delegation does not list this payer"),
            R::SpendCeiling => {
                main_hint!("the declared spending goes past the delegation's spending ceiling")
            }
            R::ExternalResourceNotPermitted => {
                main_hint!("the delegation does not list this external resource")
            }
            R::GoalPaused => match mode {
                MainMode::Supervised => {
                    "a person paused the goal, so its delegation publishes nothing; a person decides the staged change in Plan reviews"
                }
                MainMode::Personal => {
                    "a person paused the goal, so its delegation publishes nothing; show the plan to the user and pass their words as approval, or ask the user to resume the goal"
                }
            },
        },
        Starter::Human if reason.is_boundary() => {
            "approve the exact change only if you may authorize this provider, payer, spending or external resource; otherwise request changes"
        }
        Starter::Human if reason == R::GoalPaused => {
            "approve the exact change or request changes; the goal is paused, so the delegation publishes nothing and its work starts only after you resume it"
        }
        Starter::Human => {
            "approve the exact change or request changes; the delegation does not cover it"
        }
        Starter::Unsupervised => "ask the main agent to prepare the change",
        Starter::AreaLead(_) | Starter::ReviewLead => {
            "call send_message to ask the main agent to prepare the change"
        }
        Starter::ShortLived => super::workers::THROUGH_YOUR_LEAD,
        Starter::System => "a person decides the change in Plan reviews",
    }
}

#[cfg(test)]
mod tests;
