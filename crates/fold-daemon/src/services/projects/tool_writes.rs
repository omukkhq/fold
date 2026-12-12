use std::collections::{BTreeMap, VecDeque};
use std::sync::{Mutex, MutexGuard};
use std::time::SystemTime;

use fold_core::Timestamp;
use fold_vcs::shared::FileStamp;

use crate::support::lock;

/// The most files kept, so a busy project keeps a bounded list.
const MAX_WRITTEN: usize = 1024;

/// The files in the project folder that fold's own tools wrote, so the detection of a worker's changes never reports a write that no worker made. A worker's tool call and a write of fold's tool can fall in the same second, so the time cannot tell them apart; the exact size and modification time the tool left can: a later write of a worker leaves another stamp and is reported as before. It lives in memory only.
#[derive(Debug, Default)]
pub struct ToolWrites {
    written: Mutex<Written>,
}

#[derive(Debug, Default)]
struct Written {
    stamps: BTreeMap<String, FileStamp>,
    order: VecDeque<String>,
}

impl ToolWrites {
    /// Takes the list for a whole write or a whole look at the shared files, so the look never reads a file between the tool's rename and its note, and never meets the tool's temporary file. Hold it only in blocking work.
    pub fn exclusive(&self) -> WriteGuard<'_> {
        WriteGuard {
            written: lock(&self.written),
        }
    }

    /// Whether `path`, as the project folder's follow saw it changed at `at`, is a file a tool wrote and left at that time, or the temporary file of such a write ([`temp_of`]).
    pub fn covers_change(&self, path: &[u8], at: Option<Timestamp>) -> bool {
        let Ok(path) = std::str::from_utf8(path) else {
            return false;
        };
        let written = lock(&self.written);
        if let Some(stamp) = written.stamps.get(path) {
            return at.is_some() && at == time_of(stamp.modified);
        }
        written.stamps.keys().any(|file| temp_of(file, path))
    }
}

/// The exclusive hold of [`ToolWrites::exclusive`].
pub struct WriteGuard<'a> {
    written: MutexGuard<'a, Written>,
}

impl WriteGuard<'_> {
    /// Notes that a tool left `path` (relative to the project folder) with `stamp`.
    pub fn wrote(&mut self, path: &str, stamp: FileStamp) {
        if self.written.stamps.insert(path.to_owned(), stamp).is_none() {
            self.written.order.push_back(path.to_owned());
            if self.written.order.len() > MAX_WRITTEN
                && let Some(oldest) = self.written.order.pop_front()
            {
                self.written.stamps.remove(&oldest);
            }
        }
    }

    /// Whether `path` has the `stamp` a tool left.
    pub fn covers(&self, path: &str, stamp: FileStamp) -> bool {
        self.written.stamps.get(path) == Some(&stamp)
    }
}

fn time_of(modified: Option<SystemTime>) -> Option<Timestamp> {
    modified.and_then(|time| Timestamp::from_system_time(time).ok())
}

/// Whether `candidate` is the temporary file `fold_vcs::atomic::write_atomic` makes beside `file`: `.save-<name>-<process>-<number>.tmp` in the same folder.
fn temp_of(file: &str, candidate: &str) -> bool {
    let (folder, name) = file.rsplit_once('/').unwrap_or(("", file));
    let (candidate_folder, candidate_name) = candidate.rsplit_once('/').unwrap_or(("", candidate));
    folder == candidate_folder
        && candidate_name.starts_with(&format!(".save-{name}-"))
        && candidate_name.ends_with(".tmp")
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn stamp(size: u64, seconds: u64) -> FileStamp {
        FileStamp {
            size,
            modified: Some(SystemTime::UNIX_EPOCH + Duration::from_secs(seconds)),
        }
    }

    #[test]
    fn a_file_is_covered_only_at_the_stamp_the_tool_left() {
        let writes = ToolWrites::default();
        writes.exclusive().wrote("design/a.md", stamp(3, 10));
        let guard = writes.exclusive();
        assert!(guard.covers("design/a.md", stamp(3, 10)));
        assert!(!guard.covers("design/a.md", stamp(3, 11)));
        assert!(!guard.covers("design/a.md", stamp(4, 10)));
        assert!(!guard.covers("design/b.md", stamp(3, 10)));
        drop(guard);
        let at = Timestamp::from_millis(10_000).ok();
        assert!(writes.covers_change(b"design/a.md", at));
        assert!(!writes.covers_change(b"design/a.md", Timestamp::from_millis(11_000).ok()));
        assert!(!writes.covers_change(b"design/a.md", None));
        assert!(!writes.covers_change(b"\xff", at));
    }

    #[test]
    fn the_temporary_file_of_a_write_is_covered_only_beside_its_file() {
        let writes = ToolWrites::default();
        writes.exclusive().wrote("design/a.md", stamp(3, 10));
        writes.exclusive().wrote(".env", stamp(3, 10));
        assert!(writes.covers_change(b"design/.save-a.md-12-3.tmp", None));
        assert!(writes.covers_change(b".save-.env-12-3.tmp", None));
        assert!(!writes.covers_change(b"other/.save-a.md-12-3.tmp", None));
        assert!(!writes.covers_change(b"design/.save-b.md-12-3.tmp", None));
        assert!(!writes.covers_change(b"design/.save-a.md-12-3.txt", None));
    }

    #[test]
    fn the_list_keeps_the_newest_files() {
        let writes = ToolWrites::default();
        for number in 0..=MAX_WRITTEN {
            writes.exclusive().wrote(&format!("f{number}"), stamp(1, 1));
        }
        let guard = writes.exclusive();
        assert!(!guard.covers("f0", stamp(1, 1)));
        assert!(guard.covers(&format!("f{MAX_WRITTEN}"), stamp(1, 1)));
    }
}
