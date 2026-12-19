use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Weak};
use std::time::{Duration, SystemTime};

use fold_core::accounts::AccountStamp;
use fold_core::config::Runtime;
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

type IndexMark = (u64, SystemTime);

#[derive(Default)]
struct Schedule {
    due: Option<Timestamp>,
    recheck_binding: bool,
    indexes: Vec<(PathBuf, Option<IndexMark>)>,
    login: Option<accounts::LoginMark>,
    /// The mark of omp's own login, read when a worker on it waits.
    omp_login: Option<accounts::LoginMark>,
}

impl Schedule {
    fn login_of(&self, runtime: Runtime) -> Option<&accounts::LoginMark> {
        match runtime {
            Runtime::Claude => self.login.as_ref(),
            Runtime::Omp => self.omp_login.as_ref(),
        }
    }

    fn wake_at(&mut self, at: Timestamp) {
        self.due = Some(self.due.map_or(at, |old| old.min(at)));
    }

    async fn index_changed(&self) -> bool {
        for (path, seen) in &self.indexes {
            if index_mark(path).await != *seen {
                return true;
            }
        }
        false
    }
}

/// Both the timed probe and the peers an answer can release belong to this credential.
#[derive(PartialEq, Eq)]
struct Binding<'a> {
    runtime: Runtime,
    provider: Option<&'a str>,
    account: Option<&'a AccountStamp>,
    login: Option<&'a accounts::LoginMark>,
}

impl<'a> Binding<'a> {
    fn of(run: &'a Running, login: Option<&'a accounts::LoginMark>) -> Self {
        Self {
            runtime: run.runtime,
            provider: run.runtime.provider_of(run.model.as_deref()),
            account: run.account.as_ref(),
            login,
        }
    }

    fn share_recovery(
        &self,
        peer: Binding<'_>,
        groups: &[WaitGroup],
        releases: &mut Vec<WaitGroup>,
    ) {
        if self.runtime != peer.runtime || self.provider != peer.provider {
            return;
        }
        // A response proves reachability of this provider, never the quota or login of a different credential.
        for &group in groups {
            if (group == WaitGroup::NETWORK || *self == peer) && !releases.contains(&group) {
                releases.push(group);
            }
        }
    }
}

#[derive(Clone, Copy)]
struct Retry {
    index: usize,
    generation: u64,
    written: u64,
    sent: bool,
}

/// The bindings borrow the running processes. Only the batches leave the lock.
#[derive(Default)]
struct Probes<'a> {
    bindings: Vec<Binding<'a>>,
    batches: Vec<Vec<WaitingTurn<Retry>>>,
}

impl<'a> Probes<'a> {
    fn add(&mut self, binding: Binding<'a>, turn: WaitingTurn<Retry>) {
        if let Some(index) = self.bindings.iter().position(|key| *key == binding) {
            self.batches[index].push(turn);
        } else {
            self.bindings.push(binding);
            self.batches.push(vec![turn]);
        }
    }
}

pub(super) fn retry_turn(runtime: Runtime, reason: WaitReason) -> &'static str {
    match runtime {
        Runtime::Claude => rerun_turn(reason),
        Runtime::Omp => match reason {
            WaitReason::Network => {
                "Retry the assigned review. The previous turn could not reach the model's provider."
            }
            WaitReason::Login => {
                "Retry the assigned review. The model's provider refused the previous login."
            }
            WaitReason::UsageLimit => {
                "Retry the assigned review. The previous turn reached a usage limit of the model's provider."
            }
        },
    }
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

    /// The `generation`th process did not start again for the login that `login` marks, which binds no login: only a later change of it is a new login.
    pub(super) fn relogin_seen(&self, generation: u64, login: Option<accounts::LoginMark>) {
        lock(&self.inner.owed)
            .processes
            .entry(generation)
            .or_default()
            .login = login;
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

    /// The first turn after a switch answers the old wait without proving anything about the new account's login or quota.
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
        let binding = Binding::of(source, login.as_ref());
        for run in running.values() {
            if run.generation == source.generation || !idle(run) {
                continue;
            }
            let state = owed.processes.entry(run.generation).or_default();
            if !state.sent {
                binding.share_recovery(
                    Binding::of(run, state.login.as_ref()),
                    &released,
                    &mut state.released,
                );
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
        let runtime = row.planned_runtime;
        let Ok(current) = self
            .current_account(runtime, row.planned_model.as_deref())
            .await
        else {
            return Ok(None);
        };
        let changed = match agents::routes::waiting(self.inner.store.read(), row.id).await? {
            // An explicit handoff can change runtimes even with identical labels and timestamps.
            Some(route) if route.runtime != runtime => true,
            Some(route) => match current {
                Some(stamp) => {
                    stamp.name != route.account || Some(stamp.added_at) != route.account_added_at
                }
                None => !route.account.is_default() || wait.reason == WaitReason::Login,
            },
            // Rows created before launch history only identify refused logins.
            None => wait.reason == WaitReason::Login,
        };
        Ok(changed.then(|| retry_turn(runtime, wait.reason).to_owned()))
    }

    /// Only a live, idle generation on the selected binding is eligible. A sent probe keeps its place in the plan until the result, so the next worker does not probe beside it.
    async fn serve_owed_turns(&self) -> Result<Option<Schedule>, AgentError> {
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
        let held = self.retry_switch_turns();
        let mut schedule = Schedule {
            recheck_binding: held,
            ..Schedule::default()
        };
        if !waiting {
            return Ok(held.then_some(schedule));
        }
        // An unavailable selection blocks only that provider. Observe its index before reading
        // the selection so a replacement racing this pass cannot be missed.
        let mut keys: Vec<(Runtime, String)> = Vec::new();
        {
            let running = lock(&self.inner.running);
            for row in rows.iter().filter(|row| row.wait.is_some()) {
                let Some(run) = running.get(&row.agent) else {
                    continue;
                };
                if let Some(provider) = run.runtime.provider_of(run.model.as_deref()) {
                    let key = (run.runtime, provider.to_owned());
                    if !keys.contains(&key) {
                        keys.push(key);
                    }
                }
            }
        }
        let mut selected = Vec::new();
        for (runtime, provider) in keys {
            if let Some(dir) = self.accounts_dir() {
                for index in [accounts::index_path(&dir), accounts::omp::index_path(&dir)] {
                    if !schedule.indexes.iter().any(|(seen, _)| *seen == index) {
                        let seen = index_mark(&index).await;
                        schedule.indexes.push((index, seen));
                    }
                }
            }
            let Ok(current) = self.current_for(runtime, &provider).await else {
                schedule.recheck_binding = true;
                continue;
            };
            if current.is_none() {
                match runtime {
                    Runtime::Claude => schedule.login = self.login_mark().await,
                    Runtime::Omp if schedule.omp_login.is_none() => {
                        // `omp login` bypasses the project bus as well; its store wakes the loop like an index.
                        if let Some(store) = accounts::omp::login_store() {
                            let seen = index_mark(&store).await;
                            schedule.indexes.push((store, seen));
                        }
                        schedule.omp_login = self.login_mark_of(Runtime::Omp).await;
                    }
                    Runtime::Omp => {}
                }
            }
            selected.push(((runtime, provider), current));
        }
        let now = self.inner.clock.now();
        let mut due = Vec::new();
        let batches = {
            let notices = held.then(|| lock(&self.inner.switch_turns));
            let refreshing = lock(&self.inner.refreshing);
            let running = lock(&self.inner.running);
            let owed = lock(&self.inner.owed);
            if owed.changed {
                return Ok(Some(Schedule::default()));
            }
            let unseen = ProcessWait::default();
            let mut probes = Probes::default();
            for (index, row) in rows.iter().enumerate() {
                let Some(wait) = &row.wait else { continue };
                let Some(run) = running.get(&row.agent) else {
                    continue;
                };
                if refreshing.contains(&row.agent)
                    || notices
                        .as_ref()
                        .is_some_and(|turns| turns.contains_key(&row.agent))
                    || row.planned_runtime != run.runtime
                    || row.pid != run.pid.map(i64::from)
                    || run.detached.load(Ordering::SeqCst)
                    || run.reaped.load(Ordering::SeqCst)
                {
                    continue;
                }
                let provider = run.runtime.provider_of(run.model.as_deref());
                let Some((_, current)) = selected.iter().find(|((runtime, key), _)| {
                    *runtime == run.runtime && Some(key.as_str()) == provider
                }) else {
                    continue;
                };
                let state = owed.processes.get(&run.generation).unwrap_or(&unseen);
                let ready = row.state == WorkerState::Idle && idle(run) && !state.sent;
                if &run.account != current {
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
                    && state.login.as_ref() != schedule.login_of(run.runtime)
                {
                    if relogin_due(state.relogin, wait.tries, now) {
                        self.restart_soon(&row.agent, run.generation);
                        continue;
                    }
                    if let Some(at) = relogin_at(state.relogin, wait.tries) {
                        schedule.wake_at(at);
                    }
                }
                let key = Retry {
                    index,
                    generation: run.generation,
                    written: state.written,
                    sent: state.sent,
                };
                if ready && state.released.contains(&wait.group()) {
                    due.push(key);
                }
                let turn = WaitingTurn {
                    key,
                    group: wait.group(),
                    since: wait.since,
                    tried_at: wait.tried_at,
                    tries: wait.tries,
                    resets_at: wait.resets_at,
                };
                probes.add(Binding::of(run, state.login.as_ref()), turn);
            }
            probes.batches
        };
        for mut batch in batches {
            // Keep a probe in flight first even when an older worker has just become idle.
            batch.sort_unstable_by_key(|turn| {
                (!turn.key.sent, turn.since, &rows[turn.key.index].agent)
            });
            let plan = rerun_plan(now, &batch, &[]);
            if let Some(at) = plan.next_at {
                schedule.wake_at(at);
            }
            due.extend(plan.due.into_iter().filter(|retry| !retry.sent));
        }
        for retry in due {
            let generation = retry.generation;
            let row = &rows[retry.index];
            let Some(wait) = &row.wait else { continue };
            if lock(&self.inner.owed)
                .processes
                .get(&generation)
                .is_some_and(|state| state.sent)
            {
                continue;
            }
            let text = self
                .with_catch_up(
                    row,
                    Some(retry_turn(row.planned_runtime, wait.reason).to_owned()),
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
            let state = owed.processes.entry(generation).or_default();
            if state.written != retry.written || state.sent {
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
        Ok(Some(schedule))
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
        let next = match supervisor.serve_owed_turns().await {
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
                    ..Schedule::default()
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
            // Host registration changes and Claude Code's own login bypass the project bus.
            if next.index_changed().await {
                break;
            }
            if next.login.is_some() {
                let Some(strong) = inner.upgrade() else {
                    return;
                };
                let supervisor = Supervisor { inner: strong };
                if supervisor.login_mark().await != next.login {
                    break;
                }
            }
        }
    }
}

/// Every edit renames a fresh index into place.
async fn index_mark(index: &Path) -> Option<IndexMark> {
    use std::os::unix::fs::MetadataExt as _;
    let meta = tokio::fs::metadata(index).await.ok()?;
    Some((meta.ino(), meta.modified().ok()?))
}

#[cfg(test)]
mod tests {
    use fold_core::accounts::AccountName;
    use fold_core::turn_waits::{LOGIN_FIRST_WAIT, LimitKind};

    use super::*;

    #[test]
    fn only_network_recovery_can_reach_another_login_of_the_same_provider() {
        let old = AccountStamp {
            name: AccountName::parse("team").unwrap(),
            added_at: Timestamp::EPOCH,
        };
        let current = AccountStamp {
            added_at: old.added_at.checked_add(Duration::from_secs(1)).unwrap(),
            ..old.clone()
        };
        let source = Binding {
            runtime: Runtime::Omp,
            provider: None,
            account: Some(&current),
            login: None,
        };
        for group in [WaitGroup::LOGIN, WaitGroup::limit(LimitKind::Usage)] {
            let recovery = released_by(true, Some(group));
            let mut releases = Vec::new();
            for (runtime, account) in [(Runtime::Claude, &current), (Runtime::Omp, &old)] {
                source.share_recovery(
                    Binding {
                        runtime,
                        provider: None,
                        account: Some(account),
                        login: None,
                    },
                    &recovery,
                    &mut releases,
                );
                if runtime == Runtime::Claude {
                    assert!(releases.is_empty());
                } else {
                    assert_eq!(releases, [WaitGroup::NETWORK]);
                }
            }
            source.share_recovery(
                Binding {
                    runtime: Runtime::Omp,
                    provider: None,
                    account: Some(&current),
                    login: None,
                },
                &recovery,
                &mut releases,
            );
            assert_eq!(releases, [WaitGroup::NETWORK, group]);
        }
    }

    #[test]
    fn one_probe_per_credential_even_with_matching_labels_and_registration_times() {
        let start = Timestamp::EPOCH;
        let stamp = AccountStamp {
            name: AccountName::parse("team").unwrap(),
            added_at: start,
        };
        let newer = AccountStamp {
            added_at: start.checked_add(Duration::from_secs(1)).unwrap(),
            ..stamp.clone()
        };
        let now = start.checked_add(LOGIN_FIRST_WAIT).unwrap();
        for group in [
            WaitGroup::NETWORK,
            WaitGroup::LOGIN,
            WaitGroup::limit(LimitKind::Usage),
        ] {
            let mut probes = Probes::default();
            for (index, (runtime, account)) in [
                (Runtime::Claude, &stamp),
                (Runtime::Omp, &stamp),
                (Runtime::Omp, &stamp),
                (Runtime::Omp, &newer),
            ]
            .into_iter()
            .enumerate()
            {
                probes.add(
                    Binding {
                        runtime,
                        provider: None,
                        account: Some(account),
                        login: None,
                    },
                    WaitingTurn {
                        key: Retry {
                            index,
                            generation: 1,
                            written: 0,
                            sent: false,
                        },
                        group,
                        since: start,
                        tried_at: start,
                        tries: 0,
                        resets_at: None,
                    },
                );
            }
            let due: Vec<_> = probes
                .batches
                .iter()
                .flat_map(|batch| rerun_plan(now, batch, &[]).due)
                .map(|retry| retry.index)
                .collect();
            assert_eq!(due, [0, 1, 3], "{group:?}");
        }
    }
}
