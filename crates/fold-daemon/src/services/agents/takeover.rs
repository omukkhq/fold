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

/// The notice a main session gets when a newer main session, of `fld claude` or `fld omp`, took it over at `at`, once fold has closed its connection. It fits a session push notice.
pub fn taken_over_notice(at: Timestamp) -> String {
    format!(
        "fold: a newer main session took over this main session at {}. Close this window and continue in the new session: this window gets no fold notices or fold tools.",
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

/// What identifies one adapter connection of a main session across its reconnects. Claude Code names its inbox socket after its own process, and fold's omp extension serves one socket for the whole omp process, so the inbox identifies the window's process: a new `fld mcp` of the same process has another pid and the same inbox, and a new `fld claude` or `fld omp` has another inbox. Without an inbox, the pid of `fld mcp` identifies it.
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

/// A main window that a newer session took over: its inbox socket, the socket file's inode at the takeover, and when. A new process that gets the same socket path has another inode, so the record never stands for it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct LostWindow {
    socket: PathBuf,
    inode: u64,
    at: Timestamp,
}

/// The live adapter connections of the project's interactive main sessions, by session row id, the omp main windows that entered before their first adapter connection, and the windows that a newer session took over. Only one window works as the main agent unless a handshake or an omp window asks to keep the others.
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
    /// The omp main windows of each agent that entered through their session-start hook. omp starts a window's `fld mcp` only at its first fold tool call, so a window counts as live from its start without a connection. They are kept in the daemon's folder of the project's push targets too, so a restarted daemon still knows them: a window that it did not know would otherwise take the main role back with its first fold tool call.
    windows: HashMap<AgentName, Vec<Window>>,
    /// The (pid, inbox) of each closed connection with the time of its takeover, newest last.
    taken_over: VecDeque<(u32, Option<PathBuf>, Timestamp)>,
    /// The lost windows of each agent, newest last. They are kept in the daemon's folder of the project's push targets too, so a restarted daemon still knows them.
    lost: HashMap<AgentName, Vec<LostWindow>>,
    /// The agents whose kept lost windows and omp main windows were read since the daemon started.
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

/// An omp main window that entered before its adapter connected: its inbox socket and the socket file's inode when it entered.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Window {
    inbox: PathBuf,
    inode: u64,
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

    /// How many omp main windows of `agent` count as live without an adapter connection of their own.
    pub(super) fn unconnected_windows(&self, agent: &AgentName) -> usize {
        let state = self.lock();
        state.windows.get(agent).map_or(0, |windows| {
            windows
                .iter()
                .filter(|window| {
                    !state.live.values().any(|live| {
                        &live.agent == agent
                            && live.inbox.as_deref() == Some(window.inbox.as_path())
                    })
                })
                .count()
        })
    }

    /// How many omp main windows of `agent` count as live.
    pub fn window_count(&self, agent: &AgentName) -> usize {
        self.lock().windows.get(agent).map_or(0, Vec::len)
    }

    fn is_live_inbox(&self, agent: &AgentName, socket: &Path) -> bool {
        let state = self.lock();
        state
            .live
            .values()
            .any(|live| &live.agent == agent && live.inbox.as_deref() == Some(socket))
            || state
                .windows
                .get(agent)
                .is_some_and(|windows| windows.iter().any(|window| window.inbox == socket))
    }

    /// The inbox sockets of the omp main windows of `agent`.
    pub(super) fn windows_of(&self, agent: &AgentName) -> Vec<PathBuf> {
        self.lock()
            .windows
            .get(agent)
            .map(|windows| windows.iter().map(|window| window.inbox.clone()).collect())
            .unwrap_or_default()
    }

    /// Forgets the omp main windows of `agent` whose process no longer holds the socket they entered with: the file is gone or another, or nobody listens on it, as after a crash that left the file. The check connects and closes without a line, which the window's extension drops. Returns whether it forgot one. Blocking.
    pub(super) fn prune_windows(&self, agent: &AgentName) -> bool {
        let known = self.lock().windows.get(agent).cloned().unwrap_or_default();
        let gone: Vec<Window> = known
            .into_iter()
            .filter(|window| {
                socket_inode(&window.inbox) != Some(window.inode)
                    || std::os::unix::net::UnixStream::connect(&window.inbox).is_err_and(|error| {
                        matches!(
                            error.kind(),
                            io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
                        )
                    })
            })
            .collect();
        if gone.is_empty() {
            return false;
        }
        let mut state = self.lock();
        if let Some(windows) = state.windows.get_mut(agent) {
            windows.retain(|window| !gone.contains(window));
            if windows.is_empty() {
                state.windows.remove(agent);
            }
        }
        drop(state);
        self.changed.notify_waiters();
        true
    }

    /// Counts the omp main window with the inbox `inbox` of `agent` as live and, unless `keep_others`, removes the agent's live connections of other processes and its other windows in one step, remembering those connections as taken over at `now`. A live connection with the same inbox is the window's own adapter and stays.
    fn enter_window(
        &self,
        agent: &AgentName,
        inbox: &Path,
        inode: u64,
        keep_others: bool,
        now: Timestamp,
    ) -> (Vec<Replaced>, Vec<PathBuf>) {
        let mut state = self.lock();
        let mut old = Vec::new();
        let mut lost = Vec::new();
        if !keep_others {
            let ids: Vec<i64> = state
                .live
                .iter()
                .filter(|(_, live)| &live.agent == agent && live.inbox.as_deref() != Some(inbox))
                .map(|(id, _)| *id)
                .collect();
            for id in ids {
                if let Some(live) = state.live.remove(&id) {
                    state
                        .taken_over
                        .push_back((live.pid, live.inbox.clone(), now));
                    if state.taken_over.len() > TAKEN_OVER_KEPT {
                        state.taken_over.pop_front();
                    }
                    old.push(Replaced { live, taken: true });
                }
            }
            if let Some(windows) = state.windows.get_mut(agent) {
                lost.extend(
                    windows
                        .iter()
                        .filter(|window| window.inbox != inbox)
                        .map(|window| window.inbox.clone()),
                );
                windows.retain(|window| window.inbox == inbox);
            }
        }
        let windows = state.windows.entry(agent.clone()).or_default();
        windows.retain(|window| window.inbox != inbox);
        windows.push(Window {
            inbox: inbox.to_path_buf(),
            inode,
        });
        drop(state);
        self.changed.notify_waiters();
        (old, lost)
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
    ) -> (MainLink, Vec<Replaced>, Vec<PathBuf>) {
        let close = Arc::new(Notify::new());
        let (ended_tx, ended) = oneshot::channel();
        let mut state = self.lock();
        let mut old = Vec::new();
        let mut lost = Vec::new();
        if connection.takes_over() {
            if let Some(windows) = state.windows.get_mut(agent) {
                lost.extend(
                    windows
                        .iter()
                        .filter(|window| connection.inbox.as_ref() != Some(&window.inbox))
                        .map(|window| window.inbox.clone()),
                );
                windows.retain(|window| connection.inbox.as_ref() == Some(&window.inbox));
                if windows.is_empty() {
                    state.windows.remove(agent);
                }
            }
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
        (link, old, lost)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

fn taken_over(at: Timestamp) -> AgentError {
    FoldError::new(
        codes::MAIN_SESSION_TAKEN_OVER,
        format!(
            "a newer main session took over this main session at {}",
            clock_time(at)
        ),
    )
    .with_hint("continue in the new session, or start this one again with `fld claude --keep-others` or `fld omp --keep-others`")
    .into()
}

fn lost_file(agent: &AgentName) -> String {
    format!("{agent}.lost.json")
}

fn windows_file(agent: &AgentName) -> String {
    format!("{agent}.windows.json")
}

fn read_kept<T: serde::de::DeserializeOwned>(dir: &Path, file: &str) -> io::Result<Vec<T>> {
    match read_private(&dir.join(file))? {
        Some(bytes) => {
            serde_json::from_slice(&bytes).map_err(|_| io::Error::from(io::ErrorKind::InvalidData))
        }
        None => Ok(Vec::new()),
    }
}

/// Writes `items` atomically in place of the file, or removes the file when there are none.
fn write_kept<T: Serialize>(dir: &Path, file: &str, items: &[T]) -> io::Result<()> {
    if items.is_empty() {
        return match std::fs::remove_file(dir.join(file)) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        };
    }
    let bytes = serde_json::to_vec(items).map_err(io::Error::other)?;
    write_private(dir, file, &bytes)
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
        self.load_lost(agent).await;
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

    /// Reads the agent's kept lost windows and omp main windows once since the daemon started. A kept omp window whose process no longer holds its socket file is dropped. A file that cannot be read is logged with the agent alone and counts as empty.
    pub(super) async fn load_lost(&self, agent: &AgentName) {
        if self.main_sessions.lock().loaded.contains(agent) {
            return;
        }
        let name = agent.clone();
        let read = self
            .push
            .in_kept_folder(move |dir| {
                let lost = read_kept::<LostWindow>(dir, &lost_file(&name));
                let windows = read_kept::<Window>(dir, &windows_file(&name)).map(|windows| {
                    windows
                        .into_iter()
                        .filter(|window| socket_inode(&window.inbox) == Some(window.inode))
                        .collect::<Vec<_>>()
                });
                Ok((lost, windows))
            })
            .await;
        let (kept, kept_windows) = match read {
            Some(Ok((lost, windows))) => (lost, windows),
            Some(Err(error)) => (Err(error), Ok(Vec::new())),
            None => (Ok(Vec::new()), Ok(Vec::new())),
        };
        let kept = kept.unwrap_or_else(|_| {
            tracing::warn!(agent = %agent, "could not read the kept lost main windows");
            Vec::new()
        });
        let kept_windows = kept_windows.unwrap_or_else(|_| {
            tracing::warn!(agent = %agent, "could not read the kept omp main windows");
            Vec::new()
        });
        let mut state = self.main_sessions.lock();
        if !state.loaded.insert(agent.clone()) {
            return;
        }
        if !kept_windows.is_empty() {
            let windows = state.windows.entry(agent.clone()).or_default();
            for window in kept_windows {
                if !windows.iter().any(|known| known.inbox == window.inbox) {
                    windows.push(window);
                }
            }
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
                write_kept(dir, &lost_file(&name), &windows)
            })
            .await;
        if let Some(Err(_)) = written {
            tracing::warn!(agent = %agent, "could not keep the lost main windows");
        }
    }

    /// Writes the agent's omp main windows as memory holds them when the write runs, under the folder's lock, as [`AgentService::keep_lost`] does.
    pub(super) async fn keep_windows(&self, agent: &AgentName) {
        let name = agent.clone();
        let sessions = Arc::clone(&self.main_sessions);
        let written = self
            .push
            .in_kept_folder(move |dir| {
                let windows = sessions
                    .lock()
                    .windows
                    .get(&name)
                    .cloned()
                    .unwrap_or_default();
                write_kept(dir, &windows_file(&name), &windows)
            })
            .await;
        if let Some(Err(_)) = written {
            tracing::warn!(agent = %agent, "could not keep the omp main windows");
        }
    }

    /// Counts the bound session `ctx` as a live main connection when it is an interactive main agent that registered with `tags` from its handshake, and returns its link; `None` for every other session. Unless `connection` keeps the others or is a replay, it takes over the agent's other live connections and its omp main windows of other processes (see [`AgentService::retire`]). A connection of the same process is closed without a notice. A connection whose peer is already gone is forgotten the same way, so it never stands in the new session's way.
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
        self.load_lost(agent).await;
        let (link, old, windows) =
            self.main_sessions
                .enter(ctx.session_id, agent, started_at, connection, now);
        if !windows.is_empty() {
            self.keep_windows(agent).await;
        }
        self.retire(agent, old, windows, connection.inbox.as_deref(), now)
            .await;
        Ok(Some(link))
    }

    /// The session-start hook of an omp main window, which may have no adapter connection yet: omp starts `fld mcp` only at the window's first fold tool call, so the takeover happens here. A window that a newer session already took over takes nothing back and gets when it lost the role. Otherwise the window with the inbox `socket` counts as a live main window of `agent` until a newer session takes it over or its process gives up the socket, and, unless `keep_others`, it takes over the agent's live connections and windows of other processes as a handshake does. Refused for an agent that fold runs as a worker, and for a socket that nothing holds.
    pub async fn enter_main_window(
        &self,
        agent: &AgentName,
        socket: &Path,
        keep_others: bool,
    ) -> Result<MainWindowEntry, AgentError> {
        check_socket(socket)?;
        if let Some(at) = self.lost_at(agent, socket).await {
            return Ok(MainWindowEntry {
                lost_at: Some(at),
                taken_over: 0,
            });
        }
        let mut conn = self
            .store
            .read()
            .acquire()
            .await
            .map_err(fold_store::StoreError::from)?;
        let worker = agents::find_worker_process(&mut conn, agent).await?;
        drop(conn);
        if worker.is_some() {
            return Err(FoldError::new(
                codes::MAIN_SUPERVISED,
                format!("fold runs {agent} as a worker, so no omp window works as it"),
            )
            .with_hint("start the omp main window with the main agent's own name")
            .into());
        }
        let path = socket.to_path_buf();
        let inode = tokio::task::spawn_blocking(move || socket_inode(&path))
            .await
            .ok()
            .flatten()
            .ok_or_else(|| {
                FoldError::new(
                    codes::INVALID_PUSH_TARGET,
                    "no inbox socket is bound at the window's socket path",
                )
                .with_hint("start the window again with `fld omp`, which binds its inbox")
            })?;
        let now = self.clock.now();
        let (old, windows) =
            self.main_sessions
                .enter_window(agent, socket, inode, keep_others, now);
        self.keep_windows(agent).await;
        let taken_over = old.iter().filter(|replaced| replaced.taken).count() + windows.len();
        self.retire(agent, old, windows, Some(socket), now).await;
        Ok(MainWindowEntry {
            lost_at: None,
            taken_over: u64::try_from(taken_over).unwrap_or(u64::MAX),
        })
    }

    /// Ends what a new main session took over at `now`. Each connection `old` of another process is recorded as a lost window and closed; once it has ended, or after [`CLOSE_WAIT`], the old session's inbox sockets registered up to its start, except the new session's own inbox `keep`, get [`taken_over_notice`] as their last notice and are dropped. Each omp window of `windows` is recorded as lost at once, and every inbox socket of the agent registered up to `now`, except `keep`, gets the notice and is dropped. An old session without an inbox socket gets no text.
    async fn retire(
        &self,
        agent: &AgentName,
        old: Vec<Replaced>,
        windows: Vec<PathBuf>,
        keep: Option<&Path>,
        now: Timestamp,
    ) {
        let mut taken = windows.len();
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
            let keep = keep.map(Path::to_path_buf);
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
        if !windows.is_empty() {
            for inbox in &windows {
                self.lose(agent, inbox.clone(), now).await;
            }
            let retired = self
                .push
                .retire_registered_by(agent, now, keep, &taken_over_notice(now))
                .await;
            for socket in retired {
                if !windows.contains(&socket) {
                    self.lose(agent, socket, now).await;
                }
            }
        }
        if taken > 0 {
            tracing::info!(agent = %agent, closed = taken, "a new main session took over");
        }
    }
}

/// What [`AgentService::enter_main_window`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MainWindowEntry {
    /// When a newer main session took the window over; it then took nothing over itself.
    pub lost_at: Option<Timestamp>,
    /// How many live connections and windows of other processes it took over.
    pub taken_over: u64,
}
