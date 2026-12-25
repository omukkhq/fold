use std::collections::BTreeSet;

use fold_cli::claude_files::{
    self, ON_DEMAND_FILES, ON_DEMAND_TEXTS, SKILL_FILES, SKILL_TEXTS, role_skill_file,
};
use fold_core::roles::Role;
use fold_daemon::services::reviews::HumanApproval;

/// The rules every skill ends with.
const SHARED: &str = include_str!("../templates/parts/shared.md");
const AGENTS_SECTION: &str = include_str!("../templates/agents_section.md");
const REFERENCE: &str = include_str!("../templates/REFERENCE.md");

/// The name of a skill file: the skill's name for a `SKILL.md`, such as `fold-main`, else the file name, such as `ERRORS.md`.
#[cfg(test)]
fn skill_name(path: &str) -> &str {
    match path.strip_suffix("/SKILL.md") {
        Some(folder) => folder.rsplit('/').next().unwrap_or(folder),
        None => path.rsplit('/').next().unwrap_or(path),
    }
}

/// The frontmatter of a skill without its fences, and the text after it.
#[cfg(test)]
fn frontmatter(text: &str) -> (&str, &str) {
    let rest = text.strip_prefix("---\n").expect("frontmatter");
    let (frontmatter, body) = rest.split_once("\n---\n").expect("frontmatter end");
    (frontmatter, body)
}

/// The text fold writes into the skill file `path`.
#[cfg(test)]
fn skill_text(path: &str) -> &'static str {
    SKILL_FILES
        .into_iter()
        .zip(SKILL_TEXTS)
        .find(|(file, _)| *file == path)
        .map(|(_, text)| text)
        .unwrap_or_else(|| panic!("{path} is no skill file"))
}

/// The skill that holds the steps of `role`.
#[cfg(test)]
fn role_skill(role: Role) -> &'static str {
    skill_text(role_skill_file(role))
}

/// The on-demand files that `text` names, by file name in backticks, each with its text.
#[cfg(test)]
fn named_on_demand(text: &str) -> Vec<(&'static str, &'static str)> {
    ON_DEMAND_FILES
        .into_iter()
        .zip(ON_DEMAND_TEXTS)
        .filter(|(path, _)| text.contains(&format!("`{}`", skill_name(path))))
        .collect()
}

/// What a session of `role` reads: its skill and every on-demand file its skill names.
#[cfg(test)]
fn role_reading(role: Role) -> String {
    let skill = role_skill(role);
    std::iter::once(skill)
        .chain(named_on_demand(skill).into_iter().map(|(_, text)| text))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The `fold` skill: the index of the role skills and the skill of a session opened by hand.
#[cfg(test)]
fn index() -> &'static str {
    skill_text(claude_files::SKILL_FILE)
}

/// Every skill file but the reference, which has tests of its own, by file name: the index, the skill of each role and the errors.
#[cfg(test)]
fn skill_files() -> Vec<(&'static str, &'static str)> {
    SKILL_FILES
        .into_iter()
        .zip(SKILL_TEXTS)
        .filter(|(path, _)| *path != claude_files::REFERENCE_FILE)
        .map(|(path, text)| (skill_name(path), text))
        .collect()
}

/// The backticked identifiers of every file of [`skill_files`] together.
#[cfg(test)]
fn skill_identifiers() -> BTreeSet<String> {
    skill_files()
        .into_iter()
        .flat_map(|(_, text)| backticked_identifiers(text))
        .collect()
}

const FOLD_TOOLS: [&str; 137] = [
    "register_agent",
    "list_agents",
    "define_area",
    "update_area",
    "start_worker",
    "stop_worker",
    "list_workers",
    "set_worker_limits",
    "pause_project",
    "resume_project",
    "send_message",
    "get_inbox",
    "get_thread",
    "acknowledge_message",
    "get_events",
    "wait_for_events",
    "get_activity",
    "get_task_graph",
    "get_ready_tasks",
    "get_task",
    "list_decisions",
    "search_knowledge",
    "record_observation",
    "propose_project_rule",
    "get_conflict_report",
    "draft_goal",
    "submit_goal",
    "get_goal_progress",
    "link_goal_evidence",
    "get_plan_candidate",
    "propose_replan",
    "get_replan",
    "get_goal",
    "list_goals",
    "get_milestone",
    "get_goal_cost",
    "transfer_task",
    "get_adoption_preview",
    "get_task_ownership",
    "create_task",
    "create_task_plan",
    "publish_task_plan",
    "get_task_plan",
    "discard_task_plan",
    "update_task",
    "delete_task",
    "archive_task",
    "add_dependency",
    "remove_dependency",
    "add_checklist_item",
    "update_checklist_item",
    "move_checklist_item",
    "remove_checklist_item",
    "create_label",
    "claim_task",
    "release_task",
    "takeover_claim",
    "report_task",
    "complete_task",
    "send_back_task",
    "back_to_todo",
    "reopen_task",
    "record_flow_test",
    "set_hold",
    "clear_hold",
    "watch_tasks",
    "unwatch_tasks",
    "get_repository_state",
    "get_revision",
    "compare_revisions",
    "create_workspace",
    "get_workspace",
    "get_workspace_changes",
    "record_checkpoint",
    "list_checkpoints",
    "restore_checkpoint",
    "record_changes",
    "sync_workspace",
    "abandon_workspace",
    "create_proposal",
    "list_proposals",
    "get_proposal",
    "get_proposal_diff",
    "update_proposal",
    "close_proposal",
    "claim_review",
    "release_review",
    "create_review_checkout",
    "submit_review",
    "get_review_comments",
    "integrate_proposal",
    "require_human_review",
    "clear_human_review",
    "create_review_batch",
    "list_review_batches",
    "get_review_batch",
    "remove_from_batch",
    "create_batch_checkout",
    "submit_batch_review",
    "create_request",
    "list_requests",
    "get_request",
    "get_request_attachment",
    "claim_request",
    "release_request",
    "submit_request_draft",
    "request_draft_changes",
    "edit_request_draft",
    "approve_request_draft",
    "close_request",
    "write_handoff",
    "open_main_workspace",
    "submit_main_change",
    "add_exclude_patterns",
    "submit_review_fix",
    "run_checks",
    "get_check_run",
    "cancel_check_run",
    "list_flaky_checks",
    "list_check_runs",
    "clean_check_dir",
    "set_review_scope",
    "restart_worker",
    "mark_answered",
    "create_review_plan",
    "change_review_plan",
    "get_review_plan",
    "list_review_plans",
    "integrate_review_batch",
    "list_open_asks",
    "get_needs_you",
    "settle_agent_changes",
    "share_paths",
    "change_shared_file",
    "reopen_ask",
    "create_main_copy",
    "remove_main_copy",
];

/// The tools of `FOLD_TOOLS` that the MCP server lists and the skill does not teach yet. A tool leaves this list in the change that teaches it.
const PENDING_TOOLS: [&str; 1] = ["get_replan"];

/// Every code of the error table and the named `invalid_request` reasons.
const FOLD_ERROR_CODES: [&str; 252] = [
    "knowledge_off",
    "knowledge_closed",
    "invalid_id",
    "invalid_timestamp",
    "invalid_request",
    "invalid_name",
    "invalid_config",
    "invalid_handshake",
    "protocol_version_unsupported",
    "invalid_host_paths",
    "not_found",
    "auth_required",
    "invalid_token",
    "token_not_found",
    "human_name_required",
    "human_required",
    "user_words_required",
    "task_not_done",
    "ask_reopen_denied",
    "ask_still_open",
    "unknown_human",
    "host_not_allowed",
    "agent_not_registered",
    "agent_not_found",
    "agent_already_bound",
    "worker_not_found",
    "project_unavailable",
    "internal_error",
    "handshake_unavailable",
    "project_exists",
    "project_not_found",
    "daemon_already_running",
    "runtime_dir_missing",
    "schema_too_new",
    "database_locked",
    "web_not_built",
    "seed_exists",
    "doctor_checks_failed",
    "service_install_failed",
    "goal_version_stale",
    "goal_request_conflict",
    "goal_not_pending",
    "goal_not_approved",
    "milestone_blocked",
    "plan_version_stale",
    "plan_request_conflict",
    "plan_decision_conflict",
    "plan_approval_required",
    "flow_origin_invalid",
    "flow_origin_stale",
    "flow_origin_conflict",
    "goal_evidence_invalid",
    "goal_evidence_stale",
    "goal_evidence_blocked",
    "main_message_conflict",
    "main_unavailable",
    "delegation_exceeded",
    "delegation_inactive",
    "retry_limit_reached",
    "amendment_target_started",
    "adoption_conflict",
    "goal_paused",
    "goal_cancelled",
    "task_not_found",
    "task_closed",
    "label_exists",
    "label_not_found",
    "invalid_label_color",
    "dependency_cycle",
    "dependency_exists",
    "dependency_not_found",
    "already_claimed",
    "already_holder",
    "claim_not_found",
    "claim_not_stale",
    "not_claimed",
    "not_claim_holder",
    "actor_cannot_claim",
    "invalid_checklist_name",
    "invalid_step_text",
    "checklist_item_not_found",
    "workspace_exists",
    "workspace_not_found",
    "workspace_not_active",
    "not_workspace_owner",
    "unresolved_conflicts",
    "checkpoint_not_found",
    "workspace_write_unfinished",
    "already_current",
    "workspace_changed_during_sync",
    "object_missing",
    "target_not_empty",
    "too_large",
    "revision_not_found",
    "path_not_in_comparison",
    "invalid_path",
    "invalid_state_ref",
    "git_failed",
    "git_sync_map_invalid",
    "git_not_found",
    "remote_not_set",
    "remote_ahead",
    "object_corrupt",
    "object_io",
    "workspace_io",
    "unrecorded_changes",
    "invalid_hash",
    "tree_invalid",
    "revision_invalid",
    "export_diverged",
    "gc_in_progress",
    "message_not_found",
    "recipient_not_found",
    "invalid_event_filter",
    "invalid_last_event_id",
    "invalid_push_target",
    "proposal_not_found",
    "proposal_exists",
    "proposal_not_open",
    "not_proposal_author",
    "version_unchanged",
    "stale_version",
    "author_cannot_review",
    "author_cannot_integrate",
    "integrator_required",
    "review_claim_required",
    "empty_review",
    "unknown_comment_path",
    "invalid_comment_range",
    "checkout_failed",
    "human_review_already_set",
    "not_approved",
    "changes_requested",
    "human_approval_missing",
    "prerequisites_not_done",
    "head_moved",
    "integration_conflicted",
    "integration_failed",
    "integration_running",
    "request_not_found",
    "request_not_open",
    "requester_required",
    "drafter_required",
    "orchestrator_required",
    "invalid_draft",
    "review_batch_not_found",
    "review_batch_not_open",
    "already_in_batch",
    "not_batch_member",
    "batch_conflict",
    "unattributed_lines",
    "area_not_found",
    "area_exists",
    "area_has_lead",
    "main_agent_required",
    "worker_start_denied",
    "worker_stop_denied",
    "task_outside_area",
    "worker_limit_reached",
    "worker_exists",
    "task_models_differ",
    "worker_process_not_found",
    "main_tag_denied",
    "handoff_denied",
    "permission_question_not_found",
    "permission_question_closed",
    "worker_peer_refused",
    "main_session_peer_refused",
    "client_header_required",
    "invalid_task_kind",
    "task_kind_denied",
    "task_kind_mismatch",
    "task_already_reported",
    "task_not_reported",
    "task_check_denied",
    "agent_approval_required",
    "project_paused",
    "invalid_hold_reason",
    "task_on_hold",
    "task_needs_human",
    "task_hold_denied",
    "checklist_denied",
    "checklist_ambiguous",
    "human_edit_denied",
    "worker_busy",
    "file_not_editable",
    "checks_file_invalid",
    "checks_running",
    "checks_repeated_failure",
    "check_run_not_found",
    "check_cancel_denied",
    "check_run_ended",
    "worker_claim_denied",
    "main_area",
    "ask_not_open",
    "ask_close_denied",
    "recipient_not_reader",
    "review_lead_delegates",
    "review_plan_not_found",
    "review_plan_not_open",
    "review_plan_too_large",
    "review_plan_denied",
    "task_not_awaitable",
    "proposal_not_plannable",
    "already_in_plan",
    "main_supervised",
    "main_interactive",
    "main_not_supervised",
    "update_checks_running",
    "path_not_tracked",
    "notify_target_not_found",
    "invalid_notify_target",
    "notify_send_failed",
    "notify_settings_io",
    "plaintext_notify_target",
    "notify_send_not_found",
    "notify_target_inactive",
    "invalid_intent",
    "record_needs_confirmation",
    "agent_change_not_found",
    "account_in_use",
    "account_reserved",
    "account_exists",
    "account_not_found",
    "account_token_rejected",
    "account_runtime_mismatch",
    "omp_model_not_listed",
    "omp_route_changed",
    "daemon_restarting",
    "main_session_taken_over",
    "invalid_permission_rule",
    "setup_preflight_failed",
    "setup_preflight_pending",
    "setup_preflight_running",
    "git_key_refused",
    "git_host_key_unknown",
    "git_repository_not_found",
    "git_network_unreachable",
    "daemon_unreachable",
    "project_not_shared",
    "shared_command_refused",
    "linked_human_refused",
    "path_not_shared",
    "task_reopen_reason_missing",
    "task_reopen_description_unchanged",
    "task_reopen_decision_missing",
    "task_not_feature_parent",
    "feature_children_not_done",
    "workspace_setup_failed",
    "workspace_setup_timed_out",
    "workspace_cleanup_failed",
    "workspace_cleanup_timed_out",
];

/// The codes of `FOLD_ERROR_CODES` that `fold_core::codes` does not define yet. A code leaves this list in the change that adds it.
const PENDING_ERROR_CODES: [&str; 1] = ["too_large"];

/// The `invalid_request` reasons that have a name.
const INVALID_REQUEST_REASONS: [&str; 55] = [
    "self_dependency",
    "checklist_origin",
    "linked_item",
    "task_has_history",
    "proposal_open",
    "malformed_claude_file",
    "personal_skill_folder",
    "no_service_manager",
    "too_many_attachments",
    "attachment_too_large",
    "human_change_superseded",
    "checks_failed",
    "integration_queued",
    "two_areas",
    "main_approves",
    "batch_waiting",
    "integration_run",
    "branch_exists",
    "folder_held",
    "shared_path",
    "not_an_ask",
    "fixes_mismatch",
    "queued_start_overlaps",
    "queued_start_ended",
    "content_xor_edits",
    "no_edits",
    "empty_old_text",
    "edit_not_found",
    "edit_ambiguous",
    "not_text",
    "fields_for_human_task",
    "evidence_empty",
    "evidence_too_long",
    "unknown_criterion",
    "retry_failure",
    "no_operations",
    "unknown_key",
    "key_in_several_operations",
    "unclassified",
    "duplicate_split",
    "empty_split",
    "unticked_steps",
    "child_parent",
    "child_area",
    "child_kind",
    "child_marks",
    "child_needs",
    "self_order",
    "target_outside_milestone",
    "criterion_outside_milestone",
    "criterion_not_served",
    "corrective_placement",
    "operation_not_for_kind",
    "adoption_shape",
    "preview_required",
];

const NON_TOOL_NAMES: [&str; 168] = [
    "awaiting_approval",
    "preview_changed",
    "check_run",
    "team_mode",
    "area_provider",
    "area_tool",
    "lead_provider",
    "expected_scope",
    "expected_paths",
    "later_asks",
    "flow_test_state",
    "expected_goal_version",
    "request_key",
    "milestone_ids",
    "human_approval",
    "human_approval_kept",
    "not_required",
    "waits_for",
    "next_offset",
    "file_count",
    "human_review",
    "fold_failed",
    "left_out",
    "stall_minutes",
    "lease_minutes",
    "request_changes",
    "stop_hook_active",
    "linked_task",
    "start_line",
    "end_line",
    "up_to",
    "expected_version",
    "timeout_s",
    "reply_to",
    "area_lead",
    "review_lead",
    "task_worker",
    "reviewer",
    "idle_minutes",
    "handoff_at",
    "clear_max_per_area",
    "max_per_area",
    "last_reviewed",
    "clear_instructions",
    "clear_model",
    "advisor_enabled",
    "requested_model",
    "clear_mcp",
    "deny_commands",
    "clear_deny_commands",
    "no_proposal",
    "human_change",
    "new_files",
    "base_moved",
    "base_conflicts",
    "suggested_scope",
    "scope_rules",
    "large_delta",
    "v3_or_later",
    "review_scope",
    "areas_conflict",
    "main_approves",
    "previous_sessions",
    "asks_human",
    "no_reply",
    "no_reply_ask",
    "depends_on_member",
    "proposal_open",
    "area_leads",
    "include_stopped",
    "include_instructions",
    "stopped_count",
    "done_count",
    "include_done",
    "update_run",
    "related_tasks",
    "plan_hint",
    "needed_by",
    "max_chars",
    "reply_only",
    "answer_these",
    "too_long",
    "control_character",
    "not_changed",
    "no_parts",
    "too_many_parts",
    "too_many_entries",
    "duplicate_part",
    "file_in_two_parts",
    "part_without_files",
    "part_files_uncovered",
    "part_file_outside_diff",
    "empty_added",
    "agent_changed",
    "shared_changed",
    "owed_resume_waits",
    "lane_held",
    "request_escalate_minutes",
    "reviewed_alone",
    "wait_for",
    "wait_for_tasks",
    "wait_for_ask",
    "needs_person",
    "waiting_for",
    "build_slot",
    "no_build_slot",
    "max_parallel",
    "waiting_check",
    "created_at",
    "include_handoffs",
    "out_of_handles",
    "preflight_finished",
    "user_words",
    "check_dir_setup",
    "unreadable_count",
    "dir_cleaned",
    "done_parent",
    "permission_wait_minutes",
    "fix_pending",
    "unfinished_write",
    "newer_work",
    "new_version",
    "review_fix_pending",
    "review_fix_dropped",
    "reviewer_fixed",
    "park_ended",
    "next_before",
    "area_limit",
    "changes_checks_file",
    "direct_change",
    "fold_failed_checks",
    "human_review_all",
    "human_review_set",
    "integration_blocked",
    "owed_agent",
    "owed_resume",
    "presence_changed",
    "queue_changed",
    "queued_at",
    "queued_by",
    "request_draft",
    "role_limit",
    "setup_of_main",
    "setup_of_main_failed",
    "unchanged_count",
    "unlisted_count",
    "start_queued",
    "conflicted_reason",
    "lane_refresh_ended",
    "session_lost",
    "old_text",
    "new_text",
    "size_before",
    "size_after",
    "file_changed",
    "not_a_file",
    "not_a_folder",
    "missing_folder",
    "flow_test",
    "flow_tests",
    "how_found",
    "completed_by_children",
    "setup_failure",
    "timed_out",
    "exit_code",
    "cleanup_failed",
    "expected_plan_revision",
    "preview_digest",
];

/// The sections of the index before the shared ones.
const SECTIONS: [&str; 3] = ["Skills", "Sessions opened by hand", "Identity"];

/// The rules every role shares, which end each skill.
const SHARED_SECTIONS: [&str; 9] = [
    "Reference",
    "Rights",
    "Messaging",
    "Noticing news",
    "Mentions",
    "Requests",
    "Subagents",
    "Recovery",
    "Never",
];

/// The sections of each role's skill before the shared ones.
#[cfg(test)]
fn role_sections(role: Role) -> &'static [&'static str] {
    match role {
        Role::Main => &[
            "Orchestrating",
            "On-demand files",
            "Identity",
            "Orchestrator",
            "Task template",
        ],
        Role::AreaLead => &[
            "Area lead",
            "On-demand files",
            "Orchestrator",
            "Task template",
        ],
        Role::ReviewLead => &["Review lead", "On-demand files", "Review scope"],
        Role::TaskWorker => &["Task worker", "On-demand files", "Building a task"],
        Role::Reviewer => &["Reviewer", "On-demand files", "Reviewing", "Review scope"],
    }
}

/// Tools that the steps of a role call, which its prompt or its skill must teach, so that no step of the role is out of its reach.
#[cfg(test)]
fn role_steps(role: Role) -> &'static [&'static str] {
    match role {
        Role::Main => &[
            "draft_goal",
            "submit_goal",
            "get_goal_progress",
            "link_goal_evidence",
            "get_plan_candidate",
            "propose_replan",
            "get_goal_cost",
            "get_goal",
            "list_goals",
            "get_milestone",
            "define_area",
            "update_area",
            "create_label",
            "create_task_plan",
            "require_human_review",
            "clear_hold",
            "complete_task",
            "back_to_todo",
            "reopen_task",
            "start_worker",
            "stop_worker",
            "restart_worker",
            "set_worker_limits",
            "pause_project",
            "resume_project",
            "open_main_workspace",
            "submit_main_change",
            "add_exclude_patterns",
            "claim_task",
            "claim_review",
            "change_review_plan",
            "claim_request",
            "submit_request_draft",
            "submit_review",
            "integrate_proposal",
            "compare_revisions",
            "mark_answered",
            "create_review_batch",
            "create_batch_checkout",
            "submit_batch_review",
            "remove_from_batch",
            "list_review_batches",
            "get_review_batch",
            "list_open_asks",
            "get_needs_you",
            "share_paths",
            "change_shared_file",
            "record_flow_test",
        ],
        Role::AreaLead => &[
            "get_task_graph",
            "get_ready_tasks",
            "create_task_plan",
            "create_task",
            "add_dependency",
            "add_checklist_item",
            "start_worker",
            "list_workers",
            "stop_worker",
            "complete_task",
            "send_back_task",
            "set_hold",
            "takeover_claim",
            "write_handoff",
            "claim_request",
            "submit_request_draft",
            "release_request",
            "mark_answered",
            "restart_worker",
        ],
        Role::ReviewLead => &[
            "list_proposals",
            "get_proposal_diff",
            "start_worker",
            "create_review_plan",
            "get_review_plan",
            "change_review_plan",
            "list_review_plans",
            "set_review_scope",
            "release_review",
            "remove_from_batch",
            "integrate_proposal",
            "integrate_review_batch",
            "write_handoff",
        ],
        Role::TaskWorker => &[
            "get_task",
            "get_workspace",
            "create_workspace",
            "get_workspace_changes",
            "run_checks",
            "get_check_run",
            "update_checklist_item",
            "record_checkpoint",
            "list_checkpoints",
            "restore_checkpoint",
            "record_changes",
            "sync_workspace",
            "compare_revisions",
            "create_proposal",
            "update_proposal",
            "get_review_comments",
            "close_proposal",
            "abandon_workspace",
            "release_task",
            "report_task",
            "create_request",
        ],
        Role::Reviewer => &[
            "get_proposal",
            "get_proposal_diff",
            "get_review_comments",
            "create_review_checkout",
            "get_check_run",
            "submit_review_fix",
            "submit_review",
            "release_review",
            "create_batch_checkout",
            "submit_batch_review",
            "remove_from_batch",
            "list_review_batches",
            "get_review_batch",
            "integrate_proposal",
            "integrate_review_batch",
            "create_request",
        ],
    }
}

/// Each lowercase identifier with an underscore inside a backtick span.
fn backticked_identifiers(text: &str) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    for (index, span) in text.split('`').enumerate() {
        if index % 2 == 0 {
            continue;
        }
        let mut word = String::new();
        for character in span.chars().chain(std::iter::once(' ')) {
            if character.is_ascii_alphanumeric() || character == '_' {
                word.push(character);
            } else {
                let lower = word
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
                if lower && word.contains('_') && !word.starts_with('_') {
                    found.insert(word.clone());
                }
                word.clear();
            }
        }
    }
    found
}

fn known_names() -> BTreeSet<&'static str> {
    FOLD_TOOLS
        .into_iter()
        .chain(FOLD_ERROR_CODES)
        .chain(INVALID_REQUEST_REASONS)
        .chain(NON_TOOL_NAMES)
        .collect()
}

#[test]
fn every_backticked_identifier_is_a_tool_a_code_or_an_allowed_name() {
    let known = known_names();
    for (name, text) in skill_files()
        .into_iter()
        .chain([("agents_section.md", AGENTS_SECTION)])
    {
        for identifier in backticked_identifiers(text) {
            assert!(
                known.contains(identifier.as_str()),
                "{name} names `{identifier}`, which is not a tool, a code or an allowed name"
            );
        }
    }
}

fn server_tools() -> BTreeSet<String> {
    use fold_daemon::mcp::{agents, events, identity, messages, reviews, tasks, workspaces};
    [
        identity::tools(),
        agents::tools(),
        events::tools(),
        workspaces::tools(),
        tasks::tools(),
        tasks::requests::tools(),
        messages::tools(),
        reviews::tools(),
    ]
    .into_iter()
    .flatten()
    .map(|tool| tool.name.into_owned())
    .collect()
}

/// No template names the start command of a session opened by hand, which is outside the roles: `fld claude` starts the main agent, and fold starts every worker.
#[test]
fn no_template_names_a_hand_started_session() {
    let instructions = fold_daemon::mcp::INSTRUCTIONS;
    for (name, text) in skill_files().into_iter().chain([
        ("agents_section.md", AGENTS_SECTION),
        ("main.md", fold_core::main_prompt()),
        ("INSTRUCTIONS", instructions),
    ]) {
        assert!(!text.contains("FOLD_AGENT="), "{name}");
    }
}

#[test]
fn every_tool_the_main_prompt_names_is_a_fold_tool() {
    let server = server_tools();
    let named = backticked_identifiers(fold_core::main_prompt());
    for identifier in &named {
        assert!(
            server.contains(identifier)
                || FOLD_ERROR_CODES.contains(&identifier.as_str())
                || NON_TOOL_NAMES.contains(&identifier.as_str()),
            "main.md names `{identifier}`, which is not a fold tool, a code or an allowed name"
        );
    }
    for tool in [
        "get_task_graph",
        "list_requests",
        "list_workers",
        "create_label",
        "define_area",
        "create_task_plan",
        "start_worker",
        "set_worker_limits",
        "claim_request",
        "submit_request_draft",
        "pause_project",
        "resume_project",
        "restart_worker",
        "clear_hold",
        "complete_task",
    ] {
        assert!(named.contains(tool), "main.md does not name `{tool}`");
    }
}

#[test]
fn the_tool_list_is_the_server_list_and_the_skill_teaches_no_pending_tool() {
    let server = server_tools();
    for tool in PENDING_TOOLS {
        assert!(
            FOLD_TOOLS.contains(&tool),
            "pending `{tool}` is not in FOLD_TOOLS"
        );
        assert!(
            !skill_identifiers().contains(tool),
            "the skill teaches `{tool}`: remove it from PENDING_TOOLS"
        );
    }
    let listed: BTreeSet<String> = FOLD_TOOLS.into_iter().map(str::to_owned).collect();
    assert_eq!(listed, server);
}

#[test]
fn the_code_list_is_the_core_codes_and_the_pending_codes() {
    let defined: BTreeSet<&str> = fold_core::codes::ALL.iter().copied().collect();
    for code in PENDING_ERROR_CODES {
        assert!(
            FOLD_ERROR_CODES.contains(&code),
            "pending `{code}` is not in FOLD_ERROR_CODES"
        );
        assert!(
            !defined.contains(code),
            "fold_core defines `{code}`: remove it from PENDING_ERROR_CODES"
        );
    }
    for code in FOLD_ERROR_CODES {
        assert!(
            defined.contains(code) || PENDING_ERROR_CODES.contains(&code),
            "`{code}` is neither a fold_core code nor pending"
        );
    }
    for reason in INVALID_REQUEST_REASONS {
        assert!(
            !defined.contains(reason),
            "`{reason}` is a code, not a reason"
        );
    }
}

#[test]
fn the_skill_names_every_tool() {
    let named = skill_identifiers();
    for tool in FOLD_TOOLS
        .into_iter()
        .filter(|tool| !PENDING_TOOLS.contains(tool))
    {
        assert!(named.contains(tool), "no skill names `{tool}`");
    }
}

#[test]
fn the_tool_and_code_lists_have_no_duplicates() {
    assert_eq!(
        FOLD_TOOLS.into_iter().collect::<BTreeSet<_>>().len(),
        FOLD_TOOLS.len()
    );
    assert_eq!(
        FOLD_ERROR_CODES.into_iter().collect::<BTreeSet<_>>().len(),
        FOLD_ERROR_CODES.len()
    );
}

#[test]
fn the_agents_section_is_short_and_has_no_imports_or_design_documents() {
    assert!(AGENTS_SECTION.lines().count() <= 40);
    for text in skill_files()
        .into_iter()
        .map(|(_, text)| text)
        .chain([AGENTS_SECTION])
    {
        assert!(text.lines().all(|line| !line.starts_with('@')));
        assert!(!text.contains("ARCHITECTURE.md"));
        assert!(!text.contains("IMPLEMENTATION_PLAN.md"));
    }
}

#[test]
fn the_agents_section_points_to_the_skill_and_the_repository_rules() {
    assert!(AGENTS_SECTION.starts_with("## fold\n"));
    assert!(AGENTS_SECTION.contains("`fld claude`"));
    assert!(AGENTS_SECTION.contains("`fld new`"));
    assert!(AGENTS_SECTION.contains("`fold` skill"));
    assert!(AGENTS_SECTION.contains("`.fold/ws/`"));
    assert!(AGENTS_SECTION.contains("`AGENTS.md` or `CLAUDE.md`"));
}

#[test]
fn neither_template_uses_the_banned_word_for_a_proposal() {
    for text in skill_files()
        .into_iter()
        .map(|(_, text)| text)
        .chain([AGENTS_SECTION])
    {
        assert!(!text.to_lowercase().contains("pull request"));
        let abbreviation = text
            .split(|c: char| !c.is_ascii_alphanumeric())
            .any(|word| word.eq_ignore_ascii_case("pr") || word.eq_ignore_ascii_case("prs"));
        assert!(!abbreviation);
    }
}

#[test]
fn both_templates_keep_agents_out_of_the_project_folder() {
    assert!(AGENTS_SECTION.contains("Never edit the files of the project folder"));
    assert!(index().contains("Never edit the files of the project folder"));
    for role in Role::ALL {
        assert!(
            role_skill(role).contains("Never edit the files of the project folder"),
            "{role}"
        );
    }
}

#[test]
fn the_skill_has_the_frontmatter_keys_and_every_section() {
    let rest = index().strip_prefix("---\n").expect("frontmatter");
    let (frontmatter, _) = rest.split_once("\n---\n").expect("frontmatter end");
    let keys: Vec<&str> = frontmatter
        .lines()
        .filter_map(|line| line.split_once(": ").map(|(key, _)| key))
        .collect();
    assert_eq!(keys, ["name", "description"]);
    assert!(frontmatter.contains("name: fold\n"));
    assert!(frontmatter.contains("A session opened by hand loads it"));
    let headings: Vec<&str> = index()
        .lines()
        .filter_map(|line| line.strip_prefix("## "))
        .collect();
    let expected: Vec<&str> = SECTIONS.into_iter().chain(SHARED_SECTIONS).collect();
    assert_eq!(headings, expected);
    assert!(index().ends_with(SHARED));
}

#[test]
fn each_role_skill_has_its_frontmatter_its_sections_then_the_shared_ones() {
    for role in Role::ALL {
        let text = role_skill(role);
        let name = skill_name(role_skill_file(role));
        assert_eq!(
            name,
            role.skill(),
            "the update note names the skill of {role}"
        );
        assert_eq!(text, claude_files::role_skill(role), "{role}");
        let (frontmatter, body) = frontmatter(text);
        let keys: Vec<&str> = frontmatter
            .lines()
            .filter_map(|line| line.split_once(": ").map(|(key, _)| key))
            .collect();
        assert_eq!(keys, ["name", "description"], "{role}");
        assert!(
            frontmatter.starts_with(&format!("name: {name}\n")),
            "{role}"
        );
        let description = frontmatter.lines().nth(1).unwrap();
        assert!(description.contains("Load it only"), "{role}");
        assert!(description.split_whitespace().count() < 45, "{role}");
        let headings: Vec<&str> = body
            .lines()
            .filter_map(|line| line.strip_prefix("## "))
            .collect();
        let expected: Vec<&str> = role_sections(role)
            .iter()
            .copied()
            .chain(SHARED_SECTIONS)
            .collect();
        assert_eq!(headings, expected, "{role}");
        assert!(body.starts_with("\n# fold: "), "{role}");
        assert_eq!(body.matches("\n# ").count(), 1, "{role}: one title");
        assert!(
            body.contains("read `.claude/skills/fold/ERRORS.md` of the `fold` skill"),
            "{role}"
        );
        assert!(
            body.contains("`REFERENCE.md` of the `fold` skill, `.claude/skills/fold/REFERENCE.md`"),
            "{role}"
        );
    }
    let errors = skill_text(claude_files::ERRORS_FILE);
    assert!(errors.starts_with("# fold errors\n"));
    for code in [
        "agent_not_registered",
        "worker_claim_denied",
        "review_plan_denied",
        "invalid_intent",
    ] {
        assert!(errors.contains(&format!("| `{code}` |")), "{code}");
    }
}

/// The setup and cleanup codes refuse no call: they reach an agent in `setup_failure.code`, and a human in Needs you and the `fld gc` report, so each one needs its own row that says what to do.
#[test]
fn the_errors_give_a_step_for_each_setup_and_cleanup_code() {
    let errors = skill_text(claude_files::ERRORS_FILE);
    for code in [
        "workspace_setup_failed",
        "workspace_setup_timed_out",
        "workspace_cleanup_failed",
        "workspace_cleanup_timed_out",
    ] {
        assert!(
            fold_core::codes::ALL.contains(&code),
            "fold_core does not define `{code}`"
        );
        let row = errors
            .lines()
            .find(|line| line.starts_with(&format!("| `{code}` |")))
            .unwrap_or_else(|| panic!("ERRORS.md has no row for `{code}`"));
        assert!(row.contains("No call is refused with it"), "{code}");
    }
}

/// A failed setup never refuses its call, so each role that waits for one is told to follow its hint, and each role that starts or plans test services gets the rule that lets a `[cleanup]` find them.
#[test]
fn the_skills_follow_the_setup_hint_and_name_the_test_service_rule() {
    for role in [Role::TaskWorker, Role::Reviewer, Role::Main] {
        assert!(
            role_reading(role).contains("follow `setup_failure.hint`"),
            "{role}"
        );
    }
    for role in [Role::TaskWorker, Role::Reviewer, Role::AreaLead, Role::Main] {
        let skill = role_skill(role);
        assert!(
            skill.contains(
                "through the project's shared test stack or its scripts when the project has one"
            ) && skill.contains("reads as `$FOLD_WORKSPACE`, in its name and labels"),
            "{role}"
        );
    }
}

#[test]
fn the_skill_index_names_every_skill_and_file() {
    let index_folder = std::path::Path::new(claude_files::SKILL_FILE).parent();
    for role in Role::ALL {
        let path = role_skill_file(role);
        let name = skill_name(path);
        assert!(
            index().contains(&format!("- `{name}`: ")),
            "SKILL.md does not list `{name}`"
        );
        assert!(path.ends_with(&format!("/{name}/SKILL.md")), "{path}");
        assert_eq!(
            std::path::Path::new(path)
                .parent()
                .and_then(std::path::Path::parent),
            index_folder.and_then(std::path::Path::parent),
            "{path} sits next to the fold skill"
        );
    }
    for path in [claude_files::ERRORS_FILE, claude_files::REFERENCE_FILE] {
        let name = skill_name(path);
        assert!(
            index().contains(&format!("- `{name}`, next to this file: ")),
            "SKILL.md does not list `{name}`"
        );
        assert_eq!(std::path::Path::new(path).parent(), index_folder, "{path}");
    }
    for path in ON_DEMAND_FILES {
        let name = skill_name(path);
        assert!(
            index().contains(&format!("- `{name}`, next to this file: ")),
            "SKILL.md does not list `{name}`"
        );
        assert_eq!(std::path::Path::new(path).parent(), index_folder, "{path}");
    }
    assert_eq!(
        SKILL_FILES.len(),
        Role::ALL.len() + 3 + ON_DEMAND_FILES.len()
    );
    let own = index()
        .strip_suffix(SHARED)
        .expect("the shared rules end the index");
    assert!(
        own.split_whitespace().count() < 1000,
        "the index stays short before the shared rules"
    );
}

#[test]
fn every_role_prompt_loads_only_the_skill_of_its_role() {
    for role in Role::ALL {
        let name = skill_name(role_skill_file(role));
        let load = format!("Load the `{name}` skill");
        assert!(role.prompt().contains(&load), "{role} does not load {name}");
        assert!(!role.prompt().contains("Load the `fold` skill"), "{role}");
        for other in Role::ALL.into_iter().filter(|other| *other != role) {
            let other_name = skill_name(role_skill_file(other));
            assert!(
                !role.prompt().contains(&format!("`{other_name}`")),
                "{role} names {other_name}"
            );
        }
    }
    assert!(fold_core::main_prompt().contains("Load the `fold-main` skill"));
    for role in Role::ALL {
        let name = skill_name(role_skill_file(role));
        assert!(
            fold_daemon::mcp::INSTRUCTIONS.contains(name),
            "INSTRUCTIONS do not name {name}"
        );
    }
}

#[test]
fn each_role_reaches_every_step_of_its_role() {
    for role in Role::ALL {
        let named: BTreeSet<String> = backticked_identifiers(role.prompt())
            .into_iter()
            .chain(backticked_identifiers(&role_reading(role)))
            .collect();
        for tool in role_steps(role) {
            assert!(FOLD_TOOLS.contains(tool), "{role}: `{tool}` is no tool");
            assert!(
                named.contains(*tool),
                "neither the prompt nor the skill of {role} names `{tool}`"
            );
        }
    }
    let worker = role_skill(Role::TaskWorker);
    for kept in [
        "`sync_workspace(ws)`",
        "`report_task(id, note)`",
        "`unresolved_conflicts`",
        "`workspace_write_unfinished`",
    ] {
        assert!(worker.contains(kept), "{kept}");
    }
    let reviewer = role_reading(Role::Reviewer);
    for kept in [
        "`suggested_scope`",
        "`scope_rules`",
        "`batch_conflict`",
        "`left_out`",
    ] {
        assert!(reviewer.contains(kept), "{kept}");
    }
    for (role, wrong) in [
        (Role::TaskWorker, "define_area"),
        (Role::Reviewer, "create_proposal"),
        (Role::Reviewer, "define_area"),
    ] {
        assert!(
            !backticked_identifiers(role_skill(role)).contains(wrong),
            "{role} skill names `{wrong}`"
        );
    }
}

/// A rule that several skills need sits in one section that each of them includes, so it is in every skill that needs it and once in each.
#[test]
fn each_shared_rule_is_once_in_every_skill_that_needs_it() {
    let plan = "Before your first edit, write a short plan for yourself";
    assert!(!fold_core::main_prompt().contains(plan));
    assert!(
        role_skill(Role::Main)
            .contains("`BUILDING.md`: building a task. Read it before you build a task of `main`.")
    );
    for role in [Role::TaskWorker, Role::Main] {
        assert!(!role.prompt().contains(plan), "{role} repeats the skill");
        let reading = role_reading(role);
        assert_eq!(reading.matches(plan).count(), 1, "{role}");
        for rule in [
            "the existing code you will reuse and what you searched for to find it",
            "the input variants and failure paths; the tests",
            "Do not edit the workspace files until `checks.finished` comes",
            "stops the run at once with the reason files_changed",
            "call `sync_workspace(ws)` before you work in the workspace again",
            "until then `record_changes` and `update_proposal` fail with `workspace_write_unfinished`",
        ] {
            assert!(reading.contains(rule), "{role}: {rule}");
        }
    }
    let requester = "The requester and its deputy decide a draft; once an agent requester has stopped, the main agent and a named human decide it too.";
    for text in Role::ALL.into_iter().map(role_skill).chain([index()]) {
        assert_eq!(text.matches(requester).count(), 1);
    }
    let when_to_message_main = "Message the main agent only to ask for an action or a decision that is the main agent's to make";
    for text in Role::ALL
        .into_iter()
        .map(role_reading)
        .chain([index().to_owned()])
    {
        assert_eq!(text.matches(when_to_message_main).count(), 1);
        assert!(text.contains("Send it no message for information only, thanks, status or a decision that the task already records, unless your role names that message."));
        assert!(text.contains("A task worker messages its own lead, and a reviewer messages the review lead, never the main agent, except where its role allows a message to the main agent."));
        assert!(!text.contains("short line with the thread id"));
        assert!(!text.contains("short lines name"));
    }
    for role in [Role::Main, Role::Reviewer] {
        assert!(role_skill(role).contains("`BATCHES.md`"), "{role}");
        assert_eq!(
            role_reading(role).matches("## Review batches\n").count(),
            1,
            "{role}"
        );
    }
    let named = backticked_identifiers(index());
    for tool in [
        "send_message",
        "create_request",
        "submit_review",
        "mark_answered",
    ] {
        assert!(named.contains(tool), "the index does not name `{tool}`");
    }
    assert!(
        index().contains("Every tool but `register_agent` refuses with `agent_not_registered`")
    );
    assert!(role_skill(Role::Main).contains("## Identity\n"));
    assert_eq!(index().matches("## Identity\n").count(), 1);
}

/// The tools a role's session loads at once are the tools its steps call: each one is named in the role's prompt or its skill.
#[test]
fn the_tools_a_role_loads_at_once_are_named_in_its_steps() {
    use fold_daemon::mcp::loading::{Seat, always_loaded};
    for role in Role::ALL {
        let named: BTreeSet<String> = backticked_identifiers(role.prompt())
            .into_iter()
            .chain(backticked_identifiers(role_skill(role)))
            .collect();
        let loaded = always_loaded(Seat::Role(role));
        assert!(!loaded.is_empty(), "{role}");
        for tool in loaded {
            assert!(
                named.contains(*tool),
                "{role} loads `{tool}`, which its steps never name"
            );
        }
    }
    assert!(index().contains("`register_agent`"));
}

#[test]
fn the_skill_maps_existing_code_into_areas_before_planning() {
    for rule in [
        "map the code before you plan",
        "Derive the areas from that map",
        "with the folders each area owns",
        "name the folders it owns",
    ] {
        assert!(role_skill(Role::Main).contains(rule), "{rule}");
    }
}

#[test]
fn the_skill_uses_exactly_the_four_verdicts() {
    for role in [Role::Reviewer, Role::Main] {
        for verdict in ["comment", "request_changes", "approve", "reject"] {
            assert!(
                role_reading(role).contains(&format!("`{verdict}`")),
                "{role}: {verdict}"
            );
        }
    }
}

#[test]
fn the_approving_reviewer_keeps_its_claim_until_the_proposal_ends() {
    for (role, rule) in [
        (
            Role::Reviewer,
            "it keeps its claim and session until the proposal is integrated or closed",
        ),
        (
            Role::Reviewer,
            "fold resumes it there for a new version or a conflict",
        ),
        (
            Role::ReviewLead,
            "That reviewer keeps its claim and session until the proposal is integrated or closed",
        ),
        (
            Role::ReviewLead,
            "or when it cannot take the conflict (it lost the claim, another agent parked it, its session is lost, also after fold gave it the conflict, its running process did not take the turn, or its resume ended before it ran outside a pause), fold sends you one notice",
        ),
        (
            Role::ReviewLead,
            "Until a reviewer takes the review claim at or after that notice, `waits_for.next` names you and `conflicted_reason.fixer` is null; then both name that reviewer.",
        ),
    ] {
        assert!(role_skill(role).contains(rule), "{role}: {rule}");
    }
}

#[test]
fn the_main_skill_states_the_rules_of_the_main_prompt() {
    let skill = role_skill(Role::Main);
    for rule in [
        "only with the user's own words for that ask from this conversation, quoted",
        "Never classify a question for the user or widen the user's words into a project rule, area profile or `AGENTS.md` text",
        "never retell a message, a human's board answer or a decision the board shows",
        "run one gap pass",
        "never an \"ask the humans before you start\" line",
        "Every code task of a new project needs the `main` task that adds `fold-checks.toml`",
        "Submit the plan's direct change to specs",
        "run each step your own account can run",
        "add a `[[serial]]` lane for its migrations folder before migration tasks run",
        "only for the few tasks the user waits for now, never for a whole plan",
        "Clear a human review mark only when the user names the tasks in this conversation",
        "with `clear_human_review(tasks[], user_words)` quoting the user's own words, never without them",
        "when fold tells you of that clear, approve",
        "Name another task of the same plan as `#<key>`",
        "a complaint, silence, \"unless you object\" or an earlier general remark is no delegation",
        "an answer decides only its label and the user's words",
        "show the exact text first, quoting the user",
        "When a fold message or digest starts your turn, act on it",
        "Write terminal text only for what needs the user's word or a milestone, in one line",
        "becomes a hold or a human task",
        "keep only the steps that need the person or another account, and check each path with `realpath`",
        "Steps the user must do later go into a human task by default",
        "never on your own inference or because a lead asks",
        "Human review marks remain until a human clears them, or the main agent when the user names the tasks",
    ] {
        assert!(skill.contains(rule), "{rule}");
    }
    assert!(SHARED.contains(
        "- Never clear the human review mark, unless you are the main agent and the user named the tasks in this conversation.\n"
    ));
    assert!(REFERENCE.contains(
        "Every code task of a new project needs the `main` task that adds `fold-checks.toml`"
    ));
    for (name, text) in skill_files() {
        assert!(
            !text.contains("Never clear the human review mark."),
            "{name}"
        );
        assert!(!text.contains("until a human clears them."), "{name}");
        assert!(
            !text.contains("send yourself a hand-off note"),
            "{name}: the main agent stores its note with write_handoff"
        );
    }
    let reading = role_reading(Role::Main);
    for step in [
        "`- <date, UTC>: <decision>. By: <who gave it>.",
        "call `list_open_asks` and find every open ask this answers",
        "call `write_handoff`, then ask the user to run `/clear`",
        "posts the old session a notice to call `write_handoff` and waits up to 60 seconds",
        "When fold asks for a hand-off note, call `write_handoff` with the approved scope, ids, decisions, checks and next steps, then go on with your work",
        "replies to the asker in that thread with the user's own words, quoted, then calls `mark_answered`",
    ] {
        assert!(reading.contains(step), "{step}");
    }
}

#[test]
fn the_main_skill_plans_under_a_granted_delegation_and_names_each_route() {
    let skill = role_skill(Role::Main);
    for rule in [
        "Show the plan summary and wait for an explicit OK before creating work, unless a granted delegation covers the plan.",
        "only `standing` `granted` lets you act on its terms without a person's decision",
        "with `propose_replan`, a `reason` and the `criteria` the change serves",
        "For supervised main, the state `awaiting_approval` with its `escalations` means a person decides in Plan reviews.",
        "Personal main gets `delegation_exceeded`, `retry_limit_reached` or `delegation_inactive` for a change the grant does not cover: show that plan to the user and pass their words as `approval`.",
        "Never split, order or add a prerequisite to a task that has a live claim, ever had a workspace or is Done: fold refuses it with `amendment_target_started`.",
        "one `retry` operation within the limit",
        "corrective work needs a successor goal version",
        "A reopen still needs the user's words.",
    ] {
        assert!(skill.contains(rule), "{rule}");
    }
    for value in [
        "`total_micro_usd`",
        "`rework_micro_usd`",
        "`turns_without_cost`, the turns and stops",
    ] {
        assert!(REFERENCE.contains(value), "{value}");
    }
}

#[test]
fn the_templates_name_the_human_approval_and_gate_values_of_proposals() {
    for (name, text) in skill_files()
        .into_iter()
        .chain([("REFERENCE.md", REFERENCE), ("AGENTS.md", AGENTS_SECTION)])
    {
        assert!(!text.contains("human_approved"), "{name}");
        // Two kinds of new version keep an approval.
        for claim in ["one exception", "only exception"] {
            assert!(!text.contains(claim), "{name} says `{claim}`");
        }
    }
    for rule in [
        "A human edit keeps the agent approvals",
        "A conflict-only version keeps a human's approval, never an agent's, so you still approve it",
    ] {
        assert!(role_skill(Role::Reviewer).contains(rule), "{rule}");
    }
    for approval in [
        HumanApproval::NotRequired,
        HumanApproval::Waiting,
        HumanApproval::Approved,
    ] {
        let value = format!("`{}`", approval.as_str());
        assert!(REFERENCE.contains(&value), "REFERENCE.md lacks {value}");
    }
    for rule in [
        "give `human_approval`",
        "`met`; `unmet`, with the refusal's `code`; `checked_at_integration`, for `merge`; or `not_required`",
        "With the mark, `human_review` is `met` or `unmet`",
        "`human_approval_kept` `conflict only`",
        "`human_review` `met` and `approval` `unmet` with `not_approved`",
    ] {
        assert!(REFERENCE.contains(rule), "{rule}");
    }
    assert!(
        role_skill(Role::Main)
            .contains("`human_approval` and gate `human_review` are then `not_required`")
    );
}

#[test]
fn the_templates_give_the_main_change_address_and_the_replaces_key() {
    let address = "`<address>/p/<slug>/diff?to=main-change`";
    let reading = role_reading(Role::Main);
    let skill = reading.as_str();
    for rule in [
        address,
        "in `replaces` any earlier one: tell the user what `C-n` replaces",
        "an open page shows each later record",
    ] {
        assert!(skill.contains(rule), "{rule}");
    }
    assert!(!skill.contains("&to=C-n"));
    for text in [skill, REFERENCE] {
        assert!(!text.contains("from=<base>&to=main-change"));
        assert!(!text.contains("the page needs `from`"));
    }
    for rule in [
        address,
        "it also gives `replaces`, the changeset recorded just before",
        "A task workspace never gives it",
        "an open page shows each later record",
        "without `from`, as in this link, it compares with the base revision recorded for that changeset",
        "opening the page shows Comparison not found",
        "`from=main-change` is `invalid_state_ref`",
        "the route answers `not_found` with `details.reason` `no_main_change`",
        "`compare_revisions` takes no `main-change`",
    ] {
        assert!(REFERENCE.contains(rule), "{rule}");
    }
}

#[test]
fn the_templates_describe_the_notify_input_of_watch_tasks() {
    let more = fold_daemon::services::tasks::EACH_AT_MOST;
    assert!(REFERENCE.contains(&format!("`watch_tasks(tasks[], notify?)` tells the caller when tasks are Done, without a wait that blocks the turn. `notify` is `each` or `last`, by default `last` when the call names more than {more} tasks, else `each`: with `each` fold sends a message for each Done task; with `last` the main agent gets each Done task in its digest of notices that need no action and any other agent gets none.")));
    assert!(!REFERENCE.contains("`watch_tasks(tasks[])`"));
    let skill = role_skill(Role::Main);
    for rule in [
        "`watch_tasks(tasks[], notify?)`".to_owned(),
        format!(
            "`notify` defaults to `last` when a call names more than {more} tasks, else `each`"
        ),
        "With `last`, each Done goes only into your digest: read it there or with `get_task_graph`"
            .to_owned(),
        "pass it only when each needs an action".to_owned(),
    ] {
        assert!(skill.contains(&rule), "{rule}");
    }
    assert!(role_reading(Role::Main).contains(
        "The Stop hook continues your turn once when messages from others are unread. It ignores a message that you sent to yourself and, for the main agent, a message marked `no_reply`, which waits in its digest."
    ));
}

/// A lead that parks on tasks or an ask learns the inputs, the limits and the one message from here, so it never watches the tasks itself.
#[test]
fn the_templates_describe_a_park_on_tasks_or_an_ask() {
    let most = fold_daemon::services::agents::MAX_PARK_TASKS;
    let call = "`stop_worker(name, wait_for?, wait_for_tasks?, wait_for_ask?)`";
    let notice = "T-2, T-3 are Done: resume web-worker with send_message.";
    let limit = format!("takes 1 to {most} task ids, a repeat counted once");
    let workers = skill_text(ON_DEMAND_FILES[0]);
    for text in [workers, REFERENCE] {
        for rule in [
            call,
            &limit,
            notice,
            "`task_not_found`",
            "`task_closed`",
            "`message_not_found`",
            "`ask_not_open`",
            "`invalid_id`",
            "`invalid_request`",
            "A resume, a new park or a plain stop drops the waits",
            "`park_ended`",
        ] {
            assert!(text.contains(rule), "{rule}");
        }
    }
    assert!(workers.contains("a plain stop also ends the park"));
    for rule in [
        "the `worker.parked` event holds `agent`, `by`, `wait_for` and the same two",
        "a plain stop of a parked worker, running or ended, also ends its park",
        "the `worker.stopped` data has `park_ended` true too",
        "the worker's claims go stale after their lease",
    ] {
        assert!(REFERENCE.contains(rule), "{rule}");
    }
    let area_lead = role_skill(Role::AreaLead);
    assert!(area_lead.contains(call), "{call}");
    assert!(area_lead.contains("so you need not watch the tasks"));
    assert!(area_lead.contains("of a running or parked worker, with none of the three"));
    assert!(role_skill(Role::ReviewLead).contains("Read it before you park a reviewer"));
    for role in [Role::Main, Role::ReviewLead] {
        assert!(role_reading(role).contains(call), "{role}");
    }
}

/// The main agent reads the reference, so a sentence that lets its session sign in as the user makes it try `fld web` or `fld token create` and meet `main_session_peer_refused`.
#[test]
fn the_reference_keeps_the_main_session_from_signing_in_as_the_user() {
    assert!(!REFERENCE.contains("trusted terminal"));
    assert!(!REFERENCE.contains("can sign in as the user"));
    assert!(REFERENCE.contains("They also refuse every process of the main agent's session that `fld claude` or `fld new` started, with `main_session_peer_refused`"));
}

/// fold writes a task id for each `#<key>` of its own plan or draft, so a planner who is not told replaces the keys by hand. A mention in the text of a heading is replaced too, so the limits name none. A key in the form of a task id is refused, so the plan rule and the card rule state it in the same words.
#[test]
fn the_templates_say_that_fold_writes_task_ids_for_plan_and_card_keys() {
    let limits = "(not in inline or fenced code, a path or a URL), so no `update_task` follows";
    let key_rule = "1 to 32 ASCII letters, digits, `-` or `_`, never in the form of a task id";
    let plan = format!(
        "Name another task of the same plan as `#<key>` in a description or checklist step: fold writes its task id at publish {limits}"
    );
    for role in [Role::Main, Role::AreaLead] {
        let skill = role_skill(role);
        assert_eq!(skill.matches(&plan).count(), 1, "{role}");
        assert!(
            skill.contains(&format!("a unique `key` of {key_rule};")),
            "{role}"
        );
        assert!(
            skill.contains(
                "Write dependencies as edges (`needs` or `add_dependency`), never only as text."
            ),
            "{role}"
        );
    }
    let drafting = skill_text(".claude/skills/fold/DRAFTING.md");
    for rule in [
        "Write dependencies as edges, never only as text in a description.".to_owned(),
        format!(
            "A card's description may name another card as `#<key>`: fold writes its task id at approval {limits}"
        ),
        format!(
            "A card's `key` is {key_rule}, because the approval rewrites `#<key>` mentions into the new task ids."
        ),
    ] {
        assert!(drafting.contains(&rule), "{rule}");
    }
}

/// A rare procedure sits in an on-demand file: it leaves the role skill, and each role that needs it reads it once through the file its skill names.
#[test]
fn each_rare_procedure_is_in_its_on_demand_file_and_read_once_by_its_roles() {
    for (path, heading, roles) in [
        (ON_DEMAND_FILES[9], "## Direct change\n", &[Role::Main][..]),
        (
            ON_DEMAND_FILES[10],
            "## Draft plans\n",
            &[Role::Main, Role::AreaLead][..],
        ),
        (
            ON_DEMAND_FILES[11],
            "## The main session\n",
            &[Role::Main][..],
        ),
        (
            ON_DEMAND_FILES[6],
            "## Fixing an integration conflict\n",
            &[Role::Main, Role::Reviewer][..],
        ),
    ] {
        assert!(skill_text(path).contains(heading), "{path}");
        for role in Role::ALL {
            assert!(!role_skill(role).contains(heading), "{role}: {heading}");
        }
        for role in roles {
            assert_eq!(
                role_reading(*role).matches(heading).count(),
                1,
                "{role}: {heading}"
            );
        }
    }
}

/// The security method is for any project that fold builds, so its text names no fold term and only the one tool that sends a Not verified fact to its owner; the skills that build, review and plan work at a trust boundary carry its steps short and say when to read it.
#[test]
fn the_security_file_reads_on_its_own_and_its_roles_say_when_to_read_it() {
    assert_eq!(ON_DEMAND_FILES[12], ".claude/skills/fold/SECURITY.md");
    let security = skill_text(ON_DEMAND_FILES[12]);
    for heading in [
        "## When to read this file\n",
        "## The gate for a concern\n",
        "## Three outcomes\n",
        "## Priority\n",
        "## What to read for\n",
        "## The smallest check that settles a claim\n",
        "## The fix\n",
        "## Writing one concern\n",
        "## Neutral titles\n",
    ] {
        assert_eq!(security.matches(heading).count(), 1, "{heading}");
    }
    for rule in [
        "- **Blocking**: ",
        "- **Not verified**: ",
        "- **Dropped**: ",
        "- **Critical**: ",
        "- **High**: ",
        "- **Medium**: ",
        "- **Low**: ",
        "A crash is not code execution.",
        "a prompt is not a boundary",
        "Add a test that fails on the old code.",
        "a hardening note never blocks.",
        "then send a `create_request` to that owner or tell your lead.",
        "Write a neutral title, such as \"Security fix S-3 (backend)\"",
    ] {
        assert!(security.contains(rule), "{rule}");
    }
    let (_, method) = security
        .split_once("\n## ")
        .expect("the method follows the title");
    assert_eq!(
        backticked_identifiers(method),
        BTreeSet::from(["create_request".to_owned()])
    );
    assert!(
        method
            .split(|c: char| !c.is_ascii_alphanumeric())
            .all(|word| !word.eq_ignore_ascii_case("fold"))
    );
    for tool in FOLD_TOOLS
        .into_iter()
        .filter(|tool| *tool != "create_request")
    {
        assert!(!method.contains(tool), "{tool}");
    }
    for role in [Role::Main, Role::AreaLead, Role::TaskWorker, Role::Reviewer] {
        let line = role_skill(role)
            .lines()
            .find(|line| line.starts_with("- `SECURITY.md`: "))
            .unwrap_or_else(|| panic!("{role} does not list SECURITY.md"));
        assert!(line.contains("Read it before"), "{role}: {line}");
    }
    let build = "Build with the abuse case in mind. When the code sits at a trust boundary";
    for role in [Role::Main, Role::TaskWorker] {
        assert_eq!(role_reading(role).matches(build).count(), 1, "{role}");
    }
    let lens = "7. Security, when the diff touches a trust boundary: read `.claude/skills/fold/SECURITY.md` and give each concern one of its three outcomes. Blocking: ";
    for role in [Role::Main, Role::Reviewer] {
        let reading = role_reading(role);
        assert_eq!(reading.matches(lens).count(), 1, "{role}");
        for outcome in [
            "Not verified: one fact outside the source decides it",
            "Dropped: the source shows a control",
        ] {
            assert!(reading.contains(outcome), "{role}: {outcome}");
        }
    }
    let acceptance =
        "has a line that names the abuse case and a test of it that fails on the old code.";
    for role in [Role::Main, Role::AreaLead] {
        assert!(role_skill(role).contains(acceptance), "{role}");
    }
}

/// The audit file holds the main agent's steps of a code review or an audit in their order, then only the security input, the neutral titles, the false-positive close, the gap pass and the audit parent task; only the main agent reads it, and the close flow names the rights that fold gives each actor.
#[test]
fn the_audit_file_keeps_the_review_steps_and_its_additions_and_only_main_reads_it() {
    assert_eq!(ON_DEMAND_FILES[13], ".claude/skills/fold/AUDIT.md");
    let audit = skill_text(ON_DEMAND_FILES[13]);
    let headings: Vec<&str> = audit
        .lines()
        .filter(|line| line.starts_with("## ") || line.starts_with("### "))
        .collect();
    assert_eq!(
        headings,
        [
            "## Code review or audit",
            "### The review prompt",
            "## Security input",
            "## Neutral titles",
            "## Closing a false positive",
            "## Gap pass",
            "## Audit parent task",
        ]
    );
    let steps: Vec<usize> = (1..=8)
        .map(|step| {
            audit
                .find(&format!("\n{step}. "))
                .unwrap_or_else(|| panic!("step {step} is missing"))
        })
        .collect();
    assert!(steps.is_sorted(), "{steps:?}");
    for placeholder in [
        "<path>",
        "<revision>",
        "<docs to read>",
        "<exact paths>",
        "<what to look for",
    ] {
        assert!(audit.contains(placeholder), "{placeholder}");
    }
    for rule in [
        "`Security fix S-3 (backend)`",
        "`Audit A-2 of 2026-12-09`",
        "tells its lead with `send_message` on the task",
        "with `update_task`, `- <date, UTC>: False positive: <reason>. By: <lead>. Source: #m-<id>.`",
        "then calls `archive_task` on the task.",
        "the lead tells the main agent with `send_message` and `no_reply`",
        "refuses you with `not_claim_holder`",
        "give each fix task the parent's key in `parent`",
        "an audit is partial",
        "never only the file name",
    ] {
        assert!(audit.contains(rule), "{rule}");
    }
    for role in Role::ALL {
        let names = named_on_demand(role_skill(role))
            .iter()
            .any(|(path, _)| *path == ON_DEMAND_FILES[13]);
        assert_eq!(names, role == Role::Main, "{role}");
    }
    let line = role_skill(Role::Main)
        .lines()
        .find(|line| line.starts_with("- `AUDIT.md`: "))
        .expect("the main skill lists AUDIT.md");
    assert!(line.contains("Read it before"), "{line}");
}

#[test]
fn every_on_demand_file_is_named_by_a_role_skill_and_every_named_file_is_written() {
    for (path, text) in ON_DEMAND_FILES.into_iter().zip(ON_DEMAND_TEXTS) {
        assert!(SKILL_FILES.contains(&path), "{path}");
        assert!(text.starts_with("# fold: "), "{path}");
        assert_eq!(text.matches("\n# ").count(), 0, "{path}: one title");
        assert!(
            Role::ALL
                .into_iter()
                .any(|role| named_on_demand(role_skill(role))
                    .iter()
                    .any(|(named, _)| *named == path)),
            "no role skill names {path}"
        );
    }
    let written: BTreeSet<&str> = SKILL_FILES.into_iter().map(skill_name).collect();
    for (name, text) in skill_files() {
        for word in text.split('`') {
            if word.ends_with(".md")
                && word.chars().next().is_some_and(|c| c.is_ascii_uppercase())
                && !word.contains('/')
                && !["AGENTS.md", "CLAUDE.md", "CONTRIBUTING.md", "SKILL.md"].contains(&word)
            {
                assert!(
                    written.contains(word),
                    "{name} names `{word}`, which fold does not write"
                );
            }
            if word.starts_with(".claude/skills/fold") && word.ends_with(".md") {
                assert!(
                    SKILL_FILES.contains(&word),
                    "{name} names `{word}`, which fold does not write"
                );
            }
        }
    }
    for role in Role::ALL {
        let skill = role_skill(role);
        let section = skill
            .split("\n## On-demand files\n")
            .nth(1)
            .and_then(|rest| rest.split("\n## ").next())
            .unwrap_or_else(|| panic!("{role} has no On-demand files section"));
        assert!(section.contains("`.claude/skills/fold/`"), "{role}");
        for (path, _) in named_on_demand(skill) {
            assert!(
                section.contains(&format!("- `{}`: ", skill_name(path))),
                "{role} names {path}, which its On-demand files list leaves out"
            );
        }
    }
}

/// The model order and the defaults come from the daemon's constants, so the text and the code stay in step; the requested model lasts until the next `start_worker` call with a model. fold gives no worker an advisor, and old advisor keys are named, never refused.
#[test]
fn the_templates_describe_the_model_rules_and_no_advisor() {
    use fold_core::roles::{DEFAULT_LEAD_MODEL, DEFAULT_TASK_WORKER_MODEL};
    for text in [
        format!(
            "fold's default: `{DEFAULT_TASK_WORKER_MODEL}` for a task worker, `{DEFAULT_LEAD_MODEL}` for a reviewer"
        ),
        "it lasts until the next `start_worker` call with a model; a call without `model` keeps it"
            .to_owned(),
        "the `model` of its tasks: the lowest task number that sets one".to_owned(),
        "a running worker keeps its model until then".to_owned(),
        "fold gives no worker an advisor".to_owned(),
        "`fld doctor` names them in one `ignored config keys` warning".to_owned(),
    ] {
        assert!(REFERENCE.contains(&text), "{text}");
    }
    let lead = role_reading(Role::AreaLead);
    for text in [
        "Leave `model` out for the model of the tasks (the lowest task number that sets one)",
        "Tasks that name different models refuse the start with `task_models_differ`",
        "`create_task(title, description?, labels?, needs?, parent?, kind?, model?)`",
        "remove the model with `clear_model`",
    ] {
        assert!(lead.contains(text), "{text}");
    }
    let main = role_reading(Role::Main);
    for text in [
        "`define_area(name, label, instructions?, model?, mcp?, deny_commands?)`",
        "A running lead keeps its model until its next restart or resume: to change it, call `stop_worker` for it, then `start_worker` with `model`",
    ] {
        assert!(main.contains(text), "{text}");
    }
    assert!(!main.contains("advisor?"));
    let errors = skill_text(claude_files::ERRORS_FILE);
    for row in ["| `task_models_differ` |", "| `worker_exists` |"] {
        assert!(errors.contains(row), "{row}");
    }
    for file in skill_files() {
        assert!(!file.1.contains("first model"), "{}", file.0);
    }
}

/// While the author's worker works, fold holds a review fix: the reviewer waits for fold's message, and the reference and the error list give the result, the two messages, the events and the refusal.
#[test]
fn the_templates_describe_a_pending_review_fix() {
    use fold_core::events::types;
    for rule in [
        "the call answers `pending` true, or after the checks fold's message says that it holds the fix until the author's turn ends",
        "Then do not send the fix again (fold refuses it with `worker_busy`, `details.reason` `fix_pending`), do not send it as `request_changes` and do not approve the current version, because the fix version does not exist yet; end your turn.",
        "When fold's message says `fold applied your review fix`, review and approve the new version with `submit_review`; when it says `fold dropped your review fix`, read the current version and fix it again if it still needs the fix.",
    ] {
        for role in [Role::Reviewer, Role::Main] {
            assert!(role_reading(role).contains(rule), "{role}: {rule}");
        }
    }
    for text in [
        "`{pending: true, proposal, version, checkout, reason: \"working\"}`",
        "`details.reason` `fix_pending`",
        "\"fold applied your review fix of vM of P-x as vN; review and approve it with submit_review.\"",
        "\"fold dropped your review fix of vM of P-x: <why>; read the current version and fix it again if it still needs the fix.\"",
        "\"the author sent a new version first\"",
        "\"the fix was refused with\"",
    ] {
        assert!(REFERENCE.contains(text), "{text}");
    }
    for event in [
        types::PROPOSAL_REVIEW_FIX_PENDING,
        types::PROPOSAL_REVIEW_FIX_DROPPED,
        types::PROPOSAL_REVIEWER_FIXED,
    ] {
        assert!(
            REFERENCE.contains(&format!("`{}`", event.as_str())),
            "{}",
            event.as_str()
        );
    }
    let errors = skill_text(claude_files::ERRORS_FILE);
    let row = errors
        .lines()
        .find(|line| line.starts_with("| `worker_busy` |"))
        .expect("the worker_busy row");
    assert!(row.contains("`fix_pending`, from `submit_review_fix`"));
    assert!(row.contains("Do not send a fix again and do not approve; end your turn"));
}

#[test]
fn the_skill_sends_missing_work_back_and_new_work_to_a_request() {
    for rule in [
        "Send work that this task still misses, such as an unticked checklist step or an acceptance criterion with no work, back with `request_changes`.",
        "Describe new work outside the task, such as a feature the task did not ask for, with `create_request`; the proposal can still be approved.",
    ] {
        for role in [Role::Reviewer, Role::Main] {
            assert!(role_reading(role).contains(rule), "{role}: {rule}");
        }
    }
}

#[test]
fn the_review_lead_skill_groups_only_linked_proposals_and_plans_first() {
    let skill = role_skill(Role::ReviewLead);
    for rule in [
        "3. Put proposals in one group, and so in one batch, only when they cannot work without each other; every other proposal gets its own review.",
        "leaves the batch with the reason `reviewed_alone` and integrates on its own",
        "one feature or one area alone is not a reason to group.",
        "A shared request (`RQ-n`), parent task or dependency",
        "code and its tests, or the backend and the screen of one change, even when their files differ: shared files are one sign, not the test.",
        "Before a review start that is not a plan's, read `needs` and `needed_by` of each proposal with `get_proposal(id)` and the reviewers with `list_workers(role: \"reviewer\")`, then decide; never start such a reviewer without these reads.",
        "Read the full graph with `get_task_graph` only when those do not settle the grouping.",
        "`related_tasks` and `plan_hint` of `get_proposal(id)`",
        "call `create_review_plan(proposals[], tasks[])` at once, before any reviewer starts",
        "Start the review alone at once only when no related proposal waits for a review and no related task can still open a proposal.",
        "never make a plan wait for a task only because it shares the area",
        "give the new proposal and the related open proposals to one reviewer with `start_worker`: `create_review_plan` needs a task to wait for.",
        "leave it out and plan with the eligible tasks, or start the review alone when none is left",
    ] {
        assert!(skill.contains(rule), "{rule}");
    }
    assert!(!skill.contains("their areas, files and dependencies"));
    assert!(!skill.contains("then the open proposals of the same area"));
}

#[test]
fn only_the_review_lead_skill_says_that_a_released_review_claim_needs_a_new_reviewer() {
    let rule = "When the review claim of an open proposal is released with no verdict, fold tells you that the proposal has no reviewer: start a reviewer for it with `start_worker`.";
    for role in Role::ALL {
        assert_eq!(
            role_skill(role).contains(rule),
            role == Role::ReviewLead,
            "{role}"
        );
    }
}

const SUBCOMMANDS: [&str; 15] = [
    "init", "serve", "mcp", "doctor", "setup", "gc", "agent", "claude", "new", "token", "remote",
    "push", "pull", "hook", "dev",
];

/// Lines that name the old binary on purpose: the hook prefix that `fld init --refresh` replaces in files written for it, and the fixture that proves the refresh replaces its server and hooks.
const LEGACY_LINES: [(&str, &str); 4] = [
    ("crates/fold-cli/src/claude_files.rs", "const HOOK_PREFIXES"),
    (
        "crates/fold-cli/src/claude_files.rs",
        "/// `fold hook` is what files",
    ),
    (
        "crates/fold-cli/tests/claude_files.rs",
        r#""fold": {"command": "fold", "args": ["serve"]}"#,
    ),
    (
        "crates/fold-cli/tests/claude_files.rs",
        r#""command": "fold hook old-start""#,
    ),
];

/// Spellings, with the spaces taken out, that run a plain `fold` executable from JSON, TOML or Rust.
const PLAIN_LAUNCHES: [&str; 3] = [
    "\"command\":\"fold\"",
    "command=\"fold\"",
    "Command::new(\"fold\")",
];

fn text_files(dir: &std::path::Path, found: &mut Vec<std::path::PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        if path.is_dir() {
            if name != "target" && name != "node_modules" && name != "dist" {
                text_files(&path, found);
            }
        } else if name != "templates.rs" {
            found.push(path);
        }
    }
}

/// Whether `line` names a plain `fold` executable: `fold` as a word followed by a subcommand, a flag or the word binary, a path that ends in `bin/fold`, `release/fold` or `debug/fold`, or a launch from [`PLAIN_LAUNCHES`].
fn names_plain_fold(line: &str) -> bool {
    let compact: String = line.split_whitespace().collect();
    if PLAIN_LAUNCHES.iter().any(|launch| compact.contains(launch)) {
        return true;
    }
    let word_char = |c: char| c.is_alphanumeric() || c == '_' || c == '-';
    for dir in ["bin/fold", "release/fold", "debug/fold"] {
        for (at, _) in line.match_indices(dir) {
            if !line[at + dir.len()..].starts_with(|c: char| word_char(c) || c == '.') {
                return true;
            }
        }
    }
    if line.contains("`fold` binary") {
        return true;
    }
    line.match_indices("fold ").any(|(at, _)| {
        let named = line[..at]
            .chars()
            .next_back()
            .is_none_or(|c| !(word_char(c) || "./".contains(c)));
        let after = &line[at + 5..];
        let word: String = after.chars().take_while(|c| word_char(*c)).collect();
        named
            && (SUBCOMMANDS.contains(&word.as_str()) || word == "binary" || after.starts_with("--"))
    })
}

#[test]
fn the_plain_fold_check_tells_commands_from_product_prose() {
    for command in [
        "run `fold init` first",
        "fold mcp",
        "cd x && fold init",
        "`fold --version` prints it",
        r#"  "command": "fold","#,
        r#"[mcp_servers.fold] command = "fold""#,
        r#"Command::new("fold")"#,
        "mv fld-x86_64-linux ~/.local/bin/fold",
        "target/release/fold is the binary",
        "the `fold` binary",
        "find the fold binary",
        r#"{"command": "fold hook stop"}"#,
    ] {
        assert!(names_plain_fold(command), "{command}");
    }
    for prose in [
        "fold plans, builds, reviews and integrates",
        "the `fold` MCP server",
        "a message from `fold` that names the file",
        "Whether fold pushes to this remote",
        "`.fold/git`, `FOLD_AGENT` and `mcp__fold`",
        "$XDG_RUNTIME_DIR/fold/fold.sock",
        "fold-native proposals, fold-cli and fold's crates",
        "~/.local/bin/folder",
        r#"  "command": "fld","#,
        "run fld init in the project root",
        "fld hook session-start",
    ] {
        assert!(!names_plain_fold(prose), "{prose}");
    }
}

/// The executable is `fld`: no generated file, hint, doc or test names a plain `fold` binary with a subcommand.
#[test]
fn no_text_calls_a_plain_fold_binary() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut files = [
        "README.md",
        "AGENTS.md",
        "Makefile",
        ".pre-commit-config.yaml",
    ]
    .map(|name| root.join(name))
    .to_vec();
    for part in ["crates", "docs", "scripts", "web/src"] {
        text_files(&root.join(part), &mut files);
    }
    let mut offenders = Vec::new();
    for file in &files {
        let Ok(text) = std::fs::read_to_string(file) else {
            continue;
        };
        let relative = file.strip_prefix(&root).unwrap_or(file);
        for (number, line) in text.lines().enumerate() {
            let legacy = LEGACY_LINES
                .iter()
                .any(|(path, part)| relative == std::path::Path::new(path) && line.contains(part));
            if !legacy && names_plain_fold(line) {
                offenders.push(format!("{}:{}", relative.display(), number + 1));
            }
        }
    }
    assert!(offenders.is_empty(), "plain `fold` command: {offenders:?}");
}

const REFERENCE_SECTIONS: [&str; 8] = [
    "Checks",
    "Project config",
    "Areas",
    "Task descriptions",
    "Ignore files",
    "Commands",
    "Web app",
    "Tools",
];

/// Backticked names of the reference that are neither tools, codes, config or checks keys nor run states, but the values and fields it explains.
const REFERENCE_NAMES: [&str; 79] = [
    "in_progress",
    "turns_without_cost",
    "owned_micro_usd",
    "unattributed_micro_usd",
    "total_micro_usd",
    "turns",
    "rework_micro_usd",
    "live_claim",
    "mixed_areas",
    "open_proposals",
    "open_proposal",
    "unowned_cost_micro_usd",
    "include_ended",
    "superseded_by",
    "decisions_count",
    "recorded_by",
    "repeated_failure",
    "plan_by_plan",
    "add_prerequisite",
    "max_tasks_per_revision",
    "max_revisions",
    "max_retries",
    "human_review_areas",
    "allow_main_approves",
    "expires_at",
    "unknown_area",
    "in_the_past",
    "provider_not_listed",
    "area_provider",
    "area_tool",
    "lead_provider",
    "draft_digest",
    "dry_run",
    "expected_plan_revision",
    "goal_version",
    "pending_only",
    "one_at_a_time",
    "start_queued",
    "checked_at_integration",
    "session_days",
    "check_runs",
    "check_memory_gb",
    "needs_you",
    "sent_back",
    "changes_requested",
    "to_human",
    "whsec_",
    "target_changed",
    "stash_changed",
    "needs_confirmation",
    "held_by",
    "not_shown",
    "passed_run",
    "set_by",
    "human_review_cleared",
    "no_main_change",
    "permission_answered",
    "answered_by",
    "started_by",
    "finished_at",
    "cancelled_by",
    "cancel_cause",
    "worker_stop",
    "project_pause",
    "stopped_worker",
    "behind_run",
    "behind_queue",
    "main_checks_invalid",
    "estimated_start",
    "lane_refresh",
    "lane_gone",
    "no_refresh",
    "not_moved",
    "main_revision",
    "can_reopen",
    "max_spend_micro_usd",
    "external_resources",
    "spend_micro_usd",
    "task_transferred",
];

/// Every key of `.fold/config.toml` as `(section, key)`, from the serialised form of a config that sets every optional key, so a new field of the config structs fails the reference test until the reference shows it. A section of named tables, such as `[remotes.<name>]`, is its name with a `.` after it.
#[cfg(test)]
fn config_keys() -> BTreeSet<(String, String)> {
    use fold_core::config::{ProjectConfig, RoleConfig};
    let mut config = ProjectConfig::default();
    config.accounts.insert(
        "openai-codex".to_owned(),
        fold_core::accounts::AccountName::parse("review").unwrap(),
    );
    config.workers.max_per_area = Some(1);
    config.remotes.insert(
        "origin".to_owned(),
        fold_core::RemoteConfig {
            url: "https://example.com/app.git".to_owned(),
            branch: "main".to_owned(),
            push_on_integrate: true,
        },
    );
    config.roles.insert(
        "task_worker".to_owned(),
        RoleConfig {
            runtime: Some(fold_core::config::Runtime::Claude),
            model: Some("sonnet".to_owned()),
            cache_ttl: Some(fold_core::roles::CacheTtl::FiveMinutes),
            effort: Some(fold_core::effort::Effort::Medium),
            idle_minutes: Some(1),
            mcp: Some(vec!["fold".to_owned()]),
            handoff_at: Some(fold_core::roles::HandoffAt::Percent(1)),
        },
    );
    let table = toml::Table::try_from(config).unwrap();
    let mut keys = BTreeSet::new();
    for (key, value) in table {
        let Some(section) = value.as_table() else {
            keys.insert((String::new(), key));
            continue;
        };
        for (inner, value) in section {
            match value.as_table() {
                Some(named) => {
                    for field in named.keys() {
                        keys.insert((format!("{key}."), field.clone()));
                    }
                }
                None => {
                    keys.insert((key.clone(), inner.clone()));
                }
            }
        }
    }
    keys
}

/// The keys a table of `fold-checks.toml` accepts, from the refusal of an unknown key in it: serde's message lists every field of the struct after "expected".
#[cfg(test)]
fn checks_keys(table: &str) -> Vec<String> {
    let error = fold_core::reviews::checks::ChecksFile::parse(&format!("{table}unknown_key = 1\n"))
        .unwrap_err();
    let (_, expected) = error
        .message()
        .split_once("expected")
        .unwrap_or_else(|| panic!("no field list in {:?}", error.message()));
    expected
        .split('`')
        .skip(1)
        .step_by(2)
        .map(str::to_owned)
        .collect()
}

fn run_state_names() -> BTreeSet<&'static str> {
    use fold_core::reviews::checks::{Outcome, Purpose, RunReason, RunState, Stage};
    Stage::ALL
        .map(Stage::as_str)
        .into_iter()
        .chain(Purpose::ALL.map(Purpose::as_str))
        .chain(RunState::ALL.map(RunState::as_str))
        .chain(RunReason::ALL.map(RunReason::as_str))
        .chain(Outcome::ALL.map(Outcome::as_str))
        .collect()
}

/// The reasons `fld gc` gives for each closed workspace, worker folder and agent's session files, as the answer spells them.
#[cfg(test)]
fn gc_reason_names() -> BTreeSet<String> {
    use fold_daemon::http::projects::{GcSessionReason, GcWorkerReason, GcWorkspaceReason};
    let spelled = |value: serde_json::Value| value.as_str().unwrap().to_owned();
    GcWorkspaceReason::ALL
        .into_iter()
        .map(|reason| spelled(serde_json::to_value(reason).unwrap()))
        .chain(
            GcWorkerReason::ALL
                .into_iter()
                .map(|reason| spelled(serde_json::to_value(reason).unwrap())),
        )
        .chain(
            GcSessionReason::ALL
                .into_iter()
                .map(|reason| spelled(serde_json::to_value(reason).unwrap())),
        )
        .collect()
}

#[test]
fn the_reference_names_the_claude_files_fold_keeps_out_of_main() {
    for line in fold_vcs::ignore::claude_excludes()
        .into_iter()
        .chain([fold_vcs::ignore::EXCLUDE_NOTE.to_owned()])
    {
        assert!(
            REFERENCE.contains(&format!("`{line}`")),
            "REFERENCE.md does not name `{line}`"
        );
    }
    assert!(REFERENCE.contains(fold_daemon::services::projects::FOLD_SKILLS_TITLE));
    assert!(REFERENCE.contains("`fld untrack .claude/settings.local.json`"));
}

#[test]
fn the_exclude_lines_leave_out_every_skill_file_fold_writes_and_only_those_folders() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join(".fold")).unwrap();
    fold_vcs::git_remote::exclude_claude_files(&root.join(".fold")).unwrap();
    let rules = fold_vcs::ignore::IgnoreRules::new(root);
    let ignored = |path: &str| {
        rules.is_ignored(
            &fold_vcs::paths::RepoPath::parse(path.as_bytes()).unwrap(),
            false,
        )
    };
    for path in SKILL_FILES {
        assert!(ignored(path), "{path}");
    }
    for folder in &claude_files::FOLDERS[2..] {
        let name = folder.strip_prefix(".claude/skills/").unwrap();
        assert!(fold_core::layout::is_fold_skill(name), "{folder}");
    }
    for path in [
        claude_files::SETTINGS_FILE,
        claude_files::AGENTS_FILE,
        ".claude/skills/deploy/SKILL.md",
        ".claude/skills/fold-custom/SKILL.md",
    ] {
        assert!(!ignored(path), "{path}");
    }
    assert!(ignored(".claude/settings.local.json"));
}

#[test]
fn the_reference_has_every_section() {
    let headings: Vec<&str> = REFERENCE
        .lines()
        .filter_map(|line| line.strip_prefix("## "))
        .collect();
    assert_eq!(headings, REFERENCE_SECTIONS);
    assert!(REFERENCE.starts_with("# fold reference\n"));
}

#[test]
fn the_reference_names_every_tool() {
    let named = backticked_identifiers(REFERENCE);
    for tool in server_tools()
        .into_iter()
        .filter(|tool| !PENDING_TOOLS.contains(&tool.as_str()))
    {
        assert!(named.contains(&tool), "REFERENCE.md does not name `{tool}`");
    }
}

#[test]
fn the_reference_shows_every_config_key_in_its_example() {
    let keys = config_keys();
    assert!(keys.contains(&("remotes.".to_owned(), "push_on_integrate".to_owned())));
    assert!(keys.contains(&("roles.".to_owned(), "handoff_at".to_owned())));
    assert!(keys.contains(&("workers".to_owned(), "max_per_area".to_owned())));
    for (section, key) in keys {
        if !section.is_empty() {
            let header = match section.strip_suffix('.') {
                Some(_) => format!("\n[{section}"),
                None => format!("\n[{section}]"),
            };
            assert!(
                REFERENCE.contains(&header),
                "REFERENCE.md has no {header:?} section"
            );
        }
        assert!(
            REFERENCE.contains(&format!("\n{key} = ")),
            "REFERENCE.md does not show `{key}` of [{section}]"
        );
    }
}

#[test]
fn the_reference_names_every_checks_key_and_run_state() {
    let top = checks_keys("");
    assert_eq!(
        top,
        ["setup", "cleanup", "check", "serial", "runs", "preview"]
    );
    assert!(REFERENCE.contains("`[setup]`") && REFERENCE.contains("`[[check]]`"));
    assert!(REFERENCE.contains("`[[serial]]`") && REFERENCE.contains("`paths`"));
    // The keys of [runs] hold an underscore, which the backticked-name check of the reference would need on its list, so the reference names them without backticks.
    for key in checks_keys("[runs]\n") {
        assert!(
            REFERENCE.contains(&format!("[runs] with {key}")),
            "REFERENCE.md does not name the checks key {key} of [runs]"
        );
    }
    for key in checks_keys("[setup]\n")
        .into_iter()
        .chain(checks_keys("[[check]]\nname = \"a\"\nrun = \"b\"\n"))
    {
        assert!(
            REFERENCE.contains(&format!("`{key}`")),
            "REFERENCE.md does not name the checks key `{key}`"
        );
    }
    for name in run_state_names() {
        assert!(
            REFERENCE.contains(&format!("`{name}`")),
            "REFERENCE.md does not name `{name}`"
        );
    }
}

/// The reasons of `workspace.watch_degraded`, and the kernel keys the watcher and `fld doctor` name.
fn watch_names() -> Vec<String> {
    use fold_vcs::watch::DegradedReason;
    [
        DegradedReason::WatchLimit,
        DegradedReason::NoNativeWatcher,
        DegradedReason::InstanceLimit,
        DegradedReason::Overflow,
    ]
    .into_iter()
    .map(|reason| reason.as_str().to_owned())
    .chain(
        [
            "max_queued_events",
            "max_user_instances",
            "watch_degraded",
            "watch_restored",
        ]
        .map(str::to_owned),
    )
    .collect()
}

/// The user docs as one text: `README.md`, then every `docs/*.md` in name order. The README keeps the short text and `docs/` holds the long text, so a test that looks for a phrase reads both.
#[cfg(test)]
fn user_docs() -> String {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut files: Vec<std::path::PathBuf> = std::fs::read_dir(root.join("docs"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "md"))
        .collect();
    files.sort();
    files.insert(0, root.join("README.md"));
    files
        .iter()
        .map(|file| std::fs::read_to_string(file).unwrap())
        .collect::<Vec<_>>()
        .join("\n\n")
}

#[test]
fn the_reference_and_the_readme_describe_how_fold_follows_workspace_changes() {
    use fold_core::events::types;
    let readme = user_docs();
    let mut needles = vec![
        "rescan_seconds".to_owned(),
        "debounce_ms".to_owned(),
        types::WORKSPACE_WATCH_DEGRADED.to_string(),
        types::WORKSPACE_WATCH_RESTORED.to_string(),
        "fs.inotify.max_queued_events".to_owned(),
        "fs.inotify.max_user_instances".to_owned(),
    ];
    needles.extend(watch_names().into_iter().take(4));
    for needle in &needles {
        assert!(
            REFERENCE.contains(needle.as_str()),
            "REFERENCE.md lacks {needle}"
        );
    }
    for needle in [
        "rescan_seconds",
        "workspace.watch_degraded",
        "overflow",
        "instance_limit",
        "fs.inotify.max_queued_events",
        "fs.inotify.max_user_instances",
    ] {
        assert!(readme.contains(needle), "README.md and docs/ lack {needle}");
    }
}

#[test]
fn the_watch_numbers_of_the_reference_and_the_readme_are_the_code_defaults() {
    use fold_daemon::live::{DEFAULT_WATCH_GAP, DEFAULT_WATCH_GROUP};
    let readme = user_docs();
    let watch = fold_vcs::watch::WatchConfig::default();
    let rescan = fold_core::config::ProjectConfig::default().rescan_seconds;
    let limit = watch.overflow_limit;
    let window = watch.overflow_window.as_secs();
    let pause = watch.overflow_pause.as_secs() / 60;
    let timer = watch.degraded_interval.as_secs();
    for needle in [
        format!(
            "{DEFAULT_WATCH_GROUP} at a time, {} seconds apart",
            DEFAULT_WATCH_GAP.as_secs()
        ),
        format!(
            "at {limit} losses within {window} seconds it goes to timer mode for {pause} minutes"
        ),
        format!("In timer mode fold scans the workspace every {timer} seconds"),
        format!("After the {pause} minutes of an overflow"),
        format!("rescan_seconds = {rescan} "),
    ] {
        assert!(REFERENCE.contains(&needle), "REFERENCE.md lacks {needle}");
    }
    for needle in [
        format!("every `rescan_seconds` ({rescan} by default)"),
        format!("loses notifications {limit} times within {window} seconds"),
        format!("fold scans it every {timer} seconds"),
        format!("watches the workspace again {pause} minutes later"),
    ] {
        assert!(
            readme.contains(&needle),
            "README.md and docs/ lack {needle}"
        );
    }
}

/// The kinds of the `waits_for` of `get_task` in the order in which the first that applies wins, as the HTTP schema lists them.
#[cfg(test)]
fn wait_kind_names() -> Vec<String> {
    let api = serde_json::to_value(fold_daemon::http::openapi()).unwrap();
    api["components"]["schemas"]["TaskWaitKind"]["enum"]
        .as_array()
        .unwrap()
        .iter()
        .map(|kind| kind.as_str().unwrap().to_owned())
        .collect()
}

#[test]
fn the_reference_lists_every_wait_kind_of_get_task_in_order() {
    let listed: Vec<&str> = REFERENCE
        .lines()
        .skip_while(|line| !line.contains("gives `waits_for`"))
        .skip(1)
        .map_while(|line| line.strip_prefix("    - `")?.split_once("`:"))
        .map(|(kind, _)| kind)
        .collect();
    assert_eq!(listed, wait_kind_names());
}

#[test]
fn the_main_agent_and_the_area_lead_read_the_wait_of_a_task_first() {
    for role in [Role::Main, Role::AreaLead] {
        assert!(
            role_skill(role).contains("asks why a task does not move, read `waits_for` of `get_task` first: act when its `next` names you, and do not act when it is `fold`."),
            "{role}"
        );
    }
}

/// The skills say what the role texts say on asks and work flow, with the limits that the intent and review fix validation enforce.
#[test]
fn the_skills_carry_the_rules_on_asks_and_work_flow() {
    use fold_core::reviews::{
        MAX_ENTRIES, MAX_ENTRY_CHARS, MAX_PART_CHARS, MAX_PART_NAME_CHARS, MAX_REASON_CHARS,
        MAX_SUMMARY_CHARS,
    };
    for (name, text) in skill_files() {
        assert!(!text.contains("what happens if nobody answers"), "{name}");
        assert!(!text.contains("your recommendation"), "{name}");
        assert!(!text.contains("&& <command>`"), "{name}");
    }
    let one_command = "`cd '<absolute path of the workspace>' && <one command>`, never chained with `&&`, `;` or `|`";
    let standards = "\"If there are industry standards and leads can deduce that, they do it. Otherwise they ask me.\"";
    let search_first = "Before an ask, a request, a request draft or a published task, and when code, description and request disagree, search the spec, the threads of the task or proposal and the decisions of related tasks with `list_decisions(query, area)`. Ask the humans exactly what none of these settles and no open ask covers, say in the ask why the closest rule does not apply, and never pick the older value.";
    for role in Role::ALL {
        let skill = role_skill(role);
        for rule in [
            one_command,
            "with its file tools (the Read, Grep and Glob tools in Claude Code)",
            search_first,
            standards,
        ] {
            assert_eq!(skill.matches(rule).count(), 1, "{role}: {rule}");
        }
        assert!(
            role_reading(role).contains(
                "While the ask of a product decision is open, never build your own pick."
            ),
            "{role}"
        );
    }
    let shared_full = skill_text(ON_DEMAND_FILES[8]);
    assert!(shared_full.contains(search_first));
    assert!(shared_full.contains("`get_events` with `after` 0, its task or proposal and the type `message.sent`, then reads each `thread` the events name with `get_thread`"));
    let reviewer = role_skill(Role::Reviewer);
    assert!(reviewer.contains(
        "no human answer for 30 minutes, fold sends the reviewer one notice that names the ask"
    ));
    assert!(reviewer.contains("It never waits the 30 minutes in its turn with `wait_for_events`."));
    assert!(
        reviewer
            .contains("When its ask has no human answer for 30 minutes, fold sends it one notice")
    );
    assert!(role_skill(Role::ReviewLead).contains("Answer only when a recorded decision of a human settles the point, quoting it with its source"));
    let worker = role_skill(Role::TaskWorker);
    assert!(worker.contains("read `list_flaky_checks`, which shows which checks of the project fail that way, and `list_requests`"));
    assert!(worker.contains("update that document in the same proposal"));
    let area_lead = role_skill(Role::AreaLead);
    assert!(area_lead.contains("Before `start_worker`, check that each route, field, type or command the task uses from another area is on main or comes from a prerequisite"));
    assert!(area_lead.contains(
        "when that area has no task for it yet, describe the work with `create_request`"
    ));
    assert!(area_lead.contains("so its worker changes the document in the same proposal"));
    assert!(worker.contains(&format!("`name` (at most {MAX_PART_NAME_CHARS} characters), what that part of the code `does` (at most {MAX_PART_CHARS} characters)")));
    assert!(worker.contains(&format!("at most {MAX_SUMMARY_CHARS} characters: the flow")));
    assert!(worker.contains(&format!("Each entry of contracts, decisions and not_changed is one sentence on one line of at most {MAX_ENTRY_CHARS} characters, and each list has at most {MAX_ENTRIES} entries.")));
    assert!(reviewer.contains(&format!("Each reason is one line of at most {MAX_REASON_CHARS} characters. The intent's summary has at most {MAX_SUMMARY_CHARS} characters, each part's `name` {MAX_PART_NAME_CHARS} and `does` {MAX_PART_CHARS}, and each entry of contracts, decisions and not_changed is one sentence on one line of at most {MAX_ENTRY_CHARS} characters.")));
}

/// The main agent passes the user's words on both paths of `mark_answered`, and every role reopens its own ask that was answered in error.
#[test]
fn the_skills_teach_the_user_words_of_an_ask_and_its_reopen() {
    for role in Role::ALL {
        assert!(
            role_skill(role).contains(
                "`reopen_ask(message)` reopens its ask answered or marked answered in error"
            ),
            "{role}"
        );
    }
    for call in [
        "`mark_answered(message, answers, user_words)`",
        "`mark_answered(message, user_words)`",
    ] {
        assert!(role_skill(Role::Main).contains(call), "{call}");
        assert!(skill_text(ON_DEMAND_FILES[8]).contains(call), "{call}");
    }
    assert!(
        skill_text(claude_files::ERRORS_FILE).lines().any(|line| {
            line.starts_with("| `ask_not_open` |") && line.contains("`user_words`")
        })
    );
    for text in [
        "`mark_answered(message, answers?, user_words?)`",
        "`reopen_ask(message)`",
        "`not_an_ask`",
        "`ask_reopen_denied`",
        "`ask_still_open`",
    ] {
        assert!(REFERENCE.contains(text), "{text}");
    }
}

/// Every role acts on the `similar` and `flaky` fields of the `create_request` result, and the reference gives their form with the limits of the matcher and the flaky window.
#[test]
fn the_templates_describe_the_similar_and_flaky_fields_of_create_request() {
    use fold_core::tasks::similar::{MAX_MATCHES, MAX_SHARED, MIN_SCORE, PATH_WEIGHT};
    use fold_daemon::services::reviews::checks::FLAKY_DAYS_DEFAULT;
    assert_eq!(PATH_WEIGHT, MIN_SCORE, "one rare path alone lists an item");
    assert!(REFERENCE.contains(&format!("`similar` lists at most {MAX_MATCHES} open tasks (not Done, not archived) and requests (not approved, not closed) whose title or text shares with the message one rare `@path` mention or {MIN_SCORE} rare words")));
    assert!(REFERENCE.contains(
        "A task is `{id, title, status, shared}` and a request `{id, title, state, shared}`"
    ));
    assert!(REFERENCE.contains(&format!(
        "`shared` is at most {MAX_SHARED} of the shared tokens"
    )));
    assert!(REFERENCE.contains(&format!("`flaky` lists `{{check, count}}` for each check with flaky failures in runs of the last {FLAKY_DAYS_DEFAULT} days")));
    let rule = "When the result's `similar` lists the same work, close your request with `close_request` as a duplicate of that item and send what is new with `send_message` on that task or request; when `flaky` names the check, read `list_flaky_checks` before you act on the failure.";
    for skill in Role::ALL.into_iter().map(role_skill).chain([index()]) {
        assert_eq!(skill.matches(rule).count(), 1);
    }
    let shared_full = skill_text(ON_DEMAND_FILES[8]);
    assert!(shared_full.contains("which works until the request is approved or closed"));
    assert!(shared_full.contains(
        "when `flaky` names the check, it reads `list_flaky_checks` before it acts on the failure"
    ));
    for role in [Role::TaskWorker, Role::Reviewer] {
        assert!(
            role_skill(role).contains(
                "the Requests rules of your role skill say what to do with `similar` and `flaky` in its result"
            ),
            "{role}"
        );
    }
}

#[test]
fn the_templates_describe_the_argument_forms_and_the_refusal_numbers() {
    for (path, text) in SKILL_FILES.into_iter().zip(SKILL_TEXTS) {
        assert!(!text.contains("not the string `v2`"), "{path}");
        assert!(!text.contains("arguments are integers"), "{path}");
    }
    for rule in [
        "A proposal or draft version argument, such as `version`, `expected_version` or the `since` of `get_proposal_diff`, takes `2`, `\"2\"` or `\"v2\"`; another form is `invalid_request` with `details.field`.",
        "`id` also works for `thread` of `get_thread` and `ids` of `acknowledge_message` (which also takes one id alone), `note` for `text` of `write_handoff`, and `version` for `expected_version` of `approve_request_draft` and `integrate_proposal`; both names of one argument together are `invalid_request`.",
        "`get_proposal` gives `needs`, the direct prerequisites of the proposal's task, and `needed_by`, its direct dependents, each with `id`, `title` and `status`.",
        "another value is `invalid_request` with `details.field` `role`.",
    ] {
        assert!(REFERENCE.contains(rule), "{rule}");
    }
    let inputs = REFERENCE
        .lines()
        .find(|line| line.contains("`list_workers(role?, area?)`"))
        .expect("the list_workers inputs");
    for role in Role::ALL {
        assert!(inputs.contains(&format!("`{}`", role.as_str())), "{role}");
    }
    let errors = skill_text(claude_files::ERRORS_FILE);
    for rule in [
        "the message names each long text with its length and its limit, at most 5 and then how many more",
        "`too_many_parts` or `too_many_entries` (the message and `details.count` and `details.max` give the count and the limit)",
        "as `details.field`, `details.length` and `details.max_chars` do",
    ] {
        assert!(errors.contains(rule), "{rule}");
    }
}

/// A version whose integration setup failed once keeps its approvals until the main agent cleans the check directory on the user's word; the reference gives the clean result and its event.
#[test]
fn the_templates_describe_the_check_dir_setup_refusal_and_the_unreadable_clean_result() {
    use fold_core::events::types;
    use fold_daemon::services::reviews::checks::CLEANED_LIST_LIMIT;
    let main = role_skill(Role::Main);
    for rule in [
        "only on the user's word call `clean_check_dir(paths?)`",
        "After such a setup failure, integrate the same version again, unless fold does; ask for no new version without a change.",
    ] {
        assert!(main.contains(rule), "{rule}");
    }
    let errors = skill_text(claude_files::ERRORS_FILE);
    let row = errors
        .lines()
        .find(|line| line.starts_with("| `workspace_io` |"))
        .expect("the workspace_io row");
    assert!(row.contains("With `details.reason` `check_dir_setup`"));
    assert!(row.contains(
        "only on the user's word, calls `clean_check_dir`, then integrates the same version"
    ));
    let integration = skill_text(ON_DEMAND_FILES[6]);
    assert!(integration.contains("`details.reason` `check_dir_setup`"));
    assert!(REFERENCE.contains("`details.reason` `check_dir_setup`"));
    assert!(REFERENCE.contains(&format!(
        "`{}`, one for each clean",
        types::CHECKS_DIR_CLEANED.as_str()
    )));
    assert!(REFERENCE.contains(&format!("at most {CLEANED_LIST_LIMIT} `{{path, target}}`")));
    assert!(REFERENCE.contains("it also prints `unreadable`:"));
}

/// No reviewer takes an integration conflict of a task of `main`, so each file that says who fixes such a conflict gives the main agent's own steps.
#[test]
fn the_templates_give_the_main_agents_steps_for_a_conflict_of_a_task_of_main() {
    let steps = "For a task of `main`, fold tells the main agent instead: it fixes its own proposal with `sync_workspace`, `record_changes` and `update_proposal`, or sends another author's proposal back with `submit_review` and `request_changes`.";
    for text in [
        role_skill(Role::TaskWorker),
        skill_text(ON_DEMAND_FILES[0]),
        skill_text(ON_DEMAND_FILES[3]),
        skill_text(ON_DEMAND_FILES[6]),
    ] {
        assert!(text.contains(steps), "{steps}");
    }
}

/// fold owes the author no resume for a conflict, a lane's refresh or a lane's failed checks, so `queue_position` never shows for one and a conflicted proposal waits for the author only after requested changes.
#[test]
fn the_templates_owe_the_author_no_resume_for_a_conflict() {
    for text in [
        "fold owes its stopped or failed worker a resume (`position` null) for requested changes, failed integration checks, a send-back or failed proposal checks, never for a conflict, a lane's refresh or a lane's failed integration checks;",
        "A conflicted proposal (a merge conflict, a lane's refresh or a lane's failed integration checks) waits for its author only when its latest verdict requests changes; else `next` is the main agent for a task of area `main`, else `conflicted_reason.fixer` of `get_proposal`, else the review lead, else the main agent, else `humans`. `conflicted_reason.fixer` names the review claim holder only when fold did not find its session lost (a worker failed with `session_lost`) and either it is the reviewer that approved the version and fold did not tell the review lead, or it took the claim at or after the handoff, and at or after the notice when fold told the review lead; else it is null and the review lead acts. The conflict notice, `waits_for.next` and `fixer` name the same agent. fold stores `worker.resumed` with reason `conflict` for the version when the approving reviewer's resume for the conflict runs (`resumed` true) and when fold tells the review lead instead (`resumed` false).",
    ] {
        assert!(REFERENCE.contains(text), "{text}");
    }
    assert!(!REFERENCE.contains("after a request for changes or a conflict"));
    assert!(
        !REFERENCE
            .contains("else the review claim holder, else the review lead, else the main agent.")
    );
    let integration = skill_text(ON_DEMAND_FILES[6]);
    assert!(integration.contains(
        "`conflicted_reason.fixer` of `get_proposal` names the agent that acts now, as `waits_for.next` does: the review claim holder only when fold did not find its session lost (a worker failed with `session_lost`) and either it is the reviewer that approved the version and fold did not tell the review lead, or it took the claim at or after the handoff, and at or after the notice when fold told the review lead; else it is null and the review lead acts."
    ));
    assert!(integration.contains(
        "the review lead gets one notice to start a reviewer, and fold stores `worker.resumed` with reason `conflict` and `resumed` false for the version."
    ));
    let workers = skill_text(ON_DEMAND_FILES[0]);
    for text in [integration, workers] {
        assert!(!text.contains("when the resume cannot run"));
        assert!(text.contains("its running process did not take the turn, or its resume ended before it ran outside a pause)"));
    }
    for text in [
        "a conflicted proposal whose latest verdict requests changes owes its author one resume.",
        "so `list_workers` shows no `owed_resume` and `start_worker` gives no `owed_resume_waits` for an author whose proposal a reviewer fixes.",
    ] {
        assert!(workers.contains(text), "{text}");
    }
}

/// fold ends a lane's refresh hold without a new version when main no longer asks for the refresh, so the reference gives the event with its reasons, and the reviewer and the review lead read that they do nothing for it.
#[test]
fn the_templates_describe_the_end_of_a_lane_refresh_hold() {
    use fold_core::events::types;
    use fold_core::reviews::lanes::RefreshEnd;

    let event = types::PROPOSAL_LANE_REFRESH_ENDED.as_str();
    assert!(REFERENCE.contains(&format!(
        "fold stores `{event}` with actor `fold`, linked to the task, the proposal and main's head revision."
    )));
    let reasons = [
        RefreshEnd::LaneGone,
        RefreshEnd::NoRefresh,
        RefreshEnd::NotMoved,
    ]
    .map(RefreshEnd::as_str);
    assert!(REFERENCE.contains(&format!(
        "and `reason` is `{}`, `{}` or `{}`.",
        reasons[0], reasons[1], reasons[2]
    )));
    for reason in reasons {
        assert!(REFERENCE.contains(&format!("(`{reason}`)")), "{reason}");
    }
    let dropped = REFERENCE.find("`proposal.review_fix_dropped` has").unwrap();
    let ended = REFERENCE.find(&format!("fold stores `{event}`")).unwrap();
    assert!(dropped < ended);
    assert!(REFERENCE.contains(
        "fold ends a refresh hold without a new version when main no longer asks for the refresh"
    ));
    assert!(REFERENCE.contains("The reviewer and the review lead do nothing for an ended hold;"));
    assert!(REFERENCE.contains("in a project that does not integrate automatically, waits for `integrate_proposal`. The reviewer"));
    let integration = skill_text(ON_DEMAND_FILES[6]);
    for text in [
        &format!(
            "fold ends the hold without a new version and stores `{event}`: the reviewer and the review lead do nothing for it, and the proposal takes its place in the integration queue, or, in a project that does not integrate automatically, waits for `integrate_proposal`."
        ),
        &format!(
            "when its `conflicted_reason` is null, fold ended the hold with `{event}`, so send no fix; the approved version integrates as it is, by itself or, in a project that does not integrate automatically, with `integrate_proposal`."
        ),
    ] {
        assert!(integration.contains(text.as_str()), "{text}");
    }
}

/// A queued batch integration answers before fold knows how it goes, so the reference gives the refused members and fold's messages, and the integration file says what the caller does with them.
#[test]
fn the_templates_describe_the_refused_members_of_a_batch_integration() {
    for text in [
        "`refused`, a `{proposal, code, reason}` for each member whose own integration fold refused",
        "`fold did not integrate every member of rb-1:` and a line for each, conflicts first, `P-3 (<code>, <reason>): <message>. <hint>`",
        "`fold did not integrate rb-1: <message>. <hint>`",
        "`fold met a fault of its own (<code>). Integrate again once it is fixed; the daemon log names its code.`",
    ] {
        assert!(REFERENCE.contains(text), "{text}");
    }
    let integration = skill_text(ON_DEMAND_FILES[6]);
    assert!(integration.contains(
        "and each refused or conflicting member by its code and hint. A fault of fold's own needs a fix before you integrate again."
    ));
}

/// A task worker's or a reviewer's start queues by default, so no template sends a lead back to `start_worker` with `queue: true`, and each place that tells a starter about the queue names `priority`.
#[test]
fn the_templates_describe_the_default_start_queue_and_priority() {
    use fold_core::events::types;

    for (path, text) in SKILL_FILES.into_iter().zip(SKILL_TEXTS) {
        for sentence in text.split(['.', '\n']) {
            assert!(
                !(sentence.contains("`start_worker` again") && sentence.contains("`queue: true`")),
                "{path}: {sentence}"
            );
        }
    }
    for text in [
        role_skill(Role::AreaLead),
        role_skill(Role::ReviewLead),
        ON_DEMAND_TEXTS[0],
        REFERENCE,
    ] {
        assert!(text.contains("`priority"));
    }
    assert!(ON_DEMAND_TEXTS[0].contains("queues by default"));
    assert!(REFERENCE.contains("`start_worker(..., queue?, priority?)`"));
    assert!(REFERENCE.contains("`restart_worker(name, instructions?, queue?, priority?)`"));
    assert!(REFERENCE.contains(&format!("`{}`", types::WORKER_START_QUEUED.as_str())));
}

/// fold denies a permission question that nobody answers in time: the reference gives the wait, its event and its answerer, every role skill says what a denied worker does, and each lead skill says what its lead does.
#[test]
fn the_templates_describe_the_deny_of_a_waited_permission_question() {
    use fold_core::EventActor;
    use fold_core::config::ProjectConfig;
    use fold_core::events::types;
    let minutes = ProjectConfig::default().permission_wait_minutes;
    assert!(REFERENCE.contains(&format!(
        "`permission_wait_minutes` (default {minutes}, at least 1)"
    )));
    let fold = EventActor::FOLD;
    assert!(REFERENCE.contains(&format!(
        "The event is `{}` with actor `{fold}` and `timed_out: true`, and the HTTP API gives the question's `answered_by` as `{fold}`.",
        types::WORKER_PERMISSION_ANSWERED.as_str()
    )));
    let denied = "When fold denies a call because nobody answered its permission question in `permission_wait_minutes`, never repeat it: use single commands of that form without `$( )` or redirects, the file tools, or go on without it.";
    for role in Role::ALL {
        assert_eq!(role_skill(role).matches(denied).count(), 1, "{role}");
    }
    for role in [Role::AreaLead, Role::ReviewLead] {
        assert!(
            role_skill(role).contains(
                "send it a way forward with `send_message`, or `restart_worker` it when it is stuck."
            ),
            "{role}"
        );
    }
    assert!(skill_text(ON_DEMAND_FILES[8]).contains(
        "for at most `permission_wait_minutes`: then fold denies the call and tells the worker's lead."
    ));
}

#[test]
fn every_backticked_identifier_of_the_reference_is_known() {
    let mut known: BTreeSet<String> = known_names().into_iter().map(str::to_owned).collect();
    known.extend(config_keys().into_iter().map(|(_, key)| key));
    known.extend(run_state_names().into_iter().map(str::to_owned));
    known.extend(gc_reason_names());
    known.extend(REFERENCE_NAMES.map(str::to_owned));
    known.extend(watch_names());
    known.extend(wait_kind_names());
    for identifier in backticked_identifiers(REFERENCE) {
        assert!(
            known.contains(&identifier),
            "REFERENCE.md names `{identifier}`, which is not a tool, a code, a key or an allowed name"
        );
    }
}

#[test]
fn the_skill_points_to_the_reference_and_it_has_no_imports_or_design_documents() {
    assert!(index().contains("`REFERENCE.md`, next to this file"));
    assert!(REFERENCE.lines().all(|line| !line.starts_with('@')));
    assert!(!REFERENCE.contains("ARCHITECTURE.md"));
    assert!(!REFERENCE.contains("IMPLEMENTATION_PLAN.md"));
    assert!(!REFERENCE.to_lowercase().contains("pull request"));
}

/// Who decides a request draft: the requester, its deputy, and once an agent requester has stopped, the main agent and a named human. No text keeps the older rule that only the requester decides.
#[test]
fn the_templates_describe_who_decides_a_draft_of_a_stopped_requester() {
    let readme = user_docs();
    for text in SKILL_TEXTS.into_iter().chain([readme.as_str()]) {
        assert!(!text.contains("Only the requester decides"));
        assert!(!text.contains("Only the requester approves"));
    }
    let shared = skill_text(ON_DEMAND_FILES[8]);
    for needle in [
        "and its requester <agent> has stopped. Read it with get_request, then decide with approve_request_draft, request_draft_changes or close_request.",
        "its requester has stopped: the main agent or a human approves the draft, asks for changes or closes the request",
    ] {
        assert!(shared.contains(needle), "SHARED.md lacks {needle}");
    }
    let errors = skill_text(claude_files::ERRORS_FILE);
    assert!(errors.contains("call get_request to see the requester, or send_message to ask them"));
    assert!(errors.contains("the requester has stopped: call get_request to see it, then send_message to ask its starter, the main agent or a human to decide"));
    assert!(role_skill(Role::Main).contains("its agent requester has stopped, you decide it"));
    assert!(
        role_skill(Role::ReviewLead).contains("a draft of a stopped reviewer's request is ready")
    );
    assert!(REFERENCE.contains(
        "once an agent requester has stopped, the main agent and a named human may as well"
    ));
}

/// A refresh that changes no file still sends a fix with an empty `fixes`, and the refusals of a wrong list are named.
#[test]
fn the_templates_describe_a_review_fix_that_changes_no_file() {
    let fix = "call `submit_review_fix` with `fixes: []`, then approve the new version with `submit_review`";
    assert!(skill_text(ON_DEMAND_FILES[6]).contains(fix));
    assert!(REFERENCE.contains("the reviewer calls `submit_review_fix` with `fixes: []`"));
    let reviewing = skill_text(ON_DEMAND_FILES[4]);
    for needle in [
        "`details.reason` `fixes_mismatch`",
        "is refused with `version_unchanged`",
        "No file changed: the version only moves onto the new main rN.",
        "`fixes` holds at most 50 entries",
    ] {
        assert!(reviewing.contains(needle), "REVIEWING.md lacks {needle}");
    }
    let errors = skill_text(claude_files::ERRORS_FILE);
    assert!(errors.contains("| `version_unchanged` |"));
    assert!(errors.contains("With `fixes_mismatch` from `submit_review_fix`"));
}

/// The start queue: each reason of `waiting_for`, `owed_agent`, merged starts, the overlap refusal and the live event.
#[test]
fn the_templates_describe_the_reasons_and_the_merges_of_the_start_queue() {
    let workers = skill_text(ON_DEMAND_FILES[0]);
    for reason in [
        "next",
        "owed_resume",
        "setup_of_main",
        "setup_of_main_failed",
        "role_limit",
        "area_limit",
        "project_paused",
        "drops",
        "retry",
    ] {
        assert!(
            workers.contains(&format!("`{reason}`")),
            "WORKERS.md lacks {reason}"
        );
        assert!(
            REFERENCE.contains(&format!("`{reason}`")),
            "REFERENCE.md lacks {reason}"
        );
    }
    for needle in [
        "`owed_agent`",
        "holds only the starts of that area",
        "The owed worker's own queued restart is never held by its own resume.",
        "The setup of main holds only new task worker starts",
        "`worker.queue_changed`",
        "`wait_for_events` never wakes on it",
        "`merged: true`",
        "`details.reason` `queued_start_overlaps`",
    ] {
        assert!(workers.contains(needle), "WORKERS.md lacks {needle}");
    }
    assert!(REFERENCE.contains("`waiting_for` is never null"));
    assert!(
        REFERENCE.contains(
            "`direct_change.queue_changed`, `worker.queue_changed` and `needs_you.changed`"
        )
    );
    assert!(
        skill_text(claude_files::ERRORS_FILE)
            .contains("With `queued_start_overlaps` from `start_worker` or `restart_worker`")
    );
    for role in [Role::AreaLead, Role::ReviewLead] {
        assert!(
            role_skill(role).contains("`queued_start_overlaps`"),
            "{role}"
        );
    }
    assert!(workers.contains("a timer pass once 10 seconds have passed since the last pass"));
    assert!(role_skill(Role::Main).contains(
        "When the user raises a limit for named work, first ask the leads with `send_message` to queue those starts with `priority: true`, then raise the limit"
    ));
    assert!(
        role_skill(Role::ReviewLead)
            .contains("before it raises the reviewer limit, start them with `priority: true`")
    );
}

/// The flag of a version that changes the checks file, the setting that marks every proposal task, and the blocked integration.
#[test]
fn the_templates_describe_the_checks_file_flag_the_review_setting_and_a_blocked_integration() {
    let main = role_skill(Role::Main);
    assert!(main.contains("changes fold-checks.toml`: tell the user"));
    assert!(REFERENCE.contains("no gate reads it"));
    assert!(
        REFERENCE.contains("\"the project setting human_review_all marks every proposal task\"")
    );
    assert!(REFERENCE.contains("\"fold could not read .fold/config.toml, so it marked this task for human review; ask a human to fix the file\""));
    for text in [main, REFERENCE] {
        assert!(text.contains("`main_approves` has no effect"));
    }
    assert!(role_skill(Role::AreaLead).contains("except while `human_review_all` is on"));
    for text in [skill_text(ON_DEMAND_FILES[6]), main, REFERENCE] {
        assert!(text.contains("`integration_blocked`"));
        assert!(text.contains("`integrate_review_batch`"));
    }
    assert!(REFERENCE.contains("the queue reason `fold_failed_checks`"));
    assert!(skill_text(ON_DEMAND_FILES[4]).contains(
        "When `changes_checks_file` is true, read the change of `fold-checks.toml` with care"
    ));
    assert!(
        skill_text(claude_files::ERRORS_FILE)
            .contains("With `details.reason` `fold_failed` from `integrate_proposal`")
    );
    assert!(role_skill(Role::ReviewLead).contains("you and the main agent get the same message"));
    let readme = user_docs();
    assert!(readme.contains("`human_review_all = true` under `[review]`"));
    assert!(readme.contains("whose integration checks fold could not run"));
}

/// The main agent changes a shared file with `change_shared_file`, never by hand in the project folder, and for a worker or a lead only when the path and the change fit the task; the other agents ask it, and a lead names the task.
#[test]
fn the_templates_teach_change_shared_file_and_send_the_main_agent_to_no_hand_edit() {
    let project_folder = skill_text(ON_DEMAND_FILES[7]);
    for needle in [
        "When you or the user want a shared text file changed, or a worker or a lead asks for it, change it with `change_shared_file(path, content?, edits?)`, never with an edit in the project folder",
        "`size_before` (null for a new file)",
        "so no sync is needed",
        "never reports it as a worker's change",
        "`shared.file_changed`",
        "`wait_for_events` with `shared.*`",
    ] {
        assert!(project_folder.contains(needle), "{needle}");
    }
    assert!(role_skill(Role::Main).contains("`share_paths` and `change_shared_file`"));
    assert!(role_skill(Role::Main).contains("or the user, a worker or a lead asks to change a shared file, read `.claude/skills/fold/PROJECT_FOLDER.md` first."));
    for role in Role::ALL {
        assert!(
            role_skill(role).contains("To change it, call `send_message` to the main agent with the path and the change; your role allows this message to the main agent. An area lead also names an open task of its area that needs the change, and the review lead names the task of the proposal that needs it. The main agent changes it with `change_shared_file` only when the path and the change fit your task, or the task a lead names, and refuses otherwise."),
            "{role}"
        );
    }
    let guard = "For a worker's ask, change the file only when the path and the change fit its task; for a lead's ask, only when they fit the open task it names: of its area, or of a proposal for the review lead. Otherwise refuse. Tell the user each change you make; a request from the user needs no check.";
    assert!(project_folder.contains(guard));
    assert!(REFERENCE.contains("For a worker's ask, the main agent changes the file only when the path and the change fit its task; for a lead's ask, only when they fit the open task it names: of its area, or of a proposal for the review lead. Otherwise it refuses; it tells the user each change, and a request from the user needs no check."));
    assert!(REFERENCE.contains("the main agent changes it for a worker only when the path and the change fit that worker's task, for a lead only when they fit the open task it names, and tells the user each change."));
    assert!(
        skill_text(claude_files::ERRORS_FILE).contains(
            "which changes it for a worker only when the path and the change fit its task, and for a lead only when they fit the open task it names."
        )
    );
    assert!(REFERENCE.contains("`change_shared_file(path, content?, edits?)` (the main agent, when it or the user wants the change or a worker or a lead asks for it"));
    let errors = skill_text(claude_files::ERRORS_FILE);
    for row in ["| `invalid_path` |", "| `path_not_shared` |"] {
        assert!(errors.contains(row), "{row}");
    }
    for reason in [
        "content_xor_edits",
        "no_edits",
        "empty_old_text",
        "edit_not_found",
        "edit_ambiguous",
        "not_text",
        "too_large",
        "link",
        "not_a_file",
        "not_a_folder",
        "missing",
        "missing_folder",
    ] {
        assert!(errors.contains(&format!("`{reason}`")), "{reason}");
    }
    let readme = user_docs();
    assert!(readme.contains(
        "or the main agent changes a shared text file with its tool `change_shared_file`"
    ));
    for (name, text) in skill_files().into_iter().chain([
        ("REFERENCE.md", REFERENCE),
        ("README.md and docs/", readme.as_str()),
        ("agents_section.md", AGENTS_SECTION),
    ]) {
        for old in [
            "you or the user change it in the project folder",
            "you or the main agent change it in the project folder",
            "the user's or the main agent's edit",
        ] {
            assert!(!text.contains(old), "{name}: {old}");
        }
        for sentence in text.split(". ") {
            assert!(
                !(sentence.contains("change_shared_file")
                    && sentence.contains("when the user asks")),
                "{name}: {sentence}"
            );
        }
    }
}

/// The live log of a running command, as the web app reads it.
#[test]
fn the_reference_and_the_readme_describe_the_live_log_of_a_running_check() {
    let readme = user_docs();
    for text in [REFERENCE, readme.as_str()] {
        assert!(text.contains("at most once every 5 seconds"));
        assert!(text.contains("Following the end"));
        assert!(text.contains("Refresh"));
    }
}

#[test]
fn the_handoff_denied_row_names_who_writes_a_note_and_a_step_for_each_refused_caller() {
    let errors = skill_text(claude_files::ERRORS_FILE);
    let row = errors
        .lines()
        .find(|line| line.starts_with("| `handoff_denied` |"))
        .unwrap();
    for text in [
        "Only an area lead, the review lead or the main agent calls `write_handoff`",
        "As a task worker or a reviewer, keep working",
        "put what the next worker needs in the task or a message",
        "As a human or a session without a role, ask the main agent or a lead to write it with `write_handoff`",
    ] {
        assert!(row.contains(text), "{text}");
    }
    assert!(!row.contains("send yourself"), "{row}");
}

/// The flow test of a feature parent is a rare procedure of the main agent: its file reads on its own, gives the test's prompt, and only the main skill names it, with when to read it.
#[test]
fn the_flow_test_file_gives_the_main_agent_the_steps_and_the_tests_prompt() {
    assert_eq!(ON_DEMAND_FILES[14], ".claude/skills/fold/FLOW_TEST.md");
    let flow = skill_text(ON_DEMAND_FILES[14]);
    let heading = "## Flow test\n";
    assert_eq!(flow.matches(heading).count(), 1);
    for role in Role::ALL {
        assert!(!role_skill(role).contains(heading), "{role}");
        let names = named_on_demand(role_skill(role))
            .iter()
            .any(|(path, _)| *path == ON_DEMAND_FILES[14]);
        assert_eq!(names, role == Role::Main, "{role}");
    }
    assert_eq!(role_reading(Role::Main).matches(heading).count(), 1);
    let line = role_skill(Role::Main)
        .lines()
        .find(|line| line.starts_with("- `FLOW_TEST.md`: "))
        .expect("the main skill lists FLOW_TEST.md");
    assert!(
        line.contains("Read it when fold says that a feature is ready to test"),
        "{line}"
    );
    assert!(index().contains("- `FLOW_TEST.md`, next to this file: "));
    for rule in [
        "It waits for a flow test: `get_task` shows `waits_for` kind `flow_test`",
        "\"#T-12 is ready to test. Every child is Done. Call create_main_copy and work only in that copy. Start the preview with `docker compose up -d`. Seed it with `make seed`. Open it at http://localhost:8080. Run the whole user flow, then call record_flow_test with its copy and origin, the result and the evidence.\"",
        "the notice says so in place of the commands",
        "The notice comes again when a fix child is Done after a failed test.",
        "3. Never give the test to a fold worker: make no task for it and start no worker.",
        "When your runtime offers subagents, as Claude Code does, give the prompt to a subagent.",
        "When your runtime has no subagents, follow the filled-in prompt yourself as your own instructions, and write its report before step 4. Your shell then runs in the project folder, never with the copy as its folder, so run each command from there as `cd '<path>' && <one command>`.",
        "Read `down`, the command that stops the stack, from the `[preview]` section of main's `fold-checks.toml`; the notice does not give it.",
        "Record the result with `record_flow_test(task, copy, origin, passed, evidence)`.",
        "not empty and at most 20000 characters",
        "A pass counts only if the copy covers every current child completion.",
        "On `flow_origin_invalid`, reload the tool schema and retest with a new copy.",
        "On `flow_origin_stale`, a child changed or a newer test already has a verdict.",
        "On `flow_origin_conflict`, read the saved result",
        "Create a fix task under the parent with `create_task_plan` and `parent`",
        "reopen the Done child at fault with `reopen_task`",
        "`invalid_request` with `details.reason` `evidence_empty` or `evidence_too_long`",
        "### The test's prompt\n\n```text\n",
        "Test one user flow of this app once with a Playwright script in headless Chromium, run from the shell, and report the result. Never open the app in a browser by hand or with a browser tool. Change no file of the project.",
        "3. Make the scratch folder for the test's own files with: cd '<path>' && mkdir -p .flow-test. Every file of the test goes there, never elsewhere in the copy.",
        "4. When the copy already has Playwright and its Chromium installed, the script uses them. Otherwise install Playwright in the scratch folder as a package of its own, with the project's package manager, one command at a time as cd '<path>/.flow-test' && <one command>.",
        "It goes into Playwright's own cache in your home folder, outside the project, where a later test finds it again.",
        "When an install command fails, or the script cannot start Chromium in step 5, stop the test there: run step 6, then report a tool problem with that command and its error text, never a passed or failed flow.",
        "A tool problem, where Playwright or Chromium could not install or start, is no failed flow: record no result and create no fix task. Tell the person what is missing, with the command and its error, such as system libraries that `playwright install --with-deps` adds with root.",
        "test again from step 1 when the person says the tools are ready.",
        "First make its own manifest, so the install never changes the copy's manifest or lockfile: npm init -y, or bun init -y.",
        "5. Write a small Playwright script in the scratch folder that runs the whole flow once against <url> in headless Chromium, step by step, as a user does. After each step it saves a screenshot in the scratch folder, and it writes the console errors and page errors of the app to a file there.",
        "7. Report: passed or failed and the revision <revision>, then each step with what you did, what you saw and the path of its screenshot, then the path of the error file and the errors in it.",
        "4. Check the report yourself. Each step of the flow has a result and the path of its screenshot, and a failed step names",
        "2. Make the copy of main with `create_main_copy` before you start the test. The stack runs only in a separate copy of main at one fixed revision (other integrations continue during the test), never in the project folder or in the main workspace.",
        "Keep `copy`, the name such as `r812-1`, and `origin`, the opaque test reference, together from this exact call.",
        "The result also gives `path`, its absolute folder, `revision`, the revision of main that it holds, and `holds`",
        "no other ignored file, such as installed dependencies, so the `up` command must install the dependencies.",
        "The copy is below the daemon's data folder, outside the project folder, and fold removes copies older than 24 hours by itself.",
        "Write the prompt below with the copy's `path` and `revision`",
        "The subagent runs each command in the copy as `cd '<path>' && <one command>`. The copy is outside the folder of your session, so Claude Code can ask for permission the first time",
        "`evidence` describes the steps you ran and what you saw",
        "6. Remove the copy with `remove_main_copy(copy)` and the `copy` name, also after a failed test. The result gives `copy` and `removed` true.",
        "When the remove fails with `workspace_io` and `details.path`, the path that fold could not remove, such as files that a container owns, run the `down` command in the copy first, then call `remove_main_copy` again.",
        "A later integration never changes the copy.",
        "test again from step 1, with a new copy.",
        "`create_main_copy` and `remove_main_copy` refuse every caller other than the main agent; `ERRORS.md` gives the step for each of their errors.",
        "The stack runs only in a separate copy of main at revision <revision>, in the folder <path>, never in the project folder or in the main workspace. Run each command there as cd '<path>' && <one command>. Claude Code can ask for permission the first time",
        "1. Start the stack with: cd '<path>' && <up>",
        "2. Seed it with: cd '<path>' && <seed>.",
        "6. Stop the stack with: cd '<path>' && <down>. Run this step also when an earlier step failed.",
        "When `[preview]` has a `down` command, remove the copy only after it ran there: when the report does not show that the test ran it, run it in the copy yourself first.",
    ] {
        assert_eq!(flow.matches(rule).count(), 1, "{rule}");
    }
    for old in [
        "Write down that revision",
        "`evidence` names the revision of the copy that the subagent tested",
        "so the copy stays at the revision it started with",
        "Claude Code subagent",
        "Open <url> in a browser",
        "in a browser, once",
    ] {
        assert!(!flow.contains(old), "{old}");
    }
}

/// The main skill carries the planning, lead start and reopen rules of the main role text in skill form, with the reopen refusals as the code gives them.
#[test]
fn the_main_skill_plans_feature_parents_a_local_first_run_and_starts_leads_last() {
    let skill = role_skill(Role::Main);
    for rule in [
        "Give each feature a parent task with `feature` true whose Acceptance is the whole user flow, with its work as children",
        "Put the local preview stack, the `[preview]` section of `fold-checks.toml`, early in the plan.",
        "\"Run the app\" means a local `docker compose up` with seed data on the dev machine: plan servers, backups, TLS and other production work only when the user asks for them.",
        "A draft takes `feature` too, and `publish_task_plan` checks who may set it.",
        "You and a human put the mark on and take it off; the lead of the task's area only puts it on.",
        "Start no lead until the docs, the plan and the checks are complete: the plan is published, and its docs and `fold-checks.toml` are on main.",
        "never write text in `start_worker` instructions, an area profile or a task description that tells a lead or a worker not to ask the humans, or to ask you instead.",
        "When fold says a feature is ready to test, read `.claude/skills/fold/FLOW_TEST.md` first and follow it",
        "make a copy of main with `create_main_copy`, then give the test to a subagent when your runtime offers them, as Claude Code does, or run it yourself when it does not, never to a fold worker; the test starts the stack from `[preview]` in that copy",
        "Record its result with `record_flow_test`, then remove the copy with `remove_main_copy`, also after a failed test. After a failed test, create fix tasks under the parent, or reopen the child at fault with the user's words.",
        "`reopen_task(task, user_words, defect?, how_found?, evidence?, description?)`",
        "A human task that was marked Done by mistake takes only `task` and `user_words`.",
        "A Done code task (kind `proposal` or `no_proposal`) also takes the `defect` in its integrated work, `how_found`, the `evidence` and `description`",
        "gets a new dated entry with By and Source",
        "A parent that its children completed does not reopen, and neither does a linked child of a Done parent: create a new task for the missing work.",
        "While the parent is open, such as a feature parent after a failed flow test, reopen the child at fault.",
    ] {
        assert!(skill.contains(rule), "{rule}");
    }
    assert!(!skill.contains("on `done_parent`, create a new task"));
    let lead = role_skill(Role::AreaLead);
    for name in ["`feature`", "`reopen_task`", "`record_flow_test`"] {
        assert!(!lead.contains(name), "the area lead skill names {name}");
    }
}

/// The reference extends the `[preview]` paragraph with an example that fold parses, and describes the feature mark, the flow test, the `flow_test` wait and the reopen of a code task as the tools on main give them.
#[test]
fn the_reference_describes_the_feature_mark_the_flow_test_and_the_reopen_of_a_code_task() {
    assert_eq!(REFERENCE.matches("- `[preview]`, optional:").count(), 1);
    let (_, rest) = REFERENCE
        .split_once("  ```toml\n  [preview]\n")
        .expect("the preview example");
    let (body, _) = rest.split_once("  ```\n").expect("the end of the example");
    let example: String = format!("[preview]\n{body}")
        .lines()
        .map(|line| format!("{}\n", line.trim_start()))
        .collect();
    let preview = fold_core::reviews::checks::ChecksFile::parse(&example)
        .unwrap()
        .preview
        .expect("the example has a preview");
    assert_eq!(preview.up, "docker compose up -d");
    assert_eq!(preview.seed.as_deref(), Some("make seed"));
    assert_eq!(
        preview.down.as_deref(),
        Some("docker compose down -v --remove-orphans")
    );
    assert_eq!(preview.url, "http://localhost:8080");
    assert_eq!(REFERENCE.matches("    - `flow_test`: ").count(), 1);
    for text in [
        "fold's ready-to-test notice to the main agent names `up`, `seed` and `url` of main's section, and the main agent reads `down` from the file",
        "`feature`, a flag of `create_task`, `create_task_plan` and `update_task`",
        "the lead of an area whose label the task carries only puts it on, because taking it off skips the flow test",
        "`get_task` of a feature parent gives `flow_tests`, newest first, each `{result, evidence, by, at, origin, revision, current}`",
        "`record_flow_test(task, copy, origin, passed, evidence)` (the main agent only)",
        "A human instead starts a test on the task in the web app, verifies the revision shown and records the result as the same signed-in person.",
        "records the result of a flow test of a feature parent: a run of the whole user flow on the preview stack in a separate copy of main at one fixed revision (other integrations continue during the test).",
        "`evidence` describes the steps you ran and what you saw",
        "answers `task`, `result` (`passed` or `failed`) and `done`",
        "`task_not_feature_parent`, `feature_children_not_done`",
        "`since` the newest completion of its children",
        "\"#T-12 is ready to test. Every child is Done. Call create_main_copy and work only in that copy. Start the preview with `<up>`. Seed it with `<seed>`. Open it at <url>. Run the whole user flow, then call record_flow_test with its copy and origin, the result and the evidence.\"",
        "`reopen_task(task, user_words?, defect?, how_found?, evidence?, description?)`",
        "A Done code task (kind `proposal` or `no_proposal`) needs all four",
        "\"T-12 was reopened because its integrated work has a defect, and its description is corrected. It is ready again: start a task worker for it, and read its new description and Decisions with get_task.\"",
        "`details.reason` `fields_for_human_task`",
        "`task_reopen_reason_missing` (`details.part` is `defect`, `how_found` or `evidence`)",
        "`task_reopen_description_unchanged` (also for a left-out `description`)",
        "`task_reopen_decision_missing`",
        "or `completed_by_children`, the task's linked children are all Done",
        "the reopen route takes an optional JSON body with `defect`, `how_found`, `evidence` and `description`",
    ] {
        assert!(REFERENCE.contains(text), "{text}");
    }
    assert!(!REFERENCE.contains("`task_kind_mismatch` (not a human task)"));
    assert!(!REFERENCE.contains("preview stack of the newest main"));
    assert!(!REFERENCE.contains("then the steps that ran and what they showed"));
    assert!(REFERENCE.contains("A draft plan takes `feature` on a planned task, `get_task_plan` with a name shows `feature` true on each marked task of a drafting plan"));
    for (name, text) in skill_files()
        .into_iter()
        .chain([("REFERENCE.md", REFERENCE)])
    {
        assert!(
            !text.contains("then call `update_task` with `feature` true"),
            "{name}: a draft plan takes the feature mark"
        );
    }
}

/// Each new refusal of the flow test, the feature mark and the reopen has its row or reason with the step to take, and no row sends a reopen of a code task to a new task by its kind.
#[test]
fn the_errors_give_a_step_for_the_flow_test_the_feature_mark_and_the_reopen_refusals() {
    let errors = skill_text(claude_files::ERRORS_FILE);
    let row = |code: &str| {
        errors
            .lines()
            .find(|line| line.starts_with(&format!("| `{code}` |")))
            .unwrap_or_else(|| panic!("no row for {code}"))
    };
    for (code, step) in [
        (
            "task_reopen_reason_missing",
            "call `reopen_task` again with all three parts as text",
        ),
        (
            "task_reopen_description_unchanged",
            "call `get_task` to read the description, then give the whole corrected text",
        ),
        (
            "task_reopen_decision_missing",
            "add a line such as `- <date, UTC>: <decision>. By: <who>. Source: <source>. Replaces: <old value>.`",
        ),
        (
            "task_not_feature_parent",
            "Call `get_task` on the task's parent and record the flow test on the feature parent.",
        ),
        (
            "feature_children_not_done",
            "Wait until every child is Done: fold tells the main agent when the feature is ready to test.",
        ),
    ] {
        assert!(row(code).contains(step), "{code}: {step}");
    }
    for (code, text) in [
        (
            "main_agent_required",
            "records a flow test with `record_flow_test`",
        ),
        (
            "main_agent_required",
            "a lead or a worker asks a human with `send_message` and `asks_human`",
        ),
        (
            "main_agent_required",
            "Only the main agent or a human takes the `feature` mark off a task",
        ),
        (
            "orchestrator_required",
            "`record_flow_test` and for a change of the `feature` mark",
        ),
        (
            "task_closed",
            "With `completed_by_children` from `reopen_task`",
        ),
        (
            "invalid_request",
            "With `fields_for_human_task` from `reopen_task`",
        ),
        (
            "invalid_request",
            "With `evidence_empty` or `evidence_too_long` from `record_flow_test`",
        ),
        ("task_reopen_reason_missing", "`details.part`"),
    ] {
        assert!(row(code).contains(text), "{code}: {text}");
    }
    assert!(!row("task_kind_mismatch").contains("reopen_task"));
    assert!(!row("main_agent_required").contains("reopens a human task with `reopen_task`. A lead or a short-lived worker asks the main agent."));
}

/// The reference describes the two tools of the copy of main as the daemon gives them: who calls them, the result, the content, the place, the cleanup and every refusal, and each refusal has its step in the one row of its code.
#[test]
fn the_reference_and_the_errors_describe_the_copy_of_main() {
    let index = REFERENCE
        .lines()
        .find(|line| line.starts_with("- Repository and workspaces: "))
        .expect("the workspaces line of the tools index");
    assert!(
        index.contains("`create_main_copy`, `remove_main_copy` (the copy of main for a flow test: see `record_flow_test` under Tasks)"),
        "{index}"
    );
    for text in [
        "  - `create_main_copy()` (the main agent only) makes the copy of main for a flow test: the tracked files of main's head at that moment, and a real copy of each shared path (see `share_paths`) as the project folder holds it then.",
        "A shared path is left out when it is missing, is a symbolic link or lies below one, when its place in the copy lies below a link or a file, or when a tracked file is at its place. A link inside a copied folder stays a link.",
        "It answers `copy`, the name `<revision>-<n>` such as `r812-1`, `origin`, the opaque reference to that capture, `path`, the absolute folder of the copy, `revision`, and `holds`",
        "\"no shared path of the project, and no other ignored file of the project, such as installed dependencies\"",
        "\"a copy of the shared paths .env, design; no other ignored file of the project, such as installed dependencies\"",
        "The folder is `<daemon data folder>/main-copies/<project slug>/<copy>`, mode 0700, outside the project folder",
        "The copy holds no `.fold` folder and no other ignored file, such as installed dependencies, so the `[preview]` `up` command installs them.",
        "It is not a workspace: a later integration, sync, restore or gc never changes it.",
        "Even after cleanup or restart the origin remains and the name is never reused.",
        "fold's hook does not confine the main agent's shell, so fold refuses no command in the copy; Claude Code can ask for permission for a command outside the session's folder, depending on its permission mode.",
        "  - `remove_main_copy(copy)` (the main agent only) removes the copy that `copy` names, a name and never a path, and answers `copy` and `removed` true. Run the `[preview]` `down` command in the copy first, so that no container holds its files.",
        "at each `create_main_copy`, when the daemon opens the project and in its daily collection, it removes the copies older than 24 hours, the copies whose time file is missing or cannot be read, and what a stopped create left, and a failed cleanup never fails the create.",
        "Before it removes such a copy, fold runs the `[preview]` `down` command in it once, as no agent, with the copy's name as `FOLD_WORKSPACE`: the command comes from the `fold-checks.toml` of the copy's revision as main recorded it, never from the copy's files",
        "fold stores the commands and runs only `down`, in a copy of main before it removes the copy by itself",
        "A stack that publishes a port publishes it on the loopback address only, such as `127.0.0.1:5432:5432`",
        "  - Refusals of both: `orchestrator_required` (a session without a role: ask the main agent), `main_agent_required` (a human, a lead, the review lead or fold itself: ask the main agent; a task worker or a reviewer calls `send_message` to ask its area lead, or the review lead, to pass the request to the main agent)",
        "`workspace_io`: with `details.path`, a relative shared path that fold could not read, and no copy is left; without it, another file error, and the result gives no copy.",
        "`workspace_io`: with `details.path`, the absolute path that fold could not remove, in the copy or beside it, so run the `down` command in the copy, then call `remove_main_copy` again; without it, fold removed the copy but could not flush its folder.",
        "When the project leaves fold, the daemon removes its folder of copies; `fld doctor` without a running daemon takes a project whose `.fold` folder is gone out of fold but leaves its copies of main.",
        "`internal_error` (the daemon keeps no copies for the project: restart it with `fld serve`)",
        "`create_main_copy` also gives `revision_not_found` (main has no revision: run `fld init`)",
        "`remove_main_copy` also gives `invalid_id` with `details.field` `copy`",
        "`workspace_not_found` with `details.copy` (no such copy: call `create_main_copy` for a new one)",
    ] {
        assert_eq!(REFERENCE.matches(text).count(), 1, "{text}");
    }
    let errors = skill_text(claude_files::ERRORS_FILE);
    let row = |code: &str| {
        let rows: Vec<&str> = errors
            .lines()
            .filter(|line| line.starts_with(&format!("| `{code}` |")))
            .collect();
        assert_eq!(rows.len(), 1, "{code} has one row");
        rows[0]
    };
    for (code, step) in [
        (
            "orchestrator_required",
            "It also gets it from `create_main_copy` and `remove_main_copy`: ask the main agent, which makes and removes the copies of main.",
        ),
        (
            "main_agent_required",
            "Only the main agent makes and removes a copy of main with `create_main_copy` and `remove_main_copy`, and a human gets this refusal too",
        ),
        (
            "main_agent_required",
            "a task worker or a reviewer calls `send_message` to ask its area lead, or the review lead, to pass the request to the main agent; a human, a lead or the review lead asks the main agent.",
        ),
        (
            "invalid_id",
            "From `remove_main_copy` with `details.field` `copy`, pass the copy name that `create_main_copy` gave, such as `r812-1`, never a path.",
        ),
        (
            "workspace_not_found",
            "From `remove_main_copy` with `details.copy`, there is no such copy, such as after the cleanup of the copies older than 24 hours: call `create_main_copy` for a new copy.",
        ),
        (
            "workspace_io",
            "From `create_main_copy` with a relative `details.path`, fold could not read that shared path of the project folder and no copy is left: make it readable for the daemon's user, or ask the user to stop sharing it, then call `create_main_copy` again.",
        ),
        (
            "workspace_io",
            "From `create_main_copy` without `details.path`, another file error stopped the create and the result gives no copy: call `create_main_copy` again; the cleanup removes what the create left.",
        ),
        (
            "workspace_io",
            "From `remove_main_copy` with `details.path`, the absolute path that fold could not remove, in the copy or beside it, such as files that a container owns: run the `[preview]` `down` command of `fold-checks.toml` in the copy, then call `remove_main_copy` again.",
        ),
        (
            "workspace_io",
            "From `remove_main_copy` without `details.path`, fold removed the copy but could not flush its folder: a second call gives `workspace_not_found`.",
        ),
        (
            "revision_not_found",
            "From `create_main_copy`, main has no revision: a human runs `fld init` to make the first revision.",
        ),
        (
            "internal_error",
            "From `create_main_copy` or `remove_main_copy`, the daemon keeps no copies of main for the project: the hint says to restart the daemon with `fld serve`, then call `create_main_copy` again.",
        ),
    ] {
        assert!(row(code).contains(step), "{code}: {step}");
    }
}

/// The Stop hook asks for no hand-off note: the next main session reads what happened after the note from the since-the-note file, and `write_handoff` tells the interactive main to go on with its work.
#[test]
fn the_texts_describe_the_since_the_note_file_and_no_stop_hook_ask() {
    let docs = user_docs();
    let texts = skill_files().into_iter().chain([
        ("REFERENCE.md", REFERENCE),
        ("README.md and docs/", docs.as_str()),
    ]);
    for (name, text) in texts {
        for old in [
            "Update your hand-off with write_handoff",
            "at the end of a turn that changed the plan",
            "**At the end of a turn.**",
            "owes a new hand-off note",
        ] {
            assert!(!text.contains(old), "{name} says `{old}`");
        }
    }
    let next = fold_daemon::mcp::agents::MAIN_NOTE_NEXT;
    assert!(REFERENCE.contains(&format!("`next` is: \"{next}\"")));
    let reading = role_reading(Role::Main);
    for rule in [
        "fold asks for a note only when your context is large and before a takeover; the Stop hook never asks for one",
        "`next`: go on with your work; the next main session shows the note at its start, and fold does not restart this session. Only when fold asked for the note because your context is large, ask the user once to run `/clear`, and do not repeat the ask.",
        "the session start writes `.fold/main-since-note.md` with mode 0600",
        "\"fold: after this note, <n> fold changes and <m> messages of the user in session <id>. Read .fold/main-since-note.md before you act.\"",
        "a resume or a compaction under the same session id gets neither",
        "The Stop hook continues your turn once when messages from others are unread. It ignores a message that you sent to yourself and, for the main agent, a message marked `no_reply`, which waits in its digest. It never asks for a hand-off note.",
    ] {
        assert!(reading.contains(rule), "{rule}");
    }
    for rule in [
        "\"end your turn; fold starts you again with a fresh context that reads this note\"",
        "writes `.fold/main-since-note.md` with mode 0600, never through a symbolic link at that path",
        "the last 32 MiB of that session's transcript",
        "the Stop hook continues a turn only for unread messages from others and never asks for a note",
    ] {
        assert!(REFERENCE.contains(rule), "{rule}");
    }
    assert!(docs.contains("A new main session also gets `.fold/main-since-note.md`"));
}

/// Each role keeps the lines that tell it when to go on and when to stop, and how to recover a write or a message whose delivery it cannot be sure of: the prompt of the worker roles and the main agent's skill.
#[test]
fn each_role_keeps_its_lines_on_going_on_stopping_and_recovering() {
    let kept: [(&str, &str, &[&str]); 5] = [
        (
            "task worker prompt",
            Role::TaskWorker.prompt(),
            &[
                "Choose the method within the assigned scope, and continue through verification and correction.",
                "When your approach fails, try another approach that the task allows.",
                "Stop for a human's authority or a real dependency, not for routine local verification.",
                "After an interrupted or uncertain write, read its result from fold before retrying",
            ],
        ),
        (
            "reviewer prompt",
            Role::Reviewer.prompt(),
            &[
                "Check the approved behaviour against the submitted version and its evidence.",
                "Each finding names a reproducible defect or a concrete code path; the author's agreement with your reading does not prove the code correct.",
            ],
        ),
        (
            "area lead prompt",
            Role::AreaLead.prompt(),
            &[
                "While such a decision is pending, start no work that depends on it, and end your turn once no other work of your area can go on.",
            ],
        ),
        (
            "main skill",
            role_skill(Role::Main),
            &[
                "Work toward the approved outcome. Plan the next independently verifiable milestone. Adapt implementation inside the recorded delegation. Present a versioned amendment before changing an approved boundary. Report which criteria have current evidence and what still waits.",
            ],
        ),
        (
            "shared skill rules",
            SHARED,
            &[
                "A message whose notice your turn may not have read, because a restart or a usage limit ended that turn, stays unread in `get_inbox`, so you can meet it twice: check its thread before you act on it again.",
            ],
        ),
    ];
    for (place, text, lines) in kept {
        for line in lines {
            assert!(text.contains(line), "the {place} lost: {line}");
        }
    }
}
