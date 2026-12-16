use std::collections::{HashMap, HashSet, VecDeque};
use std::io;
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use fold_core::policy::TagOrigin;
use fold_core::{AgentName, FoldError, Tag, Timestamp, codes};
use fold_store::agents;
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex as AsyncMutex, Notify, oneshot};

use super::{AgentError, AgentService, SessionContext};
use crate::push::{check_socket, read_private, write_private};

/// How many taken-over adapters fold remembers in memory, so their reconnects are refused.
const TAKEN_OVER_KEPT: usize = 64;

/// How many lost windows fold keeps for one agent; a newer one pushes out the oldest.
pub const LOST_WINDOWS_KEPT: usize = 16;

/// How long fold keeps the record of a lost window whose process still holds its inbox socket.
pub const LOST_WINDOW_KEEP: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// How long the takeover notice waits for the old connection to close before fold posts it anyway.
const CLOSE_WAIT: Duration = Duration::from_secs(5);

/// The notice a main session gets when a newer `fld claude` took it over at `at`, once fold has closed its connection. It fits a session push notice.
pub fn taken_over_notice(at: Timestamp) -> String {
    format!(
        "fold: a new `fld claude` took over this main session at {}. Close this window and continue in the new session: this window gets no fold notices or fold tools.",
        clock_time(at)
    )
}

/// `2026-12-03 09:21 UTC`.
pub(super) fn clock_time(at: Timestamp) -> String {
    let text = at.to_string();
    match (text.get(..10), text.get(11..16)) {
        (Some(day), Some(time)) => format!("{day} {time} UTC"),
        _ => text,
    }
}

/// What identifies one adapter connection of a main session across its reconnects. Claude Code names its inbox socket after its own process, so the inbox identifies the Claude Code process: a new `fld mcp` of the same process has another pid and the same inbox, and a new `fld claude` has another inbox. Without an inbox, the pid of `fld mcp` identifies it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MainConnection {
    /// The kernel's peer pid, else the pid of the handshake line.
    pub pid: u32,
    /// The session's Claude Code inbox from the handshake line.
    pub inbox: Option<PathBuf>,
    /// The handshake's `keep_others`: the connection leaves the live connections of the agent's other sessions open.
    pub keep_others: bool,
    /// The handshake's `reconnect`: the line is a replay of an adapter that was connected before, so it takes nothing over either.
    pub reconnect: bool,
}

impl MainConnection {
    fn takes_over(&self) -> bool {
        !self.keep_others && !self.reconnect
    }

    /// Whether `live` is a connection of the same Claude Code process.
    fn same_client(&self, live: &Live) -> bool {
        match (&self.inbox, &live.inbox) {
            (Some(inbox), Some(old)) => inbox == old,
            _ => self.pid == live.pid && self.inbox == live.inbox,
        }
    }
}

/// The handshake's hold on a live main connection: `close` fires when a newer main session takes the connection over, and dropping the link when the connection has ended tells the takeover that it may post its notice.
#[derive(Debug)]
pub struct MainLink {
    pub(crate) session_id: i64,
    pub close: Arc<Notify>,
    _ended: oneshot::Sender<()>,
}

/// A main window that a newer session took over: its Claude Code inbox socket, the socket file's inode at the takeover, and when. A new process that gets the same socket path has another inode, so the record never stands for it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct LostWindow {
    socket: PathBuf,
    inode: u64,
    at: Timestamp,
}

/// The live adapter connections of the project's interactive main sessions, by session row id, and the windows that a newer session took over. Only one Claude Code process works as the main agent unless a handshake asks to keep the others.
#[derive(Debug, Default)]
pub struct MainSessions {
    state: Mutex<State>,
    /// Wakes a takeover that waits for a hand-off note or for a main session to end.
    changed: Notify,
    /// How many hand-off notes interactive main sessions have stored since the daemon opened the project.
    notes: AtomicU64,
    /// Held while the file copy of the newest note is read and written, so two notes stored at once end with the newer in the file.
    file: AsyncMutex<()>,
}

#[derive(Debug, Default)]
struct State {
    live: HashMap<i64, Live>,
    /// The (pid, inbox) of each closed connection with the time of its takeover, newest last.
    taken_over: VecDeque<(u32, Option<PathBuf>, Timestamp)>,
    /// The lost windows of each agent, newest last. They are kept in the daemon's folder of the project's push targets too, so a restarted daemon still knows them.
    lost: HashMap<AgentName, Vec<LostWindow>>,
    /// The agents whose kept lost windows were read since the daemon started.
    loaded: HashSet<AgentName>,
}

#[derive(Debug)]
struct Live {
    agent: AgentName,
    started_at: Timestamp,
    pid: u32,
    inbox: Option<PathBuf>,
    close: Arc<Notify>,
    ended: oneshot::Receiver<()>,
}

/// One connection that a handshake removed from the live ones.
struct Replaced {
    live: Live,
    /// Another Claude Code process took it over; a connection of the same process is replaced without a notice.
    taken: bool,
}

impl MainSessions {
    /// Forgets the connection of `session` once it has ended.
    pub fn leave(&self, session: i64) {
        self.lock().live.remove(&session);
        self.changed.notify_waiters();
    }

    /// The sessions of `agent` that are live.
    pub(super) fn live_of(&self, agent: &AgentName) -> Vec<i64> {
        self.lock()
            .live
            .iter()
            .filter(|(_, live)| &live.agent == agent)
            .map(|(id, _)| *id)
            .collect()
    }

    pub(super) fn any_live(&self, sessions: &[i64]) -> bool {
        let state = self.lock();
        sessions.iter().any(|id| state.live.contains_key(id))
    }

    pub(super) fn notes_stored(&self) -> u64 {
        self.notes.load(Ordering::SeqCst)
    }

    /// Counts a stored note and wakes the takeover that waits for it.
    pub(super) fn note_stored(&self) {
        self.notes.fetch_add(1, Ordering::SeqCst);
        self.changed.notify_waiters();
    }

    pub(super) fn notified(&self) -> tokio::sync::futures::Notified<'_> {
        self.changed.notified()
    }

    pub(super) async fn lock_file(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.file.lock().await
    }

    /// How many connections of `agent` are live.
    pub fn count(&self, agent: &AgentName) -> usize {
        self.lock()
            .live
            .values()
            .filter(|live| &live.agent == agent)
            .count()
    }

    fn is_live_inbox(&self, agent: &AgentName, socket: &Path) -> bool {
        self.lock()
            .live
            .values()
            .any(|live| &live.agent == agent && live.inbox.as_deref() == Some(socket))
    }

    fn taken_over_at(&self, pid: u32, inbox: Option<&PathBuf>) -> Option<Timestamp> {
        self.lock()
            .taken_over
            .iter()
            .rev()
            .find(|(old_pid, old_inbox, _)| *old_pid == pid && old_inbox.as_ref() == inbox)
            .map(|(_, _, at)| *at)
    }

    /// Counts `session` as live and, when the connection takes over, removes the agent's other live connections and remembers those of another Claude Code process as taken over at `now`, in one step, so two handshakes at the same moment never both stay.
    fn enter(
        &self,
        session: i64,
        agent: &AgentName,
        started_at: Timestamp,
        connection: &MainConnection,
        now: Timestamp,
    ) -> (MainLink, Vec<Replaced>) {
        let close = Arc::new(Notify::new());
        let (ended_tx, ended) = oneshot::channel();
        let mut state = self.lock();
        let mut old = Vec::new();
        if connection.takes_over() {
            let ids: Vec<i64> = state
                .live
                .iter()
                .filter(|(id, live)| **id != session && &live.agent == agent)
                .map(|(id, _)| *id)
                .collect();
            for id in ids {
                if let Some(live) = state.live.remove(&id) {
                    let taken = !connection.same_client(&live);
                    if taken {
                        state
                            .taken_over
                            .push_back((live.pid, live.inbox.clone(), now));
                        if state.taken_over.len() > TAKEN_OVER_KEPT {
                            state.taken_over.pop_front();
                        }
                    }
                    old.push(Replaced { live, taken });
                }
            }
        }
        state.live.insert(
            session,
            Live {
                agent: agent.clone(),
                started_at,
                pid: connection.pid,
                inbox: connection.inbox.clone(),
                close: Arc::clone(&close),
                ended,
            },
        );
        let link = MainLink {
            session_id: session,
            close,
            _ended: ended_tx,
        };
        (link, old)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

fn taken_over(at: Timestamp) -> AgentError {
    FoldError::new(
        codes::MAIN_SESSION_TAKEN_OVER,
        format!(
            "a new `fld claude` took over this main session at {}",
            clock_time(at)
        ),
    )
    .with_hint("continue in the new session, or start this one with `fld claude --keep-others`")
    .into()
}

fn lost_file(agent: &AgentName) -> String {
    format!("{agent}.lost.json")
}

fn read_lost(dir: &Path, agent: &AgentName) -> io::Result<Vec<LostWindow>> {
    match read_private(&dir.join(lost_file(agent)))? {
        Some(bytes) => {
            serde_json::from_slice(&bytes).map_err(|_| io::Error::from(io::ErrorKind::InvalidData))
        }
        None => Ok(Vec::new()),
    }
}

/// Writes `windows` atomically in place of the agent's file, or removes the file when there are none.
fn write_lost(dir: &Path, agent: &AgentName, windows: &[LostWindow]) -> io::Result<()> {
    if windows.is_empty() {
        return match std::fs::remove_file(dir.join(lost_file(agent))) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        };
    }
    let bytes = serde_json::to_vec(windows).map_err(io::Error::other)?;
    write_private(dir, &lost_file(agent), &bytes)
}

/// The inode of the socket at `path`, `None` when no socket is there.
fn socket_inode(path: &Path) -> Option<u64> {
    std::fs::symlink_metadata(path)
        .ok()
        .filter(|meta| meta.file_type().is_socket())
        .map(|meta| meta.ino())
}

/// Whether the process of `window` still holds its socket.
fn still_held(window: &LostWindow) -> bool {
    socket_inode(&window.socket) == Some(window.inode)
}

impl AgentService {
    /// When the window with the inbox `socket` lost the main role of `agent` to a newer session, `None` when it did not or when its process has ended. The inbox of a live main connection never lost it.
    pub async fn main_role_lost_at(
        &self,
        agent: &AgentName,
        socket: &Path,
    ) -> Result<Option<Timestamp>, AgentError> {
        check_socket(socket)?;
        Ok(self.lost_at(agent, socket).await)
    }

    async fn lost_at(&self, agent: &AgentName, socket: &Path) -> Option<Timestamp> {
        if self.main_sessions.is_live_inbox(agent, socket) {
            return None;
        }
        self.lost_windows(agent)
            .await
            .into_iter()
            .rev()
            .find(|window| window.socket == socket)
            .map(|window| window.at)
    }

    /// Refuses a push target of `agent` at `socket` with `main_session_taken_over` when `socket` is the inbox of a main window that a newer session took over, so the old Claude Code process gets no notices again after a `/clear` or a compaction.
    pub(super) async fn refuse_taken_over_inbox(
        &self,
        agent: &AgentName,
        socket: &Path,
    ) -> Result<(), AgentError> {
        match self.main_role_lost_at(agent, socket).await? {
            Some(at) => Err(taken_over(at)),
            None => Ok(()),
        }
    }

    /// Refuses the handshake of an adapter of a main window that a newer session took over, with `main_session_taken_over`: the same `fld mcp` that reconnects when fold closes its connection, and a new `fld mcp` that the taken-over Claude Code process starts. Without this refusal it would take the new session over in turn.
    pub async fn refuse_taken_over(
        &self,
        agent: Option<&AgentName>,
        pid: u32,
        inbox: Option<&PathBuf>,
    ) -> Result<(), AgentError> {
        if let Some(at) = self.main_sessions.taken_over_at(pid, inbox) {
            return Err(taken_over(at));
        }
        if let (Some(agent), Some(inbox)) = (agent, inbox)
            && let Some(at) = self.lost_at(agent, inbox).await
        {
            return Err(taken_over(at));
        }
        Ok(())
    }

    /// The agent's lost windows whose process still holds the socket and that are younger than [`LOST_WINDOW_KEEP`], oldest first. The first call for an agent reads the kept file; a window that no longer counts leaves memory and the file.
    async fn lost_windows(&self, agent: &AgentName) -> Vec<LostWindow> {
        self.load_lost(agent).await;
        let known = self
            .main_sessions
            .lock()
            .lost
            .get(agent)
            .cloned()
            .unwrap_or_default();
        if known.is_empty() {
            return known;
        }
        let since = self
            .clock
            .now()
            .checked_sub(LOST_WINDOW_KEEP)
            .unwrap_or(Timestamp::EPOCH);
        let checked = known.clone();
        let held = tokio::task::spawn_blocking(move || {
            checked
                .into_iter()
                .filter(|window| window.at >= since && still_held(window))
                .collect::<Vec<_>>()
        })
        .await
        .unwrap_or(known.clone());
        if held.len() != known.len() {
            if let Some(windows) = self.main_sessions.lock().lost.get_mut(agent) {
                windows.retain(|window| !known.contains(window) || held.contains(window));
            }
            self.keep_lost(agent).await;
        }
        held
    }

    /// Records that the window with the inbox `socket` lost the main role of `agent` at `at`, while its process still holds the socket.
    async fn lose(&self, agent: &AgentName, socket: PathBuf, at: Timestamp) {
        self.load_lost(agent).await;
        let path = socket.clone();
        let Ok(Some(inode)) = tokio::task::spawn_blocking(move || socket_inode(&path)).await else {
            return;
        };
        {
            let mut state = self.main_sessions.lock();
            let windows = state.lost.entry(agent.clone()).or_default();
            windows.retain(|window| window.socket != socket);
            windows.push(LostWindow { socket, inode, at });
            if windows.len() > LOST_WINDOWS_KEPT {
                windows.remove(0);
            }
        }
        self.keep_lost(agent).await;
    }

    /// Reads the agent's kept lost windows once since the daemon started. A file that cannot be read is logged with the agent alone and counts as empty.
    async fn load_lost(&self, agent: &AgentName) {
        if self.main_sessions.lock().loaded.contains(agent) {
            return;
        }
        let name = agent.clone();
        let read = self
            .push
            .in_kept_folder(move |dir| read_lost(dir, &name))
            .await;
        let kept = match read {
            Some(Ok(kept)) => kept,
            Some(Err(_)) => {
                tracing::warn!(agent = %agent, "could not read the kept lost main windows");
                Vec::new()
            }
            None => Vec::new(),
        };
        let mut state = self.main_sessions.lock();
        if !state.loaded.insert(agent.clone()) {
            return;
        }
        let windows = state.lost.entry(agent.clone()).or_default();
        let newer = std::mem::take(windows);
        *windows = kept;
        for window in newer {
            windows.retain(|kept| kept.socket != window.socket);
            windows.push(window);
        }
        let over = windows.len().saturating_sub(LOST_WINDOWS_KEPT);
        windows.drain(..over);
    }

    /// Writes the agent's lost windows as memory holds them when the write runs, under the folder's lock, so the last write always holds the newest list.
    async fn keep_lost(&self, agent: &AgentName) {
        let name = agent.clone();
        let sessions = Arc::clone(&self.main_sessions);
        let written = self
            .push
            .in_kept_folder(move |dir| {
                let windows = sessions.lock().lost.get(&name).cloned().unwrap_or_default();
                write_lost(dir, &name, &windows)
            })
            .await;
        if let Some(Err(_)) = written {
            tracing::warn!(agent = %agent, "could not keep the lost main windows");
        }
    }

    /// Counts the bound session `ctx` as a live main connection when it is an interactive main agent that registered with `tags` from its handshake, and returns its link; `None` for every other session. Unless `connection` keeps the others or is a replay, it takes over the agent's other live connections. A connection of the same Claude Code process is closed without a notice. Each connection of another process is recorded as a lost window and closed; once it has ended, or after [`CLOSE_WAIT`], the old session's inbox sockets registered up to its start, except the new session's own inbox, get [`taken_over_notice`] as their last notice and are dropped. An old session without an inbox socket gets no text. A connection whose peer is already gone is forgotten the same way, so it never stands in the new session's way.
    pub async fn enter_main_connection(
        &self,
        ctx: &SessionContext,
        tags: &[Tag],
        connection: &MainConnection,
    ) -> Result<Option<MainLink>, AgentError> {
        let Some(agent) = &ctx.agent else {
            return Ok(None);
        };
        if !self
            .is_interactive_main(ctx, agent, tags, TagOrigin::Handshake)
            .await?
        {
            return Ok(None);
        }
        let now = self.clock.now();
        let started_at = agents::find_session(self.store.read(), ctx.session_id)
            .await?
            .map_or(now, |session| session.started_at);
        let (link, old) =
            self.main_sessions
                .enter(ctx.session_id, agent, started_at, connection, now);
        let mut taken = 0;
        for Replaced { live, taken: lost } in old {
            if !lost {
                live.close.notify_one();
                continue;
            }
            taken += 1;
            if let Some(inbox) = &live.inbox {
                self.lose(agent, inbox.clone(), now).await;
            }
            live.close.notify_one();
            let service = self.clone();
            let agent = agent.clone();
            let keep = connection.inbox.clone();
            tokio::spawn(async move {
                let _ = tokio::time::timeout(CLOSE_WAIT, live.ended).await;
                let retired = service
                    .push
                    .retire_registered_by(
                        &agent,
                        live.started_at,
                        keep.as_deref(),
                        &taken_over_notice(now),
                    )
                    .await;
                for socket in retired {
                    if live.inbox.as_ref() != Some(&socket) {
                        service.lose(&agent, socket, now).await;
                    }
                }
            });
        }
        if taken > 0 {
            tracing::info!(agent = %agent, closed = taken, "a new main session took over");
        }
        Ok(Some(link))
    }
}
