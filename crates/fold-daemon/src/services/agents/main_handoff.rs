use std::time::Duration;

use fold_core::events::HANDOFF_CHANGE_TYPES;
use fold_core::push::Notice;
use fold_core::roles::{HandoffChange, main_handoff_due};
use fold_core::{AgentName, FoldError, Timestamp, codes};
use fold_store::agents::{self, HandoffRow};
use fold_store::events::{self, MAX_PAGE};

use super::takeover::clock_time;
use super::{AgentError, AgentService, SessionContext};
use crate::push::write_in_private;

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

/// Whether the main agent owes a note, and when its newest one was stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MainHandoffDue {
    pub due: bool,
    pub newest_note_at: Option<Timestamp>,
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
            write_in_private(&dir, MAIN_NOTE_FILE, text.as_bytes())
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

    /// Whether the main agent `agent` owes a new note, by [`main_handoff_due`] over the plan and decision changes of main or a human since its newest note. Any other agent owes none.
    pub async fn main_handoff_status(
        &self,
        agent: &AgentName,
    ) -> Result<MainHandoffDue, AgentError> {
        if !agents::standing(self.store.read(), agent)
            .await?
            .is_main_agent()
        {
            return Ok(MainHandoffDue {
                due: false,
                newest_note_at: None,
            });
        }
        let newest = self.newest_note(agent).await?.map(|note| note.at);
        let found = events::handoff_changes_after(
            self.store.read(),
            agent,
            HANDOFF_CHANGE_TYPES,
            newest,
            MAX_PAGE,
        )
        .await?;
        let changes: Vec<HandoffChange<'_>> = found
            .iter()
            .map(|event| HandoffChange {
                event_type: event.event_type,
                actor: &event.actor,
                at: event.created_at,
                integration_kind: event.data.get("kind").and_then(|kind| kind.as_str()),
            })
            .collect();
        Ok(MainHandoffDue {
            due: main_handoff_due(newest, agent, &changes),
            newest_note_at: newest,
        })
    }

    /// Before a takeover: posts the live interactive main session of `agent` a notice to write its hand-off note, then waits up to [`MAIN_HANDOFF_WAIT`] by the clock for a new note or for that session to end. It answers at once, and posts nothing, when no main session is live or fold has no inbox socket to post to. The wait wakes at each stored note and each ended session, and looks at the clock every [`WAIT_TICK`] besides. The takeover itself is not part of this call.
    pub async fn ask_main_handoff(&self, agent: &AgentName) -> Result<HandoffAsk, AgentError> {
        let started = self.clock.now();
        let asked = |outcome| HandoffAsk {
            outcome,
            waited_ms: self.waited_since(started),
        };
        let live = self.main_sessions.live_of(agent);
        if live.is_empty() {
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
            if !self.main_sessions.any_live(&live) {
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

    fn waited_since(&self, started: Timestamp) -> u64 {
        let elapsed = self.clock.now().duration_since(started).unwrap_or_default();
        u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
    }
}
