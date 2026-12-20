use fold_core::{Actor, FoldError};
use rmcp::handler::server::common::schema_for_type;
use rmcp::model::{JsonObject, Tool};
use rmcp::schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

use super::id;
use crate::http::goals::{AdoptionPreviewView, task_list};
use crate::mcp::error::from_task;
use crate::mcp::parse;
use crate::services::tasks::TaskService;

pub const GET_ADOPTION_PREVIEW: &str = "get_adoption_preview";
pub const GET_TASK_OWNERSHIP: &str = "get_task_ownership";

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
#[serde(deny_unknown_fields)]
pub(super) struct GetAdoptionPreviewInput {
    /// The approved goal, such as G-1.
    goal: String,
    /// The milestone of the goal's active version that the tasks would join, such as MS-2.
    milestone: String,
    /// The tasks you mean to adopt, such as ["T-4", "T-9"]: tasks then describes exactly these. Leave it out to list every task that no milestone owns.
    #[serde(default)]
    tasks: Option<Vec<String>>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
#[serde(deny_unknown_fields)]
pub(super) struct GetTaskOwnershipInput {
    /// The task, such as T-4.
    task: String,
}

pub(super) fn ownership_tool() -> Tool {
    Tool::new(
        GET_TASK_OWNERSHIP,
        "Read which milestone owns a task now and which owned it before, oldest first: the milestone revision that created it (receipt), an adoption, or a move to another milestone (transfer) with who made it and its reason. The newest record owns the task unless a person cancelled its goal; then milestone and goal are null and the task is a normal task. Turns keep the owner they were recorded with. Reads only. A person moves a task in Goals or with fld goal transfer, and the main agent with transfer_task; an area lead or the review lead calls send_message to ask the main agent, and a task worker or reviewer asks its lead.",
        schema_for_type::<GetTaskOwnershipInput>(),
    )
}

pub(super) async fn ownership(
    tasks: &TaskService,
    arguments: &JsonObject,
) -> Result<Value, FoldError> {
    let input: GetTaskOwnershipInput = parse(arguments)?;
    let task = id(&input.task).map_err(|error| error.with_hint("name a task id such as T-4"))?;
    let ownership = tasks.task_ownership(task).await.map_err(from_task)?;
    Ok(json!(ownership))
}

pub(super) fn tool() -> Tool {
    Tool::new(
        GET_ADOPTION_PREVIEW,
        "Main agent only. Preview the adoption of existing tasks into a milestone of a goal's active version: every task that no milestone owns, also a task of a stand-alone plan, in groups by feature or root parent and by needs, with mixed areas and open proposals flagged, and for the listed tasks their status, area, claim, open proposal and the cost of their turns so far. Reads only. To adopt, call propose_replan with only adopt operations, expected_plan_revision set to revision and preview_digest set to digest of a preview of exactly those tasks: fold adopts them under the goal's granted delegation, or for personal main with the user's words as approval, and otherwise stages the adoption for a person. Existing work joins any milestone of the active version, also before its prerequisite milestones are verified, if its needs keep the milestone order. It changes no status, claim or completion, and earlier turns keep the owner they were recorded with, often none.",
        schema_for_type::<GetAdoptionPreviewInput>(),
    )
}

pub(super) async fn preview(
    tasks: &TaskService,
    actor: &Actor,
    arguments: &JsonObject,
) -> Result<Value, FoldError> {
    let input: GetAdoptionPreviewInput = parse(arguments)?;
    tasks.require_plan_reader(actor).await.map_err(from_task)?;
    let goal = id(&input.goal)
        .map_err(|error| error.with_hint("call list_goals for a goal id such as G-1"))?;
    let milestone = id(&input.milestone)
        .map_err(|error| error.with_hint("call get_goal for a milestone id such as MS-1"))?;
    let selection = input
        .tasks
        .map(|tasks| task_list(&tasks.join(",")))
        .transpose()?;
    let preview = tasks
        .adoption_preview(goal, milestone, selection.as_deref())
        .await
        .map_err(from_task)?;
    Ok(json!(AdoptionPreviewView::from(preview)))
}
