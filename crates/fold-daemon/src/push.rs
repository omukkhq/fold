use std::borrow::Cow;
use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::io::{self, Read as _};
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::Duration;

use fold_core::carry::MAX_CARRIED_LEN;
use fold_core::events::types;
use fold_core::push::{
    MAX_NOTICE_LEN, MAX_REQUEST_NOTICE_LEN, Notice, PushContext, is_pushed, needs_no_action,
    notice_for, request_of,
};
use fold_core::requests::{Requester, deputy};
use fold_core::{
    AgentName, Clock, Event, FoldError, LiveEvent, MessageId, TaskId, TaskKind, TaskStatus,
    Timestamp, codes,
};
use fold_store::reviews;
use fold_store::tasks::{claims, requests};
use fold_store::{Store, StoreError, agents, events, tasks};
use fold_vcs::atomic::write_atomic_private;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::io::AsyncWriteExt;
use tokio::net::UnixStream;
use tokio::sync::Notify;
use tokio::sync::broadcast::error::RecvError;

use crate::jobs::ProjectTask;
use crate::services::events::{BusMessage, EventBus};
use crate::support::lock;

/// The newest sockets kept per agent. One agent rarely runs more sessions at once.
pub const MAX_TARGETS: usize = 4;

/// The most agents a session's inbox waits for before the project knows them; one more drops the oldest.
pub const MAX_PENDING: usize = 16;

/// Notices waiting for one socket; a full queue drops its oldest notice.
pub const QUEUE_LEN: usize = 16;

pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);

/// The longest a notice that needs no action waits in a main agent's digest before fold sends the digest by itself.
pub const DIGEST_WAIT_MS: i64 = 15 * 60 * 1000;

/// How often the delivery task looks at the clock for a digest that is due. It is short against [`DIGEST_WAIT_MS`], so a digest goes out at most this much late.
pub const DIGEST_TICK: Duration = Duration::from_secs(30);

/// The most notices one digest names; it counts the rest.
pub const DIGEST_ITEMS: usize = 20;

pub const WRITE_TIMEOUT: Duration = Duration::from_secs(2);

/// The longest inbox token accepted. A Claude Code token is 32 hex characters.
pub const MAX_TOKEN_LEN: usize = 512;

/// A session's inbox token. It has no `Display` and a redacted `Debug`, so it cannot reach a log line or a message by formatting.
#[derive(Clone)]
pub struct PushToken(Arc<str>);

impl PushToken {
    /// Refuses an empty token and one longer than [`MAX_TOKEN_LEN`] bytes with `invalid_push_target`.
    pub fn parse(token: &str) -> Result<PushToken, FoldError> {
        if token.is_empty() || token.len() > MAX_TOKEN_LEN {
            return Err(invalid_target(format!(
                "the token must be 1 to {MAX_TOKEN_LEN} bytes"
            )));
        }
        Ok(PushToken(token.into()))
    }
}

impl std::fmt::Debug for PushToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PushToken(<redacted>)")
    }
}

/// Refuses a relative socket path with `invalid_push_target`.
pub fn check_socket(socket: &Path) -> Result<(), FoldError> {
    if socket.is_absolute() {
        Ok(())
    } else {
        Err(invalid_target("the socket path must be absolute"))
    }
}

fn invalid_target(message: impl Into<String>) -> FoldError {
    FoldError::new(codes::INVALID_PUSH_TARGET, message).with_hint(
        "send the session's inbox socket and token: CLAUDE_CODE_MESSAGING_SOCKET and CLAUDE_CODE_MESSAGING_TOKEN in Claude Code, FOLD_OMP_INBOX and FOLD_OMP_INBOX_KEY in an omp main window",
    )
}

/// Opens a connection to a session's inbox socket. Production uses [`UnixStream::connect`]; a test can stand in a connection that never opens.
pub type Connect = Arc<
    dyn Fn(PathBuf) -> Pin<Box<dyn Future<Output = io::Result<UnixStream>> + Send>> + Send + Sync,
>;

fn unix_connect() -> Connect {
    Arc::new(|path| Box::pin(async move { UnixStream::connect(path).await }))
}

/// Hands one notice text to a supervised worker's stdin as a user turn, with the receipt of the messages the text gives in full; it returns false once the worker's process is gone.
pub type StdinSink = Arc<dyn Fn(&str, Option<Receipt>) -> bool + Send + Sync>;

/// What a notice on a worker's stdin owes the messages it carries. A write to stdin proves only that Claude Code queued the text: a process that ends before the turn, or a turn that ends at a usage limit or without reaching the model, never showed it to the model. So the messages it gives in full stay unread until the supervisor reports with [`Receipt::taken`] that the model answered the turn that carried them. A receipt that ends untaken, by [`Receipt::dropped`] or by its drop, takes back the delivery and push marks its notice wrote, so the wakes, the Stop hook and the start of a stopped worker carry those messages again: a message can come twice, never not at all. [`Receipt::forget`] keeps the marks, for a process that the daemon's own stop let go of, whose next start points the worker to its inbox.
pub struct Receipt {
    targets: Weak<Inner>,
    agent: AgentName,
    read: Vec<MessageId>,
    marks: Vec<Marks>,
    seq: u64,
    settled: bool,
}

/// The marks one notice wrote: the rows it carried, the messages that got `pushed_at`, and the time it wrote them, which its push task sends once the write is done, `None` when it wrote nothing.
struct Marks {
    rows: Vec<i64>,
    pushed: Vec<MessageId>,
    written: tokio::sync::watch::Receiver<Option<Option<Timestamp>>>,
}

impl Marks {
    /// The time the notice's marks were written, once its push task has written them; `None` when it wrote none or ended first.
    async fn written_at(mut self) -> Option<Timestamp> {
        match self.written.wait_for(Option::is_some).await {
            Ok(at) => at.flatten(),
            Err(_) => None,
        }
    }
}

impl Receipt {
    /// Marks the messages that the turn gave in full read, as the model answered the turn that carried them.
    pub async fn taken(mut self) {
        self.settled = true;
        let Some(recorder) = self
            .targets
            .upgrade()
            .and_then(|inner| inner.recorder.get().cloned())
        else {
            return;
        };
        if self.read.is_empty() {
            return;
        }
        let now = recorder.clock.now();
        if let Err(error) = crate::services::messages::record_pushed(
            &recorder.store,
            &self.agent,
            &[],
            &[],
            &self.read,
            now,
        )
        .await
        {
            tracing::warn!(agent = %self.agent, seq = self.seq, code = error.log_code(), "session push could not record the messages a worker's turn read");
        }
    }

    /// Takes back the marks of a notice whose turn the model never answered. Returns whether a message became undelivered again.
    pub async fn dropped(mut self) -> bool {
        self.settled = true;
        undo(
            self.targets.clone(),
            self.agent.clone(),
            std::mem::take(&mut self.marks),
            self.seq,
        )
        .await
    }

    /// Settles the receipt without a write: its messages keep their marks and stay unread.
    pub fn forget(mut self) {
        self.settled = true;
    }

    /// One receipt for one turn that joins the texts of `receipts`, in their order; `None` without any.
    pub fn join(receipts: impl IntoIterator<Item = Receipt>) -> Option<Receipt> {
        let mut joined: Option<Receipt> = None;
        for mut receipt in receipts {
            receipt.settled = true;
            let read = std::mem::take(&mut receipt.read);
            let marks = std::mem::take(&mut receipt.marks);
            match &mut joined {
                Some(first) => {
                    first.read.extend(read);
                    first.marks.extend(marks);
                }
                None => {
                    joined = Some(Receipt {
                        targets: receipt.targets.clone(),
                        agent: receipt.agent.clone(),
                        read,
                        marks,
                        seq: receipt.seq,
                        settled: false,
                    });
                }
            }
        }
        joined
    }
}

impl Drop for Receipt {
    fn drop(&mut self) {
        if self.settled || self.marks.is_empty() {
            return;
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        runtime.spawn(undo(
            self.targets.clone(),
            self.agent.clone(),
            std::mem::take(&mut self.marks),
            self.seq,
        ));
    }
}

/// [`Receipt::dropped`]: one write for every notice of the receipt, after each notice's own write.
async fn undo(targets: Weak<Inner>, agent: AgentName, marks: Vec<Marks>, seq: u64) -> bool {
    let mut written = Vec::new();
    for mark in marks {
        let (rows, pushed) = (mark.rows.clone(), mark.pushed.clone());
        if let Some(at) = mark.written_at().await {
            written.push((rows, pushed, at));
        }
    }
    let Some(recorder) = targets
        .upgrade()
        .and_then(|inner| inner.recorder.get().cloned())
    else {
        return false;
    };
    if written.is_empty() {
        return false;
    }
    let store = recorder.store.clone();
    let result = store
        .write(async |tx| {
            let mut changed = 0;
            for (rows, pushed, at) in &written {
                changed +=
                    fold_store::messages::unmark_pushed(tx, &agent, pushed, rows, *at).await?;
            }
            Ok::<_, StoreError>(changed)
        })
        .await;
    match result {
        Ok(changed) => changed > 0,
        Err(error) => {
            tracing::warn!(agent = %agent, seq, code = error.log_code(), "session push could not take back the marks of a notice that no turn read");
            false
        }
    }
}

/// How an agent's notices reach it now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PushReach {
    /// The agent's supervised worker process takes them on its stdin.
    Stdin,
    /// A session's inbox socket took the last notice posted to it, or has had none posted yet.
    Socket,
    /// The last post to every inbox socket of the agent failed.
    Failing,
    /// The agent has no inbox socket and no worker process, so it sees a message only when it reads its inbox.
    Unreachable,
}

impl PushReach {
    /// A notice queued now reaches the agent unless its post fails.
    pub fn reachable(self) -> bool {
        matches!(self, PushReach::Stdin | PushReach::Socket)
    }
}

/// The inbox sockets of one project's agents and the stdin of each worker process fold supervises. They are keyed by agent rather than by session because the session-start hook runs before the adapter connects. Each socket has its own queue and sender task, so a slow socket never holds up another agent's socket or the bus; the sockets of one agent take turns only for a notice that carries messages. A socket reported for an agent the project does not know yet waits in memory until a session's adapter registers that agent. With a folder from [`PushTargets::keep_files_in`], the newest socket and token of each registered agent are also kept there, so the daemon reaches the session again after it restarts.
#[derive(Clone)]
pub struct PushTargets {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for PushTargets {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PushTargets").finish_non_exhaustive()
    }
}

impl Default for PushTargets {
    fn default() -> Self {
        Self::new()
    }
}

struct Inner {
    agents: Mutex<HashMap<AgentName, Vec<Target>>>,
    /// One per supervised worker. A session ending never clears it: the worker's adapter session can reconnect while its process lives, and only the supervisor removes it when the process ends.
    stdin: Mutex<HashMap<AgentName, Arc<Queue>>>,
    connect: Connect,
    /// The inbox reported for each agent the project does not know yet, by the session-start hook or the adapter's handshake.
    pending: Mutex<HashMap<AgentName, Pending>>,
    /// One turn per agent that its socket senders hold from reading the messages a notice carries until its post is recorded, so two sessions of one agent never carry the same message.
    turns: Mutex<HashMap<AgentName, Arc<tokio::sync::Mutex<()>>>>,
    /// Unset keeps the targets in memory only.
    files: OnceLock<TargetFiles>,
    /// Unset records no push time.
    recorder: OnceLock<Recorder>,
    /// The notices that need no action and wait for each main agent's next post.
    digests: Mutex<HashMap<AgentName, Digest>>,
    /// The agents whose worker process fold started beyond the worker limits only to answer a message: no notice of owed work reaches them, see [`PushTargets::hold_owed_work`].
    answer_only: Mutex<HashSet<AgentName>>,
}

/// The notices one main agent gets later: with its next notice that needs action, or alone once the oldest waited [`DIGEST_WAIT_MS`].
struct Digest {
    since: Timestamp,
    items: Vec<String>,
    /// The notices past [`DIGEST_ITEMS`], counted only.
    more: usize,
    /// The event of the newest notice, for the log line of a failed post.
    seq: u64,
}

impl Digest {
    /// One line: `fold digest, no action needed (3): ... | ... | ...`, each item a notice without its `fold: ` start.
    fn text(&self) -> String {
        let count = self.items.len() + self.more;
        let mut text = format!(
            "fold digest, no action needed ({count}): {}",
            self.items.join(" | ")
        );
        if self.more > 0 {
            text.push_str(&format!(" | and {} more", self.more));
        }
        text
    }
}

/// Where a notice about a message that got through is recorded, as the recipients' `pushed_at`, and the bus that tells the web after the commit.
#[derive(Clone)]
struct Recorder {
    store: Store,
    clock: Arc<dyn Clock>,
    bus: EventBus,
}

struct Pending {
    socket: PathBuf,
    token: PushToken,
    at: Timestamp,
}

/// The daemon's own folder for one project's kept targets and the other records the daemon keeps next to them, outside every project folder, so no workspace, check or tree of the project reaches it by a relative path. One lock serialises every file operation in it, so a removal never takes a file that a newer session wrote in the meantime.
#[derive(Clone)]
struct TargetFiles {
    dir: PathBuf,
    lock: Arc<Mutex<()>>,
}

impl TargetFiles {
    /// Runs `work` on the blocking pool while it holds the folder's lock.
    async fn run<T: Send + 'static>(
        &self,
        work: impl FnOnce(&Path) -> io::Result<T> + Send + 'static,
    ) -> io::Result<T> {
        let files = self.clone();
        tokio::task::spawn_blocking(move || {
            let _guard = lock(&files.lock);
            work(&files.dir)
        })
        .await
        .unwrap_or_else(|error| Err(io::Error::other(error)))
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        for target in lock(&self.agents).drain().flat_map(|(_, targets)| targets) {
            target.queue.close();
        }
        for (_, queue) in lock(&self.stdin).drain() {
            queue.close();
        }
    }
}

struct Target {
    socket: PathBuf,
    queue: Arc<Queue>,
    /// When the path was first registered. A restarted session has a new path, so this is when its session started.
    registered_at: Timestamp,
}

impl PushTargets {
    pub fn new() -> Self {
        Self::with_connector(unix_connect())
    }

    pub fn with_connector(connect: Connect) -> Self {
        Self {
            inner: Arc::new(Inner {
                agents: Mutex::new(HashMap::new()),
                stdin: Mutex::new(HashMap::new()),
                connect,
                pending: Mutex::new(HashMap::new()),
                turns: Mutex::new(HashMap::new()),
                files: OnceLock::new(),
                recorder: OnceLock::new(),
                digests: Mutex::new(HashMap::new()),
                answer_only: Mutex::new(HashSet::new()),
            }),
        }
    }

    /// Records in `store` when a notice about a message reaches the recipient's agent, from now on, and sends `message.pushed` on `bus` once the first time is committed. The first call decides.
    pub fn record_pushes_in(&self, store: Store, clock: Arc<dyn Clock>, bus: EventBus) {
        let _ = self.inner.recorder.set(Recorder { store, clock, bus });
    }

    /// Keeps each registered agent's newest socket and token in `dir`, the daemon's folder for this project, from now on. The first call decides; the project's open makes it before any session can reach the targets.
    pub fn keep_files_in(&self, dir: PathBuf) {
        let _ = self.inner.files.set(TargetFiles {
            dir,
            lock: Arc::new(Mutex::new(())),
        });
    }

    /// Holds the inbox of a session whose agent the project does not know yet, in place of an earlier one for the same name, until [`PushTargets::restore`] registers it. Nothing goes to disk.
    pub fn hold(&self, agent: &AgentName, socket: PathBuf, token: PushToken, at: Timestamp) {
        let mut pending = lock(&self.inner.pending);
        pending.insert(agent.clone(), Pending { socket, token, at });
        if pending.len() > MAX_PENDING
            && let Some(oldest) = pending
                .iter()
                .min_by_key(|(_, held)| held.at)
                .map(|(name, _)| name.clone())
        {
            pending.remove(&oldest);
        }
    }

    /// Runs `work` on the blocking pool in the project's folder of kept targets while it holds the folder's lock, so other records of the daemon can live next to the targets; `None` without a folder from [`PushTargets::keep_files_in`].
    pub(crate) async fn in_kept_folder<T: Send + 'static>(
        &self,
        work: impl FnOnce(&Path) -> io::Result<T> + Send + 'static,
    ) -> Option<io::Result<T>> {
        let files = self.inner.files.get()?;
        Some(files.run(work).await)
    }

    /// Writes the agent's socket and token to its file, in place of an earlier session's. A failure is logged with the agent alone and leaves the earlier file.
    pub async fn keep(&self, agent: &AgentName, socket: &Path, token: &PushToken) {
        let Some(files) = self.inner.files.get() else {
            return;
        };
        let (name, socket, token) = (agent.clone(), socket.to_path_buf(), token.clone());
        let written = files
            .run(move |dir| write_target(dir, &name, &socket, &token))
            .await;
        if written.is_err() {
            tracing::warn!(agent = %agent, "session push could not keep the session's inbox socket");
        }
    }

    /// Registers the agent's held inbox, else the socket kept in its file, as a target registered at `at`, and keeps a held one in the file. A kept socket that is gone or that nobody listens on has its file removed. A socket the agent has already counts from `at` when that is later, so the end of an earlier session leaves it. A file that cannot be read is left and logged with the agent alone. Returns whether a target was added.
    pub async fn restore(&self, agent: &AgentName, at: Timestamp) -> bool {
        let held = lock(&self.inner.pending).remove(agent);
        if let Some(held) = held {
            if self.advance(agent, &held.socket, at) {
                return false;
            }
            self.keep(agent, &held.socket, &held.token).await;
            self.register(agent, held.socket, held.token, at);
            return true;
        }
        let Some(files) = self.inner.files.get() else {
            return false;
        };
        let name = agent.clone();
        let read = files.run(move |dir| read_live_target(dir, &name)).await;
        let (socket, token) = match read {
            Ok(Some(target)) => target,
            Ok(None) => return false,
            Err(_) => {
                tracing::warn!(agent = %agent, "session push could not read the kept inbox socket");
                return false;
            }
        };
        if self.advance(agent, &socket, at) {
            return false;
        }
        self.register(agent, socket, token, at);
        true
    }

    /// Removes the temporary files that a write cut short left in the project's folder.
    pub async fn sweep(&self) {
        let Some(files) = self.inner.files.get() else {
            return;
        };
        if files.run(remove_temporary).await.is_err() {
            tracing::warn!("session push could not clear its temporary files");
        }
    }

    /// Moves the registration of the agent's `socket` forward to `at`, when it is later. Returns whether the agent has the socket.
    fn advance(&self, agent: &AgentName, socket: &Path, at: Timestamp) -> bool {
        let mut agents = lock(&self.inner.agents);
        let Some(target) = agents
            .get_mut(agent)
            .and_then(|targets| targets.iter_mut().find(|target| target.socket == socket))
        else {
            return false;
        };
        target.registered_at = target.registered_at.max(at);
        true
    }

    /// Removes the agent's file when it still names `socket`, whose session has gone.
    async fn drop_file(&self, agent: &AgentName, socket: &Path) {
        let Some(files) = self.inner.files.get() else {
            return;
        };
        let (name, socket) = (agent.clone(), socket.to_path_buf());
        if files
            .run(move |dir| remove_target(dir, &name, &socket))
            .await
            .is_err()
        {
            tracing::warn!(agent = %agent, "session push could not remove the kept inbox socket");
        }
    }

    /// How a notice to the agent would travel now.
    pub fn reach(&self, agent: &AgentName) -> PushReach {
        if lock(&self.inner.stdin).contains_key(agent) {
            return PushReach::Stdin;
        }
        match lock(&self.inner.agents).get(agent) {
            Some(targets) if targets.iter().any(|target| !target.queue.failing()) => {
                PushReach::Socket
            }
            Some(targets) if !targets.is_empty() => PushReach::Failing,
            _ => PushReach::Unreachable,
        }
    }

    /// Adds the socket as the agent's newest target and starts its sender. The same path again takes the new token and keeps its waiting notices and its registration time; a fifth socket drops the oldest.
    pub fn register(&self, agent: &AgentName, socket: PathBuf, token: PushToken, now: Timestamp) {
        let mut agents = lock(&self.inner.agents);
        let targets = agents.entry(agent.clone()).or_default();
        let (pending, registered_at) =
            match targets.iter().position(|target| target.socket == socket) {
                Some(index) => {
                    let old = targets.remove(index);
                    (old.queue.take(), old.registered_at)
                }
                None => (VecDeque::new(), now),
            };
        if targets.len() == MAX_TARGETS {
            targets.remove(0).queue.close();
        }
        let queue = Arc::new(Queue::with_pending(pending));
        targets.push(Target {
            socket: socket.clone(),
            queue: Arc::clone(&queue),
            registered_at,
        });
        drop(agents);
        let turn = Arc::clone(lock(&self.inner.turns).entry(agent.clone()).or_default());
        let sender = Sender {
            agent: agent.clone(),
            socket,
            token,
            queue,
            turn,
            targets: Arc::downgrade(&self.inner),
            connect: Arc::clone(&self.inner.connect),
        };
        tokio::spawn(sender.run());
    }

    /// Sends the agent's notices to its worker process through `sink`, in order, in place of an earlier stdin target of the agent.
    pub fn register_stdin(&self, agent: &AgentName, sink: StdinSink) {
        let queue = Arc::new(Queue::default());
        if let Some(old) = lock(&self.inner.stdin).insert(agent.clone(), Arc::clone(&queue)) {
            old.close();
        }
        let targets = Arc::downgrade(&self.inner);
        let agent = agent.clone();
        tokio::spawn(async move {
            while let Some(notice) = queue.next().await {
                let Some(prepared) = prepare(&targets, &agent, &notice, true).await else {
                    continue;
                };
                let (written, receiver) = tokio::sync::watch::channel(None);
                let carries = !prepared.read.is_empty()
                    || !prepared.rows.is_empty()
                    || !prepared.messages.is_empty();
                let receipt = carries.then(|| Receipt {
                    targets: targets.clone(),
                    agent: agent.clone(),
                    read: prepared.read.clone(),
                    marks: vec![Marks {
                        rows: prepared.rows.clone(),
                        pushed: prepared.messages.iter().map(|(id, _)| *id).collect(),
                        written: receiver,
                    }],
                    seq: notice.seq,
                    settled: false,
                });
                if !sink(&prepared.text, receipt) {
                    let _ = written.send(Some(None));
                    if let Some(inner) = targets.upgrade() {
                        PushTargets { inner }.clear_stdin_queue(&agent, &queue);
                    }
                    return;
                }
                let at = record(&targets, &agent, &notice, &prepared, &[]).await;
                let _ = written.send(Some(at));
            }
        });
    }

    /// Holds the notices of owed work from `agent` while its worker process answers beyond the worker limits: requested changes, a send-back, and fold's own message of work its proposal owes, which no notice or push carries to it (see [`crate::services::messages::is_owed_work_note`]). The work stays recorded, and the resume that fold owes the worker after its stop tells it. The supervisor ends the hold when the process ends.
    pub fn hold_owed_work(&self, agent: &AgentName) {
        lock(&self.inner.answer_only).insert(agent.clone());
    }

    pub fn release_owed_work(&self, agent: &AgentName) {
        lock(&self.inner.answer_only).remove(agent);
    }

    pub fn holds_owed_work(&self, agent: &AgentName) -> bool {
        lock(&self.inner.answer_only).contains(agent)
    }

    /// Drops the agent's stdin target, when its worker process has ended.
    pub fn clear_stdin(&self, agent: &AgentName) {
        if let Some(queue) = lock(&self.inner.stdin).remove(agent) {
            queue.close();
        }
    }

    fn clear_stdin_queue(&self, agent: &AgentName, queue: &Arc<Queue>) {
        let mut stdin = lock(&self.inner.stdin);
        if stdin
            .get(agent)
            .is_some_and(|current| Arc::ptr_eq(current, queue))
        {
            stdin.remove(agent);
        }
    }

    /// Drops every socket target of the agent and the notices waiting for them.
    pub fn clear(&self, agent: &AgentName) {
        let removed = lock(&self.inner.agents).remove(agent);
        for target in removed.into_iter().flatten() {
            target.queue.close();
        }
    }

    /// Drops the agent's targets registered at or before `at`, with their kept files. A session's hook registers before its adapter connects, so passing the start of an ending session drops its own socket and keeps one a newer session registered since.
    pub async fn clear_registered_by(&self, agent: &AgentName, at: Timestamp) {
        let mut removed: Vec<Target> = Vec::new();
        {
            let mut agents = lock(&self.inner.agents);
            if let Some(targets) = agents.get_mut(agent) {
                let (gone, kept) = std::mem::take(targets)
                    .into_iter()
                    .partition(|target| target.registered_at <= at);
                *targets = kept;
                removed = gone;
                if targets.is_empty() {
                    agents.remove(agent);
                }
            }
        }
        for target in removed {
            target.queue.close();
            self.drop_file(agent, &target.socket).await;
        }
    }

    /// Drops the agent's targets registered at or before `at`, except the socket `keep`, with their kept files, after each posts `farewell` as its last notice in place of the notices still waiting for it. A new main session that takes over passes the start of the session it replaces and its own inbox, so the old session learns why fold went quiet and only the new one gets notices from now on. Returns the sockets it dropped.
    pub async fn retire_registered_by(
        &self,
        agent: &AgentName,
        at: Timestamp,
        keep: Option<&Path>,
        farewell: &str,
    ) -> Vec<PathBuf> {
        if !postable(farewell, MAX_NOTICE_LEN) {
            tracing::error!(agent = %agent, "session push refused a malformed farewell");
            return Vec::new();
        }
        let mut removed: Vec<Target> = Vec::new();
        {
            let mut agents = lock(&self.inner.agents);
            if let Some(targets) = agents.get_mut(agent) {
                let (gone, kept) = std::mem::take(targets).into_iter().partition(|target| {
                    target.registered_at <= at && Some(target.socket.as_path()) != keep
                });
                *targets = kept;
                removed = gone;
                if targets.is_empty() {
                    agents.remove(agent);
                }
            }
        }
        let mut sockets = Vec::with_capacity(removed.len());
        for target in removed {
            target.queue.finish(Queued {
                text: Arc::from(farewell),
                seq: 0,
                about: None,
                head: None,
                digest: None,
            });
            self.drop_file(agent, &target.socket).await;
            sockets.push(target.socket);
        }
        sockets
    }

    /// Drops every socket target and every held inbox and leaves the kept files, for a daemon that stops or starts while the sessions may live on.
    pub fn clear_all(&self) {
        lock(&self.inner.pending).clear();
        let removed: Vec<Target> = lock(&self.inner.agents)
            .drain()
            .flat_map(|(_, targets)| targets)
            .collect();
        for target in removed {
            target.queue.close();
        }
    }

    /// The agent's sockets, oldest first.
    pub fn sockets(&self, agent: &AgentName) -> Vec<PathBuf> {
        lock(&self.inner.agents)
            .get(agent)
            .map(|targets| targets.iter().map(|target| target.socket.clone()).collect())
            .unwrap_or_default()
    }

    pub fn is_empty(&self) -> bool {
        lock(&self.inner.agents).is_empty() && lock(&self.inner.stdin).is_empty()
    }

    /// Queues each notice on its supervised worker's stdin, else on every socket of its agent: a worker's own session-start hook can report an inbox socket too, and the notice must reach the worker once. `seq` is the event the notice is about and goes into the log line of a failed post. A notice that is not one short line of envelope-safe text is dropped here.
    pub fn deliver(&self, notices: &[Notice], seq: u64) {
        self.queue(notices, seq, None, MAX_NOTICE_LEN);
    }

    /// [`PushTargets::deliver`] with notices of at most `longest` bytes; with `about`, the first post of each notice that gets through sets `pushed_at` on its agent's rows of that message.
    fn queue(&self, notices: &[Notice], seq: u64, about: Option<About>, longest: usize) {
        let agents = lock(&self.inner.agents);
        let stdin = lock(&self.inner.stdin);
        let mut digests = lock(&self.inner.digests);
        for notice in notices {
            if !postable(&notice.text, longest) {
                tracing::warn!(agent = %notice.agent, seq, "session push refused a malformed notice");
                continue;
            }
            let digest = digests
                .remove(&notice.agent)
                .map(|digest| Arc::from(digest.text()));
            if let Some(queue) = stdin.get(&notice.agent) {
                queue.push(Queued {
                    text: Arc::from(notice.text.as_str()),
                    seq,
                    about,
                    head: notice.carrier_head().map(Arc::from),
                    digest,
                });
                continue;
            }
            let targets = agents.get(&notice.agent).map_or(&[][..], Vec::as_slice);
            if targets.is_empty() {
                tracing::info!(agent = %notice.agent, seq, "session push has no inbox socket for the agent");
            }
            for target in targets {
                target.queue.push(Queued {
                    text: Arc::from(notice.text.as_str()),
                    seq,
                    about,
                    head: notice.carrier_head().map(Arc::from),
                    digest: digest.clone(),
                });
            }
        }
    }

    /// Keeps each notice for its agent's digest instead of posting it, for an agent that has a target now; a notice for an agent without one is dropped, as its post would be. `now` starts a new digest's wait.
    fn hold_for_digest(&self, notices: &[Notice], seq: u64, now: Timestamp) {
        let agents = lock(&self.inner.agents);
        let stdin = lock(&self.inner.stdin);
        let mut digests = lock(&self.inner.digests);
        for notice in notices {
            if !postable(&notice.text, MAX_NOTICE_LEN)
                || !(stdin.contains_key(&notice.agent) || agents.contains_key(&notice.agent))
            {
                continue;
            }
            let digest = digests.entry(notice.agent.clone()).or_insert(Digest {
                since: now,
                items: Vec::new(),
                more: 0,
                seq,
            });
            digest.seq = seq;
            if digest.items.len() < DIGEST_ITEMS {
                let item = notice.text.strip_prefix("fold: ").unwrap_or(&notice.text);
                digest.items.push(item.to_owned());
            } else {
                digest.more += 1;
            }
        }
    }

    /// How many notices wait in the agent's digest. A test hook: the integration tests wait on it, and the daemon never calls it.
    #[doc(hidden)]
    pub fn waiting_in_digest(&self, agent: &AgentName) -> usize {
        lock(&self.inner.digests)
            .get(agent)
            .map_or(0, |digest| digest.items.len() + digest.more)
    }

    /// Posts each digest whose oldest notice waited [`DIGEST_WAIT_MS`] by `now`, alone, as one notice. Returns how many it posted.
    pub fn send_due_digests(&self, now: Timestamp) -> usize {
        let due: Vec<(AgentName, Digest)> = {
            let mut digests = lock(&self.inner.digests);
            let agents: Vec<AgentName> = digests
                .iter()
                .filter(|(_, digest)| now.as_millis() - digest.since.as_millis() >= DIGEST_WAIT_MS)
                .map(|(agent, _)| agent.clone())
                .collect();
            agents
                .into_iter()
                .filter_map(|agent| digests.remove(&agent).map(|digest| (agent, digest)))
                .collect()
        };
        let count = due.len();
        for (agent, digest) in due {
            self.queue_text(&agent, &digest.text(), digest.seq);
        }
        count
    }

    /// Queues `text` as it is for every target of `agent`.
    fn queue_text(&self, agent: &AgentName, text: &str, seq: u64) {
        if !postable(text, MAX_CARRIED_LEN) {
            tracing::warn!(agent = %agent, seq, "session push refused a malformed digest");
            return;
        }
        let queued = Queued {
            text: Arc::from(text),
            seq,
            about: None,
            head: None,
            digest: None,
        };
        if let Some(queue) = lock(&self.inner.stdin).get(agent) {
            queue.push(queued);
            return;
        }
        for target in lock(&self.inner.agents)
            .get(agent)
            .map_or(&[][..], Vec::as_slice)
        {
            target.queue.push(queued.clone());
        }
    }

    /// Removes the socket after its session has gone, unless the path was registered again since.
    fn forget(&self, agent: &AgentName, queue: &Arc<Queue>) {
        let mut agents = lock(&self.inner.agents);
        if let Some(targets) = agents.get_mut(agent) {
            targets.retain(|target| !Arc::ptr_eq(&target.queue, queue));
            if targets.is_empty() {
                agents.remove(agent);
            }
        }
    }
}

/// What one notice posts, and what its post records once it gets through.
struct Prepared {
    text: Arc<str>,
    /// The recipient rows of the messages the text carries.
    rows: Vec<i64>,
    /// The messages the text gives in full.
    read: Vec<MessageId>,
    /// The messages the notice is about or carries, each with its thread.
    messages: Vec<(MessageId, MessageId)>,
}

/// The text to post for `notice`. A notice whose next tool is `get_inbox` carries the messages that nothing has shown the agent's worker yet, read just before the post, so a notice posted after an earlier one has got through never carries the same message again. `None` skips a notice about a message that something has shown already, even when newer messages wait: each of those has its own notice behind this one. Without a store, or when the messages cannot be read, the notice keeps its call to `get_inbox`. A digest that waited for the notice follows its text in the same post, or posts alone when the notice is skipped.
async fn prepare(
    targets: &Weak<Inner>,
    agent: &AgentName,
    notice: &Queued,
    supervised: bool,
) -> Option<Prepared> {
    // A private review has no Claude socket. Never forward a body, a digest
    // or an event excerpt to an omp reviewer. Only a guarded inbox read
    // may deliver its messages, so a failed wake leaves them owed on restart.
    // An omp task worker takes its notices as a Claude Code worker does.
    let inner = targets.upgrade()?;
    if let Some(recorder) = inner.recorder.get()
        && agents::routes::is_omp_reviewer(&mut *recorder.store.read().acquire().await.ok()?, agent)
            .await
            .ok()?
    {
        if !supervised {
            return None;
        }
        let text = if let Some(about) = notice.about {
            if !fold_store::messages::review_wake(recorder.store.read(), agent, about.message)
                .await
                .ok()?
            {
                return None;
            }
            "fold: A message is waiting. Call get_inbox."
        } else {
            "fold: Check the assigned review with get_proposal and read get_inbox."
        };
        return Some(Prepared {
            text: Arc::from(text),
            rows: Vec::new(),
            read: Vec::new(),
            messages: Vec::new(),
        });
    }
    let Some(mut prepared) = prepare_own(targets, agent, notice).await else {
        return notice.digest.as_ref().map(|digest| Prepared {
            text: Arc::clone(digest),
            rows: Vec::new(),
            read: Vec::new(),
            messages: Vec::new(),
        });
    };
    if let Some(digest) = &notice.digest {
        let joined = format!("{} {digest}", prepared.text);
        if postable(&joined, MAX_CARRIED_LEN) {
            prepared.text = Arc::from(joined);
        } else {
            tracing::warn!(agent = %agent, seq = notice.seq, "session push dropped a digest that did not fit the post");
        }
    }
    Some(prepared)
}

/// The text of the notice itself, without its digest.
async fn prepare_own(
    targets: &Weak<Inner>,
    agent: &AgentName,
    notice: &Queued,
) -> Option<Prepared> {
    let about: Vec<(MessageId, MessageId)> = notice
        .about
        .iter()
        .map(|about| (about.message, about.thread))
        .collect();
    let plain = || {
        Some(Prepared {
            text: Arc::clone(&notice.text),
            rows: Vec::new(),
            read: Vec::new(),
            messages: about.clone(),
        })
    };
    let Some(head) = &notice.head else {
        return plain();
    };
    let Some(recorder) = targets
        .upgrade()
        .and_then(|inner| inner.recorder.get().cloned())
    else {
        return plain();
    };
    let shown = notice.about.map(|about| about.message);
    let hold = targets
        .upgrade()
        .is_some_and(|inner| lock(&inner.answer_only).contains(agent));
    match crate::services::messages::carry_for_push(&recorder.store, agent, head, shown, hold).await
    {
        Ok(None) => None,
        Ok(Some(carried)) if postable(&carried.text, MAX_CARRIED_LEN) => {
            let mut messages = carried.messages;
            for pair in about {
                if !messages.contains(&pair) {
                    messages.push(pair);
                }
            }
            Some(Prepared {
                text: Arc::from(carried.text),
                rows: carried.rows,
                read: carried.read,
                messages,
            })
        }
        Ok(_) => {
            tracing::error!(agent = %agent, seq = notice.seq, "session push built a malformed notice");
            plain()
        }
        Err(error) => {
            tracing::warn!(agent = %agent, seq = notice.seq, code = error.log_code(), "session push could not read the agent's new messages");
            plain()
        }
    }
}

/// Records a notice that just got through: its carried rows become delivered, the messages of `read` become read, and the messages it is about or carries get `pushed_at`, each followed by a live `message.pushed` when that set it a first time, so the web's delivery line of its thread refreshes. A socket's post reads the messages it gives in full as it gets through; a worker's stdin leaves them to its [`Receipt`]. A failure is logged with the agent and the event's seq alone and leaves the rows undelivered.
async fn record(
    targets: &Weak<Inner>,
    agent: &AgentName,
    notice: &Queued,
    prepared: &Prepared,
    read: &[MessageId],
) -> Option<Timestamp> {
    if prepared.messages.is_empty() && prepared.rows.is_empty() {
        return None;
    }
    let recorder = targets
        .upgrade()
        .and_then(|inner| inner.recorder.get().cloned())?;
    let now = recorder.clock.now();
    let ids: Vec<MessageId> = prepared.messages.iter().map(|(id, _)| *id).collect();
    match crate::services::messages::record_pushed(
        &recorder.store,
        agent,
        &ids,
        &prepared.rows,
        read,
        now,
    )
    .await
    {
        Ok(first) => {
            for (message, thread) in &prepared.messages {
                if !first.contains(message) {
                    continue;
                }
                match LiveEvent::new(
                    types::MESSAGE_PUSHED,
                    None,
                    json!({
                        "message": message.to_string(),
                        "thread": thread.to_string(),
                        "agent": agent.as_str(),
                    }),
                ) {
                    Ok(event) => recorder.bus.publish_live(event),
                    Err(error) => {
                        tracing::error!(agent = %agent, seq = notice.seq, %error, "session push could not build message.pushed");
                    }
                }
            }
            Some(now)
        }
        Err(error) => {
            tracing::warn!(agent = %agent, seq = notice.seq, code = error.log_code(), "session push could not record a delivered notice");
            None
        }
    }
}

/// The message a `message.sent` event names, with its thread, read from the event's data.
fn sent_message(event: &Event) -> Option<About> {
    if event.event_type != types::MESSAGE_SENT {
        return None;
    }
    let id = |key: &str| {
        event
            .data
            .get(key)
            .and_then(serde_json::Value::as_str)
            .and_then(|text| text.parse::<MessageId>().ok())
    };
    Some(About {
        message: id("message")?,
        thread: id("thread")?,
    })
}

/// The longest notice the event may give: a new or escalated request names its requester, its area and the start of its body, so its lead can tell from the notice alone whether the request is its own.
fn longest_notice(event: &Event) -> usize {
    if event.event_type == types::REQUEST_CREATED || event.event_type == types::REQUEST_ESCALATED {
        MAX_REQUEST_NOTICE_LEN
    } else {
        MAX_NOTICE_LEN
    }
}

/// The session shows the sender only when the content rebuilds to the same bytes, so the text holds no newline and never opens or closes the envelope tag. A notice that carries messages may be as long as [`MAX_CARRIED_LEN`]; its bodies are string literals with `<` escaped.
fn postable(text: &str, longest: usize) -> bool {
    !text.is_empty()
        && text.len() <= longest
        && !text.chars().any(char::is_control)
        && !text.contains("<cross-session-message")
        && !text.contains("</cross-session-message")
}

#[derive(Debug, Clone)]
struct Queued {
    text: Arc<str>,
    seq: u64,
    /// The sent message the notice is about, whose recipients' `pushed_at` its first successful post sets.
    about: Option<About>,
    /// For a notice whose next tool is `get_inbox`, its first sentence, which the post follows with the agent's new messages.
    head: Option<Arc<str>>,
    /// The digest of the notices that waited for this post, which the post adds after the notice's own text.
    digest: Option<Arc<str>>,
}

#[derive(Debug, Clone, Copy)]
struct About {
    message: MessageId,
    thread: MessageId,
}

#[derive(Default)]
struct Queue {
    state: Mutex<QueueState>,
    wake: Notify,
    /// The last post from this queue failed.
    failing: AtomicBool,
}

#[derive(Default)]
struct QueueState {
    pending: VecDeque<Queued>,
    closed: bool,
    /// The queue takes no new notice and ends once its pending ones are posted.
    ending: bool,
}

impl Queue {
    fn with_pending(pending: VecDeque<Queued>) -> Self {
        Self {
            state: Mutex::new(QueueState {
                pending,
                closed: false,
                ending: false,
            }),
            wake: Notify::new(),
            failing: AtomicBool::new(false),
        }
    }

    fn failing(&self) -> bool {
        self.failing.load(Ordering::Relaxed)
    }

    /// Closes the queue and hands back the notices still waiting in it.
    fn take(&self) -> VecDeque<Queued> {
        let pending = {
            let mut state = lock(&self.state);
            state.closed = true;
            std::mem::take(&mut state.pending)
        };
        self.wake.notify_one();
        pending
    }

    fn push(&self, notice: Queued) {
        {
            let mut state = lock(&self.state);
            if state.closed || state.ending {
                return;
            }
            if state.pending.len() == QUEUE_LEN {
                state.pending.pop_front();
            }
            state.pending.push_back(notice);
        }
        self.wake.notify_one();
    }

    fn close(&self) {
        {
            let mut state = lock(&self.state);
            state.closed = true;
            state.pending.clear();
        }
        self.wake.notify_one();
    }

    /// Replaces the waiting notices with `last` and ends the queue once `last` is taken.
    fn finish(&self, last: Queued) {
        {
            let mut state = lock(&self.state);
            if state.closed || state.ending {
                return;
            }
            state.pending.clear();
            state.pending.push_back(last);
            state.ending = true;
        }
        self.wake.notify_one();
    }

    /// The next notice, or `None` once the target is dropped or its last notice is taken.
    async fn next(&self) -> Option<Queued> {
        loop {
            {
                let mut state = lock(&self.state);
                if state.closed {
                    return None;
                }
                if let Some(notice) = state.pending.pop_front() {
                    return Some(notice);
                }
                if state.ending {
                    return None;
                }
            }
            self.wake.notified().await;
        }
    }
}

struct Sender {
    agent: AgentName,
    socket: PathBuf,
    token: PushToken,
    queue: Arc<Queue>,
    /// The agent's turn, shared with its other sockets' senders.
    turn: Arc<tokio::sync::Mutex<()>>,
    targets: Weak<Inner>,
    connect: Connect,
}

impl Sender {
    /// Posts one notice at a time until the target is dropped. Every failure drops only the notice and marks the target failing until a post succeeds, except a missing socket or one with no listener: the session has ended, so the socket and its kept file are dropped too. A notice that carries messages waits for the agent's turn, so it reads them only after another target's post of them is recorded or has failed. A notice that another target of the agent has already carried posts nothing here, but the sender still checks its socket with [`Sender::probe`], so the socket of an ended session goes with the agent's next notice whichever target takes that notice first.
    async fn run(self) {
        while let Some(notice) = self.queue.next().await {
            let turn = if notice.head.is_some() {
                Some(self.turn.lock().await)
            } else {
                None
            };
            let Some(prepared) = prepare(&self.targets, &self.agent, &notice, false).await else {
                drop(turn);
                if self.probe().await.is_err_and(|error| session_gone(&error)) {
                    self.drop_gone(notice.seq).await;
                    return;
                }
                continue;
            };
            let posted = self.post(&prepared.text).await;
            if posted.is_ok() {
                self.queue.failing.store(false, Ordering::Relaxed);
                let _ = record(
                    &self.targets,
                    &self.agent,
                    &notice,
                    &prepared,
                    &prepared.read,
                )
                .await;
            }
            drop(turn);
            let Err(error) = posted else {
                continue;
            };
            if session_gone(&error) {
                self.drop_gone(notice.seq).await;
                return;
            }
            self.queue.failing.store(true, Ordering::Relaxed);
            tracing::warn!(agent = %self.agent, seq = notice.seq, "session push dropped a notice");
        }
    }

    /// Drops the target and its kept file once its session has ended; `seq` is the event of the notice that found it gone.
    async fn drop_gone(&self, seq: u64) {
        tracing::warn!(agent = %self.agent, seq, "session push found the session gone and dropped its socket");
        if let Some(inner) = self.targets.upgrade() {
            let targets = PushTargets { inner };
            targets.forget(&self.agent, &self.queue);
            targets.drop_file(&self.agent, &self.socket).await;
        }
    }

    async fn open(&self) -> io::Result<UnixStream> {
        tokio::time::timeout(CONNECT_TIMEOUT, (self.connect)(self.socket.clone()))
            .await
            .map_err(|_| io::Error::from(io::ErrorKind::TimedOut))?
    }

    /// Connects and closes without sending a line, as the check of a kept socket does, which delivers nothing to the session. It is not a post, so neither outcome changes whether the target is failing.
    async fn probe(&self) -> io::Result<()> {
        self.open().await.map(drop)
    }

    /// Sends the auth line and the notice line, shuts the write half and closes without reading: the session never replies.
    async fn post(&self, text: &str) -> io::Result<()> {
        let mut stream = self.open().await?;
        let bytes = frames(&self.token, text)?;
        tokio::time::timeout(WRITE_TIMEOUT, async {
            stream.write_all(&bytes).await?;
            stream.shutdown().await
        })
        .await
        .map_err(|_| io::Error::from(io::ErrorKind::TimedOut))?
    }
}

/// Struct fields keep the key order of the session's own frames, which a JSON map does not promise.
#[derive(Serialize)]
struct AuthLine<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    token: &'a str,
}

#[derive(Serialize)]
struct NoticeLine<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    priority: &'static str,
    message: NoticeMessage<'a>,
}

#[derive(Serialize)]
struct NoticeMessage<'a> {
    role: &'static str,
    content: &'a str,
}

/// The cross-session envelope with `from-name="fold"` alone: no `from`, because fold listens on no reply address, and no `from-mode`, so every session class applies its own default.
pub fn envelope(text: &str) -> String {
    format!("<cross-session-message from-name=\"fold\">\n{text}\n</cross-session-message>")
}

/// The auth line, sent on every platform although Linux does not check it, then the notice line; each is one JSON object and a newline.
fn frames(token: &PushToken, text: &str) -> io::Result<Vec<u8>> {
    let mut bytes = serde_json::to_vec(&AuthLine {
        kind: "auth",
        token: &token.0,
    })
    .map_err(io::Error::other)?;
    bytes.push(b'\n');
    serde_json::to_writer(
        &mut bytes,
        &NoticeLine {
            kind: "user",
            priority: "next",
            message: NoticeMessage {
                role: "user",
                content: &envelope(text),
            },
        },
    )
    .map_err(io::Error::other)?;
    bytes.push(b'\n');
    Ok(bytes)
}

/// A connect that finds the socket missing or nobody listening on it: the session has ended.
fn session_gone(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
    )
}

/// One agent's kept socket and token. Not `Debug`, as it holds the token.
#[derive(Serialize, Deserialize)]
struct StoredTarget {
    socket: PathBuf,
    token: String,
}

fn target_file(dir: &Path, agent: &AgentName) -> PathBuf {
    dir.join(format!("{agent}.json"))
}

/// Makes `dir` and its parent, the daemon's folder of every project's targets, where they are missing, and accepts each only as a real directory of this user that no one else can enter, narrowing a wider mode to 0700.
pub(crate) fn private_dir(dir: &Path) -> io::Result<()> {
    private_folders(dir, true)
}

/// [`private_dir`] for `dir` alone, whose parent is fold's data folder, which a person may keep behind a link and the registry's open already narrows.
pub(crate) fn private_folder(dir: &Path) -> io::Result<()> {
    private_folders(dir, false)
}

fn private_folders(dir: &Path, with_parent: bool) -> io::Result<()> {
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    let uid = rustix::process::getuid().as_raw();
    let parent = if with_parent { dir.parent() } else { None };
    for folder in [parent, Some(dir)].into_iter().flatten() {
        let meta = std::fs::symlink_metadata(folder)?;
        if !meta.is_dir() || meta.uid() != uid {
            return Err(io::Error::from(io::ErrorKind::PermissionDenied));
        }
        if meta.mode() & 0o077 != 0 {
            std::fs::set_permissions(folder, std::fs::Permissions::from_mode(0o700))?;
        }
    }
    Ok(())
}

/// Writes `bytes` as `dir/name` through [`write_atomic_private`], after [`private_dir`], so a reader never sees half a file and a secret is never in a file anyone else can read.
pub(crate) fn write_private(dir: &Path, name: &str, bytes: &[u8]) -> io::Result<()> {
    private_dir(dir)?;
    write_atomic_private(&dir.join(name), bytes)
}

/// [`write_private`] after [`private_folder`], which leaves the parent of `dir` as it is.
pub(crate) fn write_private_here(dir: &Path, name: &str, bytes: &[u8]) -> io::Result<()> {
    private_folder(dir)?;
    write_atomic_private(&dir.join(name), bytes)
}

/// The bytes of the regular file at `path`, read without following a symlink in its place; `None` when there is no file.
pub(crate) fn read_private(path: &Path) -> io::Result<Option<Vec<u8>>> {
    use rustix::fs::{Mode, OFlags};
    let opened = rustix::fs::open(
        path,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    );
    let mut file = match opened {
        Ok(fd) => std::fs::File::from(fd),
        Err(rustix::io::Errno::NOENT) => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    if !file.metadata()?.is_file() {
        return Err(io::Error::from(io::ErrorKind::InvalidData));
    }
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    Ok(Some(bytes))
}

fn write_target(dir: &Path, agent: &AgentName, socket: &Path, token: &PushToken) -> io::Result<()> {
    let bytes = serde_json::to_vec(&StoredTarget {
        socket: socket.to_path_buf(),
        token: token.0.to_string(),
    })
    .map_err(io::Error::other)?;
    write_private(dir, &format!("{agent}.json"), &bytes)
}

fn read_target(dir: &Path, agent: &AgentName) -> io::Result<Option<StoredTarget>> {
    let Some(bytes) = read_private(&target_file(dir, agent))? else {
        return Ok(None);
    };
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|_| io::Error::from(io::ErrorKind::InvalidData))
}

/// The kept target while a session listens on its socket; the file of a socket that is gone or has no listener is removed. The check connects and closes without sending a line, which delivers nothing to the session.
fn read_live_target(dir: &Path, agent: &AgentName) -> io::Result<Option<(PathBuf, PushToken)>> {
    let Some(stored) = read_target(dir, agent)? else {
        return Ok(None);
    };
    check_socket(&stored.socket).map_err(|_| io::Error::from(io::ErrorKind::InvalidData))?;
    let token =
        PushToken::parse(&stored.token).map_err(|_| io::Error::from(io::ErrorKind::InvalidData))?;
    match std::fs::symlink_metadata(&stored.socket) {
        Ok(meta) if meta.file_type().is_socket() => {}
        Ok(_) => return Err(io::Error::from(io::ErrorKind::InvalidData)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            remove_target(dir, agent, &stored.socket)?;
            return Ok(None);
        }
        Err(error) => return Err(error),
    }
    match std::os::unix::net::UnixStream::connect(&stored.socket) {
        Ok(_) => Ok(Some((stored.socket, token))),
        Err(error) if session_gone(&error) => {
            remove_target(dir, agent, &stored.socket)?;
            Ok(None)
        }
        Err(_) => Ok(Some((stored.socket, token))),
    }
}

/// A newer session may have written its own socket since, so the file goes only while it names `socket`.
fn remove_target(dir: &Path, agent: &AgentName, socket: &Path) -> io::Result<()> {
    match read_target(dir, agent) {
        Ok(Some(stored)) if stored.socket == socket => {
            match std::fs::remove_file(target_file(dir, agent)) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
                _ => Ok(()),
            }
        }
        Ok(_) => Ok(()),
        Err(error) => Err(error),
    }
}

/// Removes every entry of `dir` whose name starts with `.` and ends with `.tmp`, which covers the `.save-<name>-<pid>-<n>.tmp` files of private writes that stopped before their rename.
pub(crate) fn remove_temporary(dir: &Path) -> io::Result<()> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with('.') && name.ends_with(".tmp") {
            match std::fs::remove_file(entry.path()) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
                _ => {}
            }
        }
    }
    Ok(())
}

/// The project's push delivery.
pub type PushTask = ProjectTask;

/// Starts the delivery task of one project: it reads each event from the bus, which carries an event only after its commit, and queues the notices the event sends. Push is a hint: an event committed while no socket was registered is never replayed. The only writes come once a notice gets through: the recipients' `pushed_at` for a notice about a message, followed by a live `message.pushed`, `delivered_at` on the rows of the messages it carried, and the read marks of the messages it gives in full: at once for a socket, and for a worker's stdin once the model answered the turn that carried them (see [`Receipt`]).
pub fn run(store: Store, clock: Arc<dyn Clock>, bus: &EventBus, targets: PushTargets) -> PushTask {
    targets.record_pushes_in(store.clone(), clock.clone(), bus.clone());
    let receiver = bus.subscribe();
    ProjectTask::spawn(deliver_events(
        store,
        clock,
        receiver,
        bus.closing(),
        targets,
    ))
}

/// It ends once the project's bus closes. A notice to a main agent that needs no action waits in the agent's digest ([`fold_core::push::needs_no_action`]); every [`DIGEST_TICK`] the digests that waited long enough by `clock` go out alone.
async fn deliver_events(
    store: Store,
    clock: Arc<dyn Clock>,
    mut receiver: tokio::sync::broadcast::Receiver<BusMessage>,
    mut closing: tokio::sync::watch::Receiver<bool>,
    targets: PushTargets,
) {
    let mut ticks = tokio::time::interval(DIGEST_TICK);
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        let received = tokio::select! {
            biased;
            _ = closing.wait_for(|closed| *closed) => return,
            received = receiver.recv() => received,
            _ = ticks.tick() => {
                targets.send_due_digests(clock.now());
                continue;
            }
        };
        let event = match received {
            Ok(BusMessage::Durable(event)) => event,
            Ok(BusMessage::Live(_)) => continue,
            Err(RecvError::Lagged(skipped)) => {
                tracing::warn!(skipped, "session push fell behind the bus");
                continue;
            }
            Err(RecvError::Closed) => return,
        };
        if !is_pushed(&event) || targets.is_empty() {
            continue;
        }
        // The supervisor delivers each direct send as its own turn, including
        // those the ordinary inbox has already shown during an earlier turn.
        if event.event_type == types::MESSAGE_SENT && event.data["main_conversation"] == true {
            continue;
        }
        let loaded = match push_input(&store, &event).await {
            Ok(loaded) => loaded,
            Err(error) => {
                tracing::warn!(
                    seq = event.seq,
                    code = error.log_code(),
                    "session push could not load the event's context"
                );
                continue;
            }
        };
        let (event, ctx) = loaded;
        let notices = without_owed_work(&store, &targets, &event, notice_for(&event, &ctx)).await;
        let (later, now): (Vec<Notice>, Vec<Notice>) = notices.into_iter().partition(|notice| {
            ctx.main_agents.contains(&notice.agent) && needs_no_action(&event, notice)
        });
        targets.hold_for_digest(&later, event.seq, clock.now());
        targets.queue(
            &now,
            event.seq,
            sent_message(&event),
            longest_notice(&event),
        );
    }
}

/// `notices` without those that tell an agent whose owed work [`PushTargets::hold_owed_work`] holds of that work: requested changes, a send-back, and fold's own message of work its proposal owes. A held agent still gets every other notice, such as one of a message from a person or an agent. A fold message that cannot be read is held too, because the held agent only answers; the other agents keep their notices.
async fn without_owed_work(
    store: &Store,
    targets: &PushTargets,
    event: &Event,
    notices: Vec<Notice>,
) -> Vec<Notice> {
    let kind = event.event_type;
    let fold_message =
        kind == types::MESSAGE_SENT && event.actor.as_str() == fold_core::EventActor::FOLD;
    let mut kept = Vec::with_capacity(notices.len());
    for notice in notices {
        if !targets.holds_owed_work(&notice.agent) {
            kept.push(notice);
            continue;
        }
        let held = kind == types::REVIEW_SUBMITTED
            || kind == types::TASK_SENT_BACK
            || (fold_message && owed_work_note(store, &notice.agent, event).await);
        if !held {
            kept.push(notice);
        }
    }
    kept
}

/// Whether fold's message of `event` is a note of work that its proposal owes `agent`; a read that fails counts as one.
async fn owed_work_note(store: &Store, agent: &AgentName, event: &Event) -> bool {
    let read = async {
        let mut conn = store.read().acquire().await.map_err(StoreError::from)?;
        crate::services::messages::is_owed_work_note(
            &mut conn,
            agent,
            &fold_core::Sender::Fold,
            event.proposal,
        )
        .await
    };
    match read.await {
        Ok(owed) => owed,
        Err(error) => {
            tracing::warn!(%agent, seq = event.seq, code = error.log_code(), "session push could not read whether fold's message tells owed work");
            true
        }
    }
}

/// The agent of a worker row's `started_by`, an event actor such as `web-lead`; `None` for a human and for fold.
pub(crate) fn starter_agent(started_by: &str) -> Option<AgentName> {
    let actor = fold_core::EventActor::parse(started_by).ok()?;
    AgentName::parse(actor.agent()?).ok()
}

/// The event as its notice reads it, with its context. A new or escalated request's notice repeats the start of the request's body, and the digest item of a message marked `no_reply` the first line of the message's body, which the stored event leaves out so that events hold names and ids only; the copy here carries as `excerpt` enough of it for the notice to cut it to its length and show the cut.
pub(crate) async fn push_input<'a>(
    store: &Store,
    event: &'a Event,
) -> Result<(Cow<'a, Event>, PushContext), StoreError> {
    let (mut ctx, body) = loaded(store, event).await?;
    human_act(store, event, &mut ctx).await?;
    let announces = event.event_type == types::REQUEST_CREATED
        || event.event_type == types::REQUEST_ESCALATED
        || event.event_type == types::MESSAGE_SENT;
    let Some(body) = body.filter(|_| announces) else {
        return Ok((Cow::Borrowed(event), ctx));
    };
    let mut copy = event.clone();
    if let Some(data) = copy.data.as_object_mut() {
        data.insert(
            "excerpt".into(),
            json!(
                body.chars()
                    .take(MAX_REQUEST_NOTICE_LEN)
                    .collect::<String>()
            ),
        );
    }
    Ok((Cow::Owned(copy), ctx))
}

/// For a human's act on an item that waited for a human, what the main agents need to hear of it: the asks a reply answered and whether a closed request's draft waited, both of which the event's data holds because the act ended them, whether a review was of a task with the human review mark and whether a completed task is a human task. It reads the main agents only for such an act, so no other rule sees them.
async fn human_act(store: &Store, event: &Event, ctx: &mut PushContext) -> Result<(), StoreError> {
    if !event.actor.is_human() {
        return Ok(());
    }
    let kind = event.event_type;
    let acts = if kind == types::MESSAGE_SENT {
        ctx.answered_asks = event
            .data
            .get("answered")
            .and_then(serde_json::Value::as_array)
            .map(|asks| {
                asks.iter()
                    .filter_map(serde_json::Value::as_str)
                    .filter_map(|ask| ask.parse::<fold_core::MessageId>().ok())
                    .collect()
            })
            .unwrap_or_default();
        !ctx.answered_asks.is_empty()
    } else if kind == types::MESSAGE_ASK_CLOSED || kind == types::REQUEST_APPROVED {
        true
    } else if kind == types::REQUEST_CLOSED {
        ctx.draft_waiting = event
            .data
            .get("draft_waiting")
            .and_then(serde_json::Value::as_bool)
            == Some(true);
        ctx.draft_waiting
    } else if kind == types::REVIEW_SUBMITTED {
        let task = match (event.task, event.proposal) {
            (Some(task), _) => Some(task),
            (None, Some(proposal)) => reviews::get_proposal(store.read(), proposal)
                .await?
                .map(|row| row.task),
            (None, None) => None,
        };
        if let Some(task) = task {
            ctx.human_review = tasks::get_by_number(store.read(), task)
                .await?
                .is_some_and(|row| row.human_review.is_some());
        }
        ctx.human_review
    } else if kind == types::TASK_COMPLETED {
        if let Some(task) = event.task {
            ctx.human_task = tasks::get_by_number(store.read(), task)
                .await?
                .is_some_and(|row| row.kind == TaskKind::Human);
        }
        ctx.human_task
    } else {
        false
    };
    if acts && ctx.main_agents.is_empty() {
        ctx.main_agents = main_agents(store).await?;
    }
    Ok(())
}

/// Reads only what the event's rule needs, with the body of the event's request when it names one.
async fn loaded(store: &Store, event: &Event) -> Result<(PushContext, Option<String>), StoreError> {
    let mut ctx = PushContext::default();
    let kind = event.event_type;
    if kind == fold_core::events::types::MESSAGE_SENT {
        ctx.recipients = events::recipient_agents(store.read(), event.seq)
            .await?
            .into_iter()
            .collect();
        let message = event
            .data
            .get("message")
            .and_then(serde_json::Value::as_str)
            .and_then(|message| message.parse::<fold_core::MessageId>().ok());
        if let Some(message) = message
            && let Some(asker) = agents::asker_answered_by(store.read(), message).await?
        {
            ctx.recipients.remove(&asker);
        }
        let no_reply = event
            .data
            .get("no_reply")
            .and_then(serde_json::Value::as_bool)
            == Some(true);
        let Some(message) = message.filter(|_| no_reply) else {
            return Ok((ctx, None));
        };
        ctx.main_agents = main_agents(store).await?;
        if ctx.recipients.is_disjoint(&ctx.main_agents) {
            return Ok((ctx, None));
        }
        let mut conn = store.read().acquire().await?;
        let body = fold_store::messages::get(&mut conn, message)
            .await?
            .map(|row| row.body);
        return Ok((ctx, body));
    }
    if kind.as_str().starts_with("request.")
        && let Some(request) = request_of(event)
    {
        let mut conn = store.read().acquire().await?;
        let mut request_area = None;
        let mut body = None;
        if let Some(row) = requests::fetch(&mut conn, request).await? {
            ctx.requester = match row.requester {
                Requester::Agent(agent) => Some(agent),
                Requester::Human(_) => None,
            };
            if let Some(agent) = &ctx.requester
                && let Some(process) = agents::find_worker_process(&mut conn, agent).await?
                && !process.state.is_running()
                && let Some(deputy) = deputy(process.role, &process.started_by)
            {
                ctx.requester = match deputy {
                    Requester::Agent(agent) => Some(agent),
                    Requester::Human(_) => None,
                };
            }
            ctx.drafter = row.drafter.map(|drafter| drafter.worker.agent());
            request_area = row.area;
            body = Some(row.body);
        }
        if kind == types::REQUEST_CREATED || kind == types::REQUEST_ESCALATED {
            let areas = agents::list_areas(store.read()).await?;
            ctx.request_area_lead = areas
                .iter()
                .find(|area| Some(&area.name) == request_area.as_ref())
                .and_then(|area| area.lead.clone());
            ctx.area_leads = areas.into_iter().filter_map(|area| area.lead).collect();
            ctx.main_agents = main_agents(store).await?;
        }
        return Ok((ctx, body));
    }
    if kind == fold_core::events::types::PROJECT_PAUSED
        || kind == fold_core::events::types::PROJECT_RESUMED
        || kind == fold_core::events::types::HUMAN_CHANGE_RECORDED
        || kind == fold_core::events::types::HUMAN_CHANGE_CONFLICTED
        || kind == fold_core::events::types::HUMAN_CHANGE_RESOLVED
        || kind == fold_core::events::types::HUMAN_CHANGE_WITHDRAWN
        || kind == fold_core::events::types::INTEGRATION_HELD
        || kind == fold_core::events::types::FOLDER_AGENT_CHANGED
    {
        ctx.main_agents = main_agents(store).await?;
        return Ok((ctx, None));
    }
    if kind == types::WORKER_FAILED || kind == types::WORKER_STOPPED {
        let agent = event
            .data
            .get("agent")
            .and_then(serde_json::Value::as_str)
            .and_then(|agent| AgentName::parse(agent).ok());
        let Some(agent) = agent else {
            return Ok((ctx, None));
        };
        let reason = event.data.get("reason").and_then(serde_json::Value::as_str);
        if kind == types::WORKER_FAILED && reason.is_some_and(fold_core::roles::needs_restart) {
            ctx.main_agents = main_agents(store).await?;
            let mut conn = store.read().acquire().await?;
            ctx.starter = agents::find_worker_process(&mut conn, &agent)
                .await?
                .and_then(|row| starter_agent(&row.started_by));
        }
        // A reviewer whose session was gone starts in a new one at once, so it leaves nothing to the review lead.
        let session_lost = event
            .data
            .get("session_lost")
            .and_then(serde_json::Value::as_bool)
            == Some(true);
        if !session_lost {
            ctx.unreviewed = unreviewed_of(store, &agent).await?;
            ctx.held_batches = held_batches_of(store, &agent).await?;
        }
        if !ctx.unreviewed.is_empty() || !ctx.held_batches.is_empty() {
            ctx.review_leads = review_leads(store).await?;
        }
        return Ok((ctx, None));
    }
    if kind == fold_core::events::types::WORKER_MODEL_UNREACHABLE {
        let agent = event
            .data
            .get("agent")
            .and_then(serde_json::Value::as_str)
            .and_then(|agent| AgentName::parse(agent).ok());
        if let Some(agent) = agent {
            ctx.main_agents = main_agents(store).await?;
            let mut conn = store.read().acquire().await?;
            ctx.starter = agents::find_worker_process(&mut conn, &agent)
                .await?
                .and_then(|row| starter_agent(&row.started_by));
        }
        return Ok((ctx, None));
    }
    // Only the release of a review claim can leave work to a review lead.
    if kind == types::CLAIM_RELEASED
        && event.data.get("kind").and_then(serde_json::Value::as_str) != Some("review")
    {
        return Ok((ctx, None));
    }
    if kind == fold_core::events::types::TASK_REPORTED {
        if let Some(task) = event.task {
            route(store, task, None, &mut ctx).await?;
        }
        return Ok((ctx, None));
    }
    if kind == fold_core::events::types::TASK_SENT_BACK {
        if let Some(task) = event.task {
            ctx.implementation_claim = claims::unreleased_for_task(store.read(), task)
                .await?
                .map(|claim| claim.worker.agent());
        }
        return Ok((ctx, None));
    }
    if kind == fold_core::events::types::TASK_STATUS_CHANGED {
        if let Some(task) = event.task {
            ctx.implementation_claim = claims::unreleased_for_task(store.read(), task)
                .await?
                .map(|claim| claim.worker.agent());
            let to = event.data.get("to").and_then(serde_json::Value::as_str);
            if to == Some(TaskStatus::Todo.as_str()) {
                ctx.held_from_agents = tasks::get_by_number(store.read(), task)
                    .await?
                    .is_some_and(|row| row.kind == TaskKind::Human || row.hold.is_some());
                if ctx.implementation_claim.is_none() && !ctx.held_from_agents {
                    route(store, task, None, &mut ctx).await?;
                }
            }
        }
        return Ok((ctx, None));
    }
    if kind == fold_core::events::types::TASK_UPDATED {
        let added: Vec<&str> = event
            .data
            .get("labels_added")
            .and_then(serde_json::Value::as_array)
            .map(|labels| {
                labels
                    .iter()
                    .filter_map(serde_json::Value::as_str)
                    .collect()
            })
            .unwrap_or_default();
        if let Some(task) = event.task
            && !added.is_empty()
        {
            ctx.held_from_agents = !open_to_agents(store, task).await?;
            if !ctx.held_from_agents {
                route(store, task, Some(&added), &mut ctx).await?;
            }
        }
        return Ok((ctx, None));
    }
    if kind == fold_core::events::types::TASK_HOLD_CLEARED {
        if let Some(task) = event.task {
            ctx.held_from_agents = !open_to_agents(store, task).await?;
            if !ctx.held_from_agents {
                route(store, task, None, &mut ctx).await?;
            }
        }
        return Ok((ctx, None));
    }
    if let Some(proposal) = event.proposal
        && let Some(row) = reviews::get_proposal(store.read(), proposal).await?
    {
        ctx.author = Some(row.author.agent());
        ctx.main_task = tasks::labels_for(store.read(), row.task)
            .await?
            .iter()
            .any(|label| label.name.is_main());
        ctx.review_claim = row.review_claim.map(|worker| worker.agent());
        ctx.retired = row.state != reviews::ProposalState::Open;
        if [
            fold_core::events::types::PROPOSAL_OPENED,
            fold_core::events::types::PROPOSAL_VERSION_ADDED,
            fold_core::events::types::PROPOSAL_REVIEW_AGAIN_REQUESTED,
            fold_core::events::types::CLAIM_RELEASED,
        ]
        .contains(&kind)
        {
            ctx.planned = reviews::plans::live_plan_of_proposal(store.read(), proposal)
                .await?
                .is_some();
        }
        // A released review claim leaves the proposal to the review lead only while its newest version has no verdict. The rule reads the main agents because a release by the main agent leaves nothing to a lead: it acts itself.
        if kind == fold_core::events::types::CLAIM_RELEASED
            && !ctx.retired
            && row.latest_verdict.is_none()
        {
            ctx.unreviewed = vec![proposal];
            ctx.main_agents = main_agents(store).await?;
        }
        let unclaimed_version =
            kind == fold_core::events::types::PROPOSAL_VERSION_ADDED && ctx.review_claim.is_none();
        if (kind == fold_core::events::types::PROPOSAL_OPENED || unclaimed_version)
            && !ctx.planned
            && !ctx.main_task
        {
            let mut read = store.read().begin().await?;
            ctx.plan_candidates = crate::services::reviews::related_plan_tasks(&mut read, proposal)
                .await?
                .into_iter()
                .map(|related| related.candidate)
                .collect();
            read.commit().await?;
        }
        if kind == fold_core::events::types::INTEGRATION_SUCCEEDED {
            ctx.reviewer = integrated_reviewer(store, event, proposal).await?;
        }
    }
    if kind != fold_core::events::types::INTEGRATION_CONFLICTED
        && kind != fold_core::events::types::INTEGRATION_SUCCEEDED
    {
        ctx.review_leads = review_leads(store).await?;
    }
    Ok((ctx, None))
}

/// An agent can take the task now: an unclaimed agent task in Todo that is neither on hold nor archived.
async fn open_to_agents(store: &Store, task: TaskId) -> Result<bool, StoreError> {
    if claims::unreleased_for_task(store.read(), task)
        .await?
        .is_some()
    {
        return Ok(false);
    }
    Ok(tasks::get_by_number(store.read(), task)
        .await?
        .is_some_and(|row| {
            row.status == TaskStatus::Todo
                && row.kind != TaskKind::Human
                && row.hold.is_none()
                && row.archived_at.is_none()
        }))
}

/// The areas whose label the task carries (only those among `only`, when given), their leads and the main agents, which take a ready or reported task when no lead does.
async fn route(
    store: &Store,
    task: TaskId,
    only: Option<&[&str]>,
    ctx: &mut PushContext,
) -> Result<(), StoreError> {
    let labels = tasks::labels_for(store.read(), task).await?;
    for area in agents::list_areas(store.read()).await? {
        if labels.iter().any(|label| label.name == area.label)
            && only.is_none_or(|only| only.contains(&area.label.as_str()))
        {
            ctx.area_leads.extend(area.lead);
            ctx.areas.insert(area.name);
        }
    }
    ctx.main_agents = main_agents(store).await?;
    Ok(())
}

/// The integration released the review claim, so the holder is read from the released row; without one, the agent whose approval of the integrated version stands.
async fn integrated_reviewer(
    store: &Store,
    event: &Event,
    proposal: fold_core::ProposalId,
) -> Result<Option<AgentName>, StoreError> {
    if let Some(holder) = reviews::integrated_review_claim_holder(store.read(), proposal).await? {
        return Ok(Some(holder.agent()));
    }
    let version = event
        .data
        .get("version")
        .and_then(serde_json::Value::as_u64)
        .and_then(|version| u32::try_from(version).ok());
    let Some(version) = version else {
        return Ok(None);
    };
    let reviews = reviews::review_facts(store.read(), proposal, version).await?;
    Ok(fold_core::reviews::standing_agent_approval(&reviews))
}

/// The proposals that a reviewer which ended leaves without a verdict, without a resume that fold owes it and without an open ask of its own to the humans, so nobody would give them to a reviewer; none while the project is paused, since the resume of the pause runs the reviewer again.
async fn unreviewed_of(
    store: &Store,
    agent: &AgentName,
) -> Result<Vec<fold_core::ProposalId>, StoreError> {
    if agents::pause_state(store.read()).await?.is_paused() {
        return Ok(Vec::new());
    }
    let held = agents::unreviewed_claims_of_ended_reviewer(store.read(), agent).await?;
    if held.is_empty() {
        return Ok(held);
    }
    let owed: std::collections::BTreeSet<fold_core::ProposalId> =
        agents::reviews_owed_to_reviewers(
            store.read(),
            &[
                fold_core::WorkerState::Stopped,
                fold_core::WorkerState::Failed,
            ],
            None,
        )
        .await?
        .into_iter()
        .filter(|review| review.agent == *agent)
        .map(|review| review.proposal)
        .collect();
    // A reviewer that asked the humans about a proposal waits for their answer, which resumes it.
    let asked = crate::services::messages::asked_proposals(store, agent).await?;
    Ok(held
        .into_iter()
        .filter(|proposal| !owed.contains(proposal) && !asked.contains(proposal))
        .collect())
}

/// The open review batches with a member left that a worker of `agent`, which ended, holds; none while the project is paused, since the resume of the pause runs the reviewer again.
async fn held_batches_of(
    store: &Store,
    agent: &AgentName,
) -> Result<Vec<fold_core::ReviewBatchId>, StoreError> {
    if agents::pause_state(store.read()).await?.is_paused() {
        return Ok(Vec::new());
    }
    let mut conn = store.read().acquire().await?;
    Ok(crate::services::reviews::held_open_batches(&mut conn)
        .await?
        .into_iter()
        .filter(|held| held.holder.belongs_to(agent))
        .map(|held| held.batch)
        .collect())
}

/// The agents that fold started as the review lead.
async fn review_leads(store: &Store) -> Result<std::collections::BTreeSet<AgentName>, StoreError> {
    Ok(agents::review_lead(store.read())
        .await?
        .into_iter()
        .collect())
}

/// The agents with the main tag.
async fn main_agents(store: &Store) -> Result<std::collections::BTreeSet<AgentName>, StoreError> {
    let main: Vec<i64> = agents::all_tags(store.read())
        .await?
        .into_iter()
        .filter(|(_, tag)| tag.is_main())
        .map(|(agent, _)| agent)
        .collect();
    Ok(agents::list_agents(store.read())
        .await?
        .into_iter()
        .filter(|agent| main.contains(&agent.id))
        .map(|agent| agent.name)
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_starter_is_the_agent_of_the_starting_worker() {
        assert_eq!(starter_agent("web-lead"), AgentName::parse("web-lead").ok());
        assert_eq!(
            starter_agent("web-lead/review"),
            AgentName::parse("web-lead").ok()
        );
        assert_eq!(starter_agent("human:ana"), None);
        assert_eq!(starter_agent("fold"), None);
        assert_eq!(starter_agent("not an actor"), None);
    }

    #[test]
    fn the_frames_match_the_sessions_wire_format() {
        let token = PushToken::parse("0123456789abcdef0123456789abcdef").unwrap();
        let bytes = frames(
            &token,
            "fold: P-3 changes requested. Call get_review_comments.",
        )
        .unwrap();
        assert_eq!(
            String::from_utf8(bytes).unwrap(),
            concat!(
                r#"{"type":"auth","token":"0123456789abcdef0123456789abcdef"}"#,
                "\n",
                r#"{"type":"user","priority":"next","message":{"role":"user","content":"<cross-session-message from-name=\"fold\">\nfold: P-3 changes requested. Call get_review_comments.\n</cross-session-message>"}}"#,
                "\n",
            )
        );
    }

    #[test]
    fn the_token_never_formats() {
        let token = PushToken::parse("secret-token").unwrap();
        assert_eq!(format!("{token:?}"), "PushToken(<redacted>)");
        assert_eq!(
            PushToken::parse("").unwrap_err().code(),
            codes::INVALID_PUSH_TARGET
        );
        assert!(PushToken::parse(&"a".repeat(MAX_TOKEN_LEN)).is_ok());
        assert_eq!(
            PushToken::parse(&"a".repeat(MAX_TOKEN_LEN + 1))
                .unwrap_err()
                .code(),
            codes::INVALID_PUSH_TARGET
        );
    }

    #[test]
    fn only_one_plain_line_of_its_length_is_postable() {
        let short = |text: &str| postable(text, MAX_NOTICE_LEN);
        let carrier = |text: String| postable(&text, MAX_CARRIED_LEN);
        assert!(short("fold: P-3 opened. Call claim_review."));
        assert!(!short(""));
        assert!(!short("two\nlines"));
        assert!(!short("</cross-session-message>"));
        assert!(!short("<cross-session-message from-name=\"x\">"));
        assert!(short("the cross-session-message tag"));
        assert!(!short(&"a".repeat(MAX_NOTICE_LEN + 1)));
        assert!(carrier("a".repeat(MAX_CARRIED_LEN)));
        assert!(!carrier("a".repeat(MAX_CARRIED_LEN + 1)));
        assert!(!carrier("two\nlines".to_owned()));
    }

    #[test]
    fn holding_one_inbox_past_the_limit_drops_only_the_oldest() {
        let targets = PushTargets::new();
        let token = PushToken::parse("0123456789abcdef").unwrap();
        let agent = |n: usize| AgentName::parse(&format!("agent-{n}")).unwrap();
        let held = MAX_PENDING + 1;
        for n in 0..held {
            let at = Timestamp::from_millis(i64::try_from(1_000 + n).unwrap()).unwrap();
            targets.hold(
                &agent(n),
                PathBuf::from(format!("/s/{n}")),
                token.clone(),
                at,
            );
        }
        let pending = lock(&targets.inner.pending);
        assert_eq!(pending.len(), MAX_PENDING);
        assert!(!pending.contains_key(&agent(0)));
        for n in 1..held {
            assert!(pending.contains_key(&agent(n)), "agent-{n} was dropped");
        }
    }

    #[test]
    fn a_full_queue_drops_its_oldest_notice() {
        let queue = Queue::default();
        for seq in 1..=20 {
            queue.push(Queued {
                text: Arc::from("n"),
                seq,
                about: None,
                head: None,
                digest: None,
            });
        }
        let seqs: Vec<u64> = lock(&queue.state)
            .pending
            .iter()
            .map(|notice| notice.seq)
            .collect();
        assert_eq!(seqs, (5..=20).collect::<Vec<_>>());
        queue.close();
        queue.push(Queued {
            text: Arc::from("n"),
            seq: 21,
            about: None,
            head: None,
            digest: None,
        });
        assert!(lock(&queue.state).pending.is_empty());
    }

    #[test]
    fn a_digest_names_its_first_notices_and_counts_the_rest() {
        let digest = Digest {
            since: Timestamp::from_millis(0).unwrap(),
            items: vec!["one. Call a.".to_owned(), "two. Call b.".to_owned()],
            more: 3,
            seq: 1,
        };
        assert_eq!(
            digest.text(),
            "fold digest, no action needed (5): one. Call a. | two. Call b. | and 3 more"
        );
    }
}
