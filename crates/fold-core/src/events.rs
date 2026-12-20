use std::collections::BTreeSet;
use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use thiserror::Error;

use crate::agents::{AgentName, HumanName, WorkerName};
use crate::ids::{MessageId, ProposalId, RevisionId, TaskId, WorkspaceId};
use crate::time::Timestamp;

/// The messages never repeat the rejected text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum EventError {
    #[error("event type is not declared")]
    UnknownType,
    #[error("event actor is not a worker name, human:<name> or fold")]
    InvalidActor,
    #[error("a live event type is never stored")]
    LiveNotStored,
    #[error("only a live event type can be sent as a live event")]
    NotLive,
    #[error("event data is not a JSON object")]
    DataNotObject,
}

macro_rules! define_event_types {
    ($($name:ident = $value:literal),+ $(,)?) => {
        /// One constant per declared event type.
        pub mod types {
            use super::EventType;
            $(pub const $name: EventType = EventType($value);)+
        }

        impl EventType {
            /// Every declared type, in declaration order.
            pub const ALL: &'static [EventType] = &[$(types::$name),+];
        }
    };
}

/// A declared event name of the form `<domain>.<verb>` in lowercase snake case. The only way to build one is a declared constant or `parse`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct EventType(&'static str);

define_event_types! {
    AGENT_REGISTERED = "agent.registered",
    WORKER_REGISTERED = "worker.registered",
    SESSION_STARTED = "session.started",
    SESSION_ENDED = "session.ended",
    AGENT_TAG_ADDED = "agent.tag_added",
    AGENT_TAG_REMOVED = "agent.tag_removed",
    TASK_CREATED = "task.created",
    TASK_UPDATED = "task.updated",
    TASK_DELETED = "task.deleted",
    TASK_ARCHIVED = "task.archived",
    TASK_COMPLETED = "task.completed",
    TASK_STATUS_CHANGED = "task.status_changed",
    TASK_BLOCKED_CHANGED = "task.blocked_changed",
    TASK_HUMAN_REVIEW_SET = "task.human_review_set",
    TASK_HUMAN_REVIEW_CLEARED = "task.human_review_cleared",
    LABEL_CREATED = "label.created",
    DEPENDENCY_ADDED = "dependency.added",
    DEPENDENCY_REMOVED = "dependency.removed",
    CHECKLIST_CREATED = "checklist.created",
    CHECKLIST_ITEM_ADDED = "checklist.item_added",
    CHECKLIST_ITEM_UPDATED = "checklist.item_updated",
    CHECKLIST_ITEM_DONE = "checklist.item_done",
    CHECKLIST_ITEM_REMOVED = "checklist.item_removed",
    CLAIM_ACQUIRED = "claim.acquired",
    CLAIM_RELEASED = "claim.released",
    CLAIM_TAKEN_OVER = "claim.taken_over",
    CLAIM_STALE = "claim.stale",
    WORKSPACE_CREATED = "workspace.created",
    WORKSPACE_ADOPTED = "workspace.adopted",
    WORKSPACE_ABANDONED = "workspace.abandoned",
    WORKSPACE_ARCHIVED = "workspace.archived",
    WORKSPACE_SYNCED = "workspace.synced",
    WORKSPACE_MISSING = "workspace.missing",
    WORKSPACE_RECOVERED = "workspace.recovered",
    WORKSPACE_WATCH_DEGRADED = "workspace.watch_degraded",
    WORKSPACE_WATCH_RESTORED = "workspace.watch_restored",
    WORKSPACE_CHANGED = "workspace.changed",
    CHECKPOINT_RECORDED = "checkpoint.recorded",
    CHECKPOINT_RESTORED = "checkpoint.restored",
    CHECKPOINT_PRUNED = "checkpoint.pruned",
    CHANGESET_RECORDED = "changeset.recorded",
    PROPOSAL_OPENED = "proposal.opened",
    PROPOSAL_VERSION_ADDED = "proposal.version_added",
    PROPOSAL_CLOSED = "proposal.closed",
    PROPOSAL_INTEGRATED = "proposal.integrated",
    REVIEW_SUBMITTED = "review.submitted",
    REVIEW_COMMENT_ADDED = "review.comment_added",
    REVIEW_BATCH_CREATED = "review.batch_created",
    REVIEW_BATCH_SUBMITTED = "review.batch_submitted",
    REVIEW_BATCH_CLOSED = "review.batch_closed",
    INTEGRATION_SUCCEEDED = "integration.succeeded",
    INTEGRATION_CONFLICTED = "integration.conflicted",
    INTEGRATION_REFUSED = "integration.refused",
    MAIN_ADVANCED = "main.advanced",
    REMOTE_PUSHED = "remote.pushed",
    REMOTE_PUSH_FAILED = "remote.push_failed",
    REMOTE_PULLED = "remote.pulled",
    REMOTE_PULL_CONFLICTED = "remote.pull_conflicted",
    MESSAGE_SENT = "message.sent",
    MESSAGE_ACKNOWLEDGED = "message.acknowledged",
    REQUEST_CREATED = "request.created",
    REQUEST_CLAIMED = "request.claimed",
    REQUEST_RELEASED = "request.released",
    REQUEST_DRAFT_SUBMITTED = "request.draft_submitted",
    REQUEST_CHANGES_REQUESTED = "request.changes_requested",
    REQUEST_APPROVED = "request.approved",
    REQUEST_CLOSED = "request.closed",
    GIT_COMMIT_FAILED = "git.commit_failed",
    GIT_OUTSIDE_COMMITS = "git.outside_commits",
    GIT_UNCOMMITTED_CHANGES = "git.uncommitted_changes",
    GIT_ATTENTION_CLEARED = "git.attention_cleared",
    GIT_COMMITTED = "git.committed",
    AGENT_PRESENCE_CHANGED = "agent.presence_changed",
    AREA_DEFINED = "area.defined",
    WORKER_STARTED = "worker.started",
    WORKER_STOPPED = "worker.stopped",
    WORKER_FAILED = "worker.failed",
    WORKER_OUTPUT = "worker.output",
    WORKER_REFRESHED = "worker.refreshed",
    WORKER_ROUTE_BOUND = "worker.route_bound",
    WORKER_RESUMED = "worker.resumed",
    WORKER_PERMISSION_ASKED = "worker.permission_asked",
    WORKER_PERMISSION_ANSWERED = "worker.permission_answered",
    WORKERS_LIMITS_CHANGED = "workers.limits_changed",
    SESSION_BIND_REFUSED = "session.bind_refused",
    AREA_UPDATED = "area.updated",
    TASK_REPORTED = "task.reported",
    TASK_SENT_BACK = "task.sent_back",
    PROPOSAL_AUTHOR_CHANGED = "proposal.author_changed",
    PROJECT_PAUSED = "project.paused",
    PROJECT_RESUMED = "project.resumed",
    TASK_HOLD_SET = "task.hold_set",
    TASK_HOLD_CLEARED = "task.hold_cleared",
    PROPOSAL_HUMAN_EDITED = "proposal.human_edited",
    PROPOSAL_REVIEW_AGAIN_REQUESTED = "proposal.review_again_requested",
    HUMAN_CHANGE_RECORDED = "human_change.recorded",
    HUMAN_CHANGE_CONFLICTED = "human_change.conflicted",
    HUMAN_CHANGE_RESOLVED = "human_change.resolved",
    GIT_SYNC_ENABLED = "git.sync_enabled",
    GIT_HEAD_MOVED = "git.head_moved",
    HUMAN_CHANGE_WITHDRAWN = "human_change.withdrawn",
    PROPOSAL_REVIEWER_FIXED = "proposal.reviewer_fixed",
    STASH_PUSHED = "stash.pushed",
    STASH_APPLIED = "stash.applied",
    STASH_CONFLICTED = "stash.conflicted",
    STASH_DROPPED = "stash.dropped",
    CHECKS_STARTED = "checks.started",
    CHECKS_FINISHED = "checks.finished",
    INTEGRATION_QUEUED = "integration.queued",
    INTEGRATION_UNQUEUED = "integration.unqueued",
    INTEGRATION_HELD = "integration.held",
    REVIEW_SCOPE_CHOSEN = "review.scope_chosen",
    WORKER_MODEL_UNREACHABLE = "worker.model_unreachable",
    MESSAGE_PUSHED = "message.pushed",
    MESSAGE_ASK_CLOSED = "message.ask_closed",
    REVIEW_PLAN_CREATED = "review.plan_created",
    REVIEW_PLAN_CHANGED = "review.plan_changed",
    REVIEW_PLAN_JOINED = "review.plan_joined",
    REVIEW_PLAN_LEFT = "review.plan_left",
    REVIEW_PLAN_WAIT_ENDED = "review.plan_wait_ended",
    REVIEW_PLAN_STARTED = "review.plan_started",
    REVIEW_PLAN_ENDED = "review.plan_ended",
    REVIEW_BATCH_INTEGRATED = "review.batch_integrated",
    REVIEW_BATCH_WAITING = "review.batch_waiting",
    REVIEW_BATCH_WAIT_ENDED = "review.batch_wait_ended",
    REVIEW_BATCH_READY = "review.batch_ready",
    NOTIFY_TARGET_CHANGED = "notify.target_changed",
    FOLDER_AGENT_CHANGED = "folder.agent_changed",
    FOLDER_AGENT_CHANGE_CLEARED = "folder.agent_change_cleared",
    SHARED_CHANGED = "shared.changed",
    SHARED_CHANGES_DISMISSED = "shared.changes_dismissed",
    SHARED_PATHS_CHANGED = "shared.paths_changed",
    SHARED_FILE_CHANGED = "shared.file_changed",
    STASH_DISCARDED = "stash.discarded",
    WORKER_STALLED = "worker.stalled",
    WORKERS_ACCOUNT_CHANGED = "workers.account_changed",
    WORKERS_ROLES_CHANGED = "workers.roles_changed",
    WORKER_WAITING = "worker.waiting",
    WORKER_WAIT_ENDED = "worker.wait_ended",
    CLAIM_NEEDS_PERSON = "claim.needs_person",
    WORKER_PARKED = "worker.parked",
    CLAIM_RENEWED = "claim.renewed",
    REQUEST_ESCALATED = "request.escalated",
    WORKER_START_QUEUED = "worker.start_queued",
    WORKER_QUEUED_START_DROPPED = "worker.queued_start_dropped",
    CHECKS_FLAKY = "checks.flaky",
    SETUP_PREFLIGHT_FINISHED = "setup.preflight_finished",
    SETUP_PREFLIGHT_OVERRIDDEN = "setup.preflight_overridden",
    CHECKS_OUTPUT = "checks.output",
    DIRECT_CHANGE_QUEUE_CHANGED = "direct_change.queue_changed",
    WORKER_QUEUE_CHANGED = "worker.queue_changed",
    NEEDS_YOU_CHANGED = "needs_you.changed",
    CHECKS_DIR_CLEANED = "checks.dir_cleaned",
    TASK_REOPENED = "task.reopened",
    PROPOSAL_REVIEW_FIX_PENDING = "proposal.review_fix_pending",
    PROPOSAL_REVIEW_FIX_DROPPED = "proposal.review_fix_dropped",
    MESSAGE_ASK_REOPENED = "message.ask_reopened",
    PROPOSAL_LANE_REFRESH_ENDED = "proposal.lane_refresh_ended",
    FLOW_TEST_RECORDED = "flow_test.recorded",
    GOAL_DRAFTED = "goal.drafted",
    GOAL_SUBMITTED = "goal.submitted",
    GOAL_DECIDED = "goal.decided",
    PLAN_STAGED = "plan.staged",
    PLAN_DECIDED = "plan.decided",
    MILESTONE_PLAN_PUBLISHED = "milestone.plan_published",
    GOAL_EVIDENCE_LINKED = "goal.evidence_linked",
    GOAL_ACHIEVED = "goal.achieved",
    GOAL_REGRESSION_REPORTED = "goal.regression_reported",
    MILESTONE_VERIFIED = "milestone.verified",
    GOAL_VERIFICATION_NEEDED = "goal.verification_needed",
    CHECKS_REPEATED_FAILURE = "checks.repeated_failure",
    WORKER_REPEATING = "worker.repeating",
    GOAL_DELEGATION_GRANTED = "goal.delegation_granted",
    GOAL_DELEGATION_REVOKED = "goal.delegation_revoked",
    EXPERIMENT_STARTED = "experiment.started",
    EXPERIMENT_DECIDED = "experiment.decided",
    WORKER_ROUTE_PLANNED = "worker.route_planned",
    TEAM_MODE_CHANGED = "team_mode.changed",
    KNOWLEDGE_RECORDED = "knowledge.recorded",
    KNOWLEDGE_DECIDED = "knowledge.decided",
    KNOWLEDGE_SWITCHED = "knowledge.switched",
    GOAL_PAUSED = "goal.paused",
    GOAL_RESUMED = "goal.resumed",
    GOAL_CANCELLED = "goal.cancelled",
    MILESTONE_TASK_TRANSFERRED = "milestone.task_transferred",
}

/// The event types by which main or a human changes the plan or a decision, which the next main session sees when they follow the newest hand-off note. `integration.succeeded` counts only with [`INTEGRATION_KIND_DIRECT`] as the `kind` of its data, so main's integration of a reviewed proposal does not count; a published plan stores as `task.created` events, and a direct change by a human stores as `human_change.recorded`.
pub const MAIN_SINCE_NOTE_TYPES: &[EventType] = &[
    types::TASK_CREATED,
    types::TASK_ARCHIVED,
    types::TASK_UPDATED,
    types::REQUEST_APPROVED,
    types::REQUEST_CLOSED,
    types::INTEGRATION_SUCCEEDED,
    types::HUMAN_CHANGE_RECORDED,
    types::TASK_HOLD_SET,
    types::TASK_HOLD_CLEARED,
    types::TASK_HUMAN_REVIEW_SET,
    types::TASK_HUMAN_REVIEW_CLEARED,
    types::AREA_DEFINED,
    types::AREA_UPDATED,
    types::TASK_REOPENED,
    types::FLOW_TEST_RECORDED,
    types::GOAL_DECIDED,
    types::PLAN_DECIDED,
    types::GOAL_DELEGATION_GRANTED,
    types::GOAL_DELEGATION_REVOKED,
    types::TEAM_MODE_CHANGED,
    types::KNOWLEDGE_DECIDED,
    types::KNOWLEDGE_SWITCHED,
    types::GOAL_PAUSED,
    types::GOAL_RESUMED,
    types::GOAL_CANCELLED,
    types::MILESTONE_TASK_TRANSFERRED,
];

/// The `kind` in the data of an `integration.succeeded` event of a direct change from the main workspace.
pub const INTEGRATION_KIND_DIRECT: &str = "direct";

/// Types that record what the machinery does, not what the work needs: sessions, workers, claims, checkpoints, workspace upkeep and acknowledgements. They never concern an agent, even on one of its tasks.
pub const LIFECYCLE: &[&str] = &[
    "session.started",
    "session.ended",
    "session.bind_refused",
    "agent.registered",
    "worker.registered",
    "worker.started",
    "worker.stopped",
    "worker.failed",
    "worker.refreshed",
    "worker.route_bound",
    "worker.route_planned",
    "worker.resumed",
    "worker.parked",
    "worker.stalled",
    "worker.repeating",
    "claim.acquired",
    "claim.renewed",
    "checkpoint.recorded",
    "checkpoint.restored",
    "checkpoint.pruned",
    "workspace.created",
    "workspace.adopted",
    "workspace.synced",
    "workspace.archived",
    "workspace.watch_degraded",
    "workspace.watch_restored",
    "checks.started",
    "changeset.recorded",
    "message.acknowledged",
    "git.committed",
];

impl EventType {
    pub fn parse(name: &str) -> Result<EventType, EventError> {
        Self::ALL
            .iter()
            .find(|declared| declared.0 == name)
            .copied()
            .ok_or(EventError::UnknownType)
    }

    pub fn as_str(self) -> &'static str {
        self.0
    }

    pub fn is_lifecycle(self) -> bool {
        LIFECYCLE.contains(&self.0)
    }

    /// `workspace.changed`, `agent.presence_changed`, `worker.output`, `message.pushed`, `checks.output`, `direct_change.queue_changed`, `worker.queue_changed` and `needs_you.changed` are the live types: they are sent on the bus and never stored.
    pub fn is_live(self) -> bool {
        self == types::WORKSPACE_CHANGED
            || self == types::AGENT_PRESENCE_CHANGED
            || self == types::WORKER_OUTPUT
            || self == types::MESSAGE_PUSHED
            || self == types::CHECKS_OUTPUT
            || self == types::DIRECT_CHANGE_QUEUE_CHANGED
            || self == types::WORKER_QUEUE_CHANGED
            || self == types::NEEDS_YOU_CHANGED
    }
}

impl fmt::Display for EventType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

impl Serialize for EventType {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.0)
    }
}

impl<'de> Deserialize<'de> for EventType {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let name = String::deserialize(deserializer)?;
        EventType::parse(&name).map_err(serde::de::Error::custom)
    }
}

const MAX_LABEL_LEN: usize = 64;

/// Who caused an event: a worker (`frontend`, `frontend/ui`, any depth a `WorkerName` allows), a human (`human:ana`) or `fold`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct EventActor(String);

impl EventActor {
    pub const FOLD: &'static str = "fold";
    /// What a human's label starts with, before the name: `human:ana`. Requesters and message addresses write humans the same way.
    pub const HUMAN_PREFIX: &'static str = "human:";

    pub fn parse(label: &str) -> Result<EventActor, EventError> {
        let valid = if label == Self::FOLD {
            true
        } else if let Some(human) = label.strip_prefix(Self::HUMAN_PREFIX) {
            Self::valid_human(human)
        } else if WorkerName::parse(label).is_ok() {
            true
        } else {
            let mut parts = label.split('/');
            let agent = parts.next().unwrap_or_default();
            let worker = parts.next();
            parts.next().is_none() && Self::valid_name(agent) && worker.is_none_or(Self::valid_name)
        };
        if valid {
            Ok(EventActor(label.to_owned()))
        } else {
            Err(EventError::InvalidActor)
        }
    }

    pub fn fold() -> EventActor {
        EventActor(Self::FOLD.to_owned())
    }

    pub fn worker(worker: &WorkerName) -> EventActor {
        EventActor(worker.as_str().to_owned())
    }

    pub fn human(name: &HumanName) -> EventActor {
        EventActor(format!("{}{name}", Self::HUMAN_PREFIX))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The agent of a worker actor, which is its first segment; `None` for a human and for `fold`.
    pub fn agent(&self) -> Option<&str> {
        if self.0 == Self::FOLD || self.is_human() {
            return None;
        }
        self.0.split('/').next()
    }

    pub fn is_human(&self) -> bool {
        self.0.starts_with(Self::HUMAN_PREFIX)
    }

    /// The name of a human actor; `None` for a worker and for `fold`.
    pub fn human_name(&self) -> Option<&str> {
        self.0.strip_prefix(Self::HUMAN_PREFIX)
    }

    fn valid_name(name: &str) -> bool {
        !name.is_empty()
            && name.len() <= MAX_LABEL_LEN
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
    }

    fn valid_human(name: &str) -> bool {
        !name.is_empty()
            && name.len() <= MAX_LABEL_LEN
            && name.trim() == name
            && !name.chars().any(char::is_control)
    }
}

impl fmt::Display for EventActor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl Serialize for EventActor {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for EventActor {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let label = String::deserialize(deserializer)?;
        EventActor::parse(&label).map_err(serde::de::Error::custom)
    }
}

/// An event before it is stored. `data` holds ids, counts and names, never content.
#[derive(Debug, Clone, PartialEq)]
pub struct NewEvent {
    pub event_type: EventType,
    pub actor: EventActor,
    pub task: Option<TaskId>,
    pub proposal: Option<ProposalId>,
    pub workspace: Option<WorkspaceId>,
    pub revision: Option<RevisionId>,
    /// Stored in its own column for the recipient rule of message events; it is not part of a stored `Event`, whose `data` names the message.
    pub message: Option<MessageId>,
    /// Why the event happened, stored in its own column so a reader that decides on it filters in SQL. `data` carries the same reason for agents and the web; it is not part of a stored `Event`.
    pub reason: Option<String>,
    pub data: serde_json::Value,
}

impl NewEvent {
    /// A live type is refused here because it is never stored.
    pub fn new(event_type: EventType, actor: EventActor) -> Result<NewEvent, EventError> {
        if event_type.is_live() {
            return Err(EventError::LiveNotStored);
        }
        Ok(NewEvent {
            event_type,
            actor,
            task: None,
            proposal: None,
            workspace: None,
            revision: None,
            message: None,
            reason: None,
            data: serde_json::Value::Object(serde_json::Map::new()),
        })
    }

    /// Takes an `Option` too, for a workspace or changeset that may belong to no task.
    #[must_use]
    pub fn task(mut self, task: impl Into<Option<TaskId>>) -> Self {
        self.task = task.into();
        self
    }

    #[must_use]
    pub fn proposal(mut self, proposal: ProposalId) -> Self {
        self.proposal = Some(proposal);
        self
    }

    #[must_use]
    pub fn workspace(mut self, workspace: WorkspaceId) -> Self {
        self.workspace = Some(workspace);
        self
    }

    #[must_use]
    pub fn revision(mut self, revision: RevisionId) -> Self {
        self.revision = Some(revision);
        self
    }

    #[must_use]
    pub fn message(mut self, message: MessageId) -> Self {
        self.message = Some(message);
        self
    }

    #[must_use]
    pub fn reason(mut self, reason: &str) -> Self {
        self.reason = Some(reason.to_owned());
        self
    }

    pub fn data(mut self, data: serde_json::Value) -> Result<Self, EventError> {
        if !data.is_object() {
            return Err(EventError::DataNotObject);
        }
        self.data = data;
        Ok(self)
    }
}

/// A stored event. The reference fields are public ids; `seq` is the per-project sequence number that is never reused.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Event {
    pub seq: u64,
    #[serde(rename = "type")]
    pub event_type: EventType,
    pub actor: EventActor,
    pub task: Option<TaskId>,
    pub proposal: Option<ProposalId>,
    pub workspace: Option<WorkspaceId>,
    pub revision: Option<RevisionId>,
    pub data: serde_json::Value,
    pub created_at: Timestamp,
}

/// A working-change, presence or worker-output notice. It has no `seq` because it is never stored.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LiveEvent {
    #[serde(rename = "type")]
    pub event_type: EventType,
    pub workspace: Option<WorkspaceId>,
    pub data: serde_json::Value,
}

impl LiveEvent {
    pub fn new(
        event_type: EventType,
        workspace: Option<WorkspaceId>,
        data: serde_json::Value,
    ) -> Result<LiveEvent, EventError> {
        if !event_type.is_live() {
            return Err(EventError::NotLive);
        }
        if !data.is_object() {
            return Err(EventError::DataNotObject);
        }
        Ok(LiveEvent {
            event_type,
            workspace,
            data,
        })
    }
}

/// Selects stored events. An empty `types` matches every type; `task` and `proposal` match only events that carry that id.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EventFilter {
    pub types: Vec<EventType>,
    pub task: Option<TaskId>,
    pub proposal: Option<ProposalId>,
}

impl EventFilter {
    pub fn matches(&self, event: &Event) -> bool {
        (self.types.is_empty() || self.types.contains(&event.event_type))
            && self.task.is_none_or(|task| event.task == Some(task))
            && self
                .proposal
                .is_none_or(|proposal| event.proposal == Some(proposal))
    }
}

/// What decides whether an event concerns one agent. It is loaded once per call from the claims, dependencies and proposals of the agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentEventFacts {
    pub agent: AgentName,
    /// Tasks a worker of the agent holds an unreleased implementation claim on.
    pub claimed: BTreeSet<TaskId>,
    /// Tasks that a claimed task needs directly.
    pub prerequisites: BTreeSet<TaskId>,
    /// Proposals a worker of the agent authored.
    pub authored: BTreeSet<ProposalId>,
    /// Proposals a worker of the agent holds the unreleased review claim on.
    pub reviewing: BTreeSet<ProposalId>,
}

impl AgentEventFacts {
    pub fn new(agent: AgentName) -> Self {
        Self {
            agent,
            claimed: BTreeSet::new(),
            prerequisites: BTreeSet::new(),
            authored: BTreeSet::new(),
            reviewing: BTreeSet::new(),
        }
    }
}

/// An event concerns an agent when it touches a task the agent works on or needs, a proposal it wrote or reviews, or moves main. What the agent's own workers did is never news to it, and a lifecycle type never is.
pub fn concerns(event: &Event, facts: &AgentEventFacts) -> bool {
    if event.event_type.is_lifecycle() || event.actor.agent() == Some(facts.agent.as_str()) {
        return false;
    }
    event.event_type == types::MAIN_ADVANCED
        || event.task.is_some_and(|task| {
            facts.claimed.contains(&task) || facts.prerequisites.contains(&task)
        })
        || event.proposal.is_some_and(|proposal| {
            facts.authored.contains(&proposal) || facts.reviewing.contains(&proposal)
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_human_actor_names_its_human() {
        let human = EventActor::human(&HumanName::parse("ana").unwrap());
        assert!(human.is_human());
        assert_eq!(human.human_name(), Some("ana"));
        assert_eq!(human.agent(), None);
        let worker = EventActor::parse("frontend/ui").unwrap();
        assert!(!worker.is_human());
        assert_eq!(worker.human_name(), None);
        assert!(!EventActor::fold().is_human());
    }

    fn event(event_type: EventType, actor: &str) -> Event {
        Event {
            seq: 1,
            event_type,
            actor: EventActor::parse(actor).unwrap(),
            task: None,
            proposal: None,
            workspace: None,
            revision: None,
            data: serde_json::json!({}),
            created_at: Timestamp::from_millis(0).unwrap(),
        }
    }

    fn task(number: u32) -> TaskId {
        TaskId::from_number(number).unwrap()
    }

    fn proposal(number: u32) -> ProposalId {
        ProposalId::from_number(number).unwrap()
    }

    fn facts() -> AgentEventFacts {
        let mut facts = AgentEventFacts::new(AgentName::parse("frontend").unwrap());
        facts.claimed.insert(task(1));
        facts.prerequisites.insert(task(2));
        facts.authored.insert(proposal(3));
        facts.reviewing.insert(proposal(4));
        facts
    }

    fn on_task(number: u32, actor: &str) -> Event {
        Event {
            task: Some(task(number)),
            ..event(types::TASK_UPDATED, actor)
        }
    }

    fn on_proposal(number: u32, actor: &str) -> Event {
        Event {
            proposal: Some(proposal(number)),
            ..event(types::REVIEW_SUBMITTED, actor)
        }
    }

    #[test]
    fn an_event_on_a_claimed_task_concerns_the_holder() {
        assert!(concerns(&on_task(1, "backend"), &facts()));
    }

    #[test]
    fn an_event_on_a_prerequisite_concerns_the_holder() {
        assert!(concerns(&on_task(2, "human:ana"), &facts()));
    }

    #[test]
    fn an_event_on_an_authored_proposal_concerns_the_author() {
        assert!(concerns(&on_proposal(3, "review"), &facts()));
    }

    #[test]
    fn an_event_on_a_reviewed_proposal_concerns_the_reviewer() {
        assert!(concerns(&on_proposal(4, "fold"), &facts()));
    }

    #[test]
    fn main_advanced_concerns_every_agent() {
        assert!(concerns(&event(types::MAIN_ADVANCED, "fold"), &facts()));
        let unrelated = AgentEventFacts::new(AgentName::parse("docs").unwrap());
        assert!(concerns(&event(types::MAIN_ADVANCED, "review"), &unrelated));
    }

    #[test]
    fn the_agents_own_workers_never_count() {
        assert!(!concerns(&on_task(1, "frontend"), &facts()));
        assert!(!concerns(&on_task(2, "frontend/ui"), &facts()));
        assert!(!concerns(
            &event(types::MAIN_ADVANCED, "frontend"),
            &facts()
        ));
        assert!(concerns(&on_task(1, "frontend-two"), &facts()));
    }

    #[test]
    fn an_unrelated_event_does_not_concern_the_agent() {
        assert!(!concerns(&on_task(9, "backend"), &facts()));
        assert!(!concerns(&on_proposal(9, "backend"), &facts()));
        assert!(!concerns(&event(types::TASK_CREATED, "backend"), &facts()));
    }

    #[test]
    fn a_lifecycle_event_never_concerns_the_agent() {
        for name in LIFECYCLE {
            let event_type = EventType::parse(name).unwrap();
            assert!(event_type.is_lifecycle(), "{name}");
            let on_task = Event {
                task: Some(task(1)),
                proposal: Some(proposal(3)),
                ..event(event_type, "backend")
            };
            assert!(!concerns(&on_task, &facts()), "{name}");
        }
        assert!(!types::TASK_UPDATED.is_lifecycle());
        assert!(!types::MAIN_ADVANCED.is_lifecycle());
        assert!(!types::CLAIM_RELEASED.is_lifecycle());
    }

    #[test]
    fn the_lifecycle_list_holds_every_session_and_checkpoint_type() {
        for event_type in EventType::ALL {
            let name = event_type.as_str();
            if name.starts_with("session.") || name.starts_with("checkpoint.") {
                assert!(
                    event_type.is_lifecycle(),
                    "{name} is missing from LIFECYCLE"
                );
            }
        }
        let mut seen = BTreeSet::new();
        for name in LIFECYCLE {
            assert!(EventType::parse(name).is_ok(), "{name} is not declared");
            assert!(seen.insert(*name), "{name} is listed twice");
        }
    }

    #[test]
    fn a_clean_of_the_check_directory_is_a_stored_checks_event() {
        let cleaned = EventType::parse("checks.dir_cleaned").unwrap();
        assert_eq!(cleaned, types::CHECKS_DIR_CLEANED);
        assert!(!cleaned.is_live());
        assert!(NewEvent::new(cleaned, EventActor::fold()).is_ok());
    }

    #[test]
    fn only_a_worker_actor_has_an_agent() {
        assert_eq!(
            EventActor::parse("frontend/ui").unwrap().agent(),
            Some("frontend")
        );
        assert_eq!(
            EventActor::parse("frontend").unwrap().agent(),
            Some("frontend")
        );
        assert_eq!(EventActor::fold().agent(), None);
        assert_eq!(EventActor::parse("human:ana").unwrap().agent(), None);
    }
}
