#[cfg(target_os = "linux")]
pub(super) use linux::{become_subreaper, sweep};

/// Without a child subreaper an orphan goes to init and its group is all the runner can stop.
#[cfg(not(target_os = "linux"))]
pub(super) fn become_subreaper() -> std::io::Result<()> {
    Ok(())
}

#[cfg(not(target_os = "linux"))]
pub(super) fn sweep(_marker: &str, _group: Option<i32>, _spare: Option<i32>) {}

#[cfg(target_os = "linux")]
mod linux {
    use std::collections::{BTreeMap, BTreeSet};
    use std::io;
    use std::time::{Duration, Instant};

    use rustix::process::{Pid, Signal, WaitOptions, getpid, kill_process, waitpid};

    /// How long a sweep waits for killed processes to come back and be reaped.
    const SWEEP_TIME: Duration = Duration::from_secs(2);
    const SWEEP_PAUSE: Duration = Duration::from_millis(10);

    pub(in crate::confine) fn become_subreaper() -> io::Result<()> {
        rustix::process::set_child_subreaper(Some(getpid())).map_err(io::Error::from)
    }

    struct Entry {
        ppid: i32,
        pgid: i32,
    }

    /// Kills every process whose environment holds the entry `marker` or whose process group is `group`, and every descendant of one, until none is left, then reaps those that came back to this process, the child subreaper, except `spare`. Never this process itself. A process whose parent dies comes back to the subreaper as it dies, so each round reads the processes again; one killed in an earlier round is reaped in a later one, after its environment is gone.
    pub(in crate::confine) fn sweep(marker: &str, group: Option<i32>, spare: Option<i32>) {
        let me = getpid().as_raw_nonzero().get();
        let deadline = Instant::now() + SWEEP_TIME;
        let mut killed = BTreeSet::new();
        loop {
            let table = processes();
            let mut found: BTreeSet<i32> = table
                .iter()
                .filter(|(pid, entry)| {
                    Some(entry.pgid) == group || carries(**pid, marker.as_bytes())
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
            killed.retain(|pid| Some(*pid) != spare && !reaped(*pid, me));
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

    /// The parent and process group of `pid` from `/proc/<pid>/stat`, read after the command name, which may hold spaces and parentheses.
    fn entry(pid: i32) -> Option<Entry> {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        let after_name = stat.get(stat.rfind(')')? + 1..)?;
        let mut fields = after_name.split_whitespace().skip(1);
        let ppid = fields.next()?.parse().ok()?;
        let pgid = fields.next()?.parse().ok()?;
        Some(Entry { ppid, pgid })
    }

    /// Whether the environment `pid` started with holds the entry `marker`; false when it cannot be read, as for another user's process or a zombie.
    fn carries(pid: i32, marker: &[u8]) -> bool {
        std::fs::read(format!("/proc/{pid}/environ"))
            .is_ok_and(|environ| environ.split(|byte| *byte == 0).any(|item| item == marker))
    }
}
