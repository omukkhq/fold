use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::str::FromStr;

use fold_core::container::FlowTestState;
use fold_core::policy::UserWords;
use fold_core::roles::check_model;
use fold_core::tasks::decisions::DecisionLine;
use fold_core::tasks::overlap::{
    ConflictReport, ExpectedPath, LiveSide, OverlapWarning, expected_paths_again,
};
use fold_core::tasks::{PlanRef, PlannedChecklistItem, PlannedReview, PlannedTask};
use fold_core::{
    Actor, AreaName, ChecklistItemId, ChecklistName, FoldError, HumanName, IdParseError,
    LabelColor, LabelName, StepText, TaskDescription, TaskId, TaskKind, TaskTitle, WorkerName,
    codes,
};
use fold_store::tasks::plans::{PlanAuthor, PlanState};
use rmcp::handler::server::common::schema_for_type;
use rmcp::model::{JsonObject, Tool};
use rmcp::schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

use super::error::{from_agent, from_task};
use super::{FoldServer, FooterCounts, FooterPart, FooterSource, footer};
use super::{full_detail, parse};
use crate::services::agents::{AgentService, SessionContext};
use crate::services::tasks::{
    ChecklistItemPatch, ClaimView, Claimed, CreateTask, CreatedAs, DecisionFilter, DetailEdge,
    FlowTestReport, ItemContent, LabelView, NewChecklistItem, NewTaskOptions, TaskDetail,
    TaskPatch, TaskService, WatchNotify, WatchView, item_content, model_change,
};
use crate::services::tasks::{
    PlanContent, PlanSource, PublishMode, Published, RESULT_FAILED, RESULT_PASSED, ReopenFields,
    problem_json,
};

mod adoption;
pub mod candidates;
mod goals;
mod knowledge;
pub mod requests;

pub const GET_TASK_GRAPH: &str = "get_task_graph";
pub const GET_READY_TASKS: &str = "get_ready_tasks";
pub const GET_TASK: &str = "get_task";
pub const LIST_DECISIONS: &str = "list_decisions";
pub const GET_CONFLICT_REPORT: &str = "get_conflict_report";
pub const CREATE_TASK: &str = "create_task";
pub const CREATE_TASK_PLAN: &str = "create_task_plan";
pub const PUBLISH_TASK_PLAN: &str = "publish_task_plan";
pub const GET_TASK_PLAN: &str = "get_task_plan";
pub const GET_PLAN_CANDIDATE: &str = "get_plan_candidate";
pub const PROPOSE_REPLAN: &str = "propose_replan";
pub const GET_REPLAN: &str = "get_replan";
pub const DISCARD_TASK_PLAN: &str = "discard_task_plan";
pub const UPDATE_TASK: &str = "update_task";
pub const DELETE_TASK: &str = "delete_task";
pub const ARCHIVE_TASK: &str = "archive_task";
pub const ADD_DEPENDENCY: &str = "add_dependency";
pub const REMOVE_DEPENDENCY: &str = "remove_dependency";
pub const ADD_CHECKLIST_ITEM: &str = "add_checklist_item";
pub const UPDATE_CHECKLIST_ITEM: &str = "update_checklist_item";
pub const MOVE_CHECKLIST_ITEM: &str = "move_checklist_item";
pub const REMOVE_CHECKLIST_ITEM: &str = "remove_checklist_item";
pub const CREATE_LABEL: &str = "create_label";
pub const CLAIM_TASK: &str = "claim_task";
pub const RELEASE_TASK: &str = "release_task";
pub const TAKEOVER_CLAIM: &str = "takeover_claim";
pub const REPORT_TASK: &str = "report_task";
pub const COMPLETE_TASK: &str = "complete_task";
pub const SEND_BACK_TASK: &str = "send_back_task";
pub const BACK_TO_TODO: &str = "back_to_todo";
pub const REOPEN_TASK: &str = "reopen_task";
pub const RECORD_FLOW_TEST: &str = "record_flow_test";
pub const SET_HOLD: &str = "set_hold";
pub const CLEAR_HOLD: &str = "clear_hold";
pub const WATCH_TASKS: &str = "watch_tasks";
pub const UNWATCH_TASKS: &str = "unwatch_tasks";

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct GetTaskGraphInput {
    /// True includes the Done tasks. Leave it out to see only the open work: a Done task then shows only as an id in the needs of the tasks that need it, and done_count counts the Done tasks.
    #[serde(default)]
    pub include_done: bool,
    /// full gives every field on each task, also a null holder and empty labels and needs. Leave it out for the short form, which leaves those empty fields out.
    #[serde(default)]
    pub detail: Option<String>,
    /// Only the tasks of this area, such as web: the tasks that carry its label, with done_count counting its Done tasks. needs still names a task outside it. Leave it out for every area.
    #[serde(default)]
    pub area: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct GetReadyTasksInput {
    /// Only the ready tasks of this area, such as web: the tasks that carry its label. Leave it out for every area.
    #[serde(default)]
    pub area: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
#[serde(deny_unknown_fields)]
pub struct GetConflictReportInput {}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct TaskIdInput {
    /// The task, such as T-12.
    pub id: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct UserCorrectionInput {
    /// The task, such as T-12.
    pub task: String,
    /// The user's own instruction for this call, quoted as the user gave it, such as "T-12 is wrong, send it back to To-do": 1 to 2000 characters. The main agent needs it; fold stores it with the change.
    #[serde(default)]
    pub user_words: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct ReopenTaskInput {
    /// The task, such as T-12.
    pub task: String,
    /// The user's own instruction for this call, quoted as the user gave it, such as "T-12 has a defect, open it again": 1 to 2000 characters. The main agent needs it; fold stores it with the change.
    #[serde(default)]
    pub user_words: Option<String>,
    /// Required for a Done code task, left out for a human task: the defect in the integrated work.
    #[serde(default)]
    pub defect: Option<String>,
    /// Required for a Done code task, left out for a human task: how the defect was found.
    #[serde(default)]
    pub how_found: Option<String>,
    /// Required for a Done code task, left out for a human task: the evidence of the defect, such as a failing test or a log line.
    #[serde(default)]
    pub evidence: Option<String>,
    /// Required for a Done code task, left out for a human task: the whole corrected task description. Its Scope or Acceptance text carries the corrected rule, so the old value no longer shows, and its **Decisions** section gets a new dated entry with its source, such as `- 2026-12-11: <decision>. By: <who>. Source: #m-9. Replaces: <old value>.`
    #[serde(default)]
    pub description: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct GetTaskInput {
    /// The task, such as T-12.
    pub id: String,
    /// all gives the newest 50 history entries. Leave it out for the newest 5, with history_count, the number of entries all would give.
    #[serde(default)]
    pub history: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct ListDecisionsInput {
    /// Words that each occur in a listed decision, in any case, such as "cache 80k". Leave it out for every decision.
    #[serde(default)]
    pub query: Option<String>,
    /// Only the decisions of the tasks of this area, such as web: the tasks that carry its label. Leave it out for every area.
    #[serde(default)]
    pub area: Option<String>,
    /// A date as YYYY-MM-DD: leaves out the entries of an earlier date. A line without the entry form has no date and stays. Leave it out for every date.
    #[serde(default)]
    pub since: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct CreateTaskInput {
    /// The title: one line, not empty.
    pub title: String,
    /// The description in Markdown. Leave it out for an empty one. In the text `#` names a fold item (#T-12) and `@` names a file (@web/src/board.ts); the daemon parses nothing.
    #[serde(default)]
    pub description: Option<String>,
    /// Names of existing labels to attach. Call create_label first for a new one. At most one may be the label of an area (two_areas); leave the area label out to let the main agent choose the area, or give main for a task the main agent builds itself.
    #[serde(default)]
    pub labels: Vec<String>,
    /// Tasks the new task needs, such as T-3. Each adds one direct dependency.
    #[serde(default)]
    pub needs: Vec<String>,
    /// A task to split: the new task becomes a linked item of its Subtasks checklist, so the parent needs the new task. Only an agent that may change the parent's checklist passes it (checklist_denied).
    #[serde(default)]
    pub parent: Option<String>,
    /// proposal (the default), no_proposal or human. A no_proposal task is for work that changes no project file, such as designs made through an MCP server: its task worker claims it, does the work without a workspace and calls report_task, and a lead check completes it. A human task is work only a person can do outside every agent, such as verifying an app with a provider: no agent claims it, and a human, or the main agent when the user says so, marks it Done with complete_task. Only the main agent, a human or the lead of the task's area creates a no_proposal or human task.
    #[serde(default)]
    pub kind: Option<String>,
    /// The Claude Code model of the task's task worker, such as opus, for work whose complexity needs another model than the area's: a name without spaces. Reviewers keep their own model. Leave it out to follow the area, role and default model.
    #[serde(default)]
    pub model: Option<String>,
    /// True marks the new task as a feature parent: its acceptance is a whole user flow, so after every child is Done it waits for a passed flow test (record_flow_test) before it is Done. Only the main agent, a human or the lead of the task's area (the task carries its label) may set it (main_agent_required). Leave it out for an ordinary task.
    #[serde(default)]
    pub feature: bool,
    /// Required for supervised main only. Stages one task with key task; other roles leave this out.
    pub candidate: Option<candidates::CandidateInput>,
    /// Files or folders the task is expected to change, relative to the project root, such as crates/fold-core/src/tasks or web/src/board.ts; a folder covers what is inside it. At most 20. Optional. start_worker compares them with the live work and warns of an overlap; they never block, order or lock work.
    #[serde(default)]
    pub expected_paths: Vec<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct WatchTasksInput {
    /// The tasks to watch, such as ["T-12", "T-13"]: 1 to 100, each an existing task. A task named twice is watched once.
    pub tasks: Vec<String>,
    /// How fold tells you that a watched task is Done: each or last. Leave it out for last when you name more than 3 tasks, else each. The last message, when every watched task is Done, comes either way. A task you watch already takes the notify of this call.
    #[serde(default)]
    pub notify: Option<WatchNotifyInput>,
}

/// How `watch_tasks` tells each Done task.
#[derive(Debug, Clone, Copy, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
#[serde(rename_all = "snake_case")]
pub enum WatchNotifyInput {
    /// One message for each Done task.
    Each,
    /// No message for each Done task that starts a turn: the main agent gets each in its digest of notices that need no action, and every other agent gets none, only the last message.
    Last,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct UnwatchTasksInput {
    /// The tasks to stop watching, such as ["T-12"]. Leave it out to end the whole watch.
    #[serde(default)]
    pub tasks: Option<Vec<String>>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct SetHoldInput {
    /// The task, such as T-12.
    pub id: String,
    /// Why the task waits for a person, such as "Wait until the Meta app review passes": plain text, not empty, at most 500 characters.
    pub reason: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct TaskNoteInput {
    /// The task, such as T-12.
    pub id: String,
    /// What was done, or what to change: plain text, not empty.
    pub note: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
#[serde(deny_unknown_fields)]
pub struct PlannedReviewInput {
    /// The registered human whose review is required. Omit to let any human review.
    #[serde(default)]
    pub reviewer: Option<String>,
    /// Why a human must review this task: not blank, at most 500 characters.
    pub reason: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
#[serde(deny_unknown_fields)]
pub struct PlannedHoldInput {
    /// Why the task waits for a person, such as "Wait until the Meta app review passes": plain text, not empty, at most 500 characters.
    pub reason: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
#[serde(deny_unknown_fields)]
pub struct PlannedChecklistItemInput {
    /// The text of a plain step: one line, not empty.
    pub text: String,
    /// The checklist name. Leave it out for the same rule as add_checklist_item: Subtasks when the task has no checklist, else its only checklist. A plan item in a task that gets two checklists from earlier items must name one. A name the task does not have creates that checklist.
    #[serde(default)]
    pub checklist: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
#[serde(deny_unknown_fields)]
pub struct PlannedTaskInput {
    /// A unique plan-local key: 1 to 32 ASCII letters, digits, - or _, never in the form of a task id such as `T-5`.
    pub key: String,
    /// The task title: one line, not empty.
    pub title: String,
    /// The task template: summary, Refs, Scope, Out of scope and testable Acceptance.
    pub description: String,
    /// Existing labels, including the one label of the area that owns this task, or main for a task the main agent builds itself. At most one may be the label of an area (two_areas).
    #[serde(default)]
    pub labels: Vec<String>,
    /// Prerequisites, each an existing task id such as T-3 or a key in this plan.
    #[serde(default)]
    pub needs: Vec<String>,
    /// The parent task's existing id or plan-local key. Creates its linked Subtasks item atomically.
    #[serde(default)]
    pub parent: Option<String>,
    /// proposal (the default), no_proposal for work that changes no project file, or human for work only a person can do outside every agent: no agent claims a human task, and a human, or the main agent when the user says so, marks it Done with complete_task. The same planners as for create_task may choose no_proposal or human.
    #[serde(default)]
    pub kind: Option<String>,
    /// The human review mark to set before workers can see this task.
    #[serde(default)]
    pub human_review: Option<PlannedReviewInput>,
    /// A hold to set before workers can see this task, for agent work that waits until a person says it can start. Only a human or the main agent takes it off with clear_hold.
    #[serde(default)]
    pub hold: Option<PlannedHoldInput>,
    /// Plain checklist steps to create with the task, in order, so they exist before any worker sees it. Do not add them with add_checklist_item after the plan.
    #[serde(default)]
    pub checklist: Vec<PlannedChecklistItemInput>,
    /// For a task with the label main only: true when the user said with this plan that you approve the task's proposal yourself. fold then leaves the task's human review mark off, except while the project setting human_review_all is on: then the task gets that setting's mark and a human approves it. Without it a human approves every task of main. Never set it on your own judgement, and do not combine it with human_review.
    #[serde(default)]
    pub main_approves: bool,
    /// True marks the task as a feature parent: its acceptance is a whole user flow, so after every child is Done it waits for a passed flow test (record_flow_test) before it is Done. Only the main agent, a human or the lead of the task's area may set it. A draft keeps the mark until publication, and publish_task_plan checks who may set it.
    #[serde(default)]
    pub feature: bool,
    /// The Claude Code model of the task's task worker, such as opus, for work whose complexity needs another model than the area's: a name without spaces. Reviewers keep their own model. Leave it out to follow the area, role and default model. Not in a draft: a plan with draft and a task with model is refused with invalid_request (details.reason model_in_draft); publish the draft, then call update_task with model.
    #[serde(default)]
    pub model: Option<String>,
    /// Files or folders the task is expected to change, relative to the project root, such as crates/fold-core/src/tasks or web/src/board.ts; a folder covers what is inside it. At most 20. Optional. start_worker compares them with the live work and warns of an overlap; they never block, order or lock work. Not in a draft (details.reason expected_paths_in_draft): publish the draft, then call update_task with expected_paths.
    #[serde(default)]
    pub expected_paths: Vec<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
#[serde(deny_unknown_fields)]
pub struct CreateTaskPlanInput {
    /// Between 1 and 100 tasks with their dependencies, parent links, human review marks and holds. Only the main agent, a human or the lead of each task's area may publish them or add them to a draft. Any refusal leaves the entire call uncreated.
    pub tasks: Vec<PlannedTaskInput>,
    /// Add a part to a draft instead of publishing. Give its name, one line of 1 to 80 characters such as billing-v2. The first call creates the draft. Needs and parents may name keys in other parts, and every key is unique in the draft.
    #[serde(default)]
    pub draft: Option<String>,
    /// Required for supervised main and milestone plans. Leave out for a draft part; pass it to publish_task_plan instead.
    pub candidate: Option<candidates::CandidateInput>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
#[serde(deny_unknown_fields)]
pub struct PublishTaskPlanInput {
    /// The draft to publish, by the name create_task_plan gave it.
    pub draft: String,
    /// Set it to true before the user's OK: the call checks the whole draft, creates nothing and gives the task count and the problems, with ready true when there are none. Then show the user the plan summary. In a personal session, leave it out to publish, which you do only after the user's OK. Supervised main leaves it out to stage a candidate for a human decision.
    #[serde(default)]
    pub dry_run: bool,
    /// What the plan does, in a few lines. Required unless dry_run or supplied in candidate.
    #[serde(default)]
    pub summary: Option<String>,
    /// The user's words for terminal publication. Required unless dry_run or supplied in candidate. Never authorizes supervised publication.
    #[serde(default)]
    pub approval: Option<String>,
    /// Required for supervised main and milestone publication. The whole draft is checked and frozen together.
    pub candidate: Option<candidates::CandidateInput>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
#[serde(deny_unknown_fields)]
pub struct GetTaskPlanInput {
    /// The plan to read, a draft or a published plan. Leave it out to list every plan you can see.
    #[serde(default)]
    pub name: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
#[serde(deny_unknown_fields)]
pub struct DiscardTaskPlanInput {
    /// The draft to delete with all its tasks. A published plan stays.
    pub draft: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct UpdateTaskInput {
    /// The task, such as T-12.
    pub id: String,
    /// The new title. Leave it out to keep the title.
    #[serde(default)]
    pub title: Option<String>,
    /// The new description in Markdown. Leave it out to keep the description. In the text `#` names a fold item (#T-12) and `@` names a file (@web/src/board.ts); the daemon parses nothing.
    #[serde(default)]
    pub description: Option<String>,
    /// The whole new label set, by name. Leave it out to keep the labels; pass an empty list to remove them all. At most one may be the label of an area (two_areas); on a task that get_task marks with areas_conflict, a new label set must keep at most one.
    #[serde(default)]
    pub labels: Option<Vec<String>>,
    /// The new Claude Code model of the task's task worker, such as opus: a name without spaces. A worker that runs gets it at its next restart. Leave it out to keep the model.
    #[serde(default)]
    pub model: Option<String>,
    /// True removes the task's model, so its task worker follows the area, role and default model again. Do not combine it with model.
    #[serde(default)]
    pub clear_model: bool,
    /// True marks the task as a feature parent, false takes the mark off. A feature parent whose children are all Done waits for a passed flow test (record_flow_test) before it is Done. Only the main agent or a human takes the mark off (main_agent_required for any other agent); the main agent, a human or the lead of the task's area puts it on. Leave it out to keep the mark.
    #[serde(default)]
    pub feature: Option<bool>,
    /// The whole new list of files or folders the task is expected to change, relative to the project root; a folder covers what is inside it. At most 20; an empty list removes them. Leave it out to keep them. start_worker compares them with the live work and warns of an overlap; they never block, order or lock work.
    #[serde(default)]
    pub expected_paths: Option<Vec<String>>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
#[serde(deny_unknown_fields)]
pub struct RecordFlowTestInput {
    /// The feature parent that was tested, such as T-12.
    pub task: String,
    /// The exact copy name returned by create_main_copy, such as r812-1. Never a path.
    // Let old clients reach flow_origin_invalid and its recovery hint, not a shape error.
    #[schemars(with = "String", required)]
    pub copy: Option<Value>,
    /// The opaque origin returned alongside copy by that same create_main_copy.
    #[schemars(with = "String", required)]
    pub origin: Option<Value>,
    /// True when the whole user flow worked on the preview stack in that copy, false when a step failed.
    pub passed: bool,
    /// What you ran and saw: the steps of the flow and the result of each, not empty, at most 20000 characters. A failed test names the step that failed.
    pub evidence: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct DependencyInput {
    /// The task that waits, such as T-12.
    pub task: String,
    /// The task it needs, such as T-3.
    pub needs: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct AddChecklistItemInput {
    /// The task that owns the checklist, such as T-12.
    pub task: String,
    /// The text of a plain step. Give text or linked_task, not both.
    #[serde(default)]
    pub text: Option<String>,
    /// A child task to link, such as T-13. The task then needs the child, and fold ticks the item when the child is Done.
    #[serde(default)]
    pub linked_task: Option<String>,
    /// The checklist name. Leave it out for a plain step to use the task's only checklist, or Subtasks when it has none; with two or more checklists the call is refused with `checklist_ambiguous`, so name one. A name the task does not have creates that checklist.
    #[serde(default)]
    pub checklist: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct UpdateChecklistItemInput {
    /// The checklist item, such as ci-4.
    pub id: String,
    /// The new text of a plain step. Leave it out to keep the text.
    #[serde(default)]
    pub text: Option<String>,
    /// Tick (true) or untick (false) a plain step. Linked items tick themselves.
    #[serde(default)]
    pub done: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct MoveChecklistItemInput {
    /// The checklist item, such as ci-4.
    pub id: String,
    /// The new place in the checklist, counted from 0. A number past the end puts the item last.
    pub position: u32,
    /// Another checklist of the same task to move the item into. Leave it out to stay in the item's checklist.
    #[serde(default)]
    pub checklist: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct ChecklistItemIdInput {
    /// The checklist item, such as ci-4.
    pub id: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct CreateLabelInput {
    /// The label name: one line, not empty, unique in the project.
    pub name: String,
    /// One of sage, slate, teal, ink, gold, moss, plum, stone.
    pub color: String,
}

pub fn tools() -> Vec<Tool> {
    let mut tools = vec![
        Tool::new(
            GET_TASK_GRAPH,
            "Read the task graph: every task that is not archived and not Done, or with include_done the Done tasks too, with its status, blocked flag, kind, labels, the tasks it needs and its claim holder, the reason of its hold when it is on hold, and held_by, the held tasks it waits on directly or through other open tasks, feature (true for a feature parent), and done_count, the number of Done tasks. A task without labels, needs, holder or held_by leaves that field out; pass detail full for every field on each task. No agent takes a human task or a task on hold.",
            schema_for_type::<GetTaskGraphInput>(),
        ),
        Tool::new(
            GET_READY_TASKS,
            "List the Todo tasks nobody has claimed, the one that unblocks the most tasks first. Human tasks and tasks on hold are left out: no agent takes them.",
            schema_for_type::<GetReadyTasksInput>(),
        ),
        Tool::new(
            GET_TASK,
            "Read one task: description, labels, checklists with progress, dependencies, dependents, claim, workspace, its hold with the reason, held_by (the held tasks it waits on directly or through other open tasks; the status reason names them), for a feature parent feature true and flow_test_state when all children are Done (ready, failed or passed), flow_tests even after the feature mark is removed (result, by, at, evidence, origin, revision and current, newest first), for a no_proposal task its reports and lead checks, and waits_for: what the task waits for (kind, item, since, next, position), or null. history holds the newest 5 events of the task, newest first, and history_count the number that history all gives (at most 50); pass history all to read them, such as to see who changed the task and when.",
            schema_for_type::<GetTaskInput>(),
        ),
        Tool::new(
            LIST_DECISIONS,
            "List the entries of the Decisions section of every task, archived tasks too, in task order: each with its task, date, decision, by, source and replaces (left out when the entry has none). A line that does not have the entry form comes back as text. query, area and since narrow the list.",
            schema_for_type::<ListDecisionsInput>(),
        ),
        Tool::new(
            GET_CONFLICT_REPORT,
            "Read the project's conflict report, from stored ids and paths only; the history counts read the newest 500 proposals: conflicts (conflicted integrations), proposals (those that conflicted) out of touched (those with recorded changed files), paths (the most conflicted files with conflicts, proposals, touched and clean, the proposals that changed the file without a conflict), conflict_only_versions (versions that only moved a reviewed change onto a newer main), wait_ms (the median time from claim to integration) and live (pairs of tasks with an implementation claim whose expected paths, newest proposal version or workspace conflicts touch the same paths, with their proposal and workspace). It never blocks, orders or locks work: use it to plan independent tasks.",
            schema_for_type::<GetConflictReportInput>(),
        ),
        Tool::new(
            CREATE_TASK,
            "Create a task with its dependencies and parent link atomically. Supervised main must pass candidate: this stages the task for human approval instead of creating it, unless a granted goal delegation covers it. Use create_task_plan for personal milestone work. Pass kind no_proposal for work that changes no project file, and kind human for work only a person can do. Pass model only when the task's complexity needs a different model.",
            schema_for_type::<CreateTaskInput>(),
        ),
        Tool::new(
            CREATE_TASK_PLAN,
            "Prepare up to 100 tasks with dependencies, parent links, human review marks, holds and checklist items. Supervised main must pass candidate and gets awaiting_approval, not task ids, unless a granted goal delegation covers the plan (route delegated). Personal main publishes after terminal consent or under such a delegation; for milestone plans pass candidate with scope and approval. Area leads publish in their own area without candidate. Recover an uncertain result with get_plan_candidate or, without candidate, get_task_graph. With draft, add a part without publishing; use publish_task_plan for the whole draft.",
            schema_for_type::<CreateTaskPlanInput>(),
        ),
        Tool::new(
            PUBLISH_TASK_PLAN,
            "Check a draft of up to 1000 tasks for atomic publication. Call with dry_run true before the user's OK: it creates nothing and gives the task count and the problems. Then show the user the plan summary. Supervised main passes candidate to stage for human review; approval text cannot publish it. For terminal publication call without dry_run, with summary and the user's words as approval, only after the user's OK. For milestone work include candidate.scope in both calls; personal main must return the preview's draft_digest in candidate.draft_digest. If the draft changes, preview it and ask again. A refusal keeps the draft.",
            schema_for_type::<PublishTaskPlanInput>(),
        ),
        Tool::new(
            GET_TASK_PLAN,
            "Read a plan by name: a draft with its planned tasks (feature true on a feature parent), or a published plan with its summary, approval and the task each key created. Leave name out to list the plans you can see.",
            schema_for_type::<GetTaskPlanInput>(),
        ),
        Tool::new(
            GET_PLAN_CANDIDATE,
            "Main agent only. Read a frozen candidate by name and optional version, including frozen_tasks, decision and published key-to-id mapping. With milestone alone, read its plan history and revision. With neither, list latest summaries; pass next as after for another page. Read before retrying a lost result. This tool cannot approve work.",
            schema_for_type::<candidates::GetPlanCandidateInput>(),
        ),
        Tool::new(
            PROPOSE_REPLAN,
            "Main agent only. Change a milestone's published work with named operations: split an unstarted task into linked children, order two unstarted tasks, add a prerequisite, or retry the latest failure of a criterion or a feature's flow test with a corrective task. Give the reason and the criteria served. Under a goal delegation that covers the change, fold publishes it (route delegated); otherwise it waits for a person (state awaiting_approval, with escalations), or personal main passes the user's words as approval. A started target is refused. With only adopt operations and no tasks it stages an adoption of existing tasks from get_adoption_preview, which a person always decides. Use dry_run true to see the route first.",
            schema_for_type::<candidates::ProposeReplanInput>(),
        ),
        Tool::new(
            GET_REPLAN,
            "Main agent only. Read how a goal's plans changed. With milestone, its published revisions in order, each with kind (plan, amendment or adoption), route (delegated, human or terminal), reason, operations, exposure and the decision with its actor; with revision too, only that one. With goal, the goal's history in time order: versions, submissions, decisions, delegation grants and withdrawals, milestone revisions, achievements, regressions and the moves of tasks into or out of its milestones (task_transferred, with transfer naming the task and both milestones); pass next as after for another page.",
            schema_for_type::<candidates::GetReplanInput>(),
        ),
        Tool::new(
            DISCARD_TASK_PLAN,
            "Delete a draft plan with all its tasks, which frees its name. A published plan stays.",
            schema_for_type::<DiscardTaskPlanInput>(),
        ),
        Tool::new(
            UPDATE_TASK,
            "Change the title, the description, the labels or the model of a task, or clear its model with clear_model. A new model reaches a running task worker at its next restart.",
            schema_for_type::<UpdateTaskInput>(),
        ),
        Tool::new(
            DELETE_TASK,
            "Delete a task that never had a workspace, a proposal, a completion or a message. Use archive_task for a task with history.",
            schema_for_type::<TaskIdInput>(),
        ),
        Tool::new(
            ARCHIVE_TASK,
            "Hide a task from the board and remove its dependencies, keeping its history.",
            schema_for_type::<TaskIdInput>(),
        ),
        Tool::new(
            ADD_DEPENDENCY,
            "Make one task need another. An edge that would close a cycle is refused.",
            schema_for_type::<DependencyInput>(),
        ),
        Tool::new(
            REMOVE_DEPENDENCY,
            "Remove a direct dependency. A dependency from a linked checklist item goes only with its item.",
            schema_for_type::<DependencyInput>(),
        ),
        Tool::new(
            ADD_CHECKLIST_ITEM,
            "Add a plain step or a linked child task to a checklist of a task. On a held task only its holder's agent, its lead, the main agent or a human changes the checklist; on a task nobody holds, the lead of its area, the main agent or a human. Anyone else gets checklist_denied.",
            schema_for_type::<AddChecklistItemInput>(),
        ),
        Tool::new(
            UPDATE_CHECKLIST_ITEM,
            "Change the text of a plain step, or tick or untick it. A task worker ticks each step of its own task when the step is done and checked. On a held task only its holder's agent, its lead, the main agent or a human changes the checklist; on a task nobody holds, the lead of its area, the main agent or a human. Anyone else gets checklist_denied.",
            schema_for_type::<UpdateChecklistItemInput>(),
        ),
        Tool::new(
            MOVE_CHECKLIST_ITEM,
            "Move a checklist item to a new place in its checklist or into another checklist of the same task. The rights of update_checklist_item apply.",
            schema_for_type::<MoveChecklistItemInput>(),
        ),
        Tool::new(
            REMOVE_CHECKLIST_ITEM,
            "Remove a checklist item. Removing a linked item also removes its dependency. The rights of update_checklist_item apply.",
            schema_for_type::<ChecklistItemIdInput>(),
        ),
        Tool::new(
            CREATE_LABEL,
            "Create a label that tasks can carry.",
            schema_for_type::<CreateLabelInput>(),
        ),
        Tool::new(
            CLAIM_TASK,
            "Claim a task before you change files for it. Only the lead of the task's area and the main agent, when the user tells it to, claim; the main agent claims a task of the area main, which it builds itself, without that word; a worker that fold started gets its claims from its lead's start_worker and gets worker_claim_denied here, and any other agent gets orchestrator_required. A repeat call by the holder renews the claim. A workspace left by a worker that released the task becomes yours; the result names it. A human task (task_needs_human) and a task on hold (task_on_hold) are refused.",
            schema_for_type::<TaskIdInput>(),
        ),
        Tool::new(
            RELEASE_TASK,
            "Give up your claim on a task. Its workspace stays in place.",
            schema_for_type::<TaskIdInput>(),
        ),
        Tool::new(
            TAKEOVER_CLAIM,
            "Take over a claim whose lease has run out, when its holder has stopped working. The task's workspace moves to you with its files as they are; the result names it. Only the lead of the task's area and the main agent take a claim over; a worker that fold started gets worker_claim_denied, and its lead starts a new task worker for the task, which takes the stale claim over.",
            schema_for_type::<TaskIdInput>(),
        ),
        Tool::new(
            REPORT_TASK,
            "Report the work on a no_proposal task you claimed as finished, with a note on what you did. The task moves to Review and waits for a lead check; it has no workspace and no proposal.",
            schema_for_type::<TaskNoteInput>(),
        ),
        Tool::new(
            COMPLETE_TASK,
            "Complete a reported no_proposal task after you checked the work, or mark a human task Done: the task is Done and its dependents unblock. Only the lead of the task's area, the main agent or a human checks a no_proposal task. Only a human or the main agent marks a human task Done, and the main agent only when the user says the work is done. Refused with prerequisites_not_done while a prerequisite is not Done, and with human_approval_missing on a task with the human review mark, which only a human completes.",
            schema_for_type::<TaskIdInput>(),
        ),
        Tool::new(
            SEND_BACK_TASK,
            "Send a reported no_proposal task back to its task worker with a note on what to change. The task returns to In Progress and fold resumes the task worker with the note.",
            schema_for_type::<TaskNoteInput>(),
        ),
        Tool::new(
            BACK_TO_TODO,
            "Main agent only, and only when the user told you to: send claimed work back to To-do. fold stops the claim holder's task worker when it runs, closes the task's open proposal, abandons its workspace (fold records its unrecorded files in a final checkpoint before it removes the folder) and releases the claim, so the task returns to To-do (or Backlog while a prerequisite is open). It works while the project is paused. The result names the released worker, whether a worker was stopped, and the closed proposal and abandoned workspace, if any. Refusals: main_agent_required (any other agent), user_words_required (no words, or words that show no text), invalid_request (words over 2000 characters), task_not_found, task_closed (a Done or archived task), invalid_request with details.reason reported (a report of a no_proposal task waits for a lead check: complete_task or send_back_task first), not_claimed (nobody holds the task).",
            schema_for_type::<UserCorrectionInput>(),
        ),
        Tool::new(
            REOPEN_TASK,
            "Main agent only, and only when the user told you to: reopen a Done task. Its completion is reversed, so it leaves Done and its dependents wait for it again. A human task that a person marked Done by mistake reopens with the task and user_words alone; mark it Done again with complete_task. A Done code task (a proposal or no_proposal task) reopens in one step with its reason (defect, how_found, evidence) and its whole corrected description: the description changes text outside its Decisions section and adds a dated Decisions entry with its source. fold keeps the reason with the reopen, stores the description, and tells the lead of the task's area that the task is ready again; its next proposal is allowed, and its old completion, integration and proposal stay in history. Refusals: main_agent_required (any other agent), user_words_required, invalid_request (words over 2000 characters, or reason or description fields for a human task), task_not_found, task_not_done (the task is open), task_closed (an archived task, or details.reason done_parent: the task is a linked checklist child of a Done task, or details.reason completed_by_children: its children are all Done, so it would complete again at once; create a new task for the missing work), task_reopen_reason_missing (details.part names defect, how_found or evidence), task_reopen_description_unchanged, task_reopen_decision_missing.",
            schema_for_type::<ReopenTaskInput>(),
        ),
        Tool::new(
            RECORD_FLOW_TEST,
            "Main agent only. After all children are Done, test the feature's whole user flow in an isolated copy of main, inspect the subagent's report and pass copy and origin from that exact create_main_copy call. A pass can complete the feature only if the copy covers every current child completion. Unrelated integrations are harmless. For flow_origin_invalid or flow_origin_stale, read get_task, create a fresh copy and retest. Retry an uncertain submission unchanged: a different report for the same test is flow_origin_conflict. Evidence is the steps and what you saw, 1–20000 characters; it stays out of events. Returns task, result (passed or failed) and done. After a failure fix the work and retest. Stop the preview and remove_main_copy even on failure. Humans start and record their own tests in the web app.",
            schema_for_type::<RecordFlowTestInput>(),
        ),
        Tool::new(
            SET_HOLD,
            "Put a task on hold with the reason it waits for a person, or change the reason. Only a task in Backlog or Todo that no agent has started can be put on hold: a task with a claim, a workspace or an open proposal is refused with task_hold_denied. While it is set, no agent claims the task, no lead starts a task worker for it and get_ready_tasks leaves it out; the status does not change. Only a human, the main agent or the lead of the task's area puts a task on hold.",
            schema_for_type::<SetHoldInput>(),
        ),
        Tool::new(
            CLEAR_HOLD,
            "Take a task off hold, so agents can take it again. Only a human or the main agent takes a hold off, and the main agent only when the user says the task can start.",
            schema_for_type::<TaskIdInput>(),
        ),
        Tool::new(
            WATCH_TASKS,
            "Watch tasks without blocking your turn: with notify each, fold sends you one message when each watched task is Done; with notify last, it sends no such message that starts a turn (the main agent gets each in its digest, any other agent none). Without notify, a call that names more than 3 tasks watches them with last, else with each. Either way a last message comes when every watched task is Done, and the watch then ends. A task that is Done already is reported at once. A second call adds its tasks to your watch; each task keeps the notify of the last call that named it. Refused with task_not_found for an unknown task, with task_closed for an archived task that is not Done, and with invalid_request for more than 100 watched tasks. A watched task that is archived or deleted later leaves the watch without a message, and a watch whose last tasks leave that way ends without a last message. The watch lives in the daemon's memory: a restart of the daemon ends it, so call watch_tasks again after one.",
            schema_for_type::<WatchTasksInput>(),
        ),
        Tool::new(
            UNWATCH_TASKS,
            "Stop watching tasks that you watch with watch_tasks, or every task of your watch when tasks is left out. A watch with no task left ends without a last message.",
            schema_for_type::<UnwatchTasksInput>(),
        ),
    ];
    tools.extend(goals::tools());
    tools.push(adoption::tool());
    tools.push(adoption::ownership_tool());
    tools.extend(knowledge::tools());
    tools
}

fn id<T>(text: &str) -> Result<T, FoldError>
where
    T: FromStr<Err = IdParseError>,
{
    text.parse().map_err(FoldError::from)
}

fn label_names(labels: &[String]) -> Result<Vec<LabelName>, FoldError> {
    labels
        .iter()
        .map(|name| LabelName::parse(name).map_err(FoldError::from))
        .collect()
}

fn labels_json(labels: &[LabelView]) -> Vec<&str> {
    labels.iter().map(|label| label.name.as_str()).collect()
}

fn claim_json(task: TaskId, holder: Option<&WorkerName>) -> Value {
    json!({"id": task, "holder": holder.map(WorkerName::as_str)})
}

/// The claim with the workspace the holder works in, adopted or already its own; `null` when it has none yet.
fn claimed_json(claimed: &Claimed) -> Value {
    let mut value = claim_json(claimed.claim.task, Some(&claimed.claim.holder));
    value["workspace"] = json!(claimed.workspace.map(|ws| ws.to_string()));
    value
}

fn edge_json(edge: &DetailEdge) -> Value {
    json!({
        "id": edge.task.id,
        "title": edge.task.title.as_str(),
        "status": edge.task.status.as_str(),
        "origin": edge.origin.as_str(),
    })
}

/// How many history entries `get_task` shows without `history: "all"`. The newest events tell what happened last; the rest is seldom needed on each read.
const HISTORY_SHOWN: usize = 5;

/// The answer of `get_task`, with the newest [`HISTORY_SHOWN`] history entries, or each entry the read holds when `all_history`.
fn detail_json(detail: &TaskDetail, all_history: bool) -> Value {
    let task = &detail.task;
    let checklists: Vec<Value> = detail
        .checklists
        .iter()
        .map(|list| {
            let items: Vec<Value> = list
                .items
                .iter()
                .map(|entry| {
                    let item = &entry.item;
                    let done = item.done_at.is_some();
                    match &item.content {
                        ItemContent::Step(text) => {
                            json!({"id": item.id, "text": text.as_str(), "done": done})
                        }
                        ItemContent::Linked(child) => json!({
                            "id": item.id,
                            "linked_task": child,
                            "status": entry.linked.as_ref().map(|linked| linked.status.as_str()),
                            "done": done,
                        }),
                    }
                })
                .collect();
            json!({"name": list.name.as_str(), "items": items})
        })
        .collect();
    let progress = &detail.progress;
    let mut value = json!({
        "id": task.id,
        "title": task.title.as_str(),
        "description": task.description.as_str(),
        "status": task.status.as_str(),
        "blocked": task.blocked,
        "kind": task.kind.as_str(),
        "archived": task.archived_at.is_some(),
        "labels": labels_json(&task.labels),
        "checklists": checklists,
        "progress": {
            "done": progress.steps_done + progress.linked_done,
            "total": progress.steps_total + progress.linked_total,
        },
        "needs": detail.needs.iter().map(edge_json).collect::<Vec<_>>(),
        "needed_by": detail.needed_by.iter().map(edge_json).collect::<Vec<_>>(),
        "claim": detail.claim.as_ref().map(|claim: &ClaimView| json!({
            "holder": claim.holder.as_str(),
            "stale": claim.stale,
            "renewed_at": claim.renewed_at,
        })),
        "workspace": detail.workspace,
        "human_review": task.human_review.as_ref().map(|mark| json!({
            "reviewer": mark.reviewer.as_ref().map(HumanName::as_str),
            "reason": mark.reason,
            "set_by": mark.set_by.as_str(),
            "set_at": detail.human_review_set_at,
        })),
        "hold": task.hold.as_ref().map(|hold| json!({
            "reason": hold.reason.as_str(),
            "set_by": hold.set_by.as_str(),
            "set_at": hold.set_at,
        })),
        "held_by": detail.held_by,
        "status_reason": detail.status_reason,
        "workspace_info": detail.workspace_info.as_ref().map(|info| json!({
            "directory": info.directory,
            "base": info.base,
            "main": info.main,
            "behind": info.behind,
        })),
        "changesets": detail.changesets.iter().map(|changeset| json!({
            "id": changeset.id,
            "message": changeset.message,
        })).collect::<Vec<_>>(),
        "proposal": detail.proposal.as_ref().map(|proposal| {
            let mut shown = json!({
                "id": proposal.id,
                "state": proposal.standing.as_str(),
                "version": proposal.version,
            });
            if proposal.changes_checks_file {
                shown["changes_checks_file"] = json!(true);
            }
            shown
        }),
        "integration": detail.integration.as_ref().map(|integration| json!({
            "revision": integration.revision,
            "proposal": integration.proposal,
            "by": integration.by,
        })),
        "history_count": detail.history.len(),
        "history": detail.history.iter().take(if all_history { usize::MAX } else { HISTORY_SHOWN }).map(|event| json!({
            "seq": event.seq,
            "type": event.event_type.as_str(),
            "actor": event.actor.to_string(),
        })).collect::<Vec<_>>(),
    });
    if task.areas_conflict {
        value["areas_conflict"] = json!(true);
    }
    if !detail.expected_paths.is_empty() {
        value["expected_paths"] = json!(detail.expected_paths);
    }
    if detail.feature {
        value["feature"] = json!(true);
        if let Some(state) = detail.flow_test_state {
            value["flow_test_state"] = json!(match state {
                FlowTestState::Ready => "ready",
                FlowTestState::Failed => "failed",
                FlowTestState::Passed => "passed",
            });
        }
    }
    if detail.feature || !detail.flow_tests.is_empty() {
        value["flow_tests"] = Value::Array(detail
            .flow_tests
            .iter()
            .map(|test| json!({
                "result": if test.passed { RESULT_PASSED } else { RESULT_FAILED },
                "by": test.agent.clone().or_else(|| test.human.as_ref().map(|human| format!("human:{human}"))),
                "at": test.created_at,
                "evidence": test.evidence,
                "origin": test.origin,
                "revision": test.revision,
                "current": test.current,
            }))
            .collect::<Vec<_>>());
    }
    if let Some(model) = &task.model {
        value["model"] = json!(model);
    }
    if task.kind == TaskKind::NoProposal {
        value["reports"] = detail
            .reports
            .iter()
            .map(|report| {
                json!({
                    "by": report.by.as_str(),
                    "note": report.note,
                    "resolution": report.resolution.map(|resolution| resolution.as_str()),
                    "resolved_by": report.resolved_by,
                    "send_back_note": report.send_back_note,
                })
            })
            .collect();
    }
    value
}

/// Runs a task, goal or request tool as the session's worker. `None` for other tools.
pub async fn call(
    server: &FoldServer,
    tool: &str,
    arguments: &JsonObject,
) -> Result<Option<Value>, FoldError> {
    let actor = server.actor().await?;
    if let Some(value) = goals::run(&server.tasks, tool, &actor, arguments).await? {
        return Ok(Some(value));
    }
    if let Some(value) = goals::run_cost(&server.agents, tool, arguments).await? {
        return Ok(Some(value));
    }
    if let Some(value) = knowledge::run(&server.tasks, tool, &actor, arguments).await? {
        return Ok(Some(value));
    }
    if let Some(value) = requests::run(server, tool, &actor, arguments).await? {
        return Ok(Some(value));
    }
    run(server, tool, &actor, arguments).await
}

async fn run(
    server: &FoldServer,
    tool: &str,
    actor: &Actor,
    arguments: &JsonObject,
) -> Result<Option<Value>, FoldError> {
    let value = match tool {
        GET_TASK_GRAPH => get_task_graph(server, arguments).await?,
        GET_READY_TASKS => get_ready_tasks(server, arguments).await?,
        GET_TASK => get_task(server, arguments).await?,
        LIST_DECISIONS => list_decisions(server, arguments).await?,
        GET_CONFLICT_REPORT => get_conflict_report(server, arguments).await?,
        CREATE_TASK => create_task(server, actor, arguments).await?,
        CREATE_TASK_PLAN => create_task_plan(server, actor, arguments).await?,
        PUBLISH_TASK_PLAN => publish_task_plan(server, actor, arguments).await?,
        GET_TASK_PLAN => get_task_plan(server, actor, arguments).await?,
        GET_PLAN_CANDIDATE => candidates::get(&server.tasks, actor, arguments).await?,
        PROPOSE_REPLAN => candidates::propose(server, actor, arguments).await?,
        GET_REPLAN => candidates::get_replan(&server.tasks, actor, arguments).await?,
        adoption::GET_ADOPTION_PREVIEW => {
            adoption::preview(&server.tasks, actor, arguments).await?
        }
        adoption::GET_TASK_OWNERSHIP => adoption::ownership(&server.tasks, arguments).await?,
        DISCARD_TASK_PLAN => discard_task_plan(server, actor, arguments).await?,
        UPDATE_TASK => update_task(server, actor, arguments).await?,
        DELETE_TASK => delete_task(server, actor, arguments).await?,
        ARCHIVE_TASK => archive_task(server, actor, arguments).await?,
        ADD_DEPENDENCY => add_dependency(server, actor, arguments).await?,
        REMOVE_DEPENDENCY => remove_dependency(server, actor, arguments).await?,
        ADD_CHECKLIST_ITEM => add_checklist_item(server, actor, arguments).await?,
        UPDATE_CHECKLIST_ITEM => update_checklist_item(server, actor, arguments).await?,
        MOVE_CHECKLIST_ITEM => move_checklist_item(server, actor, arguments).await?,
        REMOVE_CHECKLIST_ITEM => remove_checklist_item(server, actor, arguments).await?,
        CREATE_LABEL => create_label(server, actor, arguments).await?,
        CLAIM_TASK => claim_task(server, actor, arguments).await?,
        RELEASE_TASK => release_task(server, actor, arguments).await?,
        TAKEOVER_CLAIM => takeover_claim(server, actor, arguments).await?,
        REPORT_TASK => report_task(server, actor, arguments).await?,
        COMPLETE_TASK => complete_task(server, actor, arguments).await?,
        SEND_BACK_TASK => send_back_task(server, actor, arguments).await?,
        BACK_TO_TODO => back_to_todo(server, actor, arguments).await?,
        REOPEN_TASK => reopen_task(server, actor, arguments).await?,
        RECORD_FLOW_TEST => record_flow_test(server, actor, arguments).await?,
        SET_HOLD => set_hold(server, actor, arguments).await?,
        CLEAR_HOLD => clear_hold(server, actor, arguments).await?,
        WATCH_TASKS => watch_tasks(server, actor, arguments).await?,
        UNWATCH_TASKS => unwatch_tasks(server, actor, arguments)?,
        _ => return Ok(None),
    };
    Ok(Some(value))
}

async fn get_task_graph(server: &FoldServer, arguments: &JsonObject) -> Result<Value, FoldError> {
    let tasks = &server.tasks;
    let input: GetTaskGraphInput = parse(arguments)?;
    let full = full_detail(input.detail.as_deref(), "get_task_graph", "the short form")?;
    let area = input.area.as_deref().map(AreaName::parse).transpose()?;
    let graph = tasks
        .graph_in(input.include_done, area.as_ref())
        .await
        .map_err(from_task)?;
    let tasks: Vec<Value> = graph
        .tasks
        .iter()
        .map(|task| {
            let mut node = json!({
                "id": task.id,
                "title": task.title.as_str(),
                "status": task.status.as_str(),
                "blocked": task.blocked,
                "kind": task.kind.as_str(),
                "labels": labels_json(&task.labels),
                "needs": task.needs,
                "holder": task.holder.as_ref().map(WorkerName::as_str),
            });
            if let Some(hold) = &task.hold {
                node["hold"] = json!({"reason": hold.reason.as_str()});
            }
            node["held_by"] = json!(task.held_by);
            if task.feature || full {
                node["feature"] = json!(task.feature);
            }
            if !full && let Some(fields) = node.as_object_mut() {
                fields.retain(|_, value| !is_empty(value));
            }
            node
        })
        .collect();
    Ok(json!({"tasks": tasks, "done_count": graph.done_count}))
}

async fn get_ready_tasks(server: &FoldServer, arguments: &JsonObject) -> Result<Value, FoldError> {
    let tasks = &server.tasks;
    let input: GetReadyTasksInput = parse(arguments)?;
    let area = input.area.as_deref().map(AreaName::parse).transpose()?;
    let ready = tasks.ready_in(area.as_ref()).await.map_err(from_task)?;
    let tasks: Vec<Value> = ready
        .iter()
        .map(|task| {
            json!({
                "id": task.id,
                "title": task.title.as_str(),
                "labels": labels_json(&task.labels),
                "unblocks": task.unblocks,
            })
        })
        .collect();
    Ok(json!({"tasks": tasks}))
}

async fn get_conflict_report(
    server: &FoldServer,
    arguments: &JsonObject,
) -> Result<Value, FoldError> {
    let _: GetConflictReportInput = parse(arguments)?;
    let report = server.tasks.conflict_report().await.map_err(from_task)?;
    Ok(conflict_report_json(&report))
}

fn live_side_json(side: &LiveSide) -> Value {
    let mut value = json!({"task": side.task});
    if let Some(proposal) = side.proposal {
        value["proposal"] = json!(proposal);
    }
    if let Some(workspace) = side.workspace {
        value["workspace"] = json!(workspace);
    }
    value
}

/// The conflict report as `get_conflict_report` answers it.
pub(crate) fn conflict_report_json(report: &ConflictReport) -> Value {
    let paths: Vec<Value> = report
        .paths
        .iter()
        .map(|path| {
            json!({
                "path": path.path,
                "conflicts": path.conflicts,
                "proposals": path.proposals,
                "touched": path.touched,
                "clean": path.clean,
            })
        })
        .collect();
    let live: Vec<Value> = report
        .live
        .iter()
        .map(|pair| {
            let mut value = json!({
                "tasks": [live_side_json(&pair.first), live_side_json(&pair.second)],
                "paths": pair.paths.iter().map(|(first, second)| json!([first, second])).collect::<Vec<_>>(),
            });
            if pair.path_count > pair.paths.len() {
                value["more_paths"] = json!(pair.path_count - pair.paths.len());
            }
            value
        })
        .collect();
    let mut value = json!({
        "conflicts": report.conflicts,
        "proposals": report.proposals,
        "touched": report.touched,
        "paths": paths,
        "conflict_only_versions": report.conflict_only_versions,
        "wait_ms": report.wait_ms,
        "live": live,
    });
    if report.live_pair_count > report.live.len() {
        value["more_live"] = json!(report.live_pair_count - report.live.len());
    }
    value
}

/// The expected paths of the input of `tool`, whose refusal hint names the tool to call again.
fn tool_expected_paths(values: &[String], tool: &str) -> Result<Vec<ExpectedPath>, FoldError> {
    expected_paths_again(values, &format!("call {tool} again"))
}

/// The overlap warnings of a start as `start_worker` answers them: a scheduling preference, never a refusal.
pub(crate) fn overlap_json(warnings: &[OverlapWarning]) -> Value {
    let warnings: Vec<Value> = warnings
        .iter()
        .map(|warning| {
            let with: Vec<Value> = warning
                .with
                .iter()
                .map(|overlap| {
                    let mut value = json!({
                        "task": overlap.task,
                        "since": overlap.since,
                        "paths": overlap.paths.iter().map(|shared| json!({
                            "path": shared.expected,
                            "theirs": shared.theirs,
                            "touch": shared.touch.as_str(),
                        })).collect::<Vec<_>>(),
                    });
                    if let Some(proposal) = overlap.proposal {
                        value["proposal"] = json!(proposal);
                    }
                    if let Some(workspace) = overlap.workspace {
                        value["workspace"] = json!(workspace);
                    }
                    if let Some(behind) = overlap.behind {
                        value["behind"] = json!(behind);
                    }
                    if overlap.path_count > overlap.paths.len() {
                        value["more_paths"] = json!(overlap.path_count - overlap.paths.len());
                    }
                    value
                })
                .collect();
            json!({
                "task": warning.task,
                "with": with,
                "history": {
                    "touched": warning.history.touched,
                    "conflicted": warning.history.conflicted,
                    "wait_ms": warning.history.wait_ms,
                },
            })
        })
        .collect();
    json!(warnings)
}

/// What a starter does about an overlap warning.
pub(crate) const OVERLAP_HINT: &str = "a warning, not a refusal: the start went on. Prefer a ready task without an overlap when one is ready; else tell the owners of the overlapping tasks with send_message. history counts the earlier proposals that changed these paths (touched), those that conflicted on them (conflicted) and the median time from claim to integration (wait_ms); behind is how many revisions main moved past the overlapping workspace's base";

async fn list_decisions(server: &FoldServer, arguments: &JsonObject) -> Result<Value, FoldError> {
    let input: ListDecisionsInput = parse(arguments)?;
    let filter = DecisionFilter {
        query: input.query.unwrap_or_default(),
        area: input.area.as_deref().map(AreaName::parse).transpose()?,
        since: input.since,
    };
    let decisions = server.tasks.decisions(&filter).await.map_err(from_task)?;
    let decisions: Vec<Value> = decisions
        .iter()
        .map(|decision| match &decision.line {
            DecisionLine::Entry(entry) => {
                let mut value = json!({
                    "task": decision.task,
                    "date": entry.date,
                    "decision": entry.decision,
                    "by": entry.by,
                    "source": entry.source,
                });
                if let Some(replaces) = &entry.replaces {
                    value["replaces"] = json!(replaces);
                }
                value
            }
            DecisionLine::Text(text) => json!({"task": decision.task, "text": text}),
        })
        .collect();
    Ok(json!({"decisions": decisions}))
}

async fn get_task(server: &FoldServer, arguments: &JsonObject) -> Result<Value, FoldError> {
    let tasks = &server.tasks;
    let input: GetTaskInput = parse(arguments)?;
    let all_history = match input.history.as_deref() {
        None => false,
        Some("all") => true,
        Some(_) => {
            return Err(
                FoldError::new(codes::INVALID_REQUEST, "history is all or left out")
                    .with_details([("field", json!("history"))])
                    .with_hint("call get_task with history all, or leave history out for the newest entries"),
            );
        }
    };
    let detail = tasks.get_view(id(&input.id)?).await.map_err(from_task)?;
    let mut value = detail_json(&detail, all_history);
    if let Some(reviews) = &server.reviews {
        let waits_for = reviews
            .waits_for(detail.task.id)
            .await
            .map_err(super::error::from_review)?;
        value["waits_for"] = waits_for.map_or(Value::Null, |wait| {
            json!({
                "kind": wait.kind.as_str(),
                "item": wait.item,
                "since": wait.since,
                "next": wait.next,
                "position": wait.position,
            })
        });
    }
    // Names only: a worker reads the files through the links in its workspace.
    let shared = server
        .workspaces
        .shared_names()
        .await
        .map_err(super::error::from_workspace)?;
    if !shared.is_empty() {
        value["shared"] = json!(shared);
    }
    Ok(value)
}

async fn create_task(
    server: &FoldServer,
    actor: &Actor,
    arguments: &JsonObject,
) -> Result<Value, FoldError> {
    let tasks = &server.tasks;
    let input: CreateTaskInput = parse(arguments)?;
    let create = CreateTask {
        title: TaskTitle::parse(&input.title)?,
        description: TaskDescription::new(input.description.unwrap_or_default()),
        labels: label_names(&input.labels)?,
    };
    let parent = input.parent.as_deref().map(id).transpose()?;
    let kind = match input.kind.as_deref() {
        Some(kind) => kind.parse::<TaskKind>()?,
        None => TaskKind::Proposal,
    };
    if let Some(candidate) = input.candidate {
        if !tasks.supervised_main(actor).await.map_err(from_task)? {
            return Err(FoldError::new(
                codes::MAIN_NOT_SUPERVISED,
                "only supervised main stages a single task with create_task",
            )
            .with_hint("omit candidate for ordinary work; for milestone work, main uses create_task_plan with candidate.scope"));
        }
        let mut models = BTreeMap::new();
        if let Some(model) = input.model {
            check_model(&model)?;
            models.insert("task".to_owned(), model);
        }
        let task = PlannedTask {
            key: "task".to_owned(),
            title: create.title,
            description: create.description,
            labels: create.labels,
            needs: input
                .needs
                .iter()
                .map(|need| id(need).map(PlanRef::Existing))
                .collect::<Result<_, _>>()?,
            parent: parent.map(PlanRef::Existing),
            kind,
            feature: input.feature,
            human_review: None,
            hold: None,
            checklist: Vec::new(),
            main_approves: false,
            expected_paths: tool_expected_paths(&input.expected_paths, CREATE_TASK)?,
        };
        return candidates::prepare(
            server,
            actor,
            PlanSource::Direct(vec![task], models),
            candidate,
        )
        .await;
    }
    let needs = task_ids(&input.needs)?;
    let paths = tool_expected_paths(&input.expected_paths, CREATE_TASK)?;
    let view = tasks
        .create_task_with(
            actor,
            create,
            CreatedAs {
                kind,
                feature: input.feature,
            },
            &needs,
            parent,
            NewTaskOptions {
                model: input.model.as_deref(),
                expected_paths: &paths,
            },
        )
        .await
        .map_err(candidates::publication_error)?;
    Ok(json!({"id": view.id, "status": view.status.as_str()}))
}

async fn create_task_plan(
    server: &FoldServer,
    actor: &Actor,
    arguments: &JsonObject,
) -> Result<Value, FoldError> {
    let input: CreateTaskPlanInput = parse(arguments)?;
    if input.draft.is_some() && input.candidate.is_some() {
        return Err(FoldError::new(codes::INVALID_REQUEST, "a draft part cannot include a candidate")
            .with_detail("field", json!("candidate"))
            .with_hint("add parts without candidate, then call publish_task_plan with candidate for the entire draft"));
    }
    let models = planned_models(&input.tasks, input.draft.is_some())?;
    let plan = planned_tasks(input.tasks, CREATE_TASK_PLAN)?;
    if let Some(draft) = input.draft {
        let part = server
            .tasks
            .add_to_draft(actor, &draft, &plan)
            .await
            .map_err(from_task)?;
        let mut value = json!({"draft": draft, "added": part.added, "total": part.total});
        if part.created {
            value["created"] = json!(true);
        }
        return Ok(value);
    }
    if let Some(candidate) = input.candidate {
        return candidates::prepare(server, actor, PlanSource::Direct(plan, models), candidate)
            .await;
    }
    let created = server
        .tasks
        .create_task_plan(actor, plan, &models, plan_registry(server))
        .await
        .map_err(candidates::publication_error)?;
    Ok(
        json!({"tasks": created.into_iter().map(|(key, task)| json!({"key": key, "id": task.id, "status": task.status.as_str()})).collect::<Vec<_>>()}),
    )
}

fn plan_registry(server: &FoldServer) -> Option<&fold_store::Store> {
    server
        .reviews
        .as_ref()
        .and_then(crate::services::reviews::ReviewService::registry)
}

/// The model of each planned task that names one, by its key, each checked with `check_model`. A draft keeps no model, so a draft part with a model is refused whole.
fn planned_models(
    tasks: &[PlannedTaskInput],
    draft: bool,
) -> Result<BTreeMap<String, String>, FoldError> {
    let mut models = BTreeMap::new();
    for (index, task) in tasks.iter().enumerate() {
        if draft && !task.expected_paths.is_empty() {
            return Err(FoldError::new(
                codes::INVALID_REQUEST,
                "a task of a draft plan takes no expected paths",
            )
            .with_details([
                ("reason", json!("expected_paths_in_draft")),
                ("key", json!(task.key)),
                ("position", json!(index + 1)),
            ])
            .with_hint("publish the draft, then call update_task with expected_paths"));
        }
        let Some(model) = &task.model else {
            continue;
        };
        if draft {
            return Err(FoldError::new(
                codes::INVALID_REQUEST,
                "a task of a draft plan takes no model",
            )
            .with_details([
                ("reason", json!("model_in_draft")),
                ("key", json!(task.key)),
                ("position", json!(index + 1)),
            ])
            .with_hint("publish the draft, then call update_task with model"));
        }
        check_model(model)?;
        models.insert(task.key.clone(), model.clone());
    }
    Ok(models)
}

/// The planned tasks of the input of `tool`, whose name a refusal hint gives.
fn planned_tasks(tasks: Vec<PlannedTaskInput>, tool: &str) -> Result<Vec<PlannedTask>, FoldError> {
    tasks
        .into_iter()
        .map(|task| {
            Ok(PlannedTask {
                key: task.key,
                title: TaskTitle::parse(&task.title)?,
                description: TaskDescription::new(task.description),
                labels: label_names(&task.labels)?,
                kind: task
                    .kind
                    .as_deref()
                    .map(str::parse)
                    .transpose()?
                    .unwrap_or(TaskKind::Proposal),
                needs: task
                    .needs
                    .iter()
                    .map(|value| PlanRef::parse(value))
                    .collect(),
                parent: task.parent.as_deref().map(PlanRef::parse),
                human_review: task
                    .human_review
                    .map(|review| {
                        Ok::<_, FoldError>(PlannedReview {
                            reviewer: review
                                .reviewer
                                .as_deref()
                                .map(HumanName::parse)
                                .transpose()?,
                            reason: review.reason,
                        })
                    })
                    .transpose()?,
                hold: task.hold.map(|hold| hold.reason),
                checklist: task
                    .checklist
                    .into_iter()
                    .map(|item| PlannedChecklistItem {
                        text: item.text,
                        checklist: item.checklist,
                    })
                    .collect(),
                main_approves: task.main_approves,
                feature: task.feature,
                expected_paths: tool_expected_paths(&task.expected_paths, tool)?,
            })
        })
        .collect()
}

async fn publish_task_plan(
    server: &FoldServer,
    actor: &Actor,
    arguments: &JsonObject,
) -> Result<Value, FoldError> {
    let input: PublishTaskPlanInput = parse(arguments)?;
    if let Some(candidate) = input.candidate {
        let candidate = candidate.for_draft(input.dry_run, input.summary, input.approval)?;
        return candidates::prepare(server, actor, PlanSource::Draft(&input.draft), candidate)
            .await;
    }
    let mode = if input.dry_run {
        PublishMode::DryRun
    } else {
        PublishMode::Publish {
            summary: input.summary.as_deref().unwrap_or_default(),
            approval: input.approval.as_deref().unwrap_or_default(),
        }
    };
    let published = server
        .tasks
        .publish_task_plan(actor, &input.draft, mode, plan_registry(server))
        .await
        .map_err(from_task)?;
    Ok(match published {
        Published::DryRun { tasks, problems } => plan_preview(Some(&input.draft), tasks, &problems),
        Published::Created(created) => json!({
            "plan": input.draft,
            "tasks": created.into_iter().map(|(key, id, status)| json!({"key": key, "id": id, "status": status.as_str()})).collect::<Vec<_>>(),
        }),
    })
}

fn plan_preview(draft: Option<&str>, tasks: usize, problems: &[FoldError]) -> Value {
    let mut value = json!({
        "tasks": tasks,
        "ready": problems.is_empty(),
        "problems": problems.iter().map(problem_json).collect::<Vec<_>>(),
    });
    if let Some(name) = draft {
        value["draft"] = json!(name);
    }
    value
}

async fn get_task_plan(
    server: &FoldServer,
    actor: &Actor,
    arguments: &JsonObject,
) -> Result<Value, FoldError> {
    let input: GetTaskPlanInput = parse(arguments)?;
    let Some(name) = input.name else {
        let plans = server.tasks.task_plans(actor).await.map_err(from_task)?;
        return Ok(json!({"plans": plans.iter().map(|summary| json!({
            "name": summary.plan.name,
            "state": plan_state(summary.plan.state),
            "author": plan_author(&summary.plan.author),
            "tasks": summary.tasks,
        })).collect::<Vec<_>>()}));
    };
    let detail = server
        .tasks
        .task_plan(actor, &name)
        .await
        .map_err(from_task)?;
    let plan = &detail.plan;
    let mut value = json!({
        "name": plan.name,
        "state": plan_state(plan.state),
        "author": plan_author(&plan.author),
    });
    if let Some(summary) = &plan.summary {
        value["summary"] = json!(summary);
    }
    if let Some((approval, _)) = &plan.approval {
        value["approval"] = json!(approval);
    }
    value["tasks"] = match &detail.content {
        PlanContent::Draft(tasks) => tasks.iter().map(draft_task_json).collect(),
        PlanContent::Published(tasks) => tasks
            .iter()
            .map(|(key, id)| json!({"key": key, "id": id}))
            .collect(),
    };
    Ok(value)
}

/// A planned task of a draft in short form: an empty list or a missing parent is left out.
fn draft_task_json(task: &PlannedTask) -> Value {
    let mut value = json!({"key": task.key, "title": task.title.as_str()});
    let reference = |reference: &PlanRef| match reference {
        PlanRef::Existing(id) => id.to_string(),
        PlanRef::Key(key) => key.clone(),
    };
    if !task.needs.is_empty() {
        value["needs"] = task.needs.iter().map(reference).collect();
    }
    if let Some(parent) = &task.parent {
        value["parent"] = json!(reference(parent));
    }
    if !task.labels.is_empty() {
        value["labels"] = task.labels.iter().map(LabelName::as_str).collect();
    }
    if task.kind != TaskKind::Proposal {
        value["kind"] = json!(task.kind.as_str());
    }
    if task.feature {
        value["feature"] = json!(true);
    }
    value
}

fn plan_state(state: PlanState) -> &'static str {
    match state {
        PlanState::Drafting => "drafting",
        PlanState::Published => "published",
    }
}

fn plan_author(author: &PlanAuthor) -> String {
    match author {
        PlanAuthor::Agent(name) => name.to_string(),
        PlanAuthor::Human(name) => format!("human:{name}"),
    }
}

async fn discard_task_plan(
    server: &FoldServer,
    actor: &Actor,
    arguments: &JsonObject,
) -> Result<Value, FoldError> {
    let input: DiscardTaskPlanInput = parse(arguments)?;
    let discarded = server
        .tasks
        .discard_draft(actor, &input.draft)
        .await
        .map_err(from_task)?;
    Ok(json!({"draft": input.draft, "discarded": discarded}))
}

async fn update_task(
    server: &FoldServer,
    actor: &Actor,
    arguments: &JsonObject,
) -> Result<Value, FoldError> {
    let tasks = &server.tasks;
    let input: UpdateTaskInput = parse(arguments)?;
    let patch = TaskPatch {
        title: input.title.as_deref().map(TaskTitle::parse).transpose()?,
        description: input.description.map(TaskDescription::new),
        labels: input.labels.as_deref().map(label_names).transpose()?,
        model: model_change(input.model, input.clear_model)?,
        feature: input.feature,
        expected_paths: input
            .expected_paths
            .as_deref()
            .map(|paths| tool_expected_paths(paths, UPDATE_TASK))
            .transpose()?,
    };
    let view = tasks
        .update_task(actor, id(&input.id)?, patch)
        .await
        .map_err(from_task)?;
    Ok(json!({"id": view.id}))
}

async fn delete_task(
    server: &FoldServer,
    actor: &Actor,
    arguments: &JsonObject,
) -> Result<Value, FoldError> {
    let tasks = &server.tasks;
    let input: TaskIdInput = parse(arguments)?;
    let task: TaskId = id(&input.id)?;
    tasks.delete_task(actor, task).await.map_err(from_task)?;
    Ok(json!({"id": task}))
}

async fn archive_task(
    server: &FoldServer,
    actor: &Actor,
    arguments: &JsonObject,
) -> Result<Value, FoldError> {
    let tasks = &server.tasks;
    let input: TaskIdInput = parse(arguments)?;
    let view = tasks
        .archive_task(actor, id(&input.id)?)
        .await
        .map_err(from_task)?;
    Ok(json!({"id": view.id}))
}

async fn add_dependency(
    server: &FoldServer,
    actor: &Actor,
    arguments: &JsonObject,
) -> Result<Value, FoldError> {
    let tasks = &server.tasks;
    let input: DependencyInput = parse(arguments)?;
    let edge = tasks
        .add_dependency(actor, id(&input.task)?, id(&input.needs)?)
        .await
        .map_err(from_task)?;
    Ok(json!({"task": edge.task, "needs": edge.needs}))
}

async fn remove_dependency(
    server: &FoldServer,
    actor: &Actor,
    arguments: &JsonObject,
) -> Result<Value, FoldError> {
    let tasks = &server.tasks;
    let input: DependencyInput = parse(arguments)?;
    let (task, needs): (TaskId, TaskId) = (id(&input.task)?, id(&input.needs)?);
    tasks
        .remove_dependency(actor, task, needs)
        .await
        .map_err(from_task)?;
    Ok(json!({"task": task, "needs": needs}))
}

async fn add_checklist_item(
    server: &FoldServer,
    actor: &Actor,
    arguments: &JsonObject,
) -> Result<Value, FoldError> {
    let tasks = &server.tasks;
    let input: AddChecklistItemInput = parse(arguments)?;
    let item = NewChecklistItem {
        content: item_content(input.text.as_deref(), input.linked_task.as_deref())?,
        checklist: input
            .checklist
            .as_deref()
            .map(ChecklistName::parse)
            .transpose()?,
    };
    let view = tasks
        .add_checklist_item(actor, id(&input.task)?, item)
        .await
        .map_err(from_task)?;
    Ok(json!({"item": view.id, "checklist": view.checklist.as_str()}))
}

async fn update_checklist_item(
    server: &FoldServer,
    actor: &Actor,
    arguments: &JsonObject,
) -> Result<Value, FoldError> {
    let tasks = &server.tasks;
    let input: UpdateChecklistItemInput = parse(arguments)?;
    let patch = ChecklistItemPatch {
        text: input.text.as_deref().map(StepText::parse).transpose()?,
        done: input.done,
    };
    let view = tasks
        .update_checklist_item(actor, id(&input.id)?, patch)
        .await
        .map_err(from_task)?;
    Ok(json!({"item": view.id}))
}

async fn move_checklist_item(
    server: &FoldServer,
    actor: &Actor,
    arguments: &JsonObject,
) -> Result<Value, FoldError> {
    let tasks = &server.tasks;
    let input: MoveChecklistItemInput = parse(arguments)?;
    let checklist = input
        .checklist
        .as_deref()
        .map(ChecklistName::parse)
        .transpose()?;
    let item: ChecklistItemId = id(&input.id)?;
    let view = tasks
        .move_checklist_item(actor, item, Some(input.position), checklist)
        .await
        .map_err(from_task)?;
    Ok(json!({"item": view.id, "checklist": view.checklist.as_str()}))
}

async fn remove_checklist_item(
    server: &FoldServer,
    actor: &Actor,
    arguments: &JsonObject,
) -> Result<Value, FoldError> {
    let tasks = &server.tasks;
    let input: ChecklistItemIdInput = parse(arguments)?;
    let item: ChecklistItemId = id(&input.id)?;
    tasks
        .remove_checklist_item(actor, item)
        .await
        .map_err(from_task)?;
    Ok(json!({"item": item}))
}

async fn create_label(
    server: &FoldServer,
    actor: &Actor,
    arguments: &JsonObject,
) -> Result<Value, FoldError> {
    let tasks = &server.tasks;
    let input: CreateLabelInput = parse(arguments)?;
    let color: LabelColor = input.color.parse()?;
    let label = tasks
        .create_label(actor, LabelName::parse(&input.name)?, color)
        .await
        .map_err(from_task)?;
    Ok(json!({"label": label.name.as_str()}))
}

async fn claim_task(
    server: &FoldServer,
    actor: &Actor,
    arguments: &JsonObject,
) -> Result<Value, FoldError> {
    let tasks = &server.tasks;
    let input: TaskIdInput = parse(arguments)?;
    let claimed = tasks
        .claim_task(actor, id(&input.id)?)
        .await
        .map_err(from_task)?;
    Ok(claimed_json(&claimed))
}

async fn release_task(
    server: &FoldServer,
    actor: &Actor,
    arguments: &JsonObject,
) -> Result<Value, FoldError> {
    let tasks = &server.tasks;
    let input: TaskIdInput = parse(arguments)?;
    let task: TaskId = id(&input.id)?;
    tasks.release_task(actor, task).await.map_err(from_task)?;
    Ok(claim_json(task, None))
}

async fn takeover_claim(
    server: &FoldServer,
    actor: &Actor,
    arguments: &JsonObject,
) -> Result<Value, FoldError> {
    let tasks = &server.tasks;
    let input: TaskIdInput = parse(arguments)?;
    let claimed = tasks
        .takeover_claim(actor, id(&input.id)?)
        .await
        .map_err(from_task)?;
    Ok(claimed_json(&claimed))
}

/// The `claims near stale` part of the footer: the unreleased claims of the calling agent's worker that are near the end of their lease. Every recorded call renews those claims, so the count is taken as the call arrives: it tells an agent that it went quiet long enough for its claims to near stale, even though the call itself renews them.
pub struct ClaimsNearStaleFooter {
    agents: AgentService,
    tasks: TaskService,
}

impl ClaimsNearStaleFooter {
    pub fn new(agents: AgentService, tasks: TaskService) -> Self {
        Self { agents, tasks }
    }
}

impl FooterSource for ClaimsNearStaleFooter {
    fn before_call(&self) -> bool {
        true
    }

    fn count<'a>(
        &'a self,
        session: &'a SessionContext,
    ) -> Pin<Box<dyn Future<Output = FooterCounts> + Send + 'a>> {
        footer::single(FooterPart::ClaimsNearStale, async move {
            if session.agent.is_none() {
                return 0;
            }
            let agent = match self.agents.require_agent(session).await {
                Ok(agent) => agent,
                Err(error) => {
                    tracing::warn!(
                        code = from_agent(error).code(),
                        "could not count claims near stale"
                    );
                    return 0;
                }
            };
            match self.tasks.claims_near_stale(agent.id).await {
                Ok(count) => count,
                Err(error) => {
                    tracing::warn!(
                        code = from_task(error).code(),
                        "could not count claims near stale"
                    );
                    0
                }
            }
        })
    }
}

async fn report_task(
    server: &FoldServer,
    actor: &Actor,
    arguments: &JsonObject,
) -> Result<Value, FoldError> {
    let input: TaskNoteInput = parse(arguments)?;
    let view = server
        .tasks
        .report_task(actor, id(&input.id)?, &input.note)
        .await
        .map_err(from_task)?;
    Ok(json!({"id": view.id, "status": view.status.as_str()}))
}

async fn complete_task(
    server: &FoldServer,
    actor: &Actor,
    arguments: &JsonObject,
) -> Result<Value, FoldError> {
    let input: TaskIdInput = parse(arguments)?;
    let view = server
        .tasks
        .complete_task(actor, id(&input.id)?)
        .await
        .map_err(from_task)?;
    Ok(json!({"id": view.id, "status": view.status.as_str()}))
}

/// The user's words of a correction, parsed when given; the policy refuses the main agent without them.
fn user_words(input: &UserCorrectionInput) -> Result<Option<UserWords>, FoldError> {
    input
        .user_words
        .as_deref()
        .map(UserWords::parse)
        .transpose()
}

async fn back_to_todo(
    server: &FoldServer,
    actor: &Actor,
    arguments: &JsonObject,
) -> Result<Value, FoldError> {
    let input: UserCorrectionInput = parse(arguments)?;
    let task = id(&input.task)?;
    let words = user_words(&input)?;
    let sent = server
        .agents
        .back_to_todo(actor, task, words.as_ref())
        .await
        .map_err(from_agent)?;
    Ok(json!({
        "task": sent.task,
        "status": sent.status.as_str(),
        "released": sent.released.as_str(),
        "stopped": sent.stopped,
        "workspace": sent.workspace,
        "proposal": sent.proposal,
    }))
}

async fn reopen_task(
    server: &FoldServer,
    actor: &Actor,
    arguments: &JsonObject,
) -> Result<Value, FoldError> {
    let input: ReopenTaskInput = parse(arguments)?;
    let task = id(&input.task)?;
    let words = input
        .user_words
        .as_deref()
        .map(UserWords::parse)
        .transpose()?;
    let fields = ReopenFields {
        defect: input.defect,
        how_found: input.how_found,
        evidence: input.evidence,
        description: input.description,
    };
    let view = server
        .tasks
        .reopen_task(actor, task, words.as_ref(), &fields)
        .await
        .map_err(from_task)?;
    Ok(json!({"task": view.id, "status": view.status.as_str()}))
}

async fn record_flow_test(
    server: &FoldServer,
    actor: &Actor,
    arguments: &JsonObject,
) -> Result<Value, FoldError> {
    let input: RecordFlowTestInput = parse(arguments)?;
    let recorded = server
        .tasks
        .record_flow_test(
            actor,
            id(&input.task)?,
            FlowTestReport {
                origin: input
                    .origin
                    .as_ref()
                    .and_then(Value::as_str)
                    .unwrap_or_default(),
                copy: input.copy.as_ref().and_then(Value::as_str),
                passed: input.passed,
                evidence: &input.evidence,
            },
        )
        .await
        .map_err(from_task)?;
    let result = if recorded.passed {
        RESULT_PASSED
    } else {
        RESULT_FAILED
    };
    Ok(json!({"task": recorded.task, "result": result, "done": recorded.done}))
}

async fn set_hold(
    server: &FoldServer,
    actor: &Actor,
    arguments: &JsonObject,
) -> Result<Value, FoldError> {
    let input: SetHoldInput = parse(arguments)?;
    let view = server
        .tasks
        .set_hold(actor, id(&input.id)?, &input.reason)
        .await
        .map_err(from_task)?;
    let mut result = json!({"id": view.id, "hold": view.hold.is_some()});
    if crate::services::tasks::reason_names_task(&input.reason) {
        result["hint"] = json!(crate::services::tasks::HOLD_NAMES_TASK_HINT);
    }
    Ok(result)
}

async fn clear_hold(
    server: &FoldServer,
    actor: &Actor,
    arguments: &JsonObject,
) -> Result<Value, FoldError> {
    let input: TaskIdInput = parse(arguments)?;
    let view = server
        .tasks
        .clear_hold(actor, id(&input.id)?)
        .await
        .map_err(from_task)?;
    Ok(json!({"id": view.id, "hold": view.hold.is_some()}))
}

fn task_ids(tasks: &[String]) -> Result<Vec<TaskId>, FoldError> {
    tasks.iter().map(|task| id(task)).collect()
}

fn watch_json(view: &WatchView) -> Value {
    json!({"watching": view.watching, "done": view.done})
}

async fn watch_tasks(
    server: &FoldServer,
    actor: &Actor,
    arguments: &JsonObject,
) -> Result<Value, FoldError> {
    let input: WatchTasksInput = parse(arguments)?;
    let view = server
        .tasks
        .watch_tasks(
            actor,
            &task_ids(&input.tasks)?,
            input.notify.map(|notify| match notify {
                WatchNotifyInput::Each => WatchNotify::Each,
                WatchNotifyInput::Last => WatchNotify::Last,
            }),
        )
        .await
        .map_err(from_task)?;
    Ok(watch_json(&view))
}

fn unwatch_tasks(
    server: &FoldServer,
    actor: &Actor,
    arguments: &JsonObject,
) -> Result<Value, FoldError> {
    let input: UnwatchTasksInput = parse(arguments)?;
    let tasks = input.tasks.as_deref().map(task_ids).transpose()?;
    let view = server
        .tasks
        .unwatch_tasks(actor, tasks.as_deref())
        .map_err(from_task)?;
    Ok(json!({"watching": view.watching}))
}

async fn send_back_task(
    server: &FoldServer,
    actor: &Actor,
    arguments: &JsonObject,
) -> Result<Value, FoldError> {
    let input: TaskNoteInput = parse(arguments)?;
    let view = server
        .tasks
        .send_back_task(actor, id(&input.id)?, &input.note)
        .await
        .map_err(from_task)?;
    Ok(json!({"id": view.id, "status": view.status.as_str()}))
}

/// A null or an empty list, which the short form of `get_task_graph` leaves out of a task.
fn is_empty(value: &Value) -> bool {
    value.is_null() || value.as_array().is_some_and(Vec::is_empty)
}
