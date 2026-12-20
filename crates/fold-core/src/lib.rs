pub mod actor;
pub mod agents;
pub mod clock;
pub mod config;
pub mod error;
pub mod events;
pub mod git_failure;
pub mod ids;
pub mod layout;
pub mod messages;
pub mod policy;
pub mod projects;
pub mod reviews;
pub mod tasks;
pub mod text;
pub mod time;
pub mod workspaces;

// Every domain submodule is also reachable at the crate root, so callers outside the crate name it without its domain.
pub use agents::{
    accounts, assignment, carry, context_size, cost, effort, experiments, presence, profiles, push,
    recovery, roles, session_files, start_queue, tool_schemas, transcript, turn_errors, turn_waits,
    worker_folders,
};
pub use tasks::{claims, container, dag, goals, readiness, requests, status};
pub use workspaces::{
    agent_changes, checkpoint_policy, folder, merge, object, removal, revision, stall, tree,
};

pub use actor::{Actor, AgentActor};
pub use agents::presence::{ACTIVE_WINDOW_MS, Presence, SessionFact, presence_of};
pub use agents::roles::{
    CacheTtl, Role, WorkerState, main_prompt, shared_prompt, with_shared_rules,
};
pub use agents::{AgentName, AreaName, HumanName, MAIN_AREA, MAIN_TAG, NameError, Tag, WorkerName};
pub use clock::{Clock, ManualClock};
pub use config::{
    CONFIG_TEMPLATE, GitConfig, IntegrationConfig, MainConfig, ProjectConfig, RemoteConfig,
    ReviewConfig,
};
pub use error::{FoldError, codes};
pub use events::{
    AgentEventFacts, Event, EventActor, EventError, EventFilter, EventType, LIFECYCLE, LiveEvent,
    NewEvent, concerns,
};
pub use ids::{
    ChangesetId, CheckRunId, ChecklistItemId, CheckpointId, CommentId, ExperimentId, GoalId,
    IdKind, IdParseError, IntegrationId, KnowledgeId, MessageId, MilestoneId, NotifySendId,
    NotifyTargetId, PermissionQuestionId, ProposalId, RequestId, ReviewBatchId, ReviewPlanId,
    RevisionId, TaskId, WebTokenId, WorkspaceId,
};
pub use layout::{
    HostPaths, ProjectPaths, main_workspace_path, review_batch_checkout_path, review_checkout_path,
    task_workspace_path,
};
pub use messages::{
    Address, AddressError, AddressedAs, Choice, Directory, DirectoryAgent, DirectoryArea,
    MessageBody, MessageChoices, QuestionSet, Recipient, ResolveError, Sender, SetQuestion, Target,
};
pub use policy::PolicyDenied;
pub use projects::{choose_slug, slugify};
pub use tasks::status::TaskStatus;
pub use tasks::{
    ChecklistName, DependencyOrigin, HoldMark, HoldReason, LabelColor, LabelName, StepText,
    TaskDescription, TaskKind, TaskTitle, TaskValueError, unnamed_item_checklist,
};
pub use time::{TimeError, Timestamp};
