use std::str::FromStr;

use fold_core::{CheckpointId, FoldError, RevisionId, TaskId, WorkerName, WorkspaceId, codes};
use fold_vcs::compare::{FileChange, FileDiff};
use fold_vcs::diff::{Hunk, LineKind};
use rmcp::handler::server::common::schema_for_type;
use rmcp::model::{JsonObject, Tool};
use rmcp::schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

use super::error::from_workspace;
use super::{FoldServer, parse};
use crate::services::reviews::checks::SetupOutcome;
use crate::services::workspaces::{
    ChangesView, CheckoutChanges, RevisionSummary, SharedFileChange, StateRef, StateSummary,
    TextEdit, WorkspaceChanges, WorkspaceRef,
};

pub const GET_REPOSITORY_STATE: &str = "get_repository_state";
pub const GET_REVISION: &str = "get_revision";
pub const COMPARE_REVISIONS: &str = "compare_revisions";

pub const CREATE_WORKSPACE: &str = "create_workspace";
pub const GET_WORKSPACE: &str = "get_workspace";
pub const GET_WORKSPACE_CHANGES: &str = "get_workspace_changes";
pub const RECORD_CHECKPOINT: &str = "record_checkpoint";
pub const LIST_CHECKPOINTS: &str = "list_checkpoints";
pub const RESTORE_CHECKPOINT: &str = "restore_checkpoint";
pub const RECORD_CHANGES: &str = "record_changes";
pub const SYNC_WORKSPACE: &str = "sync_workspace";
pub const ABANDON_WORKSPACE: &str = "abandon_workspace";
pub const OPEN_MAIN_WORKSPACE: &str = "open_main_workspace";
pub const ADD_EXCLUDE_PATTERNS: &str = "add_exclude_patterns";
pub const SETTLE_AGENT_CHANGES: &str = "settle_agent_changes";
pub const SHARE_PATHS: &str = "share_paths";
pub const CHANGE_SHARED_FILE: &str = "change_shared_file";
pub const CREATE_MAIN_COPY: &str = "create_main_copy";
pub const REMOVE_MAIN_COPY: &str = "remove_main_copy";

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct GetRepositoryStateInput {}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct GetRevisionInput {
    /// The revision, such as r17.
    pub r: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct CompareRevisionsInput {
    /// The old side: a revision r<n>, a changeset C-<n>, a checkpoint ck-<n> or the working files of a workspace ws-<n>.
    pub from: String,
    /// The new side, in the same forms as from.
    pub to: String,
    /// One changed file, such as src/lib.rs. With it the result holds that file's hunks; without it, the list of changed files.
    #[serde(default)]
    pub path: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct CreateWorkspaceInput {
    /// The task to work on, such as T-12. The create claims it for your worker when nobody holds it.
    pub task: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct GetWorkspaceInput {
    /// The workspace, such as ws-9. Give ws or task, not both.
    #[serde(default)]
    pub ws: Option<String>,
    /// A task such as T-12, to read its live workspace, or its newest one when none is live. A task without any workspace gives workspace null and a hint to call create_workspace.
    #[serde(default)]
    pub task: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct GetWorkspaceChangesInput {
    /// The workspace, such as ws-9: a task workspace, or a review checkout of your own.
    pub ws: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct RecordCheckpointInput {
    /// Your workspace, such as ws-9.
    pub ws: String,
    /// A short note to find the checkpoint again, at most 200 characters.
    #[serde(default)]
    pub label: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct ListCheckpointsInput {
    /// The workspace, such as ws-9.
    pub ws: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct RestoreCheckpointInput {
    /// The checkpoint to put back, such as ck-88. Its workspace gets its files and its base revision.
    pub ck: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct RecordChangesInput {
    /// Your workspace, such as ws-9.
    pub ws: String,
    /// What the changes do and why, 1 to 2000 characters.
    pub message: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct SyncWorkspaceInput {
    /// Your workspace, such as ws-9.
    pub ws: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct AbandonWorkspaceInput {
    /// Your workspace, such as ws-9.
    pub ws: String,
    /// Why you stop, 1 to 500 characters. Other agents read it in the workspace.abandoned event.
    pub reason: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct OpenMainWorkspaceInput {}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct AddExcludePatternsInput {
    /// The patterns to add to .fold/exclude, each one line of .gitignore syntax, such as build/ or *.log. A pattern the file lists already is left out.
    pub patterns: Vec<String>,
}

/// What `settle_agent_changes` does with the files workers changed in the project folder.
#[derive(Debug, Clone, Copy, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
#[serde(rename_all = "snake_case")]
pub enum SettleChoice {
    /// Only show the files and the agents.
    List,
    /// Let the files count as the user's own unrecorded changes, which `fld record` records.
    Ignore,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct SettleAgentChangesInput {
    /// list or ignore. Ignore only when the user chose it; recording the files is the user's own `fld record`, and putting them aside is the user's own `fld restore <paths>`.
    pub choice: SettleChoice,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct SharePathsInput {
    /// Ignored files or folders to share, each relative to the project folder, such as design/ or docs/spec.pdf. A path that is shared already is left out.
    pub paths: Vec<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct ChangeSharedFileInput {
    /// The shared file, relative to the project folder, such as design/notes.md: a path from share_paths or a file in a shared folder. A file that does not exist yet is made when its folder exists inside a shared folder.
    pub path: String,
    /// The whole new text of the file. Give content or edits, never both.
    #[serde(default)]
    pub content: Option<String>,
    /// Exact replacements in the file's text, made in order. Each old_text occurs once in the text as the edits before it left it. Give edits or content, never both.
    #[serde(default)]
    pub edits: Option<Vec<TextEditInput>>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct TextEditInput {
    /// The text to replace. It occurs exactly once; add text around it when it does not.
    pub old_text: String,
    /// The text that takes its place; empty removes old_text.
    pub new_text: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct CreateMainCopyInput {}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct RemoveMainCopyInput {
    /// The name of the copy that create_main_copy gave, such as r812-1; never a path.
    pub copy: String,
}

pub fn tools() -> Vec<Tool> {
    vec![
        Tool::new(
            GET_REPOSITORY_STATE,
            "Show the head of main, the path of the read-only main directory, the newest 10 revisions and, while Git sync is on, `git`: the local Git branch that integrations are committed to and each remote with the remote branch main is pushed to. fold's own line is always main; the Git branch names can differ. git is null without Git sync or while .fold/config.toml cannot be read.",
            schema_for_type::<GetRepositoryStateInput>(),
        ),
        Tool::new(
            GET_REVISION,
            "Show one main revision: its parent, tree, task and proposal, and the files it changed against its parent with totals. No hunks; use compare_revisions with a path for those.",
            schema_for_type::<GetRevisionInput>(),
        ),
        Tool::new(
            COMPARE_REVISIONS,
            "Compare two states: revisions, changesets, checkpoints or the working files of a workspace. Lists the changed files with line counts, or one file's hunks when you pass path, in the form get_proposal_diff describes: a header \"@@ -old_start,old_lines +new_start,new_lines @@\" and one string per line: a mark (space, - or +), the line's number, a space and the text. Use the number on the line: a removed line has its old number, a context or added line its new number.",
            schema_for_type::<CompareRevisionsInput>(),
        ),
        Tool::new(
            CREATE_WORKSPACE,
            "Create the task workspace for a task: a copy of main under .fold/ws/ where you make your changes. It claims the task for your worker, unless your worker holds the claim already, and moves it to In Progress; the claim follows the rules of claim_task, so a worker that fold started gets worker_claim_denied for a task its lead did not give it. A workspace left by a worker that released the task is adopted instead, with its files as they are, and adopted is true. The call waits for the [setup] of fold-checks.toml in the new folder, when its for holds the folder's kind: setup is passed, failed, timed_out or none (no setup to run); a failure does not refuse the call, and setup_failure gives its code (workspace_setup_failed or workspace_setup_timed_out), exit_code, the end of its log and a hint. When the workspace closes, fold runs the [cleanup] of its newest recorded tree before it removes the folder.",
            schema_for_type::<CreateWorkspaceInput>(),
        ),
        Tool::new(
            GET_WORKSPACE,
            "Read a workspace by id or by task: state, path, base revision, owner, conflicted paths, changed file count, last activity and the newest checkpoint and changeset. A task that never had a workspace gives workspace null and a hint to call create_workspace.",
            schema_for_type::<GetWorkspaceInput>(),
        ),
        Tool::new(
            GET_WORKSPACE_CHANGES,
            "Scan a workspace now and list its working changes against its base revision: a summary line, each changed file with its kind and line counts, the last activity time, the checkpoint count and the open proposal. These are unrecorded changes, not history. It also reads a review checkout of your own, against the checkout's base revision, with kind review_checkout and totals in place of the summary line; a checkout of another agent is workspace_not_found, as for an unknown id.",
            schema_for_type::<GetWorkspaceChangesInput>(),
        ),
        Tool::new(
            RECORD_CHECKPOINT,
            "Record the current files of your workspace as a checkpoint you can restore later.",
            schema_for_type::<RecordCheckpointInput>(),
        ),
        Tool::new(
            LIST_CHECKPOINTS,
            "List the checkpoints of a workspace, newest first.",
            schema_for_type::<ListCheckpointsInput>(),
        ),
        Tool::new(
            RESTORE_CHECKPOINT,
            "Put the files and the base revision of a checkpoint back into your workspace. A safety checkpoint of the current files is taken first, so the restore can be undone. When the restore writes a path that the files pattern of the [setup] of fold-checks.toml matches, the call runs the setup again and waits for it: setup is passed, failed, timed_out or none, and setup_failure gives the code, exit_code, end of the log and hint of a failure.",
            schema_for_type::<RestoreCheckpointInput>(),
        ),
        Tool::new(
            RECORD_CHANGES,
            "Record the files of your workspace as a changeset with a message. Refused while a conflicted file still holds conflict markers or a .fold-main file. On your main workspace, replaces names the earlier changeset that the new one replaces as the change to submit.",
            schema_for_type::<RecordChangesInput>(),
        ),
        Tool::new(
            SYNC_WORKSPACE,
            "Merge the current main into your workspace. A checkpoint is taken first; a conflicting text file gets conflict markers, and any other conflict keeps your version with main's side beside it as <path>.fold-main. When main's changes touch a path that the files pattern of the [setup] of fold-checks.toml matches, the call runs the setup again and waits for it; a setup without files does not run. setup is passed, failed, timed_out or none, and setup_failure gives the code, exit_code, end of the log and hint of a failure.",
            schema_for_type::<SyncWorkspaceInput>(),
        ),
        Tool::new(
            ABANDON_WORKSPACE,
            "Give up your workspace: it closes, and the task goes back to Todo or Backlog. Its files and your claim stay.",
            schema_for_type::<AbandonWorkspaceInput>(),
        ),
        Tool::new(
            OPEN_MAIN_WORKSPACE,
            "Main agent only. Open the main workspace: a copy of main under .fold/ws/ that belongs to no task, for a change the user asks you to make yourself, such as the initial setup or a small docs change. Edit, build and test there, then call record_changes, show the user the diff and a summary, and call submit_main_change only after the user's explicit OK. While the main workspace is open this returns it with reused true. When a human change from the project folder conflicts with main, human_change names it; a new main workspace then holds the human's files with main merged in and conflict markers, which you resolve with the user before you record.",
            schema_for_type::<OpenMainWorkspaceInput>(),
        ),
        Tool::new(
            ADD_EXCLUDE_PATTERNS,
            "Main agent only, when the user asks. Add patterns to .fold/exclude, the project's local ignore rules: paths that are never recorded, imported or proposed and that Git leaves out too, without a change to .gitignore or .foldignore. A ! line in .gitignore or .foldignore brings a path back.",
            schema_for_type::<AddExcludePatternsInput>(),
        ),
        Tool::new(
            SETTLE_AGENT_CHANGES,
            "Main agent only. The files a supervised worker changed in the project folder during one of its tool calls, which fold does not offer as the user's change: list them with their agents, or, when the user chose it, ignore them (they count as the user's own unrecorded change). The user records them with fld record, or puts them into a new stash entry and brings main's version back with fld restore and the paths.",
            schema_for_type::<SettleAgentChangesInput>(),
        ),
        Tool::new(
            SHARE_PATHS,
            "Main agent only, when the user asks. Share ignored files or folders of the project folder, such as design files, with every workspace through read-only links: each workspace gets a link to the project folder's copy at its next create or sync, and workers read it but never change it. A shared path must be in the project folder and left out by .gitignore, .foldignore or .fold/exclude; fold never shares one the user did not choose, because many ignored files are secrets.",
            schema_for_type::<SharePathsInput>(),
        ),
        Tool::new(
            CHANGE_SHARED_FILE,
            "Only the main agent, the session with the main tag: any other session, also one opened by hand, gets main_agent_required, and a human changes a shared file by hand in the project folder. Change a shared text file in the project folder, with its whole new content or with exact replacements, and nothing else: no approval of a diff is needed because main never tracks a shared file. The path must be a shared path (see share_paths) or a file in a shared folder, with no symbolic link on the way, and the text at most 1 MiB. Every workspace sees the new content at once through its read-only link, so no sync is needed. fold does not report the change as a worker's change. The result names the path, the sizes and the number of edits, never the content.",
            schema_for_type::<ChangeSharedFileInput>(),
        ),
        Tool::new(
            CREATE_MAIN_COPY,
            "Main agent only. Make an isolated copy of main before a flow test. Returns copy (a unique name such as r812-1), origin (the reference to that exact capture), path (absolute), revision and holds (the shared paths copied). Keep copy and origin together for record_flow_test. Run [preview] only in the copy, never in the project folder. The copy contains the tracked files at that revision and real copies of shared paths, not other ignored files such as installed dependencies. Later integrations never change it. An unreadable shared path is workspace_io with the path. Stop the preview and call remove_main_copy after testing. Copies older than 24 hours are removed at the next create and when fold opens the project.",
            schema_for_type::<CreateMainCopyInput>(),
        ),
        Tool::new(
            REMOVE_MAIN_COPY,
            "Main agent only. Remove a copy of main that create_main_copy made, after the [preview] down command ran in it. The origin remains available and the name is never reused. A name that is no copy name is invalid_id; a copy that is not there is workspace_not_found; a removal that fails, such as of files a container owns, is workspace_io with the path.",
            schema_for_type::<RemoveMainCopyInput>(),
        ),
    ]
}

fn revision_line(summary: &RevisionSummary) -> Value {
    json!({
        "r": summary.number,
        "created_at": summary.created_at.as_millis(),
        "task": summary.task,
        "proposal": summary.proposal,
        "title": summary.title,
    })
}

pub(super) fn file_line(file: &FileChange) -> Value {
    let mut line = json!({
        "path": file.path.to_string(),
        "change": file.change.as_str(),
        "added": file.added_lines,
        "removed": file.removed_lines,
    });
    if let Some(old) = &file.old_path {
        line["old_path"] = json!(old.to_string());
    }
    if file.binary {
        line["binary"] = json!(true);
    }
    line
}

fn changes_value(changes: &WorkspaceChanges) -> Value {
    let view = &changes.live.view;
    let files: Vec<Value> = view
        .files
        .iter()
        .map(|file| {
            let mut line = json!({
                "path": file.path,
                "change": file.change,
                "added": file.added_lines,
                "removed": file.removed_lines,
            });
            if let Some(old) = &file.previous_path {
                line["old_path"] = json!(old);
            }
            if file.binary {
                line["binary"] = json!(true);
            }
            line
        })
        .collect();
    let mut value = json!({
        "workspace": view.workspace.to_string(),
        "base": view.base.to_string(),
        "summary": view.summary,
        "files": files,
        "last_activity_at": view.last_activity_at,
        "checkpoints": view.checkpoints.len(),
        "proposal": view.proposal.map(|id| id.to_string()),
    });
    let warnings = &changes.live.warnings;
    if !warnings.is_empty() {
        value["unreadable"] = json!(
            warnings
                .iter()
                .map(|warning| warning.path.to_string())
                .collect::<Vec<_>>()
        );
    }
    if let Some(checkpoint) = changes.unfinished {
        value["unfinished_write"] = json!(checkpoint.to_string());
    }
    value
}

fn checkout_changes_value(changes: &CheckoutChanges) -> Value {
    let comparison = &changes.comparison;
    let mut value = json!({
        "workspace": changes.workspace.to_string(),
        "kind": "review_checkout",
        "base": changes.base.to_string(),
        "files": comparison.files.iter().map(file_line).collect::<Vec<_>>(),
        "totals": {
            "files": comparison.totals.files,
            "added": comparison.totals.added_lines,
            "removed": comparison.totals.removed_lines,
        },
        "proposal": changes.proposal.map(|id| id.to_string()),
    });
    if !comparison.warnings.is_empty() {
        value["unreadable"] = json!(
            comparison
                .warnings
                .iter()
                .map(|warning| warning.path.to_string())
                .collect::<Vec<_>>()
        );
    }
    value
}

fn state_line(state: &StateSummary) -> Value {
    let mut line = json!({ "id": state.label, "kind": state.kind.as_str() });
    if let Some(base) = state.base {
        line["base"] = json!(base);
    }
    if let Some(task) = state.task {
        line["task"] = json!(task);
    }
    if let Some(worker) = &state.worker {
        line["worker"] = json!(worker);
    }
    line
}

/// One file's hunks, as `compare_revisions` and `get_proposal_diff` give them with a path.
pub(super) fn file_diff_value(diff: &FileDiff) -> Value {
    let mut value = json!({
        "path": diff.path.to_string(),
        "change": diff.change.as_str(),
        "binary": diff.binary,
        "hunks": diff.hunks.iter().map(hunk_value).collect::<Vec<_>>(),
    });
    if let Some(old) = &diff.old_path {
        value["old_path"] = json!(old.to_string());
    }
    if diff.too_large {
        value["too_large"] = json!(true);
    }
    value
}

/// The line after a hunk line whose file ends without a line terminator, as unified diffs write it.
const NO_NEWLINE: &str = "\\ No newline at end of file";

/// A hunk in the unified diff form: a header with the first line number and the line count of each side, and each line as one string: its mark (` ` context, `-` removed, `+` added), its line number, a space and its text with its terminator. A removed line carries its old-side number and the other lines their new-side number, so a reviewer places a comment without counting lines.
fn hunk_value(hunk: &Hunk) -> Value {
    let mut lines = Vec::with_capacity(hunk.lines.len());
    for line in &hunk.lines {
        let (mark, number) = match line.kind {
            LineKind::Context => (' ', line.new_no),
            LineKind::Added => ('+', line.new_no),
            LineKind::Removed => ('-', line.old_no),
        };
        let number = number.unwrap_or_default();
        lines.push(format!("{mark}{number} {}", line.text));
        if line.no_newline {
            lines.push(NO_NEWLINE.to_owned());
        }
    }
    json!({
        "header": format!(
            "@@ -{},{} +{},{} @@",
            hunk.old_start, hunk.old_lines, hunk.new_start, hunk.new_lines
        ),
        "lines": lines,
    })
}

pub async fn get_repository_state(
    server: &FoldServer,
    arguments: &JsonObject,
) -> Result<Value, FoldError> {
    let _: GetRepositoryStateInput = parse(arguments)?;
    let state = server
        .workspaces
        .get_repository_state()
        .await
        .map_err(from_workspace)?;
    Ok(json!({
        "head": state.head,
        "main_path": state.main_path.to_string_lossy(),
        "recent": state.recent.iter().map(revision_line).collect::<Vec<_>>(),
        "git": state.git.as_ref().map(|git| json!({
            "branch": git.branch,
            "remotes": git.remotes.iter().map(|remote| json!({
                "name": remote.name,
                "branch": remote.branch,
                "push_on_integrate": remote.push_on_integrate,
            })).collect::<Vec<_>>(),
        })),
    }))
}

pub async fn get_revision(server: &FoldServer, arguments: &JsonObject) -> Result<Value, FoldError> {
    let input: GetRevisionInput = parse(arguments)?;
    let number: RevisionId = input.r.parse()?;
    let detail = server
        .workspaces
        .get_revision(number)
        .await
        .map_err(from_workspace)?;
    let summary = &detail.summary;
    Ok(json!({
        "r": summary.number,
        "parent": summary.parent,
        "created_at": summary.created_at.as_millis(),
        "tree": summary.tree.to_string(),
        "task": summary.task,
        "proposal": summary.proposal,
        "commit": summary.commit,
        "files": detail.files.iter().map(file_line).collect::<Vec<_>>(),
        "totals": {
            "files": detail.totals.files,
            "added": detail.totals.added_lines,
            "removed": detail.totals.removed_lines,
        },
    }))
}

pub async fn compare_revisions(
    server: &FoldServer,
    arguments: &JsonObject,
) -> Result<Value, FoldError> {
    let input: CompareRevisionsInput = parse(arguments)?;
    let from = StateRef::parse(&input.from)?;
    let to = StateRef::parse(&input.to)?;
    if let Some(path) = input.path {
        let diff = server
            .workspaces
            .diff_file(from, to, &path)
            .await
            .map_err(from_workspace)?;
        return Ok(file_diff_value(&diff));
    }
    let comparison = server
        .workspaces
        .compare_states(from, to)
        .await
        .map_err(from_workspace)?;
    Ok(json!({
        "from": state_line(&comparison.from),
        "to": state_line(&comparison.to),
        "files": comparison.files.iter().map(file_line).collect::<Vec<_>>(),
        "totals": {
            "files": comparison.totals.files,
            "added": comparison.totals.added_lines,
            "removed": comparison.totals.removed_lines,
        },
    }))
}

/// Adds what the `[setup]` of a folder did to a tool's `result`: `setup` (`passed`, `failed`, `timed_out` or `none`) and, after a failure or a timeout, `setup_failure` with the stable `code`, the `exit_code`, the end of the `log` and the `hint`.
pub(crate) fn setup_fields(result: &mut Value, setup: &SetupOutcome) {
    result["setup"] = json!(setup.as_str());
    if let SetupOutcome::Failed {
        code,
        exit_code,
        log,
        hint,
    } = setup
    {
        result["setup_failure"] = json!({
            "code": code,
            "exit_code": exit_code,
            "log": log,
            "hint": hint,
        });
    }
}

/// Runs one workspace tool for the session's agent, as its worker. `None` when `tool` is not a workspace tool.
pub async fn call(
    server: &FoldServer,
    tool: &str,
    arguments: &JsonObject,
) -> Result<Option<Value>, FoldError> {
    let value = match tool {
        CREATE_WORKSPACE => {
            let input: CreateWorkspaceInput = parse(arguments)?;
            let task = id::<TaskId>(&input.task, "task", "T-12")?;
            let actor = server.actor().await?;
            let (created, setup) = match &server.reviews {
                Some(reviews) => reviews.create_workspace(&actor, task).await,
                None => server
                    .workspaces
                    .create_workspace(&actor, task)
                    .await
                    .map(|created| (created, SetupOutcome::None)),
            }
            .map_err(from_workspace)?;
            let view = created.workspace;
            let mut result = json!({
                "workspace": view.id.to_string(),
                "path": view.path,
                "base": view.base.to_string(),
                "task": view.task.map(|task| task.to_string()),
                "adopted": created.adopted,
            });
            setup_fields(&mut result, &setup);
            result
        }
        GET_WORKSPACE => {
            let input: GetWorkspaceInput = parse(arguments)?;
            let target = match (input.ws.as_deref(), input.task.as_deref()) {
                (Some(ws), None) => WorkspaceRef::Workspace(id(ws, "ws", "ws-9")?),
                (None, Some(task)) => WorkspaceRef::Task(id(task, "task", "T-12")?),
                _ => {
                    return Err(FoldError::new(
                        codes::INVALID_REQUEST,
                        "give exactly one of ws and task",
                    )
                    .with_hint("call get_workspace with ws or with task"));
                }
            };
            let Some(details) = server
                .workspaces
                .details(target)
                .await
                .map_err(from_workspace)?
            else {
                return Ok(Some(json!({
                    "workspace": null,
                    "task": match target {
                        WorkspaceRef::Task(task) => Some(task.to_string()),
                        WorkspaceRef::Workspace(_) => None,
                    },
                    "hint": "the task has no workspace yet: call create_workspace(task) to start one",
                })));
            };
            let view = &details.workspace;
            json!({
                "workspace": view.id.to_string(),
                "state": view.state.as_str(),
                "path": view.path,
                "base": view.base.to_string(),
                "task": view.task.map(|task| task.to_string()),
                "worker": view.worker.as_ref().map(WorkerName::as_str),
                "conflicted": details.conflicted,
                "changed_files": view.changed_files,
                "last_activity_at": view.last_activity_at,
                "latest_checkpoint": details.latest_checkpoint.map(|id| id.to_string()),
                "latest_changeset": details.latest_changeset.map(|id| id.to_string()),
            })
        }
        GET_WORKSPACE_CHANGES => {
            let input: GetWorkspaceChangesInput = parse(arguments)?;
            let workspace = id::<WorkspaceId>(&input.ws, "ws", "ws-9")?;
            let actor = server.actor().await?;
            let changes = server
                .workspaces
                .changes_for(&actor, workspace)
                .await
                .map_err(from_workspace)?;
            match changes {
                ChangesView::Live(changes) => changes_value(&changes),
                ChangesView::Checkout(changes) => checkout_changes_value(&changes),
            }
        }
        RECORD_CHECKPOINT => {
            let input: RecordCheckpointInput = parse(arguments)?;
            let workspace = id::<WorkspaceId>(&input.ws, "ws", "ws-9")?;
            let actor = server.actor().await?;
            let checkpoint = server
                .workspaces
                .record_checkpoint(&actor, workspace, input.label.as_deref())
                .await
                .map_err(from_workspace)?;
            json!({ "checkpoint": checkpoint.id.to_string() })
        }
        LIST_CHECKPOINTS => {
            let input: ListCheckpointsInput = parse(arguments)?;
            let workspace = id::<WorkspaceId>(&input.ws, "ws", "ws-9")?;
            let checkpoints = server
                .workspaces
                .list_checkpoints(workspace)
                .await
                .map_err(from_workspace)?;
            let checkpoints: Vec<Value> = checkpoints
                .iter()
                .map(|checkpoint| {
                    json!({
                        "checkpoint": checkpoint.id.to_string(),
                        "kind": checkpoint.kind.as_str(),
                        "reason": checkpoint.reason.as_str(),
                        "label": checkpoint.label,
                        "created_at": checkpoint.created_at,
                    })
                })
                .collect();
            json!({ "checkpoints": checkpoints })
        }
        RESTORE_CHECKPOINT => {
            let input: RestoreCheckpointInput = parse(arguments)?;
            let checkpoint = id::<CheckpointId>(&input.ck, "ck", "ck-88")?;
            let actor = server.actor().await?;
            let (restored, setup) = match &server.reviews {
                Some(reviews) => reviews.restore_checkpoint(&actor, checkpoint).await,
                None => server
                    .workspaces
                    .restore_checkpoint(&actor, checkpoint)
                    .await
                    .map(|restored| (restored, SetupOutcome::None)),
            }
            .map_err(from_workspace)?;
            let mut result = json!({
                "restored": restored.restored.to_string(),
                "safety": restored.safety.to_string(),
                "base": restored.base.to_string(),
            });
            setup_fields(&mut result, &setup);
            result
        }
        RECORD_CHANGES => {
            let input: RecordChangesInput = parse(arguments)?;
            let workspace = id::<WorkspaceId>(&input.ws, "ws", "ws-9")?;
            let actor = server.actor().await?;
            let recorded = server
                .workspaces
                .record_changes(&actor, workspace, &input.message)
                .await
                .map_err(from_workspace)?;
            let mut result = json!({
                "changeset": recorded.changeset.to_string(),
                "files": recorded.files,
            });
            if let Some(replaced) = recorded.replaces {
                result["replaces"] = json!(replaced.to_string());
            }
            result
        }
        SYNC_WORKSPACE => {
            let input: SyncWorkspaceInput = parse(arguments)?;
            let workspace = id::<WorkspaceId>(&input.ws, "ws", "ws-9")?;
            let actor = server.actor().await?;
            let (synced, setup) = match &server.reviews {
                Some(reviews) => reviews.sync_workspace(&actor, workspace).await,
                None => server
                    .workspaces
                    .sync_workspace(&actor, workspace)
                    .await
                    .map(|synced| (synced, SetupOutcome::None)),
            }
            .map_err(from_workspace)?;
            let mut result = json!({
                "base": synced.base.to_string(),
                "conflicted": synced.conflicted,
                "checkpoint": synced.checkpoint.map(|id| id.to_string()),
            });
            setup_fields(&mut result, &setup);
            result
        }
        ABANDON_WORKSPACE => {
            let input: AbandonWorkspaceInput = parse(arguments)?;
            let workspace = id::<WorkspaceId>(&input.ws, "ws", "ws-9")?;
            let actor = server.actor().await?;
            let abandoned = server
                .workspaces
                .abandon_workspace(&actor, workspace, &input.reason)
                .await
                .map_err(from_workspace)?;
            json!({
                "workspace": abandoned.workspace.id.to_string(),
                "task_status": abandoned.task_status.map(|status| status.as_str()),
            })
        }
        OPEN_MAIN_WORKSPACE => {
            let _: OpenMainWorkspaceInput = parse(arguments)?;
            let actor = server.actor().await?;
            let opened = server
                .workspaces
                .open_main_workspace(&actor)
                .await
                .map_err(from_workspace)?;
            let view = opened.workspace;
            let mut value = json!({
                "workspace": view.id.to_string(),
                "path": view.path,
                "base": view.base.to_string(),
                "reused": opened.reused,
            });
            if let Some(change) = opened.human_change {
                value["human_change"] = json!({
                    "commit": change.commit,
                    "human": change.human,
                    "held": change.held,
                    "conflicted": change.conflicted,
                });
            }
            value
        }
        ADD_EXCLUDE_PATTERNS => {
            let input: AddExcludePatternsInput = parse(arguments)?;
            let actor = server.actor().await?;
            let added = server
                .workspaces
                .add_exclude_patterns(&actor, input.patterns)
                .await
                .map_err(from_workspace)?;
            json!({"file": ".fold/exclude", "added": added})
        }
        SETTLE_AGENT_CHANGES => {
            let input: SettleAgentChangesInput = parse(arguments)?;
            let actor = server.actor().await?;
            let handle = server.project()?;
            let project_error = |error: crate::services::projects::ProjectError| match error {
                crate::services::projects::ProjectError::Fold(error) => error,
                crate::services::projects::ProjectError::Store(error) => {
                    crate::services::error::from_store(error)
                }
            };
            match input.choice {
                SettleChoice::List => {
                    let changes = crate::services::projects::list_agent_changes(&handle, &actor)
                        .await
                        .map_err(project_error)?;
                    let files: Vec<Value> = changes
                        .iter()
                        .map(|change| {
                            json!({
                                "path": change.path,
                                "agents": change.agents.iter().map(ToString::to_string).collect::<Vec<_>>(),
                            })
                        })
                        .collect();
                    json!({"files": files})
                }
                SettleChoice::Ignore => {
                    let files = crate::services::projects::ignore_agent_changes(&handle, &actor)
                        .await
                        .map_err(project_error)?;
                    json!({"ignored": files})
                }
            }
        }
        SHARE_PATHS => {
            let input: SharePathsInput = parse(arguments)?;
            let actor = server.actor().await?;
            let added = server
                .workspaces
                .share_paths(&actor, input.paths)
                .await
                .map_err(from_workspace)?;
            json!({"file": ".fold/shared", "added": added})
        }
        CHANGE_SHARED_FILE => {
            let input: ChangeSharedFileInput = parse(arguments)?;
            let actor = server.actor().await?;
            let change = match (input.content, input.edits) {
                (Some(content), None) => SharedFileChange::Content(content),
                (None, Some(edits)) => SharedFileChange::Edits(
                    edits
                        .into_iter()
                        .map(|edit| TextEdit {
                            old_text: edit.old_text,
                            new_text: edit.new_text,
                        })
                        .collect(),
                ),
                _ => {
                    return Err(FoldError::new(
                        codes::INVALID_REQUEST,
                        "give content or edits, not both and not neither",
                    )
                    .with_details([("reason", json!("content_xor_edits"))])
                    .with_hint("give the whole text as content, or a list of edits"));
                }
            };
            let changed = server
                .workspaces
                .change_shared_file(&actor, &input.path, change)
                .await
                .map_err(from_workspace)?;
            json!({
                "path": changed.path,
                "size_before": changed.size_before,
                "size_after": changed.size_after,
                "edits": changed.edits,
            })
        }
        CREATE_MAIN_COPY => {
            let _: CreateMainCopyInput = parse(arguments)?;
            let actor = server.actor().await?;
            let made = match &server.reviews {
                Some(reviews) => reviews.create_main_copy(&actor).await,
                None => server.workspaces.create_main_copy(&actor).await,
            }
            .map_err(from_workspace)?;
            json!({
                "copy": made.copy.to_string(),
                "origin": made.origin,
                "path": made.path.to_string_lossy(),
                "revision": made.copy.revision.to_string(),
                "holds": made.holds,
            })
        }
        REMOVE_MAIN_COPY => {
            let input: RemoveMainCopyInput = parse(arguments)?;
            let actor = server.actor().await?;
            server
                .workspaces
                .remove_main_copy(&actor, &input.copy)
                .await
                .map_err(from_workspace)?;
            json!({"copy": input.copy, "removed": true})
        }
        _ => return Ok(None),
    };
    Ok(Some(value))
}

fn id<T: FromStr>(text: &str, field: &'static str, example: &str) -> Result<T, FoldError> {
    text.parse().map_err(|_| {
        FoldError::new(
            codes::INVALID_ID,
            format!("{field} is not an id such as {example}"),
        )
        .with_details([("field", json!(field))])
    })
}

#[cfg(test)]
mod tests {
    use fold_vcs::diff::{DiffLine, diff_text};

    use super::*;

    /// Reads a hunk of [`hunk_value`] back into its lines, numbering them from the header, and checks that the number on each line is that number.
    fn decode(value: &Value) -> (u32, u32, u32, u32, Vec<DiffLine>) {
        let header = value["header"].as_str().unwrap();
        let numbers: Vec<u32> = header
            .trim_start_matches("@@ -")
            .trim_end_matches(" @@")
            .split([',', ' ', '+'])
            .filter(|part| !part.is_empty())
            .map(|part| part.parse().unwrap())
            .collect();
        let [old_start, old_lines, new_start, new_lines] = numbers[..] else {
            panic!("{header}");
        };
        // A side with no lines in the hunk names the line before it.
        let mut old = if old_lines == 0 {
            old_start + 1
        } else {
            old_start
        };
        let mut new = if new_lines == 0 {
            new_start + 1
        } else {
            new_start
        };
        let mut lines: Vec<DiffLine> = Vec::new();
        for text in value["lines"].as_array().unwrap() {
            let text = text.as_str().unwrap();
            if text == NO_NEWLINE {
                lines.last_mut().unwrap().no_newline = true;
                continue;
            }
            let (mark, rest) = text.split_at(1);
            let (number, rest) = rest.split_once(' ').unwrap();
            let number: u32 = number.parse().unwrap();
            let (kind, old_no, new_no) = match mark {
                " " => (LineKind::Context, Some(old), Some(new)),
                "-" => (LineKind::Removed, Some(old), None),
                "+" => (LineKind::Added, None, Some(new)),
                _ => panic!("{text}"),
            };
            assert_eq!(
                Some(number),
                if kind == LineKind::Removed {
                    old_no
                } else {
                    new_no
                },
                "the number on {text:?} is the one counted from the header"
            );
            old += u32::from(old_no.is_some());
            new += u32::from(new_no.is_some());
            lines.push(DiffLine {
                kind,
                old_no,
                new_no,
                text: rest.to_owned(),
                no_newline: false,
            });
        }
        (old_start, old_lines, new_start, new_lines, lines)
    }

    #[test]
    fn a_compact_hunk_gives_back_every_line_with_its_mark_and_numbers() {
        let old = "a\nb\nc\nd\ne\nf\ng\nh\ni\nj\nk\nl\nlast";
        let new = "a\nB\nc\nd\ne\nf\ng\nh\ni\nj\nk\nl\nadded\r\nlast\n";
        let hunks = diff_text(old, new, 3);
        assert_eq!(
            hunks.len(),
            2,
            "two hunks, so the second starts past line 1"
        );
        let kinds: Vec<LineKind> = hunks
            .iter()
            .flat_map(|hunk| hunk.lines.iter().map(|line| line.kind))
            .collect();
        assert!(kinds.contains(&LineKind::Context));
        assert!(kinds.contains(&LineKind::Added));
        assert!(kinds.contains(&LineKind::Removed));
        assert!(hunks[1].lines.iter().any(|line| line.no_newline));
        for hunk in &hunks {
            let value = hunk_value(hunk);
            let (old_start, old_lines, new_start, new_lines, lines) = decode(&value);
            assert_eq!(
                (old_start, old_lines, new_start, new_lines),
                (
                    hunk.old_start,
                    hunk.old_lines,
                    hunk.new_start,
                    hunk.new_lines
                )
            );
            assert_eq!(lines, hunk.lines, "{value}");
        }
    }

    #[test]
    fn a_hunk_of_a_new_file_starts_its_empty_old_side_at_zero() {
        let hunks = diff_text("", "one\ntwo\n", 3);
        let value = hunk_value(&hunks[0]);
        assert_eq!(value["header"], "@@ -0,0 +1,2 @@");
        assert_eq!(value["lines"], json!(["+1 one\n", "+2 two\n"]));
        assert_eq!(decode(&value).4, hunks[0].lines);
    }
}
