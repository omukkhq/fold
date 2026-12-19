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

pub(super) fn tool() -> Tool {
    Tool::new(
        GET_ADOPTION_PREVIEW,
        "Main agent only. Preview the adoption of existing tasks into a milestone of a goal's active version: every task that no milestone owns, also a task of a stand-alone plan, in groups by feature or root parent and by needs, with mixed areas and open proposals flagged, and for the listed tasks their status, area, claim, open proposal and the cost of their turns so far. Reads only. To adopt, call propose_replan with only adopt operations and expected_plan_revision set to revision; a person always decides an adoption. Existing work joins any milestone of the active version, also before its prerequisite milestones are verified, if its needs keep the milestone order. It changes no status, claim or completion, and earlier turns keep the owner they were recorded with, often none.",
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
