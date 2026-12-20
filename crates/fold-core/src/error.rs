use std::fmt;

/// Every error code exists once, here. A shipped code never changes; a new code adds a constant and a line to `tests/error_codes.golden`. A new code names its subject first and the fault after, such as `task_not_found`, `worker_limit_reached` or `review_claim_required`; malformed input keeps the `invalid_<subject>` form of `invalid_id` and `invalid_task_title`. The shipped exceptions, such as `tree_invalid` and `not_claimed`, keep their names.
macro_rules! define_codes {
    ($($name:ident = $value:literal),+ $(,)?) => {
        pub mod codes {
            $(pub const $name: &str = $value;)+
            pub const ALL: &[&str] = &[$($name),+];
        }
    };
}

define_codes! {
    INVALID_ID = "invalid_id",
    INVALID_TIMESTAMP = "invalid_timestamp",
    AGENT_NOT_REGISTERED = "agent_not_registered",
    DEPENDENCY_CYCLE = "dependency_cycle",
    ALREADY_CLAIMED = "already_claimed",
    INVALID_HASH = "invalid_hash",
    TREE_INVALID = "tree_invalid",
    REVISION_INVALID = "revision_invalid",
    OBJECT_MISSING = "object_missing",
    OBJECT_CORRUPT = "object_corrupt",
    OBJECT_IO = "object_io",
    SCHEMA_TOO_NEW = "schema_too_new",
    INVALID_PATH = "invalid_path",
    TARGET_NOT_EMPTY = "target_not_empty",
    WORKSPACE_IO = "workspace_io",
    NOT_FOUND = "not_found",
    PROJECT_NOT_FOUND = "project_not_found",
    INVALID_REQUEST = "invalid_request",
    PROJECT_UNAVAILABLE = "project_unavailable",
    INTERNAL_ERROR = "internal_error",
    RUNTIME_DIR_MISSING = "runtime_dir_missing",
    DAEMON_ALREADY_RUNNING = "daemon_already_running",
    AUTH_REQUIRED = "auth_required",
    // Nothing raises it: the socket server takes its handshake handler at bind. It stays so that no other error reuses a shipped code.
    HANDSHAKE_UNAVAILABLE = "handshake_unavailable",
    INVALID_NAME = "invalid_name",
    HUMAN_REQUIRED = "human_required",
    AGENT_ALREADY_BOUND = "agent_already_bound",
    WORKER_NOT_FOUND = "worker_not_found",
    REVISION_NOT_FOUND = "revision_not_found",
    HEAD_MOVED = "head_moved",
    INVALID_TASK_TITLE = "invalid_task_title",
    INVALID_LABEL_NAME = "invalid_label_name",
    INVALID_LABEL_COLOR = "invalid_label_color",
    INVALID_TASK_STATUS = "invalid_task_status",
    TASK_NOT_FOUND = "task_not_found",
    TASK_CLOSED = "task_closed",
    LABEL_NOT_FOUND = "label_not_found",
    LABEL_EXISTS = "label_exists",
    DEPENDENCY_EXISTS = "dependency_exists",
    DEPENDENCY_NOT_FOUND = "dependency_not_found",
    UNRECORDED_CHANGES = "unrecorded_changes",
    PROJECT_EXISTS = "project_exists",
    INVALID_HOST_PATHS = "invalid_host_paths",
    INVALID_CONFIG = "invalid_config",
    // Nothing raises it: a sync at the head it already has reports `already_current` in its outcome and succeeds. It stays so that no other error reuses a shipped code.
    ALREADY_CURRENT = "already_current",
    WORKSPACE_CHANGED_DURING_SYNC = "workspace_changed_during_sync",
    PROTOCOL_VERSION_UNSUPPORTED = "protocol_version_unsupported",
    INVALID_HANDSHAKE = "invalid_handshake",
    NOT_CLAIM_HOLDER = "not_claim_holder",
    CLAIM_NOT_FOUND = "claim_not_found",
    WEB_NOT_BUILT = "web_not_built",
    DATABASE_LOCKED = "database_locked",
    GIT_NOT_FOUND = "git_not_found",
    GIT_FAILED = "git_failed",
    EXPORT_DIVERGED = "export_diverged",
    GIT_SYNC_MAP_INVALID = "git_sync_map_invalid",
    DOCTOR_CHECKS_FAILED = "doctor_checks_failed",
    SERVICE_INSTALL_FAILED = "service_install_failed",
    INVALID_CHECKLIST_NAME = "invalid_checklist_name",
    INVALID_STEP_TEXT = "invalid_step_text",
    CHECKLIST_ITEM_NOT_FOUND = "checklist_item_not_found",
    INVALID_EVENT_FILTER = "invalid_event_filter",
    GC_IN_PROGRESS = "gc_in_progress",
    HUMAN_NAME_REQUIRED = "human_name_required",
    AGENT_NOT_FOUND = "agent_not_found",
    ACTOR_CANNOT_CLAIM = "actor_cannot_claim",
    WORKSPACE_EXISTS = "workspace_exists",
    WORKSPACE_NOT_FOUND = "workspace_not_found",
    WORKSPACE_NOT_ACTIVE = "workspace_not_active",
    NOT_WORKSPACE_OWNER = "not_workspace_owner",
    INVALID_STATE_REF = "invalid_state_ref",
    PATH_NOT_IN_COMPARISON = "path_not_in_comparison",
    // Only a fired failpoint of the `failpoints` test feature returns it; a release build never does.
    FAILPOINT = "failpoint",
    MESSAGE_NOT_FOUND = "message_not_found",
    RECIPIENT_NOT_FOUND = "recipient_not_found",
    UNKNOWN_HUMAN = "unknown_human",
    PROPOSAL_NOT_FOUND = "proposal_not_found",
    INVALID_TOKEN = "invalid_token",
    HOST_NOT_ALLOWED = "host_not_allowed",
    REMOTE_NOT_SET = "remote_not_set",
    REMOTE_AHEAD = "remote_ahead",
    UNRESOLVED_CONFLICTS = "unresolved_conflicts",
    CHECKPOINT_NOT_FOUND = "checkpoint_not_found",
    WORKSPACE_WRITE_UNFINISHED = "workspace_write_unfinished",
    TOKEN_NOT_FOUND = "token_not_found",
    PROPOSAL_EXISTS = "proposal_exists",
    PROPOSAL_NOT_OPEN = "proposal_not_open",
    NOT_PROPOSAL_AUTHOR = "not_proposal_author",
    VERSION_UNCHANGED = "version_unchanged",
    CLAIM_NOT_STALE = "claim_not_stale",
    NOT_CLAIMED = "not_claimed",
    ALREADY_HOLDER = "already_holder",
    AUTHOR_CANNOT_REVIEW = "author_cannot_review",
    INTEGRATOR_REQUIRED = "integrator_required",
    UNKNOWN_COMMENT_PATH = "unknown_comment_path",
    INVALID_COMMENT_RANGE = "invalid_comment_range",
    EMPTY_REVIEW = "empty_review",
    REVIEW_CLAIM_REQUIRED = "review_claim_required",
    CHECKOUT_FAILED = "checkout_failed",
    INVALID_LAST_EVENT_ID = "invalid_last_event_id",
    INVALID_PUSH_TARGET = "invalid_push_target",
    HUMAN_REVIEW_ALREADY_SET = "human_review_already_set",
    STALE_VERSION = "stale_version",
    AUTHOR_CANNOT_INTEGRATE = "author_cannot_integrate",
    CHANGES_REQUESTED = "changes_requested",
    NOT_APPROVED = "not_approved",
    HUMAN_APPROVAL_MISSING = "human_approval_missing",
    PREREQUISITES_NOT_DONE = "prerequisites_not_done",
    INTEGRATION_FAILED = "integration_failed",
    DAEMON_UNREACHABLE = "daemon_unreachable",
    INTEGRATION_CONFLICTED = "integration_conflicted",
    SEED_EXISTS = "seed_exists",
    PROJECT_INCOMPLETE = "project_incomplete",
    REQUEST_NOT_FOUND = "request_not_found",
    REQUEST_NOT_OPEN = "request_not_open",
    REQUESTER_REQUIRED = "requester_required",
    DRAFTER_REQUIRED = "drafter_required",
    ORCHESTRATOR_REQUIRED = "orchestrator_required",
    INVALID_DRAFT = "invalid_draft",
    REVIEW_BATCH_NOT_FOUND = "review_batch_not_found",
    REVIEW_BATCH_NOT_OPEN = "review_batch_not_open",
    ALREADY_IN_BATCH = "already_in_batch",
    NOT_BATCH_MEMBER = "not_batch_member",
    BATCH_CONFLICT = "batch_conflict",
    UNATTRIBUTED_LINES = "unattributed_lines",
    AREA_NOT_FOUND = "area_not_found",
    AREA_EXISTS = "area_exists",
    AREA_HAS_LEAD = "area_has_lead",
    MAIN_AGENT_REQUIRED = "main_agent_required",
    WORKER_START_DENIED = "worker_start_denied",
    WORKER_STOP_DENIED = "worker_stop_denied",
    TASK_OUTSIDE_AREA = "task_outside_area",
    TASK_MODELS_DIFFER = "task_models_differ",
    WORKER_LIMIT_REACHED = "worker_limit_reached",
    WORKER_EXISTS = "worker_exists",
    WORKER_PROCESS_NOT_FOUND = "worker_process_not_found",
    MAIN_TAG_DENIED = "main_tag_denied",
    HANDOFF_DENIED = "handoff_denied",
    PERMISSION_QUESTION_NOT_FOUND = "permission_question_not_found",
    PERMISSION_QUESTION_CLOSED = "permission_question_closed",
    WORKER_PEER_REFUSED = "worker_peer_refused",
    MAIN_SESSION_PEER_REFUSED = "main_session_peer_refused",
    CLIENT_HEADER_REQUIRED = "client_header_required",
    INVALID_TASK_KIND = "invalid_task_kind",
    TASK_KIND_DENIED = "task_kind_denied",
    TASK_KIND_MISMATCH = "task_kind_mismatch",
    TASK_ALREADY_REPORTED = "task_already_reported",
    TASK_NOT_REPORTED = "task_not_reported",
    TASK_CHECK_DENIED = "task_check_denied",
    AGENT_APPROVAL_REQUIRED = "agent_approval_required",
    PROJECT_PAUSED = "project_paused",
    INVALID_HOLD_REASON = "invalid_hold_reason",
    TASK_ON_HOLD = "task_on_hold",
    TASK_NEEDS_HUMAN = "task_needs_human",
    TASK_HOLD_DENIED = "task_hold_denied",
    CHECKLIST_DENIED = "checklist_denied",
    CHECKLIST_AMBIGUOUS = "checklist_ambiguous",
    HUMAN_EDIT_DENIED = "human_edit_denied",
    WORKER_BUSY = "worker_busy",
    FILE_NOT_EDITABLE = "file_not_editable",
    CHECKS_FILE_INVALID = "checks_file_invalid",
    CHECKS_RUNNING = "checks_running",
    CHECK_RUN_NOT_FOUND = "check_run_not_found",
    CHECK_CANCEL_DENIED = "check_cancel_denied",
    CHECK_RUN_ENDED = "check_run_ended",
    WORKER_CLAIM_DENIED = "worker_claim_denied",
    MAIN_AREA = "main_area",
    AGENT_SESSION_NOT_FOUND = "agent_session_not_found",
    TRANSCRIPT_NOT_FOUND = "transcript_not_found",
    ASK_NOT_OPEN = "ask_not_open",
    ASK_CLOSE_DENIED = "ask_close_denied",
    ASK_REOPEN_DENIED = "ask_reopen_denied",
    ASK_STILL_OPEN = "ask_still_open",
    PROJECT_WORKERS_RUNNING = "project_workers_running",
    RECIPIENT_NOT_READER = "recipient_not_reader",
    REVIEW_LEAD_DELEGATES = "review_lead_delegates",
    REVIEW_PLAN_NOT_FOUND = "review_plan_not_found",
    REVIEW_PLAN_NOT_OPEN = "review_plan_not_open",
    REVIEW_PLAN_TOO_LARGE = "review_plan_too_large",
    REVIEW_PLAN_DENIED = "review_plan_denied",
    TASK_NOT_AWAITABLE = "task_not_awaitable",
    PROPOSAL_NOT_PLANNABLE = "proposal_not_plannable",
    ALREADY_IN_PLAN = "already_in_plan",
    MAIN_SUPERVISED = "main_supervised",
    MAIN_INTERACTIVE = "main_interactive",
    MAIN_NOT_SUPERVISED = "main_not_supervised",
    INVALID_SIGN_IN_LINK = "invalid_sign_in_link",
    UPDATE_CHECKS_RUNNING = "update_checks_running",
    PATH_NOT_TRACKED = "path_not_tracked",
    NOTIFY_TARGET_NOT_FOUND = "notify_target_not_found",
    INVALID_NOTIFY_TARGET = "invalid_notify_target",
    NOTIFY_SEND_FAILED = "notify_send_failed",
    NOTIFY_SETTINGS_IO = "notify_settings_io",
    PLAINTEXT_NOTIFY_TARGET = "plaintext_notify_target",
    NOTIFY_SEND_NOT_FOUND = "notify_send_not_found",
    NOTIFY_TARGET_INACTIVE = "notify_target_inactive",
    INVALID_INTENT = "invalid_intent",
    RECORD_NEEDS_CONFIRMATION = "record_needs_confirmation",
    AGENT_CHANGE_NOT_FOUND = "agent_change_not_found",
    INVALID_ACCOUNT_NAME = "invalid_account_name",
    INVALID_ACCOUNT_TOKEN = "invalid_account_token",
    ACCOUNT_NOT_FOUND = "account_not_found",
    ACCOUNT_IN_USE = "account_in_use",
    ACCOUNTS_IO = "accounts_io",
    ACCOUNT_EXISTS = "account_exists",
    ACCOUNT_RESERVED = "account_reserved",
    ACCOUNT_TOKEN_REJECTED = "account_token_rejected",
    ACCOUNT_RUNTIME_MISMATCH = "account_runtime_mismatch",
    ACCOUNT_DISABLED = "account_disabled",
    ACCOUNT_DRAINING = "account_draining",
    ACCOUNT_IDENTITY_CHANGED = "account_identity_changed",
    PAID_CHECK_UNCONFIRMED = "paid_check_unconfirmed",
    OMP_MODEL_NOT_LISTED = "omp_model_not_listed",
    OMP_ROUTE_CHANGED = "omp_route_changed",
    DIRECTORY_OTHER_FILESYSTEM = "directory_other_filesystem",
    DATABASE_REPLACED = "database_replaced",
    DAEMON_RESTARTING = "daemon_restarting",
    MAIN_SESSION_TAKEN_OVER = "main_session_taken_over",
    INVALID_PERMISSION_RULE = "invalid_permission_rule",
    GIT_KEY_REFUSED = "git_key_refused",
    GIT_HOST_KEY_UNKNOWN = "git_host_key_unknown",
    GIT_REPOSITORY_NOT_FOUND = "git_repository_not_found",
    GIT_NETWORK_UNREACHABLE = "git_network_unreachable",
    PROJECT_NOT_SHARED = "project_not_shared",
    SHARED_COMMAND_REFUSED = "shared_command_refused",
    PROJECT_OWNED_BY_OTHER_USER = "project_owned_by_other_user",
    SETUP_PREFLIGHT_FAILED = "setup_preflight_failed",
    SETUP_PREFLIGHT_RUNNING = "setup_preflight_running",
    SETUP_PREFLIGHT_PENDING = "setup_preflight_pending",
    INTEGRATION_RUNNING = "integration_running",
    LINKED_HUMAN_REFUSED = "linked_human_refused",
    USER_WORDS_REQUIRED = "user_words_required",
    TASK_NOT_DONE = "task_not_done",
    PATH_NOT_SHARED = "path_not_shared",
    TASK_REOPEN_REASON_MISSING = "task_reopen_reason_missing",
    TASK_REOPEN_DESCRIPTION_UNCHANGED = "task_reopen_description_unchanged",
    TASK_REOPEN_DECISION_MISSING = "task_reopen_decision_missing",
    TASK_NOT_FEATURE_PARENT = "task_not_feature_parent",
    FEATURE_CHILDREN_NOT_DONE = "feature_children_not_done",
    WORKSPACE_SETUP_FAILED = "workspace_setup_failed",
    WORKSPACE_SETUP_TIMED_OUT = "workspace_setup_timed_out",
    WORKSPACE_CLEANUP_FAILED = "workspace_cleanup_failed",
    WORKSPACE_CLEANUP_TIMED_OUT = "workspace_cleanup_timed_out",
    GOAL_VERSION_STALE = "goal_version_stale",
    GOAL_REQUEST_CONFLICT = "goal_request_conflict",
    GOAL_NOT_PENDING = "goal_not_pending",
    GOAL_NOT_APPROVED = "goal_not_approved",
    MILESTONE_BLOCKED = "milestone_blocked",
    PLAN_VERSION_STALE = "plan_version_stale",
    PLAN_REQUEST_CONFLICT = "plan_request_conflict",
    PLAN_DECISION_CONFLICT = "plan_decision_conflict",
    PLAN_APPROVAL_REQUIRED = "plan_approval_required",
    FLOW_ORIGIN_INVALID = "flow_origin_invalid",
    FLOW_ORIGIN_STALE = "flow_origin_stale",
    FLOW_ORIGIN_CONFLICT = "flow_origin_conflict",
    GOAL_EVIDENCE_INVALID = "goal_evidence_invalid",
    GOAL_EVIDENCE_STALE = "goal_evidence_stale",
    GOAL_EVIDENCE_BLOCKED = "goal_evidence_blocked",
    MAIN_MESSAGE_CONFLICT = "main_message_conflict",
    MAIN_UNAVAILABLE = "main_unavailable",
    CHECKS_REPEATED_FAILURE = "checks_repeated_failure",
    DELEGATION_EXCEEDED = "delegation_exceeded",
    DELEGATION_INACTIVE = "delegation_inactive",
    RETRY_LIMIT_REACHED = "retry_limit_reached",
    AMENDMENT_TARGET_STARTED = "amendment_target_started",
    ADOPTION_CONFLICT = "adoption_conflict",
    OMP_EFFORT_NOT_LISTED = "omp_effort_not_listed",
    EXPERIMENT_NOT_FOUND = "experiment_not_found",
    EXPERIMENT_RUNNING = "experiment_running",
    EXPERIMENT_DECIDED = "experiment_decided",
    KNOWLEDGE_CLOSED = "knowledge_closed",
    KNOWLEDGE_OFF = "knowledge_off",
    GOAL_PAUSED = "goal_paused",
    GOAL_CANCELLED = "goal_cancelled",
}

/// The error every transport reports. The message and details name ids, never content.
#[derive(Debug, Clone, PartialEq)]
pub struct FoldError {
    code: &'static str,
    message: String,
    hint: Option<String>,
    /// Boxed because the order-preserving map would make every `Result<_, FoldError>` large.
    details: Option<Box<serde_json::Map<String, serde_json::Value>>>,
}

impl FoldError {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            hint: None,
            details: None,
        }
    }

    #[must_use]
    pub fn with_hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = Some(hint.into());
        self
    }

    /// Details are named fields, so every transport sends them as one JSON object.
    #[must_use]
    pub fn with_details(
        mut self,
        details: impl IntoIterator<Item = (&'static str, serde_json::Value)>,
    ) -> Self {
        self.details = Some(Box::new(
            details
                .into_iter()
                .map(|(name, value)| (name.to_owned(), value))
                .collect(),
        ));
        self
    }

    /// Adds one named field and keeps the details already set.
    #[must_use]
    pub fn with_detail(mut self, name: &'static str, value: serde_json::Value) -> Self {
        self.details
            .get_or_insert_with(Default::default)
            .insert(name.to_owned(), value);
        self
    }

    pub fn code(&self) -> &'static str {
        self.code
    }

    pub fn message(&self) -> &str {
        &self.message
    }

    pub fn hint(&self) -> Option<&str> {
        self.hint.as_deref()
    }

    pub fn details(&self) -> Option<&serde_json::Map<String, serde_json::Value>> {
        self.details.as_deref()
    }
}

impl fmt::Display for FoldError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for FoldError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builders_set_every_field() {
        let error = FoldError::new(codes::ALREADY_CLAIMED, "T-1 is claimed")
            .with_hint("call task_list")
            .with_details([("task", serde_json::json!("T-1"))]);
        assert_eq!(error.code(), "already_claimed");
        assert_eq!(error.message(), "T-1 is claimed");
        assert_eq!(error.to_string(), "T-1 is claimed");
        assert_eq!(error.hint(), Some("call task_list"));
        assert_eq!(
            error.details().cloned().map(serde_json::Value::Object),
            Some(serde_json::json!({"task": "T-1"}))
        );
        let bare = FoldError::new(codes::DEPENDENCY_CYCLE, "cycle");
        assert_eq!(bare.hint(), None);
        assert_eq!(bare.details(), None);
        let added = bare.with_detail("key", serde_json::json!("a"));
        assert_eq!(added.details().unwrap()["key"], "a");
        let kept = error.with_detail("key", serde_json::json!("b"));
        assert_eq!(
            kept.details().cloned().map(serde_json::Value::Object),
            Some(serde_json::json!({"task": "T-1", "key": "b"}))
        );
    }
}
