use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};

use fold_core::policy::{self, HumanPeer, SessionPeer};
use fold_core::{AgentName, FoldError, Timestamp, codes};
use fold_store::projects::{self, MainSessionProcess};
use fold_store::{Store, agents};

use super::AgentError;
use crate::projects::Projects;
use crate::support::lock;

/// The most parents a walk follows. A real process tree is far shallower; the bound only ends a walk through a table that changed under it.
const MAX_DEPTH: usize = 64;

/// A worker that fold started, of any open project, whose process is the socket peer or one of its ancestors, or a check command that fold runs. A check acts for the worker that asked for its run, and `agent` is `None` for a check that fold runs for no worker, such as an integration check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerWorker {
    pub project: String,
    pub agent: Option<AgentName>,
}

/// The check commands this daemon runs, by the pid of each command's shell, which leads the command's process group: the registration's token and the worker the check acts for.
static CHECKS: LazyLock<Mutex<HashMap<u32, (u64, PeerWorker)>>> = LazyLock::new(Mutex::default);

static NEXT_CHECK: AtomicU64 = AtomicU64::new(0);

/// A check command's place in the registry the peer checks read, from its spawn until it is dropped. A check runs commands from a file that a worker can change, so a process under it must not pass for the user's terminal. Dropping removes only this registration, so a later check whose shell got the same pid keeps its own.
#[derive(Debug)]
pub(crate) struct CheckPeer {
    pid: u32,
    token: u64,
}

impl Drop for CheckPeer {
    fn drop(&mut self) {
        let mut checks = lock(&CHECKS);
        if checks
            .get(&self.pid)
            .is_some_and(|(token, _)| *token == self.token)
        {
            checks.remove(&self.pid);
        }
    }
}

/// Registers the shell `pid` of a check command that this daemon spawned, acting for `owner`.
pub(crate) fn register_check(pid: u32, owner: PeerWorker) -> CheckPeer {
    let token = NEXT_CHECK.fetch_add(1, Ordering::Relaxed);
    lock(&CHECKS).insert(pid, (token, owner));
    CheckPeer { pid, token }
}

/// The check that `chain`, a process and its ancestors nearest first, runs under. A registered pid counts only while this daemon is its parent, so a pid that an ended check's shell left and another process took never matches.
pub fn check_peer(chain: &[u32]) -> Option<PeerWorker> {
    let checks = lock(&CHECKS);
    let daemon = std::process::id();
    chain.iter().enumerate().find_map(|(at, pid)| {
        let parent = chain.get(at + 1).copied().unwrap_or(1);
        checks
            .get(pid)
            .filter(|_| parent == daemon)
            .map(|(_, owner)| owner.clone())
    })
}

/// Records `pid`, the kernel's peer pid of `fld claude` or `fld new`, as the Claude Code process of a personal main session in the host registry, with its start time, which tells it from a later process with the same pid. The launcher registers itself just before it replaces itself with `claude`, which keeps the pid and the start time, so the row names the Claude Code process and every process it starts, such as its `fld mcp` adapter, its Bash commands and its hooks. A connection with the `main` tag records nothing, because a seed or a test client connects as main from the person's own terminal. The row outlives a daemon restart and stays while that process runs, also after a newer main session took the window over; the rows of processes that ended go at the next record. Returns `None` when the process is gone or is init.
pub async fn register_main_session(
    registry: &Store,
    now: Timestamp,
    pid: u32,
) -> Result<Option<u32>, AgentError> {
    if pid <= 1 {
        return Ok(None);
    }
    let recorded = projects::main_session_processes(registry.read()).await?;
    let found = tokio::task::spawn_blocking(move || {
        let started = process_start(pid)?;
        let ended: Vec<MainSessionProcess> = recorded
            .into_iter()
            .filter(|process| process.pid != pid && !runs(process))
            .collect();
        Some((MainSessionProcess { pid, started }, ended))
    })
    .await
    .map_err(|_| walk_failed())?;
    let Some((process, ended)) = found else {
        return Ok(None);
    };
    registry
        .write(async |tx| projects::record_main_session_process(tx, &process, &ended, now).await)
        .await?;
    Ok(Some(process.pid))
}

/// Whether `chain`, a process and its ancestors nearest first, runs under one of the `recorded` Claude Code processes of personal main sessions that still runs. Blocking: it reads the start time of each recorded process in the chain.
pub fn main_session_peer(chain: &[u32], recorded: &[MainSessionProcess]) -> bool {
    recorded
        .iter()
        .any(|process| chain.contains(&process.pid) && runs(process))
}

/// Whether the recorded process still runs: no later process took its pid.
fn runs(process: &MainSessionProcess) -> bool {
    process_start(process.pid).as_ref() == Some(&process.started)
}

/// The process tree that a request naming a human comes from: under a worker or a check of any open project, under the Claude Code process of a personal main session that `registry` records, or neither. A worker or a check wins over a main session that started it. Like [`peer_worker`], a process table that cannot be read fails the lookup, and a peer that forked twice to leave a tree is not found.
pub async fn human_peer(
    projects: &Projects,
    registry: &Store,
    pid: Option<u32>,
) -> Result<HumanPeer, AgentError> {
    let Some(pid) = pid else {
        return Ok(HumanPeer::Person);
    };
    let workers = live_workers(projects).await?;
    let recorded = projects::main_session_processes(registry.read()).await?;
    if workers.is_empty() && lock(&CHECKS).is_empty() && recorded.is_empty() {
        return Ok(HumanPeer::Person);
    }
    let (chain, main) = tokio::task::spawn_blocking(move || {
        let chain = process_chain(pid)?;
        let main = main_session_peer(&chain, &recorded);
        Some((chain, main))
    })
    .await
    .map_err(|_| walk_failed())?
    .ok_or_else(unreadable_parents)?;
    if chain.iter().any(|pid| workers.contains_key(pid)) || check_peer(&chain).is_some() {
        return Ok(HumanPeer::Worker);
    }
    Ok(if main {
        HumanPeer::MainSession
    } else {
        HumanPeer::Person
    })
}

/// The worker whose process tree holds the process `pid`, or the check command it runs under, if any. Without a live worker process or a running check on the host it reads no process table. A process table that cannot be read fails the lookup, so a peer is never counted outside every worker only because its parents are unknown. A peer that forked twice to leave the tree is not found, whether it left a worker or a check.
pub async fn peer_worker(
    projects: &Projects,
    pid: Option<u32>,
) -> Result<Option<PeerWorker>, AgentError> {
    let Some(pid) = pid else {
        return Ok(None);
    };
    let mut workers = live_workers(projects).await?;
    if workers.is_empty() && lock(&CHECKS).is_empty() {
        return Ok(None);
    }
    let chain = tokio::task::spawn_blocking(move || process_chain(pid))
        .await
        .map_err(|_| walk_failed())?
        .ok_or_else(unreadable_parents)?;
    let worker = chain.iter().find_map(|pid| workers.remove(pid));
    Ok(worker.or_else(|| check_peer(&chain)))
}

/// The live worker processes of every open project, by pid.
async fn live_workers(projects: &Projects) -> Result<HashMap<u32, PeerWorker>, AgentError> {
    let mut workers = HashMap::new();
    for handle in projects.handles() {
        for (worker, agent) in agents::live_worker_pids(handle.store.read()).await? {
            workers.insert(
                worker,
                PeerWorker {
                    project: handle.slug.clone(),
                    agent: Some(agent),
                },
            );
        }
    }
    Ok(workers)
}

fn walk_failed() -> FoldError {
    FoldError::new(codes::INTERNAL_ERROR, "the process walk failed")
}

fn unreadable_parents() -> FoldError {
    FoldError::new(
        codes::INTERNAL_ERROR,
        "the daemon could not read the parent processes of the socket peer",
    )
    .with_hint("run the command again")
}

/// Refuses `agent` to a socket peer under a worker of another agent, for a socket route that names its agent itself instead of a bound session.
pub async fn require_peer_agent(
    projects: &Projects,
    pid: Option<u32>,
    project: &str,
    agent: &AgentName,
) -> Result<(), AgentError> {
    let peer = session_peer(peer_worker(projects, pid).await?, project);
    if let Err(denied) = policy::can_bind_agent(&peer, agent) {
        let worker = peer.worker().map(AgentName::as_str);
        tracing::warn!(agent = %agent, worker, "refused a hook from a worker's or a check's process tree");
        return Err(FoldError::from(denied).into());
    }
    Ok(())
}

/// What a session in project `project` may act as, given the worker or the check its peer runs under.
pub fn session_peer(worker: Option<PeerWorker>, project: &str) -> SessionPeer {
    match worker {
        None => SessionPeer::Unsupervised,
        Some(PeerWorker { agent: None, .. }) => SessionPeer::Check,
        Some(PeerWorker {
            project: own,
            agent: Some(agent),
        }) if own == project => SessionPeer::Worker(agent),
        Some(_) => SessionPeer::OtherProjectWorker,
    }
}

/// `pid` and its ancestors, nearest first, up to the first process without a readable parent. Pid 1 and the kernel's pid 0 end the chain, because every process descends from them. `None` when the process table or the entry of `pid` itself cannot be read.
pub fn process_chain(pid: u32) -> Option<Vec<u32>> {
    walk(pid, parents()?)
}

fn walk(pid: u32, mut parent_of: impl FnMut(u32) -> Option<u32>) -> Option<Vec<u32>> {
    let mut chain = vec![pid];
    let mut parent = parent_of(pid)?;
    while parent > 1 && !chain.contains(&parent) && chain.len() < MAX_DEPTH {
        chain.push(parent);
        match parent_of(parent) {
            Some(next) => parent = next,
            None => break,
        }
    }
    Some(chain)
}

/// The fourth field of `/proc/<pid>/stat`. The second field, the command name, sits in parentheses and may hold spaces and parentheses itself, so the fields are counted after its last `)`.
#[cfg(target_os = "linux")]
fn parents() -> Option<impl FnMut(u32) -> Option<u32>> {
    Some(|pid| {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        parse_stat_parent(&stat)
    })
}

#[cfg(any(target_os = "linux", test))]
fn parse_stat_parent(stat: &str) -> Option<u32> {
    let (_, fields) = stat.rsplit_once(')')?;
    fields.split_whitespace().nth(1)?.parse().ok()
}

/// The start time of the process `pid`, the 22nd field of `/proc/<pid>/stat`, counted after the command name's last `)` as in [`parse_stat_parent`]. `None` when the process is gone.
#[cfg(target_os = "linux")]
pub fn process_start(pid: u32) -> Option<String> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    parse_stat_start(&stat).map(str::to_owned)
}

#[cfg(any(target_os = "linux", test))]
fn parse_stat_start(stat: &str) -> Option<&str> {
    let (_, fields) = stat.rsplit_once(')')?;
    fields.split_whitespace().nth(19)
}

/// The start time of the process `pid` as `ps` gives it. `None` when the process is gone or `ps` fails.
#[cfg(not(target_os = "linux"))]
pub fn process_start(pid: u32) -> Option<String> {
    let output = start_command(pid)
        .output()
        .ok()
        .filter(|output| output.status.success())?;
    let started = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    (!started.is_empty()).then_some(started)
}

/// `ps` prints `lstart` in the local time zone and the locale's date format, so a fixed zone and locale keep a recorded start time equal to the one that a daemon started from another environment, such as launchd, reads later.
#[cfg(any(not(target_os = "linux"), test))]
fn start_command(pid: u32) -> std::process::Command {
    let mut command = std::process::Command::new("/bin/ps");
    command
        .args(["-o", "lstart=", "-p", &pid.to_string()])
        .env("LC_ALL", "C")
        .env("TZ", "UTC0");
    command
}

/// One `ps` listing of every process, read once per walk. macOS has no `/proc`. `None` when `ps` fails or lists nothing.
#[cfg(not(target_os = "linux"))]
fn parents() -> Option<impl FnMut(u32) -> Option<u32>> {
    let output = std::process::Command::new("/bin/ps")
        .args(["-A", "-o", "pid=", "-o", "ppid="])
        .output()
        .ok()
        .filter(|output| output.status.success())?;
    let table = parse_ps_table(&String::from_utf8_lossy(&output.stdout));
    (!table.is_empty()).then_some(move |pid| table.get(&pid).copied())
}

#[cfg(any(not(target_os = "linux"), test))]
fn parse_ps_table(listing: &str) -> HashMap<u32, u32> {
    listing
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            Some((fields.next()?.parse().ok()?, fields.next()?.parse().ok()?))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_walk_follows_parents_and_stops_at_init_a_loop_or_the_bound() {
        let table = HashMap::from([(40, 30), (30, 20), (20, 1)]);
        let parent = |pid| table.get(&pid).copied();
        assert_eq!(walk(40, parent), Some(vec![40, 30, 20]));
        let looped = HashMap::from([(5, 6), (6, 5)]);
        assert_eq!(walk(5, |pid| looped.get(&pid).copied()), Some(vec![5, 6]));
        let orphan = HashMap::from([(8, 9)]);
        assert_eq!(walk(8, |pid| orphan.get(&pid).copied()), Some(vec![8, 9]));
        let deep = walk(1000, |pid| Some(pid + 1)).unwrap();
        assert_eq!(deep.len(), MAX_DEPTH);
    }

    #[test]
    fn an_unreadable_peer_has_no_chain() {
        assert_eq!(walk(7, |_| None), None);
        let empty = parse_ps_table("");
        assert_eq!(walk(7, |pid| empty.get(&pid).copied()), None);
    }

    #[test]
    fn a_stat_line_gives_the_start_time_after_the_command_name() {
        let stat = "4242 (we (ird) name) S 17 4242 4242 0 -1 4194560 100 0 0 0 1 2 0 0 20 0 1 0 987654 1234 56";
        assert_eq!(parse_stat_start(stat), Some("987654"));
        assert_eq!(parse_stat_start("4242 (short) S 17"), None);
    }

    #[test]
    fn ps_gives_a_start_time_in_one_zone_and_locale_whatever_the_daemon_runs_with() {
        use std::ffi::OsStr;
        let command = start_command(42);
        let envs: Vec<_> = command.get_envs().collect();
        assert_eq!(
            envs,
            [
                (OsStr::new("LC_ALL"), Some(OsStr::new("C"))),
                (OsStr::new("TZ"), Some(OsStr::new("UTC0"))),
            ]
        );
        assert_eq!(
            command.get_args().collect::<Vec<_>>(),
            ["-o", "lstart=", "-p", "42"]
        );
    }

    #[test]
    fn a_recorded_main_session_counts_only_while_its_process_runs() {
        let mut claude = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        let me = std::process::id();
        let process = MainSessionProcess {
            pid: claude.id(),
            started: process_start(claude.id()).unwrap(),
        };
        let recorded = [process.clone()];
        assert!(main_session_peer(&[claude.id(), me], &recorded));
        assert!(!main_session_peer(&[me], &recorded), "outside the session");
        let reused = [MainSessionProcess {
            started: format!("{}0", process.started),
            ..process.clone()
        }];
        assert!(
            !main_session_peer(&[claude.id(), me], &reused),
            "another process with the same pid"
        );
        claude.kill().unwrap();
        claude.wait().unwrap();
        assert!(
            !main_session_peer(&[claude.id()], &recorded),
            "an ended process"
        );
    }

    #[test]
    fn stat_and_ps_lines_give_the_parent() {
        assert_eq!(
            parse_stat_parent("4242 (we (ird) name) S 17 4242 4242 0"),
            Some(17)
        );
        assert_eq!(parse_stat_parent("4242 no parens"), None);
        let table = parse_ps_table("  1     0\n 812     1\nbad line\n 900   812\n");
        assert_eq!(table.get(&900), Some(&812));
        assert_eq!(table.get(&812), Some(&1));
        assert_eq!(table.len(), 3);
    }

    #[test]
    fn the_chain_of_a_child_holds_this_process() {
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        let chain = process_chain(child.id()).unwrap();
        child.kill().unwrap();
        child.wait().unwrap();
        assert_eq!(chain[0], child.id());
        assert_eq!(chain.get(1), Some(&std::process::id()));
        assert_eq!(process_chain(child.id()), None, "a reaped peer");
    }

    #[test]
    fn a_session_in_the_workers_project_is_that_worker() {
        let worker = || {
            Some(PeerWorker {
                project: "app".to_owned(),
                agent: Some(AgentName::parse("web-worker").unwrap()),
            })
        };
        assert_eq!(
            session_peer(worker(), "app"),
            SessionPeer::Worker(AgentName::parse("web-worker").unwrap())
        );
        assert_eq!(
            session_peer(worker(), "other"),
            SessionPeer::OtherProjectWorker
        );
        assert_eq!(session_peer(None, "app"), SessionPeer::Unsupervised);
        let check = PeerWorker {
            project: "app".to_owned(),
            agent: None,
        };
        assert_eq!(session_peer(Some(check), "app"), SessionPeer::Check);
    }

    #[test]
    fn a_registered_check_counts_only_while_this_process_is_its_parent() {
        let owner = PeerWorker {
            project: "app".to_owned(),
            agent: Some(AgentName::parse("web-worker").unwrap()),
        };
        let me = std::process::id();
        let (leader, child) = (u32::MAX - 7, u32::MAX - 8);
        let first = register_check(leader, owner.clone());
        assert_eq!(check_peer(&[child, leader, me]), Some(owner.clone()));
        assert_eq!(check_peer(&[leader, me, 1]), Some(owner.clone()));
        assert_eq!(check_peer(&[child, leader, me - 1]), None, "another parent");
        assert_eq!(check_peer(&[child, me]), None);
        let later = PeerWorker {
            project: "app".to_owned(),
            agent: None,
        };
        let second = register_check(leader, later.clone());
        drop(first);
        assert_eq!(
            check_peer(&[leader, me]),
            Some(later),
            "the older registration leaves the newer one"
        );
        drop(second);
        assert_eq!(check_peer(&[leader, me]), None);
    }
}
