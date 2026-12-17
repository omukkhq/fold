use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Weak};
use std::time::{Duration, SystemTime};

use fold_core::turn_waits::{
    LOGIN_RELEASES, WaitGroup, WaitReason, WaitingTurn, released_by, relogin_at, relogin_due,
    rerun_plan, rerun_turn,
};
use fold_core::{AgentName, Timestamp, WorkerState};
use fold_store::StoreError;
use fold_store::agents::{self, WorkerProcessRow};
use tokio::sync::Notify;
use tokio::task::JoinHandle;
use tokio::time::Instant;

use super::{Inner, Input, Process, Running, Supervisor, lock};
use crate::services::agents::workers::code_of;
use crate::services::agents::{AgentError, accounts};

/// How often the loop that runs owed turns again looks at the project's clock while it waits for the next one.
const OWED_POLL: Duration = Duration::from_secs(1);

/// Restoring a native credential or repairing the project config need not touch the account index. This checks local state only; provider probes still follow the project's clock.
const BINDING_RECHECK: Duration = Duration::from_secs(5);

#[derive(Default)]
struct Schedule {
    due: Option<Timestamp>,
    recheck_binding: bool,
}

impl Schedule {
    const RECHECK: Self = Self {
        due: None,
        recheck_binding: true,
    };
}

/// A new process can inherit a wait, but never the old process's proof of recovery or its queued input. The generation also distinguishes two attempts at the same clock instant.
#[derive(Default)]
struct ProcessWait {
    login: Option<accounts::LoginMark>,
    relogin: Option<Timestamp>,
    /// A turn that arrived while fold read the rows or prepared a retry answers it instead.
    written: u64,
    sent: bool,
    /// Only a success on the same binding as the failure can release peers.
    failed: Option<WaitGroup>,
    released: Vec<WaitGroup>,
}

/// The waits are durable on the worker rows. Only the live processes' deliveries belong to the supervisor.
#[derive(Default)]
pub(super) struct OwedTurns {
    task: Option<JoinHandle<()>>,
    wake: Arc<Notify>,
    changed: bool,
    processes: HashMap<u64, ProcessWait>,
}

impl Drop for OwedTurns {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

impl Supervisor {
    pub(in crate::services::agents::workers) fn owed_turns_changed(&self) {
        self.wake_owed(&mut lock(&self.inner.owed));
    }

    fn wake_owed(&self, owed: &mut OwedTurns) {
        owed.changed = true;
        if owed.task.as_ref().is_none_or(JoinHandle::is_finished) {
            let wake = owed.wake.clone();
            owed.task = Some(tokio::spawn(run_owed_turns(
                Arc::downgrade(&self.inner),
                wake,
            )));
        } else {
            owed.wake.notify_one();
        }
    }

    /// The login may change before fold sees the first refusal. Compare with the file at launch, not the first poll after that refusal.
    pub(super) fn default_login_at_start(
        &self,
        generation: u64,
        login: Option<accounts::LoginMark>,
    ) {
        if let Some(login) = login {
            lock(&self.inner.owed)
                .processes
                .entry(generation)
                .or_default()
                .login = Some(login);
        }
    }

    pub(super) fn forget_wait_generation(&self, generation: u64) {
        lock(&self.inner.owed).processes.remove(&generation);
    }

    /// A change of selection is not a successful switch. Only the process that actually started can receive this release, and its own first turn can consume it.
    pub(super) fn account_replaced(
        &self,
        agent: &AgentName,
        relogin: Option<u64>,
        sent_turn: bool,
    ) {
        let running = lock(&self.inner.running);
        let Some(run) = running.get(agent) else {
            return;
        };
        let mut owed = lock(&self.inner.owed);
        let state = owed.processes.entry(run.generation).or_default();
        if relogin.is_some() {
            state.relogin = Some(self.inner.clock.now());
        }
        if state.written == 0 && !state.sent && idle(run) {
            if sent_turn {
                // A held notice can be queued before the writer sees it.
                state.sent = true;
            } else if relogin.is_some() {
                state.released.push(WaitGroup::LOGIN);
            } else {
                state.released.extend(LOGIN_RELEASES);
            }
        }
        self.wake_owed(&mut owed);
    }

    pub(super) fn turn_written(&self, process: &Process) {
        let mut owed = lock(&self.inner.owed);
        let state = owed.processes.entry(process.generation).or_default();
        state.written += 1;
        state.released.clear();
    }

    pub(super) fn turn_waiting(&self, process: &Process, group: WaitGroup) {
        let mut owed = lock(&self.inner.owed);
        let state = owed.processes.entry(process.generation).or_default();
        state.sent = false;
        state.failed = Some(group);
        self.wake_owed(&mut owed);
    }

    /// Network recovery is shared. A quota or login probe proves recovery only for processes on the same credential, not an earlier or later token with the same name. The first turn after a switch answers the old wait without proving anything about other waits on the new account.
    pub(super) fn turn_answered(
        &self,
        process: &Process,
        answered: bool,
        cleared: Option<WaitGroup>,
    ) {
        let running = lock(&self.inner.running);
        let Some(source) = running.get(&process.agent).filter(|run| {
            run.generation == process.generation && !run.detached.load(Ordering::SeqCst)
        }) else {
            return;
        };
        let mut owed = lock(&self.inner.owed);
        if cleared.is_none() && owed.task.is_none() {
            return;
        }
        let state = owed.processes.entry(process.generation).or_default();
        state.sent = false;
        let failed = state.failed.take();
        let released = released_by(answered, cleared.filter(|group| Some(*group) == failed));
        let login = state.login.clone();
        if released.is_empty() {
            self.wake_owed(&mut owed);
            return;
        }
        for run in running.values() {
            if run.generation == source.generation || !idle(run) {
                continue;
            }
            let state = owed.processes.entry(run.generation).or_default();
            if state.sent {
                continue;
            }
            for &group in &released {
                if (group == WaitGroup::NETWORK
                    || (run.account == source.account && state.login == login))
                    && !state.released.contains(&group)
                {
                    state.released.push(group);
                }
            }
        }
        self.wake_owed(&mut owed);
    }

    /// A replacement can launch and stop without receiving its first turn. Only the binding that actually failed determines whether the wait is still current. The default login has no durable version, so a refused default login gets one check at startup.
    pub(super) async fn recover_wait(
        &self,
        row: &WorkerProcessRow,
    ) -> Result<Option<String>, AgentError> {
        let Some(wait) = row
            .wait
            .as_ref()
            .filter(|wait| wait.reason != WaitReason::Network)
        else {
            return Ok(None);
        };
        let Ok(current) = self.current_account().await else {
            return Ok(None);
        };
        let changed = match agents::routes::waiting(self.inner.store.read(), row.id).await? {
            Some(route) => match current {
                Some(stamp) => {
                    stamp.name != route.account || Some(stamp.added_at) != route.account_added_at
                }
                None => !route.account.is_default() || wait.reason == WaitReason::Login,
            },
            // Rows created before launch history only identify refused logins.
            None => wait.reason == WaitReason::Login,
        };
        Ok(changed.then(|| rerun_turn(wait.reason).to_owned()))
    }

    /// Only a live, idle generation on the selected binding is eligible. A sent probe keeps its place in the plan until the result, so the next worker does not probe beside it.
    async fn serve_owed_turns(
        &self,
        login: Option<&accounts::LoginMark>,
    ) -> Result<Option<Schedule>, AgentError> {
        let rows = self.worker_rows().await?;
        let waiting = rows
            .iter()
            .any(|row| row.wait.is_some() && row.state.is_running());
        if !waiting && lock(&self.inner.switch_turns).is_empty() {
            return Ok(None);
        }
        if self.is_paused().await? {
            return Ok(Some(Schedule::default()));
        }
        let Ok(current) = self.current_account().await else {
            return Ok(Some(Schedule::RECHECK));
        };
        let held = self.retry_switch_turns();
        if !waiting {
            return Ok(held.then_some(Schedule::RECHECK));
        }
        let now = self.inner.clock.now();
        let mut turns = Vec::new();
        let mut due = Vec::new();
        let mut next = None;
        {
            let notices = held.then(|| lock(&self.inner.switch_turns));
            let refreshing = lock(&self.inner.refreshing);
            let running = lock(&self.inner.running);
            let mut owed = lock(&self.inner.owed);
            if owed.changed {
                return Ok(Some(Schedule::default()));
            }
            for (index, row) in rows.iter().enumerate() {
                let Some(wait) = &row.wait else { continue };
                let Some(run) = running.get(&row.agent) else {
                    continue;
                };
                if refreshing.contains(&row.agent)
                    || notices
                        .as_ref()
                        .is_some_and(|turns| turns.contains_key(&row.agent))
                    || row.pid != run.pid.map(i64::from)
                    || run.detached.load(Ordering::SeqCst)
                    || run.reaped.load(Ordering::SeqCst)
                {
                    continue;
                }
                let state = owed.processes.entry(run.generation).or_default();
                let ready = row.state == WorkerState::Idle && idle(run) && !state.sent;
                if run.account != current {
                    if ready {
                        self.switch_soon(&row.agent);
                    }
                    continue;
                }
                if !ready && !state.sent {
                    continue;
                }
                if ready
                    && current.is_none()
                    && wait.reason == WaitReason::Login
                    && state.login.as_ref() != login
                {
                    if relogin_due(state.relogin, wait.tries, now) {
                        self.restart_soon(&row.agent, run.generation);
                        continue;
                    }
                    if let Some(at) = relogin_at(state.relogin, wait.tries) {
                        next = Some(next.map_or(at, |old: Timestamp| old.min(at)));
                    }
                }
                let key = (index, run.generation, state.written);
                if ready && state.released.contains(&wait.group()) {
                    due.push(key);
                }
                turns.push(WaitingTurn {
                    key,
                    group: wait.group(),
                    since: wait.since,
                    tried_at: wait.tried_at,
                    tries: wait.tries,
                    resets_at: wait.resets_at,
                });
            }
        }
        turns.sort_by_key(|turn| (turn.since, &rows[turn.key.0].agent));
        let plan = rerun_plan(now, &turns, &[]);
        if let Some(at) = plan.next_at {
            next = Some(next.map_or(at, |old| old.min(at)));
        }
        for (index, generation, written) in due.into_iter().chain(plan.due) {
            let row = &rows[index];
            let Some(wait) = &row.wait else { continue };
            if lock(&self.inner.owed)
                .processes
                .get(&generation)
                .is_none_or(|state| state.sent)
            {
                continue;
            }
            let text = self
                .with_catch_up(
                    row,
                    Some(rerun_turn(wait.reason).to_owned()),
                    &BTreeSet::new(),
                )
                .await
                .unwrap_or_default();
            let refreshing = lock(&self.inner.refreshing);
            let running = lock(&self.inner.running);
            let Some(run) = running.get(&row.agent).filter(|run| {
                run.generation == generation && idle(run) && !refreshing.contains(&row.agent)
            }) else {
                continue;
            };
            let mut owed = lock(&self.inner.owed);
            let Some(state) = owed.processes.get_mut(&generation) else {
                continue;
            };
            if state.written != written || state.sent {
                continue;
            }
            if run.input.send(Input::Turn(text)).is_ok() {
                if !state.released.contains(&wait.group()) {
                    // A timed probe can be the first turn after a restart on the same binding.
                    state.failed = Some(wait.group());
                }
                state.sent = true;
                tracing::info!(agent = %row.agent, reason = wait.reason.as_str(), "fold runs a worker's waiting turn again");
            }
        }
        Ok(Some(Schedule {
            due: next,
            recheck_binding: held,
        }))
    }

    async fn worker_rows(&self) -> Result<Vec<WorkerProcessRow>, AgentError> {
        let mut conn = self
            .inner
            .store
            .read()
            .acquire()
            .await
            .map_err(StoreError::from)?;
        Ok(agents::list_running_worker_processes(&mut conn).await?)
    }
}

fn idle(run: &Running) -> bool {
    !run.detached.load(Ordering::SeqCst)
        && !run.reaped.load(Ordering::SeqCst)
        && run.open_turns.load(Ordering::SeqCst) == 0
}

/// The loop holds the supervisor weakly between reads. It ends when no row or held notice waits.
async fn run_owed_turns(inner: Weak<Inner>, wake: Arc<Notify>) {
    loop {
        let Some(strong) = inner.upgrade() else {
            return;
        };
        let supervisor = Supervisor { inner: strong };
        lock(&supervisor.inner.owed).changed = false;
        let index = supervisor
            .accounts_dir()
            .map(|dir| accounts::index_path(&dir));
        let seen = index_mark(index.as_deref()).await;
        let login = supervisor.login_mark().await;
        let next = match supervisor.serve_owed_turns(login.as_ref()).await {
            Ok(Some(next)) => next,
            Ok(None) => {
                let mut owed = lock(&supervisor.inner.owed);
                if owed.changed {
                    continue;
                }
                drop(owed.task.take());
                return;
            }
            Err(error) => {
                tracing::warn!(
                    code = code_of(&error),
                    "could not run the waiting turns again; fold tries again soon"
                );
                Schedule {
                    due: supervisor
                        .inner
                        .clock
                        .now()
                        .checked_add(fold_core::turn_waits::NETWORK_FIRST_WAIT),
                    recheck_binding: !lock(&supervisor.inner.switch_turns).is_empty(),
                }
            }
        };
        let clock = supervisor.inner.clock.clone();
        let recheck = next
            .recheck_binding
            .then(|| Instant::now() + BINDING_RECHECK);
        drop(supervisor);
        loop {
            tokio::select! {
                () = wake.notified() => break,
                () = tokio::time::sleep(OWED_POLL) => {}
            }
            if next.due.is_some_and(|due| clock.now() >= due)
                || recheck.is_some_and(|at| Instant::now() >= at)
                || inner.strong_count() == 0
            {
                break;
            }
            // Neither the host's account index nor Claude Code's own login changes through the project bus.
            if index_mark(index.as_deref()).await != seen {
                break;
            }
            let Some(strong) = inner.upgrade() else {
                return;
            };
            let supervisor = Supervisor { inner: strong };
            if supervisor.login_mark().await != login {
                break;
            }
        }
    }
}

/// Every edit renames a fresh index into place.
async fn index_mark(index: Option<&Path>) -> Option<(u64, SystemTime)> {
    use std::os::unix::fs::MetadataExt as _;
    let meta = tokio::fs::metadata(index?).await.ok()?;
    Some((meta.ino(), meta.modified().ok()?))
}
