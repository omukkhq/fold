use fold_core::tasks::goals::{GoalDraft, Object};
use fold_core::{Actor, FoldError, GoalId, codes};
use rmcp::handler::server::common::schema_for_type;
use rmcp::model::{JsonObject, Tool};
use rmcp::schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

use super::id;
use crate::goal_wire::{GoalDraftBody, GoalPageView, GoalVersionView};
use crate::mcp::error::from_task;
use crate::mcp::parse;
use crate::services::tasks::TaskService;

const DRAFT_GOAL: &str = "draft_goal";
const SUBMIT_GOAL: &str = "submit_goal";
const GET_GOAL: &str = "get_goal";
const LIST_GOALS: &str = "list_goals";
const GET_MILESTONE: &str = "get_milestone";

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

pub(super) fn tools() -> [Tool; 5] {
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
            "Read a goal at its latest or a specified version: summary, complete draft and milestone_ids by local key. summary.review records this version's submission and decision; active_version is the currently approved version, not necessarily the latest.",
            schema_for_type::<GetGoalInput>(),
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
    ]
}

fn goal_id(text: &str) -> Result<GoalId, FoldError> {
    id(text).map_err(|error| error.with_hint("call list_goals for a goal id such as G-1"))
}

fn version_error(error: FoldError, tool: &str) -> FoldError {
    match error.code() {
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
        LIST_GOALS => {
            let input: ListGoalsInput = parse(arguments)?;
            let after = input.after.as_deref().map(goal_id).transpose()?;
            let page = tasks.goals(after, input.limit).await.map_err(from_task)?;
            return Ok(Some(json!(GoalPageView::from(page))));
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
    Ok(Some(json!(GoalVersionView::from(version))))
}
