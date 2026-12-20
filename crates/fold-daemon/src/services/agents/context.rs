use std::fmt::Write as _;
use std::path::PathBuf;
use std::time::Duration;

use fold_core::assignment::{AssignmentFacts, render as render_assignment};
use fold_core::requests::Requester;
use fold_core::text::shorten;
use fold_core::{AgentName, RequestId, Role, TaskId, Timestamp, codes};
use fold_store::agents::{self, ClaimKind};
use fold_store::tasks::requests;
use fold_store::{StoreError, messages};

use super::assignment::assignment_or_none;
use super::main_handoff::{ChangesAfterNote, MainNote};
use super::overview::OverviewFilter;
use super::{AgentError, AgentService, taken_over_notice};
use crate::services::tasks::TaskService;

/// The longest context the session-start hook hands to Claude Code, in characters. For the main agent the lines count at most this much, and its hand-off note follows them.
pub const MAX_SESSION_CONTEXT: usize = 1500;
/// The longest context of the main agent, in characters: [`MAX_SESSION_CONTEXT`], the line that names the note, and a note of at most [`fold_core::roles::MAX_HANDOFF_CHARS`]. Claude Code keeps at most 10,000 characters of hook text.
pub const MAX_MAIN_SESSION_CONTEXT: usize = 10_000;
/// How many ready tasks the context names.
pub const CONTEXT_READY_TASKS: usize = 5;
/// How many claims the context lists before it only counts the rest.
const CONTEXT_CLAIMS: usize = 10;
/// How many requests to claim the context names before it only counts the rest.
const CONTEXT_REQUESTS: usize = 10;
/// The longest task title the context repeats, in characters.
const CONTEXT_TITLE: usize = 100;

/// One claim as the context names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextClaim {
    pub task: TaskId,
    pub kind: ClaimKind,
    /// Whole minutes until the lease runs out; zero once it has.
    pub minutes_left: u64,
}

/// What the session-start context says, read at one time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionFacts {
    pub project: String,
    pub agent: AgentName,
    /// False for an agent the project does not know yet: the adapter registers it when it connects, which can be after the hook runs.
    pub registered: bool,
    pub unread: u64,
    /// For the main agent and an area lead, the requests that wait for a drafter, oldest first, but those it made itself; `None` for any other agent.
    pub requests: Option<Vec<RequestId>>,
    pub claims: Vec<ContextClaim>,
    /// The first [`CONTEXT_READY_TASKS`] ready tasks, in ready order.
    pub ready: Vec<(TaskId, String)>,
    /// For the interactive main agent, its newest hand-off note; `None` for any other agent and for a main agent without a note.
    pub note: Option<MainNote>,
    /// For a task worker and a reviewer that fold supervises, its assignment facts, which take the place of its claims. `None` for any other agent, whose summary comes in the first turn of each new session, and for the first start of a session whose first turn carried the summary already.
    pub assignment: Option<AssignmentFacts>,
}

/// The session-start answer: the context text, and for the interactive main agent the fold changes after its newest note.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionStart {
    pub context: String,
    /// `None` for every agent but the interactive main agent, and for a main session that a newer one took over.
    pub changes_after_note: Option<ChangesAfterNote>,
}

impl AgentService {
    /// The text the session-start hook adds to a new Claude Code session of `agent`: who it is, its unread messages, for the main agent and an area lead the requests that wait for a drafter, its claims with the minutes left on each lease at the clock's time, and the top ready tasks. A request made while the orchestrator was not running reaches it this way, because fold keeps no push for a session that is not open. Nothing is written.
    pub async fn session_context(
        &self,
        project: &str,
        agent: &AgentName,
        tasks: &TaskService,
    ) -> Result<String, AgentError> {
        Ok(self.session_answer(project, agent, tasks).await?.context)
    }

    /// [`AgentService::session_context`] with, for the interactive main agent, the changes after its newest note from [`AgentService::changes_after_note`].
    async fn session_answer(
        &self,
        project: &str,
        agent: &AgentName,
        tasks: &TaskService,
    ) -> Result<SessionStart, AgentError> {
        let ready = tasks
            .ready()
            .await?
            .into_iter()
            .take(CONTEXT_READY_TASKS)
            .map(|task| (task.id, task.title.as_str().to_owned()))
            .collect();
        let mut facts = SessionFacts {
            project: project.to_owned(),
            agent: agent.clone(),
            registered: false,
            unread: 0,
            requests: None,
            claims: Vec::new(),
            ready,
            note: None,
            assignment: None,
        };
        let Some(row) = agents::find_agent(self.store.read(), agent).await? else {
            return Ok(SessionStart {
                context: render(&facts),
                changes_after_note: None,
            });
        };
        facts.registered = true;
        facts.unread = messages::unread_count(self.store.read(), row.id).await?;
        let standing = agents::standing(self.store.read(), agent).await?;
        if matches!(standing.role, Some(Role::TaskWorker | Role::Reviewer)) {
            facts.assignment = self.hook_assignment(agent).await;
        }
        let mut changes_after_note = None;
        if standing.holds_main && standing.role.is_none() {
            facts.note = self.newest_note(agent).await?;
            let note_at = facts.note.as_ref().map(|note| note.at);
            changes_after_note = Some(self.changes_after_note(agent, note_at).await?);
        }
        if standing.claims_requests() {
            let own = Requester::Agent(agent.clone());
            facts.requests = Some(
                requests::unfinished(self.store.read())
                    .await?
                    .into_iter()
                    .filter(|request| {
                        request.state.waits_for_drafter(request.has_drafter)
                            && request.requester != own
                    })
                    .map(|request| request.id)
                    .collect(),
            );
        }
        let lease_minutes = self.lease.minutes().await?;
        let now = self.clock.now();
        let filter = OverviewFilter {
            agent: Some(agent.clone()),
            ..OverviewFilter::default()
        };
        for overview in self.overview(&filter).await? {
            for worker in overview.workers {
                for claim in worker.claims {
                    facts.claims.push(ContextClaim {
                        task: claim.task,
                        kind: claim.kind,
                        minutes_left: minutes_left(claim.renewed_at, now, lease_minutes),
                    });
                }
            }
        }
        facts.claims.sort_by_key(|claim| claim.task);
        Ok(SessionStart {
            context: render(&facts),
            changes_after_note,
        })
    }
}

impl AgentService {
    /// The assignment facts the session-start hook shows the supervised worker `agent`. A session whose first turn fold built with the summary gets none at its first start, so the summary reaches it once; its later starts, such as a resume or a compaction, get it again. The summary only saves the agent reads of its own, so a read that fails is logged by its code and leaves it out rather than failing the hook.
    async fn hook_assignment(&self, agent: &AgentName) -> Option<AssignmentFacts> {
        let row = match self.store.read().acquire().await {
            Ok(mut conn) => agents::find_worker_process(&mut conn, agent).await,
            Err(error) => Err(StoreError::from(error)),
        };
        let row = match row {
            Ok(row) => row?,
            Err(error) => {
                tracing::warn!(%agent, code = error.log_code(), "could not read the worker of an assignment summary");
                return None;
            }
        };
        if self
            .workers
            .as_ref()
            .is_some_and(|workers| workers.take_summarized(agent, &row.session_id))
        {
            return None;
        }
        assignment_or_none(&self.store, &row, self.clock.now()).await
    }
}

/// Rounded down, so a lease is never shown with more time than it has.
fn minutes_left(renewed_at: Timestamp, now: Timestamp, lease_minutes: u64) -> u64 {
    let lease = Duration::from_secs(lease_minutes.saturating_mul(60));
    let elapsed = now.duration_since(renewed_at).unwrap_or_default();
    lease.saturating_sub(elapsed).as_secs() / 60
}

/// The context text: the lines at most [`MAX_SESSION_CONTEXT`] characters long, with a supervised worker's assignment summary in place of its claims, then the main agent's hand-off note with its time and session, at most [`MAX_MAIN_SESSION_CONTEXT`] characters in all.
pub fn render(facts: &SessionFacts) -> String {
    let mut text = String::new();
    let agent = &facts.agent;
    let _ = writeln!(text, "fold project {}.", facts.project);
    if facts.registered {
        let _ = writeln!(text, "You are agent {agent}.");
        let _ = writeln!(
            text,
            "Unread messages: {}.{}",
            facts.unread,
            if facts.unread > 0 {
                " Call get_inbox."
            } else {
                ""
            }
        );
    } else {
        let _ = writeln!(
            text,
            "You are agent {agent}, not registered in this project yet; the fold MCP server registers it when it connects."
        );
    }
    match facts.requests.as_deref() {
        None => {}
        Some([]) => text.push_str("Requests to claim: none.\n"),
        Some(requests) => {
            let named = requests
                .iter()
                .take(CONTEXT_REQUESTS)
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ");
            let more = requests.len().saturating_sub(CONTEXT_REQUESTS);
            let more = if more > 0 {
                format!(" and {more} more")
            } else {
                String::new()
            };
            let _ = writeln!(
                text,
                "Requests to claim: {named}{more}. Call get_request for each, then claim_request."
            );
        }
    }
    if !matches!(
        facts.assignment,
        Some(AssignmentFacts::TaskWorker(_) | AssignmentFacts::Reviewer(_))
    ) {
        claim_lines(&mut text, &facts.claims);
    }
    let mut tail = String::new();
    if facts.ready.is_empty() {
        tail.push_str("Ready tasks: none.\n");
    } else {
        tail.push_str("Ready tasks:\n");
        for (task, title) in &facts.ready {
            let _ = writeln!(tail, "- {task} {}", shorten(title, CONTEXT_TITLE));
        }
    }
    if let Some(assignment) = &facts.assignment {
        // The summary takes the room the other lines leave, so it never pushes the ready tasks out.
        let budget = MAX_SESSION_CONTEXT
            .saturating_sub(text.chars().count() + tail.trim_end().chars().count() + 1);
        let summary = render_assignment(assignment, budget);
        if !summary.is_empty() {
            text.push_str(&summary);
            text.push('\n');
        }
    }
    text.push_str(&tail);
    let mut context = shorten(text.trim_end(), MAX_SESSION_CONTEXT);
    if let Some(note) = &facts.note {
        context.push_str("\n\n");
        context.push_str(&note.render());
    }
    context
}

/// The claims with the minutes left on each lease, the first [`CONTEXT_CLAIMS`] of them.
fn claim_lines(text: &mut String, claims: &[ContextClaim]) {
    if claims.is_empty() {
        text.push_str("Claims: none.\n");
    } else {
        text.push_str("Claims:\n");
        for claim in claims.iter().take(CONTEXT_CLAIMS) {
            let lease = match claim.minutes_left {
                0 => "lease expired".to_owned(),
                1 => "1 minute left".to_owned(),
                minutes => format!("{minutes} minutes left"),
            };
            let _ = writeln!(text, "- {} {}: {lease}", claim.task, claim.kind.as_str());
        }
        let more = claims.len().saturating_sub(CONTEXT_CLAIMS);
        if more > 0 {
            let _ = writeln!(text, "- and {more} more");
        }
    }
}

impl AgentService {
    /// The session-start hook: stores the session's inbox socket when the hook sent one, then builds [`AgentService::session_context`] and, for the interactive main agent, the changes after its newest note. A process whose main session a newer session took over gets no target, [`taken_over_notice`] as its context and no changes. For an agent the project does not know yet the socket only waits in memory, because the adapter registers the agent only when it connects, and that registration takes it.
    pub async fn session_start(
        &self,
        project: &str,
        agent: &AgentName,
        tasks: &TaskService,
        push: Option<(PathBuf, &str)>,
    ) -> Result<SessionStart, AgentError> {
        if let Some((socket, token)) = push {
            if let Some(at) = self.main_role_lost_at(agent, &socket).await? {
                return Ok(SessionStart {
                    context: taken_over_notice(at),
                    changes_after_note: None,
                });
            }
            match self.register_push_target(agent, socket, token).await {
                Ok(()) => {}
                Err(AgentError::Fold(error)) if error.code() == codes::AGENT_NOT_REGISTERED => {}
                Err(error) => return Err(error),
            }
        }
        self.session_answer(project, agent, tasks).await
    }
}
