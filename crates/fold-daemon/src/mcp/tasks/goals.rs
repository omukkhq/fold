use fold_core::cost::{GoalCostReport, TurnGroup, TurnPhase};
use fold_core::tasks::goals::{GoalDraft, Object};
use fold_core::{Actor, FoldError, GoalId, codes};
use rmcp::handler::server::common::schema_for_type;
use rmcp::model::{JsonObject, Tool};
use rmcp::schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

use super::id;
use crate::goal_wire::{GoalDraftBody, GoalPageView, GoalVersionView};
use crate::mcp::error::{from_agent, from_task};
use crate::mcp::parse;
use crate::services::agents::AgentService;
use crate::services::tasks::{EvidenceSource, LinkEvidence, TaskService, TransferCommand};

const DRAFT_GOAL: &str = "draft_goal";
const SUBMIT_GOAL: &str = "submit_goal";
const GET_GOAL: &str = "get_goal";
const GET_GOAL_PROGRESS: &str = "get_goal_progress";
const LINK_GOAL_EVIDENCE: &str = "link_goal_evidence";
const LIST_GOALS: &str = "list_goals";
const GET_MILESTONE: &str = "get_milestone";
const GET_GOAL_COST: &str = "get_goal_cost";
const TRANSFER_TASK: &str = "transfer_task";

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
#[serde(deny_unknown_fields)]
struct TransferTaskInput {
    /// The open task to move, such as T-4. A milestone must own it now; get_task_ownership shows which.
    task: String,
    /// The milestone of a goal's active approved version that the task moves to, such as MS-3.
    milestone: String,
    /// Why the task's work belongs to the other milestone, for the people who read the goal's history: 1 to 1000 characters.
    reason: String,
    /// A unique key for this move, 1 to 128 characters. Reuse it only to retry the same move after a lost reply.
    #[schemars(length(min = 1, max = 128))]
    request_key: String,
    /// Personal main only: the user's words approving this exact move, quoted from the conversation. Leave it out when the granted delegations of both goals cover the move.
    approval: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
#[serde(deny_unknown_fields)]
struct DraftGoalInput {
    /// The goal to revise, such as G-1. Leave it out to create a goal.
    goal: Option<String>,
    /// Set to 0 for a new goal. For a revision, give the latest version you read with get_goal.
    #[serde(deserialize_with = "crate::mcp::args::version")]
    expected_goal_version: u32,
    /// A unique key for this write, 1 to 128 characters. Reuse it only to retry the same arguments after an uncertain result.
    request_key: String,
    /// The complete draft, not a patch. Keep the keys of unchanged criteria and milestones. Use local keys, not public ids, for references.
    #[schemars(with = "GoalDraftBody")]
    draft: Object<GoalDraft>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
#[serde(deny_unknown_fields)]
struct SubmitGoalInput {
    /// The goal to submit, such as G-1.
    goal: String,
    /// The exact latest version you inspected with get_goal, starting at 1.
    #[serde(deserialize_with = "crate::mcp::args::version")]
    #[schemars(range(min = 1))]
    expected_goal_version: u32,
    /// A unique key for this submission, 1 to 128 characters. Reuse it only to retry the same arguments.
    #[schemars(length(min = 1, max = 128))]
    request_key: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
#[serde(deny_unknown_fields)]
struct GetGoalInput {
    /// The goal, such as G-1. Call list_goals to see the ids.
    id: String,
    /// The version to read, starting at 1. Leave it out for the latest.
    #[serde(default, deserialize_with = "crate::mcp::args::optional_version")]
    version: Option<u32>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
#[serde(deny_unknown_fields)]
struct ListGoalsInput {
    /// The previous page's next goal id, such as G-5. The page starts after that goal.
    after: Option<String>,
    /// How many goals to return: a positive number, capped at 100. Leave it out for 25.
    limit: Option<u32>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
#[serde(deny_unknown_fields)]
struct GetMilestoneInput {
    /// The public milestone id, such as MS-1, from milestone_ids in get_goal.
    id: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
#[serde(deny_unknown_fields)]
struct GetGoalProgressInput {
    /// The goal, such as G-1.
    goal: String,
    /// Exact version to inspect. Defaults to the latest, which may not be active.
    #[serde(default, deserialize_with = "crate::mcp::args::optional_version")]
    version: Option<u32>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
#[serde(deny_unknown_fields)]
struct GetGoalCostInput {
    /// The goal, such as G-1.
    goal: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
#[serde(deny_unknown_fields)]
struct LinkGoalEvidenceInput {
    /// The goal, such as G-1.
    goal: String,
    /// Criterion key from this goal version, such as C1.
    key: String,
    /// Active approved version inspected with get_goal_progress.
    #[serde(deserialize_with = "crate::mcp::args::version")]
    #[schemars(range(min = 1))]
    expected_goal_version: u32,
    /// Copy this criterion's scope from get_goal_progress. It binds the work and evidence you inspected.
    expected_scope: String,
    /// A unique key for this write. Reuse only to retry identical arguments.
    #[schemars(length(min = 1, max = 128))]
    request_key: String,
    /// Explain why the result demonstrates the expected outcome on this target, or why it no longer applies.
    #[schemars(length(min = 1, max = 1000))]
    note: String,
    /// Task covered by the integration check or recorded flow.
    task: Option<String>,
    /// Integration check run id, such as cr-1. Requires task.
    check: Option<String>,
    /// Exact origin of a recorded flow test. Requires task.
    origin: Option<String>,
    /// Current head at which the regression was observed. Requires regression.
    revision: Option<String>,
    /// Corrective request id, such as RQ-1. Requires revision.
    regression: Option<String>,
    /// Number of the latest evidence association to invalidate. Do not include source fields.
    #[schemars(range(min = 1))]
    invalidate: Option<u32>,
}

impl LinkGoalEvidenceInput {
    fn into_link(self) -> Result<LinkEvidence, FoldError> {
        let source = match (
            self.task,
            self.check,
            self.origin,
            self.revision,
            self.regression,
            self.invalidate,
        ) {
            (Some(task), Some(run), None, None, None, None) => EvidenceSource::Check {
                task: id(&task)?,
                run: id(&run)?,
            },
            (Some(task), None, Some(origin), None, None, None) => EvidenceSource::Flow {
                task: id(&task)?,
                origin,
            },
            (None, None, None, Some(revision), Some(request), None) => EvidenceSource::Regression {
                revision: id(&revision)?,
                request: id(&request)?,
            },
            (None, None, None, None, None, Some(number)) => EvidenceSource::Invalidate { number },
            _ => return Err(FoldError::new(
                codes::INVALID_REQUEST,
                "give only task and check, task and origin, revision and regression, or invalidate",
            )
            .with_hint(
                "inspect get_goal_progress; human attestations cannot be submitted by an agent",
            )),
        };
        Ok(LinkEvidence {
            version: self.expected_goal_version,
            expected_scope: self.expected_scope,
            key: self.key,
            request_key: self.request_key,
            note: self.note,
            source,
        })
    }
}

pub(super) fn tools() -> [Tool; 9] {
    [
        Tool::new(
            DRAFT_GOAL,
            "Main agent only: save a new goal or an immutable revision of its draft. Returns the saved version and milestone ids. A draft grants no approval, creates no tasks and starts no work. On goal_version_stale, read get_goal before revising.",
            schema_for_type::<DraftGoalInput>(),
        ),
        Tool::new(
            SUBMIT_GOAL,
            "Main agent only: submit the latest goal version for a human decision. It needs a required criterion and a milestone. Submission does not approve the goal or start work. Check summary.review with get_goal; only a human can approve or return it.",
            schema_for_type::<SubmitGoalInput>(),
        ),
        Tool::new(
            GET_GOAL,
            "Read a goal at its latest or a specified version: summary, complete draft, milestone_ids by local key, planning and delegation. summary.review records this version's submission and decision; active_version is the currently approved version, not necessarily the latest. planning is bounded when draft.delegation proposes terms; delegation.standing is granted only while a person's grant of those exact terms holds, and otherwise each plan needs a person's decision. Only a person grants or withdraws a delegation, in Goals or with fld goal.",
            schema_for_type::<GetGoalInput>(),
        ),
        Tool::new(
            GET_GOAL_PROGRESS,
            "Inspect milestone work, current criterion verdicts, evidence history, past achievement and the next action, and for a version with delegation terms their standing, terms and usage against the limits. lifecycle gives the goal's state (draft, awaiting_approval, superseded, active, waiting, paused, verifying, achieved, follow_up or cancelled), since when, the next_actor and the control, a person's latest pause, resume or cancellation with its reason. While a goal is paused fold starts none of its work and stages its delegated plans for a person; a cancelled goal changes no more and its tasks are normal tasks again. Only a person pauses, resumes or cancels a goal, in Goals or with fld goal, so ask the user. Use the active approved version before linking proof.",
            schema_for_type::<GetGoalProgressInput>(),
        ),
        Tool::new(
            LINK_GOAL_EVIDENCE,
            "Main agent only: certify an applicable integration check (task + check) or recorded flow (task + origin), report a regression (revision + regression), or invalidate the latest association (invalidate). No human sign-off or invalidation of human criteria. Returns progress. On stale proof read get_goal_progress and obtain fresh evidence.",
            schema_for_type::<LinkGoalEvidenceInput>(),
        ),
        Tool::new(
            LIST_GOALS,
            "List the latest summary and review status of each goal in goal number order. Pass next as after for another page. Read a full version with get_goal.",
            schema_for_type::<ListGoalsInput>(),
        ),
        Tool::new(
            GET_MILESTONE,
            "Read the most recent goal version containing this milestone, even if a later draft omits it. Match the id in milestone_ids to the key in draft.milestones.",
            schema_for_type::<GetMilestoneInput>(),
        ),
        Tool::new(
            GET_GOAL_COST,
            "Read the reported cost equivalents of a goal's work in all time, in millionths of a US dollar: owned, the turns whose recorded owner is a milestone of the goal, by goal version, milestone and phase; unattributed, the turns of the goal's tasks that have no recorded owner, by task; and total, both added up. Shared work of leads, main and review batches is in no goal, and a turn counts in one goal at most. turns_without_cost counts the turns and stops that reported no cost: their cost is unknown, not zero. Not a bill.",
            schema_for_type::<GetGoalCostInput>(),
        ),
        Tool::new(
            TRANSFER_TASK,
            "Main agent only: move an open task from the milestone that owns it to a milestone of a goal's active version, in the same goal or another. Supervised main moves it while the granted delegations of the goal it leaves and the goal it joins hold and neither goal is paused; otherwise a person moves it in Goals or with fld goal transfer, so ask the user. Personal main moves it under those delegations too, and otherwise with the user's words for this move as approval. The earlier owner stays in the task's history, turns already recorded keep their owner, and later turns count for the new milestone; statuses, claims and workspaces stay as they are. Returns the move with by, the actor that made it.",
            schema_for_type::<TransferTaskInput>(),
        ),
    ]
}

/// Runs `get_goal_cost`. `None` for other tools.
pub(super) async fn run_cost(
    agents: &AgentService,
    tool: &str,
    arguments: &JsonObject,
) -> Result<Option<Value>, FoldError> {
    if tool != GET_GOAL_COST {
        return Ok(None);
    }
    let input: GetGoalCostInput = parse(arguments)?;
    let goal = goal_id(&input.goal)?;
    let (report, groups) = agents
        .goal_cost(goal)
        .await
        .map_err(|error| version_error(from_agent(error), tool))?;
    Ok(Some(goal_cost(goal, &report, &groups)))
}

fn phase(phase: TurnPhase) -> &'static str {
    match phase {
        TurnPhase::Build => "build",
        TurnPhase::Rework => "rework",
        TurnPhase::Review => "review",
        TurnPhase::Shared => "shared",
        TurnPhase::Unknown => "unknown",
    }
}

fn goal_cost(goal: GoalId, report: &GoalCostReport, groups: &[TurnGroup]) -> Value {
    let turns_without_cost: u64 = groups
        .iter()
        .map(|group| {
            (group.turns + group.coverage.interrupted).saturating_sub(group.coverage.cost_reports)
        })
        .sum();
    json!({
        "goal": goal,
        "total_micro_usd": report.total.cost_micro_usd,
        "turns": report.total.turns,
        "turns_without_cost": turns_without_cost,
        "owned_micro_usd": report.owned_total.cost_micro_usd,
        "owned": report.owned.iter().map(|((version, milestone, part), amount)| json!({
            "version": version, "milestone": milestone, "phase": phase(*part),
            "cost_micro_usd": amount.cost_micro_usd,
        })).collect::<Vec<_>>(),
        "unattributed_micro_usd": report.unattributed_total.cost_micro_usd,
        "unattributed": report.unattributed.iter().map(|(task, _, amount)| json!({
            "task": task, "cost_micro_usd": amount.cost_micro_usd,
        })).collect::<Vec<_>>(),
        "rework_micro_usd": report.rework.rework.total(),
    })
}

fn goal_id(text: &str) -> Result<GoalId, FoldError> {
    id(text).map_err(|error| error.with_hint("call list_goals for a goal id such as G-1"))
}

fn version_error(error: FoldError, tool: &str) -> FoldError {
    match error.code() {
        codes::MAIN_AGENT_REQUIRED if tool == LINK_GOAL_EVIDENCE => error.with_hint(
            "send the result, goal version and criterion key to main with send_message for review",
        ),
        codes::HUMAN_REQUIRED if tool == LINK_GOAL_EVIDENCE => error.with_hint(
            "ask a human to inspect this criterion and record their own decision",
        ),
        codes::GOAL_VERSION_STALE if tool == LINK_GOAL_EVIDENCE => error.with_hint(
            "read get_goal for the active version, then get_goal_progress before reassessing the proof",
        ),
        codes::GOAL_REQUEST_CONFLICT if tool == LINK_GOAL_EVIDENCE => error.with_hint(
            "inspect get_goal_progress and use a new request_key for a different link",
        ),
        _ if tool == LINK_GOAL_EVIDENCE => error,
        codes::GOAL_VERSION_STALE => error.with_hint(
            "call get_goal without version and compare the latest version before trying again",
        ),
        codes::GOAL_REQUEST_CONFLICT => error.with_hint(
            "call get_goal with the goal and version in details; use a new request_key for a different write",
        ),
        codes::GOAL_NOT_PENDING => error.with_hint(
            "call get_goal to inspect summary.review; use draft_goal for a replacement version",
        ),
        codes::NOT_FOUND if tool == GET_MILESTONE => error.with_hint(
            "call get_goal and choose an id from milestone_ids for the version you want",
        ),
        codes::NOT_FOUND => error.with_hint(
            "call list_goals for the goal id and latest version, then get_goal for an existing version",
        ),
        _ => error,
    }
}

pub(super) async fn run(
    tasks: &TaskService,
    tool: &str,
    actor: &Actor,
    arguments: &JsonObject,
) -> Result<Option<Value>, FoldError> {
    let version = match tool {
        DRAFT_GOAL => {
            let input: DraftGoalInput = parse(arguments)?;
            let goal = input.goal.as_deref().map(goal_id).transpose()?;
            tasks
                .draft_goal(
                    actor,
                    goal,
                    input.expected_goal_version,
                    &input.request_key,
                    &input.draft.0,
                )
                .await
        }
        SUBMIT_GOAL => {
            let input: SubmitGoalInput = parse(arguments)?;
            tasks
                .submit_goal(
                    actor,
                    goal_id(&input.goal)?,
                    input.expected_goal_version,
                    &input.request_key,
                )
                .await
        }
        GET_GOAL => {
            let input: GetGoalInput = parse(arguments)?;
            tasks.goal(goal_id(&input.id)?, input.version).await
        }
        GET_GOAL_PROGRESS => {
            let input: GetGoalProgressInput = parse(arguments)?;
            let progress = tasks
                .goal_progress(goal_id(&input.goal)?, input.version)
                .await
                .map_err(|error| version_error(from_task(error), tool))?;
            return Ok(Some(json!(progress)));
        }
        LINK_GOAL_EVIDENCE => {
            let input: LinkGoalEvidenceInput = parse(arguments)?;
            let goal = goal_id(&input.goal)?;
            let progress = tasks
                .link_goal_evidence(actor, goal, input.into_link()?)
                .await
                .map_err(|error| version_error(from_task(error), tool))?;
            return Ok(Some(json!(progress)));
        }
        LIST_GOALS => {
            let input: ListGoalsInput = parse(arguments)?;
            let after = input.after.as_deref().map(goal_id).transpose()?;
            let page = tasks
                .goals(
                    after,
                    input.limit,
                    fold_store::tasks::goals::GoalFilter::All,
                )
                .await
                .map_err(from_task)?;
            return Ok(Some(json!(GoalPageView::from(page))));
        }
        TRANSFER_TASK => {
            let input: TransferTaskInput = parse(arguments)?;
            let command = TransferCommand {
                task: id(&input.task)
                    .map_err(|error| error.with_hint("name a task id such as T-4"))?,
                to: id(&input.milestone).map_err(|error| {
                    error.with_hint("call get_goal for a milestone id such as MS-3")
                })?,
                reason: &input.reason,
                request_key: &input.request_key,
                approval: input.approval.as_deref(),
            };
            let transfer = tasks
                .transfer_task(actor, command)
                .await
                .map_err(from_task)?;
            return Ok(Some(json!(transfer)));
        }
        GET_MILESTONE => {
            let input: GetMilestoneInput = parse(arguments)?;
            let milestone = id(&input.id).map_err(|error| {
                error.with_hint("call get_goal for a milestone id such as MS-1")
            })?;
            tasks.milestone(milestone).await
        }
        _ => return Ok(None),
    }
    .map_err(|error| version_error(from_task(error), tool))?;
    Ok(Some(json!(GoalVersionView::at(version, tasks.now()))))
}
