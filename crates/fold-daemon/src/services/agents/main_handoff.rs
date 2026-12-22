use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::time::Duration;

use fold_core::events::{Event, EventActor, EventFilter, EventType, MAIN_SINCE_NOTE_TYPES, types};
use fold_core::push::Notice;
use fold_core::roles::{HandoffChange, main_sees_change};
use fold_core::{AgentName, FoldError, TaskId, Timestamp, codes};
use fold_store::agents::{self, HandoffRow};
use fold_store::events::{self, MAX_PAGE};
use fold_store::tasks;

use super::takeover::clock_time;
use super::{AgentError, AgentService, SessionContext};
use fold_vcs::atomic::write_atomic_private;

/// The file in `.fold/` that holds a copy of the newest main hand-off note, in the text the session-start context shows, so a hook can show the note while the daemon is down.
pub const MAIN_NOTE_FILE: &str = "main-handoff.md";

/// How long a takeover waits for the old main session to write its note or to end.
pub const MAIN_HANDOFF_WAIT: Duration = Duration::from_secs(60);

/// How often a waiting takeover looks at the clock again when nothing woke it.
const WAIT_TICK: Duration = Duration::from_millis(200);

/// The notice that asks the live main session for its note. One short line, as a session push needs.
const ASK_NOTICE: &str = "fold: a new main session will take over. Call write_handoff now with your hand-off note, then end your turn.";

/// The notice's next tool.
const ASK_TOOL: &str = "write_handoff";

/// What a stored note does next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HandoffStored {
    /// The interactive main agent's note waits for its next session; fold restarts nothing.
    MainNote,
    /// fold starts the lead or the supervised main again with a fresh context that reads the note.
    Refresh,
}

/// A stored note of the main agent as the session-start context, the file copy and the hooks show it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MainNote {
    /// The note as the agent wrote it.
    pub text: String,
    /// When the note was stored.
    pub at: Timestamp,
    /// The session that wrote it.
    pub session: String,
}

impl MainNote {
    fn from_row(row: HandoffRow) -> Self {
        Self {
            text: row.body,
            at: row.created_at,
            session: row.session_id,
        }
    }

    /// The note with its time (UTC) and session on the line before it.
    pub fn render(&self) -> String {
        format!(
            "Main hand-off note, written {} by session {}:\n{}",
            clock_time(self.at),
            self.session,
            self.text
        )
    }
}

/// How many fold changes after the note the session-start answer of the main agent lists; it counts the rest.
pub const MAX_SINCE_NOTE_CHANGES: usize = 200;

/// One fold change after the main agent's newest note, as its session-start answer lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoteChange {
    pub at: Timestamp,
    pub actor: EventActor,
    pub event_type: EventType,
    /// The public id of the item the change is about: the task, else the request, the changeset or the area of the event's data, else the revision.
    pub item: Option<String>,
    /// The current title of the task the change is about; `None` for an item without a title.
    pub title: Option<String>,
}

/// The fold changes that [`main_sees_change`] keeps after the main agent's newest note, oldest first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangesAfterNote {
    /// When the newest note was stored; `None` without a note, and then the changes count from the start of the project.
    pub note_at: Option<Timestamp>,
    /// At most [`MAX_SINCE_NOTE_CHANGES`].
    pub changes: Vec<NoteChange>,
    /// How many more changes follow those listed.
    pub more: u64,
}

/// How a takeover's request for the old main session's note ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HandoffAskOutcome {
    /// A new note was stored.
    Written,
    /// The old session ended without a new note.
    SessionEnded,
    /// The wait ran out without a new note.
    TimedOut,
    /// No interactive main session is live, so nobody was asked.
    NoLiveSession,
    /// A main session is live but fold has no inbox socket to post the notice to, so nobody was asked.
    Unreachable,
}

impl HandoffAskOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Written => "written",
            Self::SessionEnded => "session_ended",
            Self::TimedOut => "timed_out",
            Self::NoLiveSession => "no_live_session",
            Self::Unreachable => "unreachable",
        }
    }
}

/// The result of [`AgentService::ask_main_handoff`]: how it ended and how long it waited, by the clock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HandoffAsk {
    pub outcome: HandoffAskOutcome,
    pub waited_ms: u64,
}

impl AgentService {
    /// Stores the interactive main agent's note for the session `ctx`, then keeps the copy in `.fold/` and wakes a takeover that waits for it. fold does not refresh or restart the session. The note is content and goes into no log, event or error.
    pub(super) async fn store_main_handoff(
        &self,
        ctx: &SessionContext,
        body: &str,
    ) -> Result<(), AgentError> {
        let agent = self.require_agent(ctx).await?;
        let session = agents::find_session(self.store.read(), ctx.session_id)
            .await?
            .ok_or_else(|| {
                FoldError::new(
                    codes::AGENT_NOT_REGISTERED,
                    "this session has no registered agent",
                )
                .with_hint("call register_agent")
            })?;
        let label = format!("main-{}-{}", session.pid, session.started_at.as_millis());
        let now = self.clock.now();
        self.store
            .write(async |tx| {
                agents::insert_handoff(tx, agent.id, &label, body, now).await?;
                Ok::<_, AgentError>(())
            })
            .await?;
        self.main_sessions.note_stored();
        self.keep_main_note_file(&agent.name).await;
        Ok(())
    }

    /// Writes the newest note of `agent` to [`MAIN_NOTE_FILE`] with mode 0600, through a temporary file and a rename. The newest note is read under the lock that every copy takes, so two notes stored at once leave the newer one in the file. A failure is logged with the agent alone, because the note is stored already.
    async fn keep_main_note_file(&self, agent: &AgentName) {
        let Some(dir) = self.fold_dir.clone() else {
            return;
        };
        let _guard = self.main_sessions.lock_file().await;
        let note = match self.newest_note(agent).await {
            Ok(Some(note)) => note,
            Ok(None) => return,
            Err(_) => {
                tracing::warn!(agent = %agent, "could not read the main hand-off note for its file");
                return;
            }
        };
        let text = note.render();
        let written = tokio::task::spawn_blocking(move || {
            write_atomic_private(&dir.join(MAIN_NOTE_FILE), text.as_bytes())
        })
        .await;
        if !matches!(written, Ok(Ok(()))) {
            tracing::warn!(agent = %agent, "could not keep the main hand-off file");
        }
    }

    /// The newest note of `agent`, from any of its sessions.
    pub(super) async fn newest_note(
        &self,
        agent: &AgentName,
    ) -> Result<Option<MainNote>, AgentError> {
        let Some(row) = agents::find_agent(self.store.read(), agent).await? else {
            return Ok(None);
        };
        Ok(agents::latest_handoff(self.store.read(), row.id)
            .await?
            .map(MainNote::from_row))
    }

    /// The newest note of the main agent `agent`, for the hook that shows it after a compaction; `None` for an agent that is not the main agent and for a main agent without a note.
    pub async fn main_handoff_text(
        &self,
        agent: &AgentName,
    ) -> Result<Option<MainNote>, AgentError> {
        if !agents::standing(self.store.read(), agent)
            .await?
            .is_main_agent()
        {
            return Ok(None);
        }
        self.newest_note(agent).await
    }

    /// The changes of main or a human after the note at `note_at` that [`main_sees_change`] keeps, oldest first: the first [`MAX_SINCE_NOTE_CHANGES`] with their items and task titles, and the count of the rest. The first page comes from the actor filter of [`events::handoff_changes_after`]; when it is full, the rest is read by `seq`, so the count is exact.
    pub(super) async fn changes_after_note(
        &self,
        main: &AgentName,
        note_at: Option<Timestamp>,
    ) -> Result<ChangesAfterNote, AgentError> {
        let mut kept: Vec<Event> = Vec::new();
        let mut more: u64 = 0;
        let mut page = events::handoff_changes_after(
            self.store.read(),
            main,
            MAIN_SINCE_NOTE_TYPES,
            note_at,
            MAX_PAGE,
        )
        .await?;
        let filter = EventFilter {
            types: MAIN_SINCE_NOTE_TYPES.to_vec(),
            ..EventFilter::default()
        };
        loop {
            let full = page.len() >= MAX_PAGE;
            let last = page.last().map(|event| event.seq);
            for event in page {
                if !main_sees_change(note_at, main, &handoff_change(&event)) {
                    continue;
                }
                if kept.len() < MAX_SINCE_NOTE_CHANGES {
                    kept.push(event);
                } else {
                    more += 1;
                }
            }
            let Some(last) = last.filter(|_| full) else {
                break;
            };
            page = events::read_after(self.store.read(), last, &filter, MAX_PAGE).await?;
        }
        let mut titles: HashMap<TaskId, Option<String>> = HashMap::new();
        for task in kept.iter().filter_map(|event| event.task) {
            if let Entry::Vacant(entry) = titles.entry(task) {
                let row = tasks::get_by_number(self.store.read(), task).await?;
                entry.insert(row.map(|row| row.title.as_str().to_owned()));
            }
        }
        let changes = kept
            .into_iter()
            .map(|event| NoteChange {
                title: event
                    .task
                    .and_then(|task| titles.get(&task).cloned().flatten()),
                item: change_item(&event),
                at: event.created_at,
                actor: event.actor,
                event_type: event.event_type,
            })
            .collect();
        Ok(ChangesAfterNote {
            note_at,
            changes,
            more,
        })
    }

    /// Before a takeover: posts the live interactive main session of `agent`, a live adapter connection or an omp main window, a notice to write its hand-off note, then waits up to [`MAIN_HANDOFF_WAIT`] by the clock for a new note or for that session to end. It answers at once, and posts nothing, when no main session is live or fold has no inbox socket to post to. The wait wakes at each stored note and each ended session, and looks at the clock every [`WAIT_TICK`] besides. The takeover itself is not part of this call.
    pub async fn ask_main_handoff(&self, agent: &AgentName) -> Result<HandoffAsk, AgentError> {
        let started = self.clock.now();
        let asked = |outcome| HandoffAsk {
            outcome,
            waited_ms: self.waited_since(started),
        };
        let live = self.main_sessions.live_of(agent);
        self.prune_main_windows(agent).await;
        let windows = !self.main_sessions.windows_of(agent).is_empty();
        if live.is_empty() && !windows {
            return Ok(asked(HandoffAskOutcome::NoLiveSession));
        }
        if !self.push.reach(agent).reachable() {
            return Ok(asked(HandoffAskOutcome::Unreachable));
        }
        let deadline = started.checked_add(MAIN_HANDOFF_WAIT).unwrap_or(started);
        let before = self.main_sessions.notes_stored();
        self.push.deliver(
            &[Notice {
                agent: agent.clone(),
                text: ASK_NOTICE.to_owned(),
                next_tool: ASK_TOOL,
                needs_no_action: false,
            }],
            0,
        );
        loop {
            let woken = self.main_sessions.notified();
            tokio::pin!(woken);
            woken.as_mut().enable();
            if self.main_sessions.notes_stored() > before {
                return Ok(asked(HandoffAskOutcome::Written));
            }
            if windows {
                self.prune_main_windows(agent).await;
            }
            if !self.main_sessions.any_live(&live)
                && self.main_sessions.windows_of(agent).is_empty()
            {
                return Ok(asked(HandoffAskOutcome::SessionEnded));
            }
            if self.clock.now() >= deadline {
                return Ok(asked(HandoffAskOutcome::TimedOut));
            }
            tokio::select! {
                () = &mut woken => {}
                () = tokio::time::sleep(WAIT_TICK) => {}
            }
        }
    }

    /// Forgets the omp main windows of `agent` whose process gave up its inbox socket, after it read the kept ones of a restarted daemon.
    pub(super) async fn prune_main_windows(&self, agent: &AgentName) {
        self.load_lost(agent).await;
        let sessions = std::sync::Arc::clone(&self.main_sessions);
        let name = agent.clone();
        let pruned = tokio::task::spawn_blocking(move || sessions.prune_windows(&name)).await;
        if matches!(pruned, Ok(true)) {
            self.keep_windows(agent).await;
        }
    }

    fn waited_since(&self, started: Timestamp) -> u64 {
        let elapsed = self.clock.now().duration_since(started).unwrap_or_default();
        u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
    }
}

fn handoff_change(event: &Event) -> HandoffChange<'_> {
    HandoffChange {
        event_type: event.event_type,
        actor: &event.actor,
        at: event.created_at,
        integration_kind: event.data.get("kind").and_then(|kind| kind.as_str()),
    }
}

fn change_item(event: &Event) -> Option<String> {
    if event.event_type == types::GOAL_DECIDED || event.event_type == types::PLAN_DECIDED {
        let key = if event.event_type == types::GOAL_DECIDED {
            "goal"
        } else {
            "plan"
        };
        let subject = event.data.get(key)?.as_str()?;
        let version = event.data.get("version")?.as_u64()?;
        let action = event.data.get("action")?.as_str()?;
        return Some(format!("{subject} version {version}: {action}"));
    }
    if event.event_type == types::GOAL_DELEGATION_GRANTED
        || event.event_type == types::GOAL_DELEGATION_REVOKED
    {
        let goal = event.data.get("goal")?.as_str()?;
        let version = event.data.get("version")?.as_u64()?;
        let change = if event.event_type == types::GOAL_DELEGATION_GRANTED {
            "delegation granted"
        } else {
            "delegation withdrawn"
        };
        return Some(format!("{goal} version {version}: {change}"));
    }
    let control = match event.event_type {
        types::GOAL_PAUSED => Some("paused"),
        types::GOAL_RESUMED => Some("resumed"),
        types::GOAL_CANCELLED => Some("cancelled"),
        _ => None,
    };
    if let Some(control) = control {
        let goal = event.data.get("goal")?.as_str()?;
        let version = event.data.get("version")?.as_u64()?;
        return Some(format!("{goal} version {version}: {control}"));
    }
    if let Some(task) = event.task {
        return Some(task.to_string());
    }
    ["request", "changeset", "area"]
        .into_iter()
        .find_map(|key| event.data.get(key).and_then(|value| value.as_str()))
        .map(str::to_owned)
        .or_else(|| event.revision.map(|revision| revision.to_string()))
}
