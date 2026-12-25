use std::str::FromStr;

use fold_core::policy::{Gate, GateState, GateStatus, UserWords};
use fold_core::reviews::lanes::LanePlace;
use fold_core::reviews::plans::{PlanCandidate, plan_hint};
use fold_core::reviews::{
    Contracts, HumanReviewMark, IntentPart, MAX_ENTRIES, MAX_ENTRY_CHARS, MAX_PART_CHARS,
    MAX_PART_NAME_CHARS, MAX_PARTS, MAX_SUMMARY_CHARS, ProposalIntent, ReviewScope,
    ReviewScopeRecord, ScopeChoice, Side, Verdict, misshapen_intent, missing_intent,
};
use fold_core::text::shorten;
use fold_core::{
    Actor, ChangesetId, CommentId, FoldError, HumanName, IdParseError, ProposalId, TaskId,
    Timestamp, WorkerName, codes,
};
use fold_store::reviews::ProposalState;
use fold_store::tasks::TaskRef;
use fold_vcs::compare::Totals;
use rmcp::handler::server::common::schema_for_type;
use rmcp::model::{JsonObject, Tool};
use rmcp::schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

use super::FoldServer;
use super::error::from_review;
use super::workspaces::{file_diff_value, file_line};
use super::{full_detail, parse};
use crate::services::reviews::{
    ChangeRange, CommentInput, CommentLocation, CommentView, ConflictedReason,
    DEFAULT_PROPOSAL_LIST, DirectChange, DirectOutcome, FixOutcome, IntegrationOutcome,
    ProposalDetail, ProposalFilter, ProposalSummary, ProposalView, Proposed, QueueStanding,
    ReviewFix, ReviewService, WaitReason, direct_conflicted, integration_conflicted,
    scope_suggestion,
};
use crate::services::workspaces::StateComparison;

pub mod batches;
pub mod checks;
pub mod plans;

pub const CREATE_PROPOSAL: &str = "create_proposal";
pub const LIST_PROPOSALS: &str = "list_proposals";
pub const GET_PROPOSAL: &str = "get_proposal";
pub const GET_PROPOSAL_DIFF: &str = "get_proposal_diff";
pub const UPDATE_PROPOSAL: &str = "update_proposal";
pub const CLOSE_PROPOSAL: &str = "close_proposal";
pub const CLAIM_REVIEW: &str = "claim_review";
pub const RELEASE_REVIEW: &str = "release_review";
pub const CREATE_REVIEW_CHECKOUT: &str = "create_review_checkout";
pub const SUBMIT_REVIEW: &str = "submit_review";
pub const GET_REVIEW_COMMENTS: &str = "get_review_comments";
pub const INTEGRATE_PROPOSAL: &str = "integrate_proposal";
pub const REQUIRE_HUMAN_REVIEW: &str = "require_human_review";
pub const CLEAR_HUMAN_REVIEW: &str = "clear_human_review";
pub const SUBMIT_MAIN_CHANGE: &str = "submit_main_change";
pub const SUBMIT_REVIEW_FIX: &str = "submit_review_fix";
pub const SET_REVIEW_SCOPE: &str = "set_review_scope";

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct CreateProposalInput {
    /// The task the work is for, such as T-12. You must hold its claim and own its active workspace.
    pub task: String,
    /// The proposal title: one line of at most 200 characters.
    pub title: String,
    /// How the change works in the code, so a human understands and judges it without reading every line and the reviewer checks every hunk against it: a summary and the parts of the diff, each with its files, so every file the version changes is in exactly one part; contracts, decisions and not_changed only when they apply. Its summary and parts become the body of the Git commit when the version integrates.
    // The intent is read as a `Value` and decoded by `intent_arg`, so a missing or misshapen intent is `invalid_intent` with its field, while the schema lists it as a required `IntentInput`.
    #[schemars(required, with = "IntentInput")]
    pub intent: Option<Value>,
    /// What shows the work is done, such as the tests you ran and their result. Leave it out for none. In the text `#` names a fold item (#T-12) and `@` names a file (@web/src/board.ts); the daemon parses nothing.
    #[serde(default)]
    pub evidence: Option<String>,
}

/// The intent of a proposal version as an agent writes it.
#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
#[serde(deny_unknown_fields)]
pub struct IntentInput {
    /// How the change works in the code, in 2 to 4 sentences of at most 1200 characters: the flow, the states and the rules it adds or changes, in the terms of the code (functions, tables, routes), not the task's words.
    #[schemars(length(min = 1, max = MAX_SUMMARY_CHARS))]
    pub summary: String,
    /// The parts of the diff, 1 to 12, in reading order. Every file the version changes against its base, generated files too, belongs to exactly one part, and no part names another file. A small fix has one part.
    #[schemars(length(min = 1, max = MAX_PARTS))]
    pub parts: Vec<IntentPartInput>,
    /// Only the kinds of contract the change adds or changes, each a list of entries, such as routes ["POST /v1/cases"] or errors ["case_open"]. Leave out a kind, or the whole field, that the change does not touch.
    #[serde(default)]
    pub contracts: Option<ContractsInput>,
    /// The choices you made and why, and the open questions with the message that asks them (m-12): up to 20 one-line entries of at most 300 characters. Leave it out when there are none.
    #[serde(default)]
    #[schemars(length(max = MAX_ENTRIES), inner(length(max = MAX_ENTRY_CHARS)))]
    pub decisions: Vec<String>,
    /// What a reader may think the change touches but it does not: up to 20 one-line entries of at most 300 characters. Leave it out when nothing applies.
    #[serde(default)]
    #[schemars(length(max = MAX_ENTRIES), inner(length(max = MAX_ENTRY_CHARS)))]
    pub not_changed: Vec<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
#[serde(deny_unknown_fields)]
pub struct IntentPartInput {
    /// A short name of the part, one line of at most 80 characters, such as "Case model and migration" or "Generated API client". Each part has its own name.
    #[schemars(length(min = 1, max = MAX_PART_NAME_CHARS))]
    pub name: String,
    /// What this part of the code does, at most 800 characters: the functions, tables and rules it adds or changes.
    #[schemars(length(min = 1, max = MAX_PART_CHARS))]
    pub does: String,
    /// The changed files of this part, as get_proposal_diff or the workspace diff lists them (a renamed file by its new path).
    pub files: Vec<String>,
}

#[derive(Debug, Default, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
#[serde(deny_unknown_fields)]
pub struct ContractsInput {
    /// HTTP or other routes added or changed, such as "POST /v1/cases (staff only)".
    #[serde(default)]
    #[schemars(length(max = MAX_ENTRIES), inner(length(max = MAX_ENTRY_CHARS)))]
    pub routes: Vec<String>,
    /// Tables, columns, indexes, migrations and enum values added or changed.
    #[serde(default)]
    #[schemars(length(max = MAX_ENTRIES), inner(length(max = MAX_ENTRY_CHARS)))]
    pub database: Vec<String>,
    /// Rights or roles added or changed, and who may now do what.
    #[serde(default)]
    #[schemars(length(max = MAX_ENTRIES), inner(length(max = MAX_ENTRY_CHARS)))]
    pub rights: Vec<String>,
    /// Configuration keys or environment variables added or changed, with their defaults.
    #[serde(default)]
    #[schemars(length(max = MAX_ENTRIES), inner(length(max = MAX_ENTRY_CHARS)))]
    pub config: Vec<String>,
    /// Error codes added or changed.
    #[serde(default)]
    #[schemars(length(max = MAX_ENTRIES), inner(length(max = MAX_ENTRY_CHARS)))]
    pub errors: Vec<String>,
    /// Events or messages added or changed.
    #[serde(default)]
    #[schemars(length(max = MAX_ENTRIES), inner(length(max = MAX_ENTRY_CHARS)))]
    pub events: Vec<String>,
    /// CLI commands, tools or scripts added or changed.
    #[serde(default)]
    #[schemars(length(max = MAX_ENTRIES), inner(length(max = MAX_ENTRY_CHARS)))]
    pub commands: Vec<String>,
}

impl From<IntentInput> for ProposalIntent {
    fn from(input: IntentInput) -> Self {
        let contracts = input.contracts.unwrap_or_default();
        ProposalIntent {
            summary: input.summary,
            parts: input
                .parts
                .into_iter()
                .map(|part| IntentPart {
                    name: part.name,
                    does: part.does,
                    files: part.files,
                })
                .collect(),
            contracts: Contracts {
                routes: contracts.routes,
                database: contracts.database,
                rights: contracts.rights,
                config: contracts.config,
                errors: contracts.errors,
                events: contracts.events,
                commands: contracts.commands,
            },
            decisions: input.decisions,
            not_changed: input.not_changed,
        }
    }
}

/// The intent argument of `tool` decoded: a missing or `null` intent is `invalid_intent` with the reason `missing`, and one that does not have the form of [`IntentInput`] is `invalid_intent` with the reason `shape` and the path of the value that does not fit, such as `intent.parts[0].files`, the missing field or the unknown key, such as `intent.parts[0].why`, by [`super::shape_field`].
fn intent_arg(intent: Option<Value>, tool: &str) -> Result<ProposalIntent, FoldError> {
    let intent = intent.ok_or_else(|| missing_intent(tool))?;
    serde_path_to_error::deserialize::<_, IntentInput>(intent)
        .map(ProposalIntent::from)
        .map_err(|error| misshapen_intent(tool, &super::shape_field("intent", &error)))
}

/// An intent as `get_proposal` gives it. The short form holds the summary and each part's name with its `file_count`; the full form adds what each part does, its files, and the contracts, decisions and not_changed the intent has. A section without entries is left out.
pub(super) fn intent_json(intent: &ProposalIntent, full: bool) -> Value {
    if !full {
        return json!({
            "summary": intent.summary,
            "parts": intent.parts.iter().map(|part| json!({
                "name": part.name,
                "file_count": part.files.len(),
            })).collect::<Vec<_>>(),
        });
    }
    let mut value = json!({
        "summary": intent.summary,
        "parts": intent.parts.iter().map(|part| json!({
            "name": part.name,
            "does": part.does,
            "files": part.files,
        })).collect::<Vec<_>>(),
    });
    let contracts: serde_json::Map<String, Value> = intent
        .contracts
        .by_kind()
        .iter()
        .filter(|(_, entries)| !entries.is_empty())
        .map(|(kind, entries)| (kind.as_str().to_owned(), json!(entries)))
        .collect();
    if !contracts.is_empty() {
        value["contracts"] = Value::Object(contracts);
    }
    for (name, entries) in [
        ("decisions", &intent.decisions),
        ("not_changed", &intent.not_changed),
    ] {
        if !entries.is_empty() {
            value[name] = json!(entries);
        }
    }
    value
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct ListProposalsInput {
    /// Only proposals in this state: open, integrated or closed. Leave it out for every state.
    #[serde(default)]
    pub state: Option<String>,
    /// Only proposals that no reviewer has claimed.
    #[serde(default)]
    pub unclaimed: bool,
    /// The most proposals to return, the newest ones, in number order: 1 to 200, 50 when left out.
    #[serde(default)]
    pub limit: Option<u32>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct ProposalVersionInput {
    /// The proposal, such as P-3.
    pub id: String,
    /// A version number, such as 2 for v2. Leave it out for the current version.
    #[serde(default, deserialize_with = "super::args::optional_version")]
    pub version: Option<u32>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct GetProposalInput {
    /// The proposal, such as P-3.
    pub id: String,
    /// A version number, such as 2 for v2. Leave it out for the current version.
    #[serde(default, deserialize_with = "super::args::optional_version")]
    pub version: Option<u32>,
    /// For a supervised reviewer only: pin the read to your running session and its single pending review. Pass the current version explicitly and require reviewer_bound: true in the result. Omit for an ordinary read.
    #[serde(default)]
    pub reviewer_session: Option<String>,
    /// full adds the evidence text, the whole intent (what each part does, its files, and the contracts, decisions and not_changed it has), the task description and the whole body of each review of an earlier version. Leave it out for the short form, which gives evidence_chars, the intent's summary with each part's name and file_count, and the first 200 characters of those bodies with body_chars.
    #[serde(default)]
    pub detail: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct GetProposalDiffInput {
    /// The proposal, such as P-3.
    pub id: String,
    /// The version to read, such as 2 for v2. Leave it out for the current version.
    #[serde(default, deserialize_with = "super::args::optional_version")]
    pub version: Option<u32>,
    /// For a supervised reviewer only: pin the read to your running session and its single pending review. Pass the current version explicitly and require reviewer_bound: true in the result. Omit for an ordinary read.
    #[serde(default)]
    pub reviewer_session: Option<String>,
    /// An earlier version, such as 1 for v1, to read only what changed since it; pass the last_reviewed version of get_proposal, the newest earlier version that has a verdict. Leave it out for the full change against the version's base.
    #[serde(default, deserialize_with = "super::args::optional_version")]
    pub since: Option<u32>,
    /// One changed file, such as src/lib.rs. With it the result holds that file's hunks; without it, the list of changed files.
    #[serde(default)]
    pub path: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct UpdateProposalInput {
    /// The proposal, such as P-3. Only its author's worker can add a version.
    pub id: String,
    /// The intent of the new version as a whole, written for it as for create_proposal: the summary and the parts covering every file the version changes against its base, and only the sections that apply.
    #[schemars(required, with = "IntentInput")]
    pub intent: Option<Value>,
    /// New evidence for the new version. Leave it out to keep the current evidence. In the text `#` names a fold item (#T-12) and `@` names a file (@web/src/board.ts); the daemon parses nothing.
    #[serde(default)]
    pub evidence: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct CloseProposalInput {
    /// The proposal, such as P-3.
    pub id: String,
    /// Why the proposal closes: 1 to 500 characters.
    pub reason: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct CreateReviewCheckoutInput {
    /// The proposal, such as P-3.
    pub id: String,
    /// The current version, such as 2 for v2, which a supervised reviewer passes with reviewer_session. Leave it out for an ordinary checkout: it holds the current version.
    #[serde(default, deserialize_with = "super::args::optional_version")]
    pub version: Option<u32>,
    /// Pin the checkout to your supervised reviewer session and its single pending review. Pass the current version explicitly and require reviewer_bound: true in the result. Omit for an ordinary checkout.
    #[serde(default)]
    pub reviewer_session: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct ClaimReviewInput {
    /// The proposal, such as P-3.
    pub id: String,
    /// For a revised version: the scope of your review, change or full, when you do not follow fold's suggested_scope from get_proposal_diff. Pass reason with it. Leave it out to follow the suggestion.
    #[serde(default)]
    pub scope: Option<String>,
    /// Why the chosen scope fits, in one line, such as "the change renames a public API" or "only strings changed". Needed with scope.
    #[serde(default)]
    pub reason: Option<String>,
}

/// One review scope that the review lead chooses when it assigns a review.
#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct ScopeChoiceInput {
    /// The proposal, such as P-3; one of the proposals of the call.
    pub proposal: String,
    /// change or full: the scope of the review of the proposal's current version, instead of fold's suggested_scope.
    pub scope: String,
    /// Why this scope fits, in one line, such as "the change renames a public API" or "only strings changed".
    pub reason: String,
}

/// The review scope `scope` of `proposal` with its reason, as the tools take it.
pub(crate) fn scope_choice(
    proposal: &str,
    scope: &str,
    reason: &str,
) -> Result<ScopeChoice, FoldError> {
    let proposal = proposal_id(proposal)?;
    let scope = ReviewScope::parse(scope).ok_or_else(|| {
        FoldError::new(codes::INVALID_REQUEST, "scope is change or full")
            .with_details([("field", json!("scope"))])
            .with_hint("pass change or full")
    })?;
    ScopeChoice::new(proposal, scope, reason)
}

/// The scope choices of a call's `scopes` list.
pub(crate) fn scope_choices(inputs: &[ScopeChoiceInput]) -> Result<Vec<ScopeChoice>, FoldError> {
    inputs
        .iter()
        .map(|input| scope_choice(&input.proposal, &input.scope, &input.reason))
        .collect()
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct SetReviewScopeInput {
    /// The proposal, such as P-3.
    pub id: String,
    /// The version whose review scope you choose, such as 3: one that came after you assigned the review, such as a reviewer's own fix version, or one whose scope you choose again.
    #[serde(deserialize_with = "super::args::version")]
    pub version: u32,
    /// change or full: the scope of the review of that version, instead of fold's suggested_scope.
    pub scope: String,
    /// Why this scope fits, in one line, such as "the fix only adds a test".
    pub reason: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct ReleaseReviewInput {
    /// The proposal, such as P-3.
    pub id: String,
    /// Why you give the review up, at most 500 characters. Leave it out for none.
    #[serde(default)]
    pub reason: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct ReviewCommentInput {
    /// The file the comment is about, relative to the project root. Leave it out, with the lines and side, for a comment on the whole version.
    #[serde(default)]
    pub path: Option<String>,
    /// The first line of the range, from 1.
    #[serde(default)]
    pub start_line: Option<u32>,
    /// The last line of the range, inclusive; equal to start_line for one line.
    #[serde(default)]
    pub end_line: Option<u32>,
    /// old for the lines of the version's base, new for the lines of the version.
    #[serde(default)]
    pub side: Option<String>,
    /// The comment text. In the text `#` names a fold item (#T-12) and `@` names a file (@web/src/board.ts); the daemon parses nothing.
    pub body: String,
    /// A comment of the same proposal this one answers, such as rc-5.
    #[serde(default)]
    pub reply_to: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct SubmitReviewInput {
    /// The proposal, such as P-3.
    pub id: String,
    /// The version you reviewed, such as 2 for v2: the version of your review checkout. When the current version is another one, nothing is written and the error is stale_version.
    #[serde(deserialize_with = "super::args::version")]
    pub version: u32,
    /// Pin approve or request_changes to your supervised reviewer session and its single pending review. Require reviewer_bound: true in the result. Omit for an ordinary review.
    #[serde(default)]
    pub reviewer_session: Option<String>,
    /// comment, request_changes, approve or reject. Only the main agent and the reviewers that the review lead starts can approve or reject; reject closes the proposal. The review lead gives no verdict (review_lead_delegates).
    pub verdict: String,
    /// The review text. It may be empty only when the review carries a comment; a reject needs it. In the text `#` names a fold item (#T-12) and `@` names a file (@web/src/board.ts); the daemon parses nothing.
    pub body: String,
    /// Line comments that come with the review.
    #[serde(default)]
    pub comments: Vec<ReviewCommentInput>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct IntegrateProposalInput {
    /// The proposal, such as P-3.
    pub id: String,
    /// The version you reviewed, such as 2 for v2. When the current version is another one, nothing integrates and the error is stale_version.
    #[serde(
        default,
        alias = "version",
        deserialize_with = "super::args::optional_version"
    )]
    pub expected_version: Option<u32>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct RequireHumanReviewInput {
    /// The task, such as T-12.
    pub task: String,
    /// The one human whose approval counts, such as tanim. Leave it out to let any human approve.
    #[serde(default)]
    pub reviewer: Option<String>,
    /// Why a human must look: 1 to 500 characters.
    pub reason: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct ClearHumanReviewInput {
    /// The tasks whose human review mark the user told you to clear, such as ["T-12", "T-13"]: 1 to 100. A task named twice is cleared once.
    pub tasks: Vec<String>,
    /// The user's own instruction for this clear, quoted as the user gave it, such as "clear the human review of T-12 and T-13": 1 to 2000 characters. fold stores it in the event of each cleared mark.
    pub user_words: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct SubmitMainChangeInput {
    /// The newest changeset of your main workspace, such as C-40: the change whose diff the user saw and approved.
    pub changeset: String,
    /// The Git commit message of the change, 1 to 5000 characters: a subject line, then a blank line and a body when one helps. Show it to the user with the diff.
    pub message: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct ReviewFixInput {
    /// A file you changed in your review checkout, relative to the checkout root, such as src/lib.rs.
    pub path: String,
    /// Why the file changed, in one line of at most 500 characters: what was wrong, and the regression test or check that shows the fix.
    pub reason: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct SubmitReviewFixInput {
    /// The proposal, such as P-3. You must hold its review claim.
    pub id: String,
    /// The version your review checkout holds and you fixed, such as 2 for v2. When the current version is another one, nothing is written and the error is stale_version.
    #[serde(deserialize_with = "super::args::version")]
    pub version: u32,
    /// Pin the fix to your supervised reviewer session and its single pending review. Require reviewer_bound: true in the result. Omit for an ordinary fix.
    #[serde(default)]
    pub reviewer_session: Option<String>,
    /// Every file that differs from that version in your checkout, each once with its reason, and no other file: at most 50 entries. Empty only in a checkout merged onto a newer main whose files you left as they were, such as a lane refresh that gives the same files: the new version then only moves onto that main.
    pub fixes: Vec<ReviewFixInput>,
    /// The commands you ran on the fixed files, such as the narrow tests of each fix, the build and the required checks, with their results.
    pub checks: String,
    /// The intent of the fixed version as a whole, as for create_proposal: start from the intent of the version you fixed (get_proposal with detail full), say what your fix changes in the summary and in the part it touches, and keep every file the fixed version changes against its base in exactly one part.
    #[schemars(required, with = "IntentInput")]
    pub intent: Option<Value>,
}

pub fn tools() -> Vec<Tool> {
    let mut tools = vec![
        Tool::new(
            CREATE_PROPOSAL,
            "Send the work in your task workspace for review as a new proposal (v1), with its intent: a summary of how the change works in the code and the parts of the diff, each with what it does and its files, so every changed file is in exactly one part; contracts, decisions and not_changed only when they apply. invalid_intent names the field and the reason in its details: missing, shape (the intent does not have the schema's form; details.field gives the path of the value that does not fit), empty, too_long, control_character, no_parts, too_many_parts, too_many_entries, duplicate_part, file_in_two_parts, part_without_files, part_files_uncovered (details.uncovered lists the changed files no part names) or part_file_outside_diff (details.outside lists the files the version does not change). You must hold the task's claim. The task moves to Review. When fold-checks.toml has proposal checks for your change and no passed run_checks of the same files stands, it returns at once with checks running and a run id: fold runs the checks and opens the proposal only when they pass; the result comes as a message from fold. Wait for checks.finished with wait_for_events. A change of fold-checks.toml puts the human review mark on the task.",
            schema_for_type::<CreateProposalInput>(),
        ),
        Tool::new(
            LIST_PROPOSALS,
            "List proposals with their task, author, whose turn it is, the review claim holder, the human review mark and human_approval (not_required without a mark, waiting, or approved by a human the mark accepts; with human_approval_kept \"conflict only\" when the approval is a human's approval of an earlier version that a conflict-only version keeps), and changes_checks_file true only when the current version changes fold-checks.toml against its base (with or without a human review mark). A member of a serial lane of main's fold-checks.toml has lane: its name, its position (1 is the front, null before its first approval) and held, the reason \"lane <name>, position <n>\" while it waits behind the front. An open proposal whose latest verdict is an approval has queue (position from 1 in the order the automatic integration takes the turns, integrating_now, ahead: the proposal or review batch one place ahead, estimated_start in UTC milliseconds or null without integration run history, and batch when it integrates with a review batch) or waits_for (reason: automatic_off, config_invalid, main_checks_invalid, conflict, checks_failed, lane with lane and position, lane_refresh with lane, batch with batch, fold_failed_checks, next_version_run, prerequisites with prerequisites, human_review with reviewer, or not_approved).",
            schema_for_type::<ListProposalsInput>(),
        ),
        Tool::new(
            GET_PROPOSAL,
            "Read one proposal: versions, the intent of the version (its summary of how the change works and the parts of the diff with their files; check every hunk against its part), the evidence size, the task, needs (its direct prerequisites) and needed_by (the tasks that need it directly), each with its status, related_tasks with plan_hint while it waits for nobody's review (the related open proposals without a review, each with its proposal, and the related tasks that can still open proposals, strongest link first, with the create_review_plan or start_worker call that has one reviewer review them together), the review claim, reviews with the scope of each review of a revised version (the scope followed, fold's suggestion, its rules and the reason of a choice), comment counts, last_reviewed (the newest earlier version that has a verdict, by any reviewer), review_scope (that since version and the review lead's newest chosen scope for the version, which the review follows instead of fold's suggestion), the gate report for integrating (each gate met, unmet with its code, checked_at_integration, or not_required: the human_review gate of a task without the mark, which never blocks), the human review mark with human_approval (not_required, waiting or approved; with human_approval_kept \"conflict only\" when a version that only resolves an integration conflict keeps a human's approval of an earlier version, which answers the human review gate but is no approval of the version), changes_checks_file true only when the current version changes fold-checks.toml against its base, the conflict report with its files, conflicted_reason while the proposal is flagged (kind merge_conflict, lane_refresh with lane, refresh, fixer and before_turn, or lane_checks_failed with lane, run and fixer; fixer: the agent that acts on it now, the review claim holder when it approved the version or took the claim after the handoff and its session is not lost, null when the review lead acts; before_turn true when fold found the conflict by its test-merge after another integration moved main, before the proposal's own turn), lane for a member of a serial lane of main's fold-checks.toml (name, position from 1 at the front in the order of first approval, null before one, and held, the reason \"lane <name>, position <n>\" while only the front may integrate), the check runs of the version (read their results instead of running the same checks again), update_run (run and purpose) when the author's update (update_proposal) or a reviewer's fix (review_fix) runs the checks of the next version (approve and integrate wait for its checks.finished) and the changed files. An open proposal whose latest verdict is an approval has queue (position from 1 in the order the automatic integration takes the turns, integrating_now, ahead: the proposal or review batch one place ahead, estimated_start in UTC milliseconds or null without integration run history, and batch when it integrates with a review batch) or waits_for (reason: automatic_off, config_invalid, main_checks_invalid, conflict, checks_failed, lane with lane and position, lane_refresh with lane, batch with batch, fold_failed_checks, next_version_run, prerequisites with prerequisites, human_review with reviewer, or not_approved). The short form gives evidence_chars for the evidence, the intent's summary with each part's name and file_count, the task without its description, and of each review of an earlier version the first 200 characters of its body with body_chars; pass detail full for the evidence text, the whole intent (what each part does, its files, contracts, decisions and not_changed), the task description and every whole body, such as before a review or when the task description matters.",
            schema_for_type::<GetProposalInput>(),
        ),
        Tool::new(
            GET_PROPOSAL_DIFF,
            "Read the change of a proposal version: against its base, or with since only what changed after an earlier version, such as last_reviewed, the newest earlier version that has a verdict. Lists the changed files with line counts, or one file's hunks when you pass path. A since change leaves out what main gained when the worker synced, and its file list adds earlier (the earlier version's own change size), new_files (files the earlier version did not change), base_moved and base_conflicts (files where the worker merged main by hand), with fold's suggested_scope, change or full, and scope_rules, the rules behind a suggested full review: new_files, large_delta, base_conflicts or v3_or_later. On a since change, comment with side new and the new line numbers: they are the version's own lines. Each hunk has a header \"@@ -old_start,old_lines +new_start,new_lines @@\" and lines, each one string: a mark (space for context, - removed, + added), the line's number, a space, then the line's text, such as \"+14 let x = 1;\", \" 15 }\" or \"-9 old\"; a \"\\ No newline at end of file\" line follows a last line without a terminator. Use the number on the line for a comment: a removed line has its old number (side old), a context or added line its new number (side new). The new numbers are the line numbers of the file in your review checkout.",
            schema_for_type::<GetProposalDiffInput>(),
        ),
        Tool::new(
            UPDATE_PROPOSAL,
            "Send the current state of your task workspace as the next version of your open proposal, after a change request or a conflict, with the intent of the new version, written as for create_proposal and covering every file the new version changes (invalid_intent with the reasons of create_proposal). The proposal checks gate the version as for create_proposal: checks running means fold adds the version only when they pass.",
            schema_for_type::<UpdateProposalInput>(),
        ),
        Tool::new(
            CLOSE_PROPOSAL,
            "Close an open proposal without integrating it. The task workspace stays active.",
            schema_for_type::<CloseProposalInput>(),
        ),
        Tool::new(
            CLAIM_REVIEW,
            "For a review of its own, when the user tells it to: the main agent claims the review of an open proposal before it reviews it. The review lead never reviews and gets review_lead_delegates: it gives the review to a reviewer with start_worker. A reviewer gets its claims from the review lead's start_worker and gets worker_claim_denied here; any other agent gets integrator_required and messages the review lead. The author's agent cannot claim it. Nobody claims the review of a task of the area main (main_area): a human approves it. A repeat call renews the claim.",
            schema_for_type::<ClaimReviewInput>(),
        ),
        Tool::new(
            RELEASE_REVIEW,
            "Give up your review claim so another reviewer can claim the proposal.",
            schema_for_type::<ReleaseReviewInput>(),
        ),
        Tool::new(
            CREATE_REVIEW_CHECKOUT,
            "Get a copy of the current version of a proposal you hold the review claim of, to read, build and test it, and to fix what you find in the task's scope; submit_review_fix makes the fix the next version. When the version conflicted with main at integration, the copy holds it merged onto the current main, with conflict markers in each conflicted text file and main's side of each other conflict as <path>.fold-main: you fix the conflict there, not the author. The call waits for the [setup] of fold-checks.toml in the new folder, when its for holds the folder's kind: setup is passed, failed, timed_out or none (no setup to run); a failure does not refuse the call, and setup_failure gives its code (workspace_setup_failed or workspace_setup_timed_out), exit_code, the end of its log and a hint. When the checkout closes, fold runs the [cleanup] of its version's tree before it removes the folder. The review lead never reviews and gets review_lead_delegates.",
            schema_for_type::<CreateReviewCheckoutInput>(),
        ),
        Tool::new(
            SUBMIT_REVIEW,
            "Review the version of a proposal you read, the version of your review checkout, with a verdict, a text and line comments. request_changes gives the turn to the author; reject closes the proposal. A verdict other than comment on a member of an open review batch takes it out of the batch (its release reason is reviewed_alone), so an approval integrates it on its own; a batch with no member left closes. A version that is no longer current is refused with stale_version; an approve of a version whose integration checks failed is refused with invalid_request and the reason checks_failed until the author sends a new version, and an approve while the author's update or a reviewer's fix runs the checks of the next version (update_run in get_proposal) with update_checks_running: wait for checks.finished with wait_for_events, then review the new version, or the current one again when the checks failed. On a task of the area main only a human approves or rejects, or the main agent while the task has no human review mark, its own proposal included; any other agent gets main_area. The review lead gives no verdict and gets review_lead_delegates.",
            schema_for_type::<SubmitReviewInput>(),
        ),
        Tool::new(
            GET_REVIEW_COMMENTS,
            "Read the comments of a proposal with their line range, side, author and reply link. A comment on an earlier version is outdated.",
            schema_for_type::<ProposalVersionInput>(),
        ),
        Tool::new(
            INTEGRATE_PROPOSAL,
            "Integrate the current version of a proposal onto main; only the main agent, the review lead and its reviewers may. Refusals: stale_version, changes_requested, not_approved, human_approval_missing, prerequisites_not_done (the gates are not met), author_cannot_integrate (your agent wrote it), integrator_required, invalid_request with the reason lane_held (the proposal changes a path of a serial lane of main's fold-checks.toml and waits behind the front: lane members integrate one at a time in the order of their first approval; details give lane and position), and integration_conflicted (the version conflicts with main; details list the files and kinds; the reviewer that approved the version fixes it, or the review lead starts a reviewer for it, while the task stays in Review; with no file, the version's serial lane moved and names a refresh, which that reviewer redoes). When fold-checks.toml has integration checks, the result is queued: fold integrates the queued proposals one at a time in the order asked, after the integration checks pass on the merge with main; failed checks (result checks_failed when it ran at once) send the proposal back to its author, except for a member of a serial lane that another member moved since the version's base: that one goes to the reviewer that approved it, flagged like a conflict, with the note that the lane moved, and until a new version the call is refused with invalid_request and the reason checks_failed. While the author's update or a reviewer's fix runs the checks of the next version, the call is refused with update_checks_running. A second call while the version waits in the queue is refused with invalid_request and the reason integration_queued; get_proposal shows integration_queued. When fold itself cannot run the checks, it answers workspace_io with the reason fold_failed: nothing is sent back, and you integrate again once the fault is fixed. For this and for the first setup failure below, fold tells the review lead and the main agent once for the run (except the caller), and Needs you lists integration_blocked until the version integrates or runs again. When only the setup command fails (not a time-out), the first time for the version, it answers workspace_io with the reason check_dir_setup: nothing is sent back and the approvals stay; a human, or the main agent on the user's word, cleans fold's check directory with clean_check_dir, after which the automatic integration tries the same version again, or you integrate again. A second setup failure of the same version sends it back to its author. When fold-checks.toml on main itself is not valid, the integration stays queued until a revision of main fixes it. fold sends each result as a message.",
            schema_for_type::<IntegrateProposalInput>(),
        ),
        Tool::new(
            REQUIRE_HUMAN_REVIEW,
            "Mark a task so its proposal integrates only after a human approves the current version.",
            schema_for_type::<RequireHumanReviewInput>(),
        ),
        Tool::new(
            CLEAR_HUMAN_REVIEW,
            "Main agent only, and only when the user told you to: clear the human review mark of each named task, with the user's own words for it, in one step: every mark clears, or none does. Each cleared mark gives task.human_review_cleared with your name and the words. The result lists the cleared marks and the tasks that had no mark (unmarked). Refusals: human_required (any other agent), user_words_required (the words are empty or show no text), invalid_request (words over 2000 characters, or not 1 to 100 tasks), task_not_found, task_closed (a Done or archived task).",
            schema_for_type::<ClearHumanReviewInput>(),
        ),
    ];
    tools.extend(batches::tools());
    tools.extend(plans::tools());
    tools.push(Tool::new(
        SUBMIT_MAIN_CHANGE,
        "Main agent only, and only after the user's explicit OK to the diff and summary you showed. Integrate the newest changeset of your main workspace onto main as one revision and one Git commit with your message, with no task, proposal or review; the main workspace then closes. It waits for the integration that runs, then runs the project's integration checks on the merge with main, as for a proposal, so the call can take as long as those checks. result checks_failed means main did not move and the main workspace stays open: read the run with get_check_run (fold also sends you a message that names the changeset), fix the change there, call record_changes, show the user the new diff and submit again. integration_conflicted means main moved: details list the files; call sync_workspace, resolve them, call record_changes, show the user the new diff and submit again.",
        schema_for_type::<SubmitMainChangeInput>(),
    ));
    tools.push(Tool::new(
        SUBMIT_REVIEW_FIX,
        "Reviewer only: send the fixes you made in your review checkout as the next version of the proposal, under your name, with each changed file and its reason, the checks you ran and the intent of the fixed version, written as for create_proposal and covering every file the fixed version changes against its base. Fix only what the task's agreed scope settles. Send work that the task still misses back with request_changes, describe new work outside the task with create_request (the proposal can still be approved), and ask the humans with asks_human for a product decision or a conflict with a settled decision. When fold-checks.toml has proposal checks for the fixed files, it returns at once with checks running and a run id: fold runs them in your checkout and makes the version only when they pass; the result comes as a message from fold. Until the run ends, an approve or an integration of the version you fixed is refused with update_checks_running. The version starts without approvals and your checkout then holds it: build it, run the required checks, then approve it with submit_review. The author's agent gets a push to sync its workspace. While the author's worker works, the fix is not refused: the result is pending true, fold holds the fix, makes it the next version when the author's turn ends and tells you with a message from fold, or drops it with a message when the author sends a new version first or a refusal stops it. A fix in a checkout merged onto main after a conflict takes that main as the new version's base, names the files that differ from the merged checkout as it was made (none when the refresh or the merge needed no change of a file: the version then only moves onto that main), and is refused with unresolved_conflicts while a conflicted path holds a marker or its .fold-main file. A batch checkout never becomes a version: fix a member in its own create_review_checkout. Refusals: review_claim_required, author_cannot_review, review_lead_delegates (the review lead never reviews), stale_version, version_unchanged (the checkout holds the version on its own base unchanged), worker_busy (the task workspace waits for a sync or holds newer work; reason fix_pending while a fix of the proposal waits), workspace_not_found (no checkout of that version), invalid_request with reason fixes_mismatch (details list the unlisted and unchanged files) and invalid_intent with the reasons of create_proposal.",
        schema_for_type::<SubmitReviewFixInput>(),
    ));
    tools.extend(checks::tools());
    tools.push(Tool::new(
        SET_REVIEW_SCOPE,
        "Review lead or main agent only: choose the review scope, change or full, of a version of an open proposal, with a reason, when fold's suggested_scope does not fit and you did not choose it when you assigned the review, for example a reviewer's own fix version. The newest choice for a version applies, and the reviewer follows it. A version with no earlier version that has a verdict is reviewed whole and is refused with invalid_request; another agent gets integrator_required.",
        schema_for_type::<SetReviewScopeInput>(),
    ));
    tools
}

/// Runs a proposal tool as the session's worker. `None` when `tool` is not a proposal tool or the server has no review service.
pub async fn call(
    server: &FoldServer,
    tool: &str,
    arguments: &JsonObject,
) -> Result<Option<Value>, FoldError> {
    let Some(reviews) = &server.reviews else {
        return Ok(None);
    };
    let actor = server.actor().await?;
    let value = match tool {
        CREATE_PROPOSAL => create_proposal(reviews, &actor, arguments).await?,
        LIST_PROPOSALS => list_proposals(reviews, arguments).await?,
        GET_PROPOSAL => get_proposal(server, reviews, &actor, arguments).await?,
        GET_PROPOSAL_DIFF => get_proposal_diff(server, reviews, arguments).await?,
        UPDATE_PROPOSAL => update_proposal(reviews, &actor, arguments).await?,
        CLOSE_PROPOSAL => close_proposal(reviews, &actor, arguments).await?,
        SET_REVIEW_SCOPE => set_review_scope(reviews, &actor, arguments).await?,
        CLAIM_REVIEW => claim_review(reviews, &actor, arguments).await?,
        RELEASE_REVIEW => release_review(reviews, &actor, arguments).await?,
        CREATE_REVIEW_CHECKOUT => {
            create_review_checkout(server, reviews, &actor, arguments).await?
        }
        SUBMIT_REVIEW => submit_review(server, reviews, &actor, arguments).await?,
        GET_REVIEW_COMMENTS => get_review_comments(reviews, arguments).await?,
        INTEGRATE_PROPOSAL => integrate_proposal(reviews, &actor, arguments).await?,
        REQUIRE_HUMAN_REVIEW => require_human_review(reviews, &actor, arguments).await?,
        CLEAR_HUMAN_REVIEW => clear_human_review(reviews, &actor, arguments).await?,
        SUBMIT_REVIEW_FIX => submit_review_fix(server, reviews, &actor, arguments).await?,
        _ => match batches::run(reviews, tool, &actor, arguments).await? {
            Some(value) => value,
            None => match plans::run(reviews, tool, &actor, arguments).await? {
                Some(value) => value,
                None => match checks::run(reviews, tool, &actor, arguments).await? {
                    Some(value) => value,
                    None => return Ok(None),
                },
            },
        },
    };
    Ok(Some(value))
}

fn id<T>(text: &str, hint: &'static str) -> Result<T, FoldError>
where
    T: FromStr<Err = IdParseError>,
{
    text.parse()
        .map_err(|error: IdParseError| FoldError::from(error).with_hint(hint))
}

fn proposal_id(text: &str) -> Result<ProposalId, FoldError> {
    id(
        text,
        "pass a proposal id such as P-3; call list_proposals to see them",
    )
}

fn task_id(text: &str) -> Result<TaskId, FoldError> {
    id(
        text,
        "pass a task id such as T-12; call get_task_graph to see them",
    )
}

fn version(number: u32) -> String {
    format!("v{number}")
}

fn mark_json(mark: Option<&HumanReviewMark>) -> Value {
    mark.map_or(Value::Null, |mark| {
        json!({
            "reviewer": mark.reviewer.as_ref().map(HumanName::as_str),
            "reason": mark.reason,
            "set_by": mark.set_by.as_str(),
        })
    })
}

/// A lane member's place: the lane, its position from 1 at the front (null before its first approval) and, behind the front, the hold reason.
pub(crate) fn lane_json(place: &LanePlace) -> Value {
    json!({
        "name": place.lane,
        "position": place.position,
        "held": place.reason(),
    })
}

/// Sets `queue` or `waits_for` on an approved open proposal: its place in the automatic integration queue, or why the job does not take it.
fn put_queue(value: &mut Value, standing: Option<&QueueStanding>) {
    match standing {
        Some(QueueStanding::Queued { place, batch }) => {
            let mut queue = json!({
                "position": place.position,
                "integrating_now": place.integrating_now,
                "ahead": place.ahead.map(|item| item.to_string()),
                "estimated_start": place.estimated_start.map(Timestamp::as_millis),
            });
            if let Some(batch) = batch {
                queue["batch"] = json!(batch.to_string());
            }
            value["queue"] = queue;
        }
        Some(QueueStanding::Waits(reason)) => {
            let mut waits = json!({"reason": reason.as_str()});
            match reason {
                WaitReason::Lane { lane, position } => {
                    waits["lane"] = json!(lane);
                    waits["position"] = json!(position);
                }
                WaitReason::LaneRefresh { lane } => waits["lane"] = json!(lane),
                WaitReason::Batch { batch } => waits["batch"] = json!(batch.to_string()),
                WaitReason::Prerequisites { unfinished } => {
                    waits["prerequisites"] = unfinished
                        .iter()
                        .map(|(task, status)| json!({"task": task.to_string(), "status": status.as_str()}))
                        .collect();
                }
                WaitReason::HumanReview { reviewer } => {
                    waits["reviewer"] = json!(reviewer.as_ref().map(HumanName::as_str));
                }
                WaitReason::AutomaticOff
                | WaitReason::ConfigInvalid
                | WaitReason::MainChecksInvalid
                | WaitReason::Conflict
                | WaitReason::ChecksFailed
                | WaitReason::FoldFailedChecks
                | WaitReason::NextVersionRun
                | WaitReason::NotApproved => {}
            }
            value["waits_for"] = waits;
        }
        None => {}
    }
}

fn summary_json(summary: &ProposalSummary) -> Value {
    let mut value = json!({
        "id": summary.id,
        "title": summary.title,
        "task": summary.task,
        "author": summary.author.as_str(),
        "state": summary.state.as_str(),
        "version": version(summary.current_version),
        "turn": summary.turn.map(|turn| turn.as_str()),
        "claim": summary.review_claim.as_ref().map(WorkerName::as_str),
        "human_review": mark_json(summary.human_review.as_ref()),
        "human_approval": summary.human_approval.as_str(),
    });
    kept_json(&mut value, summary);
    value
}

/// Names the human approval that a conflict-only version keeps from an earlier version, only when one is kept, and marks a current version that changes the checks file, so the result stays compact.
fn kept_json(value: &mut Value, summary: &ProposalSummary) {
    if summary.human_approval_kept {
        value["human_approval_kept"] = json!("conflict only");
    }
    if summary.changes_checks_file {
        value["changes_checks_file"] = json!(true);
    }
}

/// The result of a command that leaves the proposal with a version: its id, current version, state and the task's status.
fn changed_json(detail: &ProposalDetail) -> Value {
    json!({
        "id": detail.summary.id,
        "version": version(detail.summary.current_version),
        "state": detail.summary.state.as_str(),
        "task": detail.summary.task,
        "status": detail.task_status.as_str(),
    })
}

/// The result of `create_proposal` or `update_proposal`: the proposal when its version was made, or the check run fold makes it after.
fn proposed_json(proposed: Proposed) -> Value {
    match proposed {
        Proposed::Made(detail) => changed_json(&detail),
        Proposed::Checking {
            run,
            task,
            workspace,
        } => json!({
            "task": task,
            "workspace": workspace,
            "checks": "running",
            "run": run,
            "hint": checks::EDIT_HINT,
        }),
    }
}

/// Why the open proposal is flagged, with the agent that acts on it now: null when the review lead acts, to start a reviewer.
fn conflicted_reason_json(reason: &ConflictedReason) -> Value {
    match reason {
        ConflictedReason::MergeConflict { fixer, before_turn } => json!({
            "kind": "merge_conflict",
            "fixer": fixer.as_ref().map(ToString::to_string),
            "before_turn": before_turn,
        }),
        ConflictedReason::LaneRefresh {
            lane,
            refresh,
            fixer,
            before_turn,
        } => json!({
            "kind": "lane_refresh",
            "lane": lane,
            "refresh": refresh,
            "fixer": fixer.as_ref().map(ToString::to_string),
            "before_turn": before_turn,
        }),
        ConflictedReason::LaneChecksFailed { lane, run, fixer } => json!({
            "kind": "lane_checks_failed",
            "lane": lane,
            "run": run.to_string(),
            "fixer": fixer.as_ref().map(ToString::to_string),
        }),
    }
}

fn gate_json(state: &GateState) -> Value {
    let gate = match state.gate {
        Gate::Open => "open",
        Gate::Version => "version",
        Gate::Caller => "caller",
        Gate::Approval => "approval",
        Gate::HumanReview => "human_review",
        Gate::Prerequisites => "prerequisites",
        Gate::Merge => "merge",
    };
    match &state.status {
        GateStatus::Met => json!({"gate": gate, "status": "met"}),
        GateStatus::Unmet(refusal) => {
            json!({"gate": gate, "status": "unmet", "code": refusal.code()})
        }
        GateStatus::CheckedAtIntegration => {
            json!({"gate": gate, "status": "checked_at_integration"})
        }
        GateStatus::NotRequired => json!({"gate": gate, "status": "not_required"}),
    }
}

/// The scope a review followed, with fold's suggestion and the rules behind it.
fn scope_record_json(scope: &ReviewScopeRecord) -> Value {
    json!({
        "scope": scope.scope.as_str(),
        "since": version(scope.since),
        "suggested": scope.suggested.as_str(),
        "rules": scope.rules.iter().map(|rule| rule.as_str()).collect::<Vec<_>>(),
        "reason": scope.reason,
    })
}

/// How much of a review body of an earlier version the short form of `get_proposal` shows: enough to see what the review was about. The reviews of the selected version keep their whole body, which is what its author acts on.
const EARLIER_REVIEW_HEAD_CHARS: usize = 200;

/// A task the proposal's task needs or that needs it, with its status.
fn task_ref_json(task: &TaskRef) -> Value {
    json!({
        "id": task.id,
        "title": task.title.as_str(),
        "status": task.status.as_str(),
    })
}

/// The answer of `get_proposal`. Without `full` it leaves out the evidence text, all of the intent but its summary and its parts' names and file counts, the task description and most of each earlier version's review bodies, the largest parts of a proposal that a caller rarely needs on every read.
fn view_json(view: &ProposalView, full: bool) -> Value {
    let detail = &view.detail;
    let summary = &detail.summary;
    let selected = &detail.selected;
    let versions: Vec<Value> = detail
        .versions
        .iter()
        .map(|entry| {
            let mut line = json!({
                "version": version(entry.version),
                "base": entry.base,
                "changeset": entry.changeset,
                "created_by": entry.created_by,
                "created_at": entry.created_at.as_millis(),
            });
            // The reviewer that holds the review claim made this version in its review checkout, so `created_by` is not the author.
            if entry.fixed_in_checkout.is_some() {
                line["reviewer_fix"] = json!(true);
            }
            line
        })
        .collect();
    let reviews: Vec<Value> = view
        .reviews
        .iter()
        .map(|review| {
            let mut line = json!({
                "version": version(review.version),
                "verdict": review.verdict.as_str(),
                "reviewer": review.reviewer.as_str(),
                "body": review.body,
                "comments": review.comments,
            });
            if !full && review.version < selected.version {
                line["body"] = json!(shorten(&review.body, EARLIER_REVIEW_HEAD_CHARS));
                line["body_chars"] = json!(review.body.chars().count());
            }
            // A human edit keeps the agent approvals of the version it was made from.
            if let Some(kept) = review.kept_from {
                line["kept_from"] = json!(version(kept));
            }
            if let Some(scope) = &review.scope {
                line["scope"] = scope_record_json(scope);
            }
            line
        })
        .collect();
    let mut value = json!({
        "id": summary.id,
        "title": summary.title,
        "author": summary.author.as_str(),
        "state": summary.state.as_str(),
        "turn": summary.turn.map(|turn| turn.as_str()),
        "close_reason": summary.close_reason,
        "version": version(selected.version),
        "current_version": version(summary.current_version),
        "versions": versions,
        "base": selected.base,
        "changeset": selected.changeset,
        "task": {
            "id": view.task.id,
            "title": view.task.title.as_str(),
            "status": view.task.status.as_str(),
        },
        "needs": view.prerequisites.iter().map(task_ref_json).collect::<Vec<_>>(),
        "needed_by": view.dependents.iter().map(task_ref_json).collect::<Vec<_>>(),
        "claim": view.claim.as_ref().map(|claim| json!({
            "holder": claim.holder.as_str(),
            "stale": claim.stale,
            "renewed_at": claim.renewed_at.as_millis(),
        })),
        "reviews": reviews,
        "comments": {
            "total": view.comments.total,
            "on_version": view.comments.selected,
            "outdated": view.comments.outdated,
        },
        "last_reviewed": view.last_reviewed.map(version),
        "review_scope": view.last_reviewed.map(|since| json!({
            "since": version(since),
            "chosen": view.scope_choice.as_ref().map(|choice| json!({
                "scope": choice.scope.as_str(),
                "reason": choice.reason,
                "by": choice.chosen_by,
            })),
        })),
        "gates": view.gates.iter().map(gate_json).collect::<Vec<_>>(),
        "human_review": mark_json(summary.human_review.as_ref()),
        "human_approval": summary.human_approval.as_str(),
        "conflict": detail.conflict,
        "conflicted_reason": view.conflicted_reason.as_ref().map(conflicted_reason_json),
        "checks": view.checks.iter().map(checks::run_json).collect::<Vec<_>>(),
        "checks_failed": summary.checks_failed,
        "integration_queued": summary.integration_queued,
        "review_plan": view.review_plan.as_ref().map(plans::proposal_plan_json),
        "integrated": view.integrated.map(|(revision, batch)| json!({
            "revision": revision,
            "batch": batch,
        })),
        "files": view.files.iter().map(file_line).collect::<Vec<_>>(),
        "totals": {
            "files": view.totals.files,
            "added": view.totals.added_lines,
            "removed": view.totals.removed_lines,
        },
    });
    kept_json(&mut value, summary);
    if !view.related_tasks.is_empty() {
        value["related_tasks"] = view
            .related_tasks
            .iter()
            .map(|related| {
                let candidate = &related.candidate;
                let mut task = json!({
                    "id": candidate.task,
                    "status": candidate.status.as_str(),
                    "title": related.title.as_str(),
                    "relation": candidate.relation.as_str(),
                });
                if let Some(proposal) = candidate.proposal {
                    task["proposal"] = json!(proposal);
                }
                task
            })
            .collect();
        let candidates: Vec<PlanCandidate> = view
            .related_tasks
            .iter()
            .map(|related| related.candidate)
            .collect();
        value["plan_hint"] = json!(plan_hint(summary.id, &candidates).0);
    }
    // The run of an update or a reviewer's fix has no version until its checks pass, so it is not among the version's checks; approve and integrate wait for it.
    if let Some(update) = view.update_run {
        value["update_run"] = json!({
            "run": update.run,
            "purpose": update.purpose.as_str(),
        });
    }
    if let Some(place) = &view.lane {
        value["lane"] = lane_json(place);
    }
    put_queue(&mut value, view.queue.as_ref());
    value["intent"] = selected
        .intent
        .as_ref()
        .map_or(Value::Null, |intent| intent_json(intent, full));
    if full {
        value["evidence"] = json!(selected.evidence);
        value["task"]["description"] = json!(view.task.description.as_str());
    } else {
        value["evidence_chars"] = json!(
            selected
                .evidence
                .as_deref()
                .map_or(0, |text| text.chars().count())
        );
    }
    value
}

fn comment_json(comment: &CommentView) -> Value {
    let mut line = json!({
        "id": comment.id,
        "version": version(comment.version),
        "author": comment.author.as_str(),
        "verdict": comment.verdict.as_str(),
        "body": comment.body,
        "outdated": comment.outdated,
    });
    if let Some(location) = &comment.location {
        line["path"] = json!(location.path);
        line["side"] = json!(location.side.as_str());
        line["start_line"] = json!(location.start_line);
        line["end_line"] = json!(location.end_line);
    }
    if let Some(reply) = comment.reply_to {
        line["reply_to"] = json!(reply);
    }
    if let Some(link) = &comment.batch_comment {
        line["batch_comment"] = json!({
            "batch": link.batch,
            "number": link.number,
            "members": link.members,
        });
    }
    line
}

fn comment_input(index: usize, input: ReviewCommentInput) -> Result<CommentInput, FoldError> {
    let field = format!("comments[{index}]");
    let side = input
        .side
        .as_deref()
        .map(|side| {
            Side::parse(side).ok_or_else(|| {
                FoldError::new(
                    codes::INVALID_REQUEST,
                    format!("{field}: side is old or new"),
                )
                .with_details([("field", json!(field))])
                .with_hint("give side as old or new, then call submit_review again")
            })
        })
        .transpose()?;
    let location =
        CommentLocation::from_parts(&field, input.path, side, input.start_line, input.end_line)?;
    let reply_to = input
        .reply_to
        .as_deref()
        .map(|text| id::<CommentId>(text, "call get_review_comments to see the comment ids"))
        .transpose()?;
    Ok(CommentInput {
        location,
        reply_to,
        body: input.body,
    })
}

async fn create_proposal(
    reviews: &ReviewService,
    actor: &Actor,
    arguments: &JsonObject,
) -> Result<Value, FoldError> {
    let input: CreateProposalInput = parse(arguments)?;
    let detail = reviews
        .create_proposal(
            actor,
            task_id(&input.task)?,
            &input.title,
            intent_arg(input.intent, CREATE_PROPOSAL)?,
            input.evidence.as_deref(),
        )
        .await
        .map_err(from_review)?;
    Ok(proposed_json(detail))
}

async fn list_proposals(
    reviews: &ReviewService,
    arguments: &JsonObject,
) -> Result<Value, FoldError> {
    let input: ListProposalsInput = parse(arguments)?;
    let state = input
        .state
        .as_deref()
        .map(|text| {
            ProposalState::parse(text).ok_or_else(|| {
                FoldError::new(
                    codes::INVALID_REQUEST,
                    "state is open, integrated or closed",
                )
                .with_details([("field", json!("state"))])
                .with_hint("call list_proposals with state open, integrated or closed")
            })
        })
        .transpose()?;
    let (rows, lanes, queue) = reviews
        .list_proposals_in_lanes(ProposalFilter {
            state,
            unclaimed: input.unclaimed,
            limit: Some(input.limit.unwrap_or(DEFAULT_PROPOSAL_LIST)),
            ..ProposalFilter::default()
        })
        .await
        .map_err(from_review)?;
    let listed: Vec<Value> = rows
        .iter()
        .map(|row| {
            let mut value = summary_json(row);
            if let Some(place) = lanes.iter().find(|place| place.proposal == row.id) {
                value["lane"] = lane_json(place);
            }
            put_queue(&mut value, queue.standing(row.id));
            value
        })
        .collect();
    Ok(json!({"proposals": listed}))
}

async fn get_proposal(
    server: &FoldServer,
    reviews: &ReviewService,
    actor: &Actor,
    arguments: &JsonObject,
) -> Result<Value, FoldError> {
    let input: GetProposalInput = parse(arguments)?;
    let full = full_detail(input.detail.as_deref(), "get_proposal", "the short form")?;
    let proposal = proposal_id(&input.id)?;
    server
        .bind_review(
            input.reviewer_session.as_deref(),
            Some(proposal),
            input.version,
        )
        .await?;
    let view = reviews
        .view_proposal(actor, proposal, input.version)
        .await
        .map_err(from_review)?;
    Ok(view_json(&view, full))
}

async fn get_proposal_diff(
    server: &FoldServer,
    reviews: &ReviewService,
    arguments: &JsonObject,
) -> Result<Value, FoldError> {
    let input: GetProposalDiffInput = parse(arguments)?;
    let proposal = proposal_id(&input.id)?;
    let range = ChangeRange {
        version: input.version,
        since: input.since,
    };
    server
        .bind_review(
            input.reviewer_session.as_deref(),
            Some(proposal),
            input.version,
        )
        .await?;
    proposal_diff(reviews, proposal, range, input.path.as_deref()).await
}

async fn proposal_diff(
    reviews: &ReviewService,
    proposal: ProposalId,
    range: ChangeRange,
    path: Option<&str>,
) -> Result<Value, FoldError> {
    let (shown, since, mut value) = match path {
        Some(path) => {
            let diff = reviews
                .proposal_file_diff(proposal, range, path)
                .await
                .map_err(from_review)?;
            (diff.version, diff.since, file_diff_value(&diff.change))
        }
        None => match range.since {
            Some(since) => {
                let changes = reviews
                    .proposal_since_change(proposal, range.version, since)
                    .await
                    .map_err(from_review)?;
                let facts = &changes.change;
                let mut value = comparison_value(proposal, &facts.delta);
                value["earlier"] = totals_value(&facts.earlier);
                value["new_files"] = json!(facts.new_files);
                value["base_moved"] = json!(facts.base_moved);
                value["base_conflicts"] = json!(facts.base_conflicts);
                let suggestion = scope_suggestion(changes.version, facts);
                value["suggested_scope"] = json!(suggestion.scope.as_str());
                value["scope_rules"] = json!(
                    suggestion
                        .rules
                        .iter()
                        .map(|rule| rule.as_str())
                        .collect::<Vec<_>>()
                );
                (changes.version, changes.since, value)
            }
            None => {
                let changes = reviews
                    .proposal_changes(proposal, range)
                    .await
                    .map_err(from_review)?;
                let value = comparison_value(proposal, &changes.change);
                (changes.version, changes.since, value)
            }
        },
    };
    let last = reviews
        .last_reviewed(proposal, shown)
        .await
        .map_err(from_review)?;
    value["version"] = json!(version(shown));
    value["since"] = json!(since.map(version));
    value["last_reviewed"] = json!(last.map(version));
    Ok(value)
}

fn comparison_value(proposal: ProposalId, comparison: &StateComparison) -> Value {
    json!({
        "id": proposal,
        "from": comparison.from.label,
        "to": comparison.to.label,
        "files": comparison.files.iter().map(file_line).collect::<Vec<_>>(),
        "totals": totals_value(&comparison.totals),
    })
}

fn totals_value(totals: &Totals) -> Value {
    json!({
        "files": totals.files,
        "added": totals.added_lines,
        "removed": totals.removed_lines,
    })
}

async fn update_proposal(
    reviews: &ReviewService,
    actor: &Actor,
    arguments: &JsonObject,
) -> Result<Value, FoldError> {
    let input: UpdateProposalInput = parse(arguments)?;
    let detail = reviews
        .update_proposal(
            actor,
            proposal_id(&input.id)?,
            intent_arg(input.intent, UPDATE_PROPOSAL)?,
            input.evidence.as_deref(),
        )
        .await
        .map_err(from_review)?;
    Ok(proposed_json(detail))
}

async fn close_proposal(
    reviews: &ReviewService,
    actor: &Actor,
    arguments: &JsonObject,
) -> Result<Value, FoldError> {
    let input: CloseProposalInput = parse(arguments)?;
    let detail = reviews
        .close_proposal(actor, proposal_id(&input.id)?, &input.reason)
        .await
        .map_err(from_review)?;
    Ok(changed_json(&detail))
}

async fn claim_review(
    reviews: &ReviewService,
    actor: &Actor,
    arguments: &JsonObject,
) -> Result<Value, FoldError> {
    let input: ClaimReviewInput = parse(arguments)?;
    let choice = match (&input.scope, &input.reason) {
        (Some(scope), reason) => Some(scope_choice(
            &input.id,
            scope,
            reason.as_deref().unwrap_or_default(),
        )?),
        (None, Some(_)) => {
            return Err(
                FoldError::new(codes::INVALID_REQUEST, "a reason goes with a scope")
                    .with_details([("field", json!("reason"))])
                    .with_hint("pass scope with the reason, or leave both out"),
            );
        }
        (None, None) => None,
    };
    let claim = reviews
        .claim_review_with_scope(actor, proposal_id(&input.id)?, choice)
        .await
        .map_err(from_review)?;
    Ok(json!({
        "id": claim.proposal,
        "holder": claim.holder.as_str(),
        "acquired_at": claim.acquired_at.as_millis(),
        "renewed_at": claim.renewed_at.as_millis(),
        "stale": claim.stale,
    }))
}

async fn set_review_scope(
    reviews: &ReviewService,
    actor: &Actor,
    arguments: &JsonObject,
) -> Result<Value, FoldError> {
    let input: SetReviewScopeInput = parse(arguments)?;
    let choice = scope_choice(&input.id, &input.scope, &input.reason)?;
    let proposal = choice.proposal;
    let scope = choice.scope;
    reviews
        .set_review_scope(actor, input.version, choice)
        .await
        .map_err(from_review)?;
    Ok(json!({
        "id": proposal,
        "version": version(input.version),
        "scope": scope.as_str(),
    }))
}

async fn release_review(
    reviews: &ReviewService,
    actor: &Actor,
    arguments: &JsonObject,
) -> Result<Value, FoldError> {
    let input: ReleaseReviewInput = parse(arguments)?;
    let proposal = proposal_id(&input.id)?;
    reviews
        .release_review(actor, proposal, input.reason.as_deref())
        .await
        .map_err(from_review)?;
    Ok(json!({"id": proposal, "released": true}))
}

async fn create_review_checkout(
    server: &FoldServer,
    reviews: &ReviewService,
    actor: &Actor,
    arguments: &JsonObject,
) -> Result<Value, FoldError> {
    let input: CreateReviewCheckoutInput = parse(arguments)?;
    let proposal = proposal_id(&input.id)?;
    server
        .bind_review(
            input.reviewer_session.as_deref(),
            Some(proposal),
            input.version,
        )
        .await?;
    let checkout = reviews
        .create_review_checkout(actor, proposal)
        .await
        .map_err(from_review)?;
    let mut result = json!({
        "workspace": checkout.workspace.id,
        "path": checkout.workspace.path,
        "version": version(checkout.version),
    });
    super::workspaces::setup_fields(&mut result, &checkout.setup);
    Ok(result)
}

async fn submit_review_fix(
    server: &FoldServer,
    reviews: &ReviewService,
    actor: &Actor,
    arguments: &JsonObject,
) -> Result<Value, FoldError> {
    let input: SubmitReviewFixInput = parse(arguments)?;
    let proposal = proposal_id(&input.id)?;
    let guard = server
        .bind_review(
            input.reviewer_session.as_deref(),
            Some(proposal),
            Some(input.version),
        )
        .await?;
    let fixes: Vec<ReviewFix> = input
        .fixes
        .into_iter()
        .map(|fix| ReviewFix {
            path: fix.path,
            reason: fix.reason,
        })
        .collect();
    let fixed = reviews
        .submit_authorized_review_fix(
            (actor, guard.as_deref()),
            proposal,
            input.version,
            &fixes,
            &input.checks,
            intent_arg(input.intent, SUBMIT_REVIEW_FIX)?,
        )
        .await
        .map_err(from_review)?;
    let fixed = match fixed {
        FixOutcome::Fixed(fixed) => fixed,
        FixOutcome::Checking {
            run,
            task,
            checkout,
        } => {
            return Ok(json!({
                "task": task,
                "checkout": checkout,
                "checks": "running",
                "run": run,
            }));
        }
        FixOutcome::Pending {
            proposal,
            version: fixed,
            checkout,
        } => {
            return Ok(json!({
                "pending": true,
                "proposal": proposal,
                "version": version(fixed),
                "checkout": checkout,
                "reason": "working",
            }));
        }
    };
    let mut value = changed_json(&fixed.detail);
    value["from_version"] = json!(version(fixed.from_version));
    value["changeset"] = json!(fixed.changeset);
    value["checkout"] = json!(fixed.checkout);
    Ok(value)
}

async fn submit_review(
    server: &FoldServer,
    reviews: &ReviewService,
    actor: &Actor,
    arguments: &JsonObject,
) -> Result<Value, FoldError> {
    let input: SubmitReviewInput = parse(arguments)?;
    let proposal = proposal_id(&input.id)?;
    let verdict = Verdict::parse(&input.verdict).ok_or_else(|| {
        FoldError::new(
            codes::INVALID_REQUEST,
            "verdict is comment, request_changes, approve or reject",
        )
        .with_details([("field", json!("verdict"))])
        .with_hint("call submit_review with verdict comment, request_changes, approve or reject")
    })?;
    let comments = input
        .comments
        .into_iter()
        .enumerate()
        .map(|(index, comment)| comment_input(index, comment))
        .collect::<Result<Vec<_>, _>>()?;
    let guard = server
        .bind_review(
            input.reviewer_session.as_deref(),
            Some(proposal),
            Some(input.version),
        )
        .await?;
    let submitted = reviews
        .submit_authorized_review(
            (actor, guard.as_deref()),
            proposal,
            input.version,
            verdict,
            &input.body,
            comments,
        )
        .await
        .map_err(from_review)?;
    Ok(json!({
        "id": submitted.proposal,
        "version": version(submitted.version),
        "verdict": submitted.verdict.as_str(),
        "comments": submitted.comments,
        "state": submitted.summary.state.as_str(),
        "turn": submitted.summary.turn.map(|turn| turn.as_str()),
    }))
}

async fn get_review_comments(
    reviews: &ReviewService,
    arguments: &JsonObject,
) -> Result<Value, FoldError> {
    let input: ProposalVersionInput = parse(arguments)?;
    let comments = reviews
        .list_comments(proposal_id(&input.id)?, input.version)
        .await
        .map_err(from_review)?;
    Ok(json!({"comments": comments.iter().map(comment_json).collect::<Vec<_>>()}))
}

async fn integrate_proposal(
    reviews: &ReviewService,
    actor: &Actor,
    arguments: &JsonObject,
) -> Result<Value, FoldError> {
    let input: IntegrateProposalInput = parse(arguments)?;
    let proposal = proposal_id(&input.id)?;
    match reviews
        .integrate_proposal(actor, proposal, input.expected_version)
        .await
        .map_err(from_review)?
    {
        IntegrationOutcome::Succeeded { revision } => Ok(json!({
            "id": proposal,
            "result": "succeeded",
            "revision": revision,
        })),
        IntegrationOutcome::Conflicted(conflicts) => {
            Err(integration_conflicted(proposal, &conflicts))
        }
        IntegrationOutcome::ChecksFailed { run } => Ok(json!({
            "id": proposal,
            "result": "checks_failed",
            "run": run,
        })),
        IntegrationOutcome::Queued => Ok(json!({
            "id": proposal,
            "result": "queued",
        })),
    }
}

/// `submit_main_change`, which waits for the integration checks inside the call: a cancelled call stops waiting, and once its turn is held the integration goes on and fold sends the main agent its result.
pub async fn submit_main_change_tool(
    server: &FoldServer,
    arguments: &JsonObject,
    context: &rmcp::service::RequestContext<rmcp::RoleServer>,
) -> Result<Option<Value>, FoldError> {
    let Some(reviews) = &server.reviews else {
        return Ok(None);
    };
    let actor = server.actor().await?;
    tokio::select! {
        value = submit_main_change(reviews, &actor, arguments) => value.map(Some),
        () = context.ct.cancelled() => Ok(Some(json!({"cancelled": true}))),
    }
}

async fn submit_main_change(
    reviews: &ReviewService,
    actor: &Actor,
    arguments: &JsonObject,
) -> Result<Value, FoldError> {
    let input: SubmitMainChangeInput = parse(arguments)?;
    let changeset: ChangesetId = id(
        &input.changeset,
        "pass the changeset that record_changes returned, such as C-40",
    )?;
    let change = DirectChange {
        changeset,
        message: input.message,
    };
    match reviews
        .integrate_direct(actor, change)
        .await
        .map_err(from_review)?
    {
        DirectOutcome::Succeeded { revision } => Ok(json!({
            "changeset": changeset,
            "result": "succeeded",
            "revision": revision,
        })),
        DirectOutcome::Conflicted(conflicts) => Err(direct_conflicted(changeset, &conflicts)),
        DirectOutcome::ChecksFailed { run } => Ok(json!({
            "changeset": changeset,
            "result": "checks_failed",
            "run": run,
        })),
    }
}

async fn clear_human_review(
    reviews: &ReviewService,
    actor: &Actor,
    arguments: &JsonObject,
) -> Result<Value, FoldError> {
    let input: ClearHumanReviewInput = parse(arguments)?;
    let tasks = input
        .tasks
        .iter()
        .map(|task| task_id(task))
        .collect::<Result<Vec<_>, _>>()?;
    let words = UserWords::parse(&input.user_words)?;
    let results = reviews
        .clear_human_review(actor, &tasks, Some(&words))
        .await
        .map_err(from_review)?;
    let mut cleared = Vec::new();
    let mut unmarked = Vec::new();
    for (task, mark) in results {
        match mark {
            Some(mark) => {
                let mut value = mark_json(Some(&mark));
                value["task"] = json!(task);
                cleared.push(value);
            }
            None => unmarked.push(task),
        }
    }
    Ok(json!({"cleared": cleared, "unmarked": unmarked}))
}

async fn require_human_review(
    reviews: &ReviewService,
    actor: &Actor,
    arguments: &JsonObject,
) -> Result<Value, FoldError> {
    let input: RequireHumanReviewInput = parse(arguments)?;
    let task = task_id(&input.task)?;
    let reviewer = input
        .reviewer
        .as_deref()
        .map(HumanName::parse)
        .transpose()
        .map_err(|error| {
            FoldError::from(error).with_hint(
                "pass a human name such as tanim as reviewer, or leave it out, then call require_human_review again",
            )
        })?;
    let mark = reviews
        .require_human_review(actor, task, reviewer, &input.reason)
        .await
        .map_err(from_review)?;
    let mut value = mark_json(Some(&mark));
    value["task"] = json!(task);
    Ok(value)
}
