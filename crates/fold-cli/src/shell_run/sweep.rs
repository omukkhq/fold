use std::collections::BTreeSet;

#[cfg(target_os = "linux")]
pub(super) use linux::{become_subreaper, children, now_ticks, sweep};

/// What one sweep kills, with every process below each.
#[cfg_attr(
    not(target_os = "linux"),
    expect(
        dead_code,
        reason = "only the Linux sweep reads the targets; elsewhere the runner stops the process group alone"
    )
)]
pub(super) struct Targets<'a> {
    /// The processes whose environment holds this entry.
    pub(super) marker: Option<&'a str>,
    /// The processes of this process group.
    pub(super) group: Option<i32>,
    /// With a set, every child of this process that the set does not hold: the processes that came back to the child subreaper, such as one that left its group and cleared its environment.
    pub(super) strays_except: Option<&'a BTreeSet<i32>>,
    /// With a tick of [`now_ticks`], only the strays that started before it: a sweep that runs beside the runner, after a dropped command, never takes a child that the runner started since.
    pub(super) strays_before: Option<u64>,
    /// Processes killed but never waited for, and never taken as strays: the children tokio owns, which tokio reaps.
    pub(super) spare: &'a BTreeSet<i32>,
}

/// Without a child subreaper an orphan goes to init and its group is all the runner can stop.
#[cfg(not(target_os = "linux"))]
pub(super) fn become_subreaper() -> std::io::Result<()> {
    Ok(())
}

#[cfg(not(target_os = "linux"))]
pub(super) fn sweep(_targets: &Targets<'_>) {}

#[cfg(not(target_os = "linux"))]
pub(super) fn children() -> BTreeSet<i32> {
    BTreeSet::new()
}

#[cfg(not(target_os = "linux"))]
pub(super) fn now_ticks() -> Option<u64> {
    None
}

#[cfg(target_os = "linux")]
mod linux {
    use std::collections::{BTreeMap, BTreeSet};
    use std::io;
    use std::time::{Duration, Instant};

    use rustix::process::{Pid, Signal, WaitOptions, getpid, kill_process, waitpid};

    use super::Targets;

    /// How long a sweep waits for killed processes to come back and be reaped.
    const SWEEP_TIME: Duration = Duration::from_secs(2);
    const SWEEP_PAUSE: Duration = Duration::from_millis(10);

    pub(in crate::shell_run) fn become_subreaper() -> io::Result<()> {
        rustix::process::set_child_subreaper(Some(getpid())).map_err(io::Error::from)
    }

    struct Entry {
        ppid: i32,
        pgid: i32,
        /// When the process started, in clock ticks since boot.
        start: u64,
    }

    /// The time since boot in the clock ticks that `/proc/<pid>/stat` gives a process's start in.
    pub(in crate::shell_run) fn now_ticks() -> Option<u64> {
        // SAFETY: `sysconf` only reads a constant of the system.
        let hz = u64::try_from(unsafe { libc::sysconf(libc::_SC_CLK_TCK) }).ok()?;
        let mut now = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // SAFETY: `clock_gettime` writes only the `timespec` it gets, which lives for the whole call.
        if unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &raw mut now) } != 0 {
            return None;
        }
        let seconds = u64::try_from(now.tv_sec).ok()?;
        let nanos = u64::try_from(now.tv_nsec).ok()?;
        Some(seconds * hz + nanos * hz / 1_000_000_000)
    }

    /// The children of this process now.
    pub(in crate::shell_run) fn children() -> BTreeSet<i32> {
        let me = getpid().as_raw_nonzero().get();
        processes()
            .into_iter()
            .filter(|(_, entry)| entry.ppid == me)
            .map(|(pid, _)| pid)
            .collect()
    }

    /// Kills every process of `targets` and every descendant of one, until none is left, then reaps those that came back to this process, the child subreaper, except the spared ones. Never this process itself. A process whose parent dies comes back to the subreaper as it dies, so each round reads the processes again; one killed in an earlier round is reaped in a later one, after its environment is gone.
    pub(in crate::shell_run) fn sweep(targets: &Targets<'_>) {
        let me = getpid().as_raw_nonzero().get();
        let deadline = Instant::now() + SWEEP_TIME;
        let mut killed = BTreeSet::new();
        loop {
            let table = processes();
            let mut found: BTreeSet<i32> = table
                .iter()
                .filter(|(pid, entry)| {
                    Some(entry.pgid) == targets.group
                        || targets
                            .marker
                            .is_some_and(|marker| carries(**pid, marker.as_bytes()))
                        || targets.strays_except.is_some_and(|keep| {
                            entry.ppid == me
                                && !keep.contains(*pid)
                                && !targets.spare.contains(*pid)
                                && targets.strays_before.is_none_or(|tick| entry.start < tick)
                        })
                })
                .map(|(pid, _)| *pid)
                .collect();
            // Before the descendants: a runner that carries the marker itself would otherwise take in its own children, tokio's among them.
            found.remove(&me);
            loop {
                let below: Vec<i32> = table
                    .iter()
                    .filter(|(pid, entry)| !found.contains(*pid) && found.contains(&entry.ppid))
                    .map(|(pid, _)| *pid)
                    .collect();
                if below.is_empty() {
                    break;
                }
                found.extend(below);
            }
            for pid in &found {
                if let Some(pid) = Pid::from_raw(*pid) {
                    let _ = kill_process(pid, Signal::KILL);
                }
            }
            killed.extend(found.iter().copied());
            killed.retain(|pid| !targets.spare.contains(pid) && !reaped(*pid, me));
            if (found.is_empty() && killed.is_empty()) || Instant::now() >= deadline {
                return;
            }
            std::thread::sleep(SWEEP_PAUSE);
        }
    }

    /// Whether `pid` is gone or now reaped. A process that is still another process's child stays, to be reaped once it comes back.
    fn reaped(pid: i32, me: i32) -> bool {
        let Some(entry) = entry(pid) else {
            return true;
        };
        if entry.ppid != me {
            return false;
        }
        let Some(pid) = Pid::from_raw(pid) else {
            return true;
        };
        // Only this pid: waiting for any child would take tokio's children from it.
        !matches!(waitpid(Some(pid), WaitOptions::NOHANG), Ok(None))
    }

    fn processes() -> BTreeMap<i32, Entry> {
        let Ok(dir) = std::fs::read_dir("/proc") else {
            return BTreeMap::new();
        };
        dir.filter_map(Result::ok)
            .filter_map(|item| item.file_name().to_str()?.parse::<i32>().ok())
            .filter_map(|pid| Some((pid, entry(pid)?)))
            .collect()
    }

    /// The parent, process group and start of `pid` from `/proc/<pid>/stat`, read after the command name, which may hold spaces and parentheses.
    fn entry(pid: i32) -> Option<Entry> {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        let after_name = stat.get(stat.rfind(')')? + 1..)?;
        let mut fields = after_name.split_whitespace().skip(1);
        let ppid = fields.next()?.parse().ok()?;
        let pgid = fields.next()?.parse().ok()?;
        // The start is the 22nd field of the line, the 17th after the process group.
        let start = fields.nth(16)?.parse().ok()?;
        Some(Entry { ppid, pgid, start })
    }

    /// Whether the environment `pid` started with holds the entry `marker`; false when it cannot be read, as for another user's process or a zombie.
    fn carries(pid: i32, marker: &[u8]) -> bool {
        std::fs::read(format!("/proc/{pid}/environ"))
            .is_ok_and(|environ| environ.split(|byte| *byte == 0).any(|item| item == marker))
    }
}
