use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use fold_core::events::types;
use fold_core::layout::CHECKS_DIR;
use fold_core::{CheckRunId, FoldError, LiveEvent, Timestamp, codes};
use fold_store::Store;
use fold_store::reviews::checks;
use serde_json::json;

use crate::services::events::EventBus;
use crate::services::reviews::ReviewError;
use crate::support::{blocking, lock};

/// The most bytes of a command's output that its log file keeps: the first half and the last half of a larger output, with one line between them that says how many bytes were cut. The first error of a long build is near the start, the summary of a test run at the end.
pub const LOG_FILE_LIMIT: usize = 4 * 1024 * 1024;

/// How often a running command tells the event stream that its output grew, at most.
pub const OUTPUT_TICK: Duration = Duration::from_secs(1);

/// The most lines a line range of a log gives.
pub const RANGE_LINES: u64 = 200;

/// The most matching lines a search of a log gives.
pub const MATCH_LINES: usize = 100;

/// The most characters of all the lines one read of a log gives.
pub const LINES_CHARS: usize = 20_000;

/// The most characters of one line of a log that a read gives; a longer line ends with `…`.
pub const LINE_CHARS: usize = 1_000;

/// The longest search pattern, in characters.
pub const PATTERN_CHARS: usize = 200;

/// The folder of the log files of every check run of the project at `root`. It is beside fold's check directory, never in it, so the integration checks' tree never holds a log.
pub fn logs_dir(root: &Path) -> PathBuf {
    root.join(CHECKS_DIR).join("logs")
}

/// The log file of the command at `position` of `run`. Named by position, as a check's name comes from the checks file.
pub fn log_file(logs: &Path, run: CheckRunId, position: u32) -> PathBuf {
    logs.join(run.to_string()).join(format!("{position}.log"))
}

/// The output of one command as it arrives: its start up to half the file limit, then its end, of which at least the stored log's limit and the file's other half are kept.
#[derive(Debug)]
pub(super) struct Output {
    head: Vec<u8>,
    tail: Vec<u8>,
    total: u64,
    head_limit: usize,
    file_tail: usize,
    keep: usize,
}

impl Output {
    pub(super) fn new(file_limit: usize, log_limit: usize) -> Self {
        let head_limit = file_limit / 2;
        let file_tail = file_limit - head_limit;
        Self {
            head: Vec::new(),
            tail: Vec::new(),
            total: 0,
            head_limit,
            file_tail,
            keep: file_tail.max(log_limit),
        }
    }

    pub(super) fn push(&mut self, chunk: &[u8]) {
        self.total = self.total.saturating_add(chunk.len() as u64);
        let room = self
            .head_limit
            .saturating_sub(self.head.len())
            .min(chunk.len());
        let (head, rest) = chunk.split_at(room);
        self.head.extend_from_slice(head);
        self.tail.extend_from_slice(rest);
        // Trimmed only once the buffer holds twice what it keeps, so a long output is not moved on every chunk.
        if self.tail.len() > self.keep.saturating_mul(2) {
            let cut = self.tail.len() - self.keep;
            self.tail.drain(..cut);
        }
    }

    pub(super) fn total(&self) -> u64 {
        self.total
    }

    /// The bytes between the start and the end that are no longer held.
    fn dropped(&self) -> u64 {
        self.total
            .saturating_sub(self.head.len() as u64)
            .saturating_sub(self.tail.len() as u64)
    }

    /// The last `limit` bytes of the output, or fewer when the held end is shorter than `limit`.
    pub(super) fn end(&self, limit: usize) -> Vec<u8> {
        let from_tail = self.tail.len().min(limit);
        let from_head = if self.dropped() == 0 {
            (limit - from_tail).min(self.head.len())
        } else {
            0
        };
        let mut end = Vec::with_capacity(from_head + from_tail);
        end.extend_from_slice(&self.head[self.head.len() - from_head..]);
        end.extend_from_slice(&self.tail[self.tail.len() - from_tail..]);
        end
    }

    /// The text of the log file: the whole output, or its start and its end with a line between them that says how many bytes were cut.
    pub(super) fn file(&self) -> Vec<u8> {
        let end = self.tail.len().min(self.file_tail);
        let cut = self
            .total
            .saturating_sub(self.head.len() as u64)
            .saturating_sub(end as u64);
        let mut file = Vec::with_capacity(self.head.len() + end + 64);
        file.extend_from_slice(&self.head);
        if cut > 0 {
            if !file.is_empty() && !file.ends_with(b"\n") {
                file.push(b'\n');
            }
            file.extend_from_slice(
                format!("[fold cut {cut} bytes of the output here]\n").as_bytes(),
            );
        }
        file.extend_from_slice(&self.tail[self.tail.len() - end..]);
        file
    }
}

/// The command that runs in a run, and the end of its output so far.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunningOutput {
    pub position: u32,
    /// The check of the command; `None` is the setup.
    pub check: Option<String>,
    /// The end of the output so far, at most the stored log's limit.
    pub log: Vec<u8>,
    /// The size of the output so far.
    pub log_bytes: u64,
}

/// The commands of a running run as a read of the run shows them.
#[derive(Debug, Clone)]
pub(super) struct RunOutput {
    /// The check of each command in run order; `None` is the setup.
    pub commands: Vec<Option<String>>,
    /// The position of the command that runs, and its output so far.
    pub running: Option<(u32, Arc<Mutex<Output>>)>,
}

/// The running runs of a project, by run.
pub(super) type Outputs = Arc<Mutex<HashMap<CheckRunId, RunOutput>>>;

/// Where the output of a project's runs goes: the folder of their log files, and the bus of the live `checks.output` events.
#[derive(Debug, Clone)]
pub(super) struct OutputSink {
    pub logs: PathBuf,
    pub bus: EventBus,
}

/// The place of a run among the running runs, left when its commands end or the run is aborted.
pub(super) struct Registered {
    outputs: Outputs,
    run: CheckRunId,
}

impl Registered {
    pub(super) fn new(outputs: &Outputs, run: CheckRunId, commands: Vec<Option<String>>) -> Self {
        lock(outputs).insert(
            run,
            RunOutput {
                commands,
                running: None,
            },
        );
        Self {
            outputs: Arc::clone(outputs),
            run,
        }
    }

    /// Shows `output` as the output of the command at `position`, or no command when `None`.
    pub(super) fn running(&self, running: Option<(u32, Arc<Mutex<Output>>)>) {
        if let Some(entry) = lock(&self.outputs).get_mut(&self.run) {
            entry.running = running;
        }
    }
}

impl Drop for Registered {
    fn drop(&mut self) {
        lock(&self.outputs).remove(&self.run);
    }
}

/// The live `checks.output` events of one command: ids, its position and the size of its output, never its text.
pub(super) struct Notice {
    pub bus: EventBus,
    pub run: CheckRunId,
    pub position: u32,
    pub check: Option<String>,
    /// The size the last event told; `None` before the first.
    pub told: Option<u64>,
}

impl Notice {
    /// Sends an event when the output grew since the last one, or when none was sent yet.
    pub(super) fn tell(&mut self, total: u64) {
        if self.told != Some(total) {
            self.send(total, true);
        }
    }

    /// Sends the event of the command's end.
    pub(super) fn ended(&mut self, total: u64) {
        self.send(total, false);
    }

    fn send(&mut self, total: u64, running: bool) {
        self.told = Some(total);
        let data = json!({
            "run": self.run.to_string(),
            "position": self.position,
            "name": self.check.as_deref().unwrap_or("setup"),
            "setup": self.check.is_none(),
            "log_bytes": total,
            "running": running,
        });
        match LiveEvent::new(types::CHECKS_OUTPUT, None, data) {
            Ok(event) => self.bus.publish_live(event),
            Err(error) => {
                tracing::error!(run = %self.run, %error, "the checks.output event could not be made");
            }
        }
    }
}

/// Writes the log file of the command at `position` of `run`. A failed write leaves the stored end of the log as the only log and is logged, never a failure of the run.
pub(super) async fn write_log(logs: &Path, run: CheckRunId, position: u32, bytes: Vec<u8>) {
    let path = log_file(logs, run, position);
    let written = blocking(move || {
        fold_vcs::atomic::write_atomic(&path, &bytes).map_err(|error| {
            FoldError::new(
                codes::WORKSPACE_IO,
                format!("cannot write a check log: {}", error.kind()),
            )
        })
    })
    .await;
    if let Err(error) = written {
        tracing::warn!(run = %run, position, code = error.code(), "the log file of a check could not be written");
    }
}

/// The log file of the command at `position` of `run`, or `None` when there is none, such as for a run before log files or one whose logs gc removed.
pub(super) async fn read_log(
    logs: &Path,
    run: CheckRunId,
    position: u32,
) -> Result<Option<Vec<u8>>, FoldError> {
    let path = log_file(logs, run, position);
    blocking(move || match std::fs::read(&path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(FoldError::new(
            codes::WORKSPACE_IO,
            format!("cannot read a check log: {}", error.kind()),
        )),
    })
    .await
}

/// The part of a log that one read asks for: a line range, a search, or both, where the search looks only in the range.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LogQuery {
    /// The first line, from 1; 1 when `None`.
    pub from: Option<u64>,
    /// The last line; with no pattern, at most [`RANGE_LINES`] lines from `from` when `None`, and the end of the log with a pattern.
    pub to: Option<u64>,
    /// A literal text that each given line contains, case-sensitive.
    pub pattern: Option<String>,
}

impl LogQuery {
    /// Refuses a range that ends before it starts, a line 0 and an empty or too long pattern.
    pub fn check(&self) -> Result<(), FoldError> {
        let refuse = |field: &str, message: String| {
            Err(FoldError::new(codes::INVALID_REQUEST, message)
                .with_details([("field", json!(field))])
                .with_hint(
                    "lines count from 1, from is at most to, and a pattern is 1 to 200 characters",
                ))
        };
        if self.from == Some(0) {
            return refuse("from", "lines count from 1".to_owned());
        }
        if self.to == Some(0) {
            return refuse("to", "lines count from 1".to_owned());
        }
        if let (Some(from), Some(to)) = (self.from, self.to)
            && to < from
        {
            return refuse("to", "to is before from".to_owned());
        }
        if let Some(pattern) = &self.pattern {
            let chars = pattern.chars().count();
            if chars == 0 || chars > PATTERN_CHARS {
                return refuse(
                    "pattern",
                    format!("a pattern is 1 to {PATTERN_CHARS} characters"),
                );
            }
        }
        Ok(())
    }
}

/// The lines one read of a log gives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogLines {
    /// The check of the command; `None` is the setup.
    pub check: Option<String>,
    pub position: u32,
    /// True when the lines come from the log file or the running output; false when they come from the stored end of the log, whose line 1 is the first line of that end.
    pub whole: bool,
    pub selected: Selected,
}

/// The lines of one log that a query selects.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Selected {
    /// The number of lines of the log.
    pub total_lines: u64,
    /// Each line with its number, in order.
    pub lines: Vec<(u64, String)>,
    /// The number of lines in the range that contain the pattern; `None` without a pattern.
    pub matches: Option<u64>,
    /// More lines of the range or more matches exist than the read gives; read on from the line after the last one given.
    pub more: bool,
}

/// The lines of `log` that `query` selects, at most [`RANGE_LINES`] lines or [`MATCH_LINES`] matches and [`LINES_CHARS`] characters, each line cut at [`LINE_CHARS`].
pub fn select_lines(log: &[u8], query: &LogQuery) -> Selected {
    let text = String::from_utf8_lossy(log);
    let total = text.lines().count() as u64;
    let from = query.from.unwrap_or(1);
    let mut lines = Vec::new();
    let mut chars = 0;
    let mut more = false;
    let mut take = |number: u64, line: &str, lines: &mut Vec<(u64, String)>| -> bool {
        let line = cut_line(line);
        let size = line.chars().count();
        if chars + size > LINES_CHARS && !lines.is_empty() {
            return false;
        }
        chars += size;
        lines.push((number, line));
        true
    };
    let numbered = (1_u64..).zip(text.lines());
    match &query.pattern {
        None => {
            let to = query
                .to
                .unwrap_or(u64::MAX)
                .min(from.saturating_add(RANGE_LINES - 1));
            for (number, line) in numbered.skip_while(|(n, _)| *n < from) {
                if number > to {
                    break;
                }
                if !take(number, line, &mut lines) {
                    more = true;
                    break;
                }
            }
            if query.to.is_none_or(|end| end > to) && to < total && !more {
                more = true;
            }
            Selected {
                total_lines: total,
                lines,
                matches: None,
                more,
            }
        }
        Some(pattern) => {
            let to = query.to.unwrap_or(u64::MAX);
            let mut matches = 0;
            for (number, line) in numbered.skip_while(|(n, _)| *n < from) {
                if number > to {
                    break;
                }
                if !line.contains(pattern.as_str()) {
                    continue;
                }
                matches += 1;
                if more {
                    continue;
                }
                if lines.len() >= MATCH_LINES || !take(number, line, &mut lines) {
                    more = true;
                }
            }
            Selected {
                total_lines: total,
                lines,
                matches: Some(matches),
                more,
            }
        }
    }
}

fn cut_line(line: &str) -> String {
    match line.char_indices().nth(LINE_CHARS) {
        Some((at, _)) => format!("{}…", &line[..at]),
        None => line.to_owned(),
    }
}

/// Removes the log folder of every run that ended before `cutoff` and of every run id without a row, and leaves a running run's folder and every other name alone. A dry run removes nothing. Returns the number of folders it removed, or would remove.
pub async fn sweep_logs(
    store: &Store,
    root: &Path,
    cutoff: Option<Timestamp>,
    dry_run: bool,
) -> Result<u64, ReviewError> {
    let logs = logs_dir(root);
    let listed = logs.clone();
    let names = blocking(move || match std::fs::read_dir(&listed) {
        Ok(entries) => Ok(entries
            .filter_map(Result::ok)
            .filter_map(|entry| entry.file_name().into_string().ok())
            .collect::<Vec<_>>()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(FoldError::new(
            codes::WORKSPACE_IO,
            format!("cannot read the check logs: {}", error.kind()),
        )),
    })
    .await?;
    let mut removed = 0;
    for name in names {
        let Ok(run) = name.parse::<CheckRunId>() else {
            continue;
        };
        let row = checks::get_run(store.read(), run).await?;
        let due = match row {
            None => true,
            Some(row) => row
                .finished_at
                .zip(cutoff)
                .is_some_and(|(finished, cutoff)| finished < cutoff),
        };
        if !due {
            continue;
        }
        removed += 1;
        if dry_run {
            continue;
        }
        let folder = logs.join(&name);
        blocking(move || match std::fs::remove_dir_all(&folder) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(FoldError::new(
                codes::WORKSPACE_IO,
                format!("cannot remove a check log folder: {}", error.kind()),
            )),
        })
        .await?;
    }
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn output(file_limit: usize, log_limit: usize, chunks: &[&[u8]]) -> Output {
        let mut output = Output::new(file_limit, log_limit);
        for chunk in chunks {
            output.push(chunk);
        }
        output
    }

    #[test]
    fn a_short_output_is_the_whole_file_and_its_end() {
        let output = output(100, 10, &[b"one\n", b"two\n"]);
        assert_eq!(output.file(), b"one\ntwo\n");
        assert_eq!(output.end(10), b"one\ntwo\n");
        assert_eq!(output.end(3), b"wo\n");
        assert_eq!(output.total(), 8);
    }

    #[test]
    fn a_long_output_keeps_its_start_and_its_end_with_the_cut_between() {
        let mut chunks: Vec<Vec<u8>> = vec![b"error: first\n".to_vec()];
        chunks.extend((0..1000).map(|n| format!("line {n}\n").into_bytes()));
        let refs: Vec<&[u8]> = chunks.iter().map(Vec::as_slice).collect();
        let output = output(64, 16, &refs);
        let file = String::from_utf8(output.file()).unwrap();
        assert!(file.starts_with("error: first\n"), "{file}");
        assert!(file.ends_with("line 999\n"), "{file}");
        let total: usize = chunks.iter().map(Vec::len).sum();
        let cut = total - 32 - 32;
        assert!(
            file.contains(&format!("\n[fold cut {cut} bytes of the output here]\n")),
            "{file}"
        );
        assert_eq!(output.end(16), b"ine 998\nline 999\n"[1..].to_vec());
        assert_eq!(output.total(), total as u64);
    }

    #[test]
    fn the_end_never_joins_the_start_across_a_cut() {
        let output = output(8, 4, &[b"abcdefghijklmnopqrstuvwxyz"]);
        assert_eq!(output.end(100), b"wxyz");
        assert_eq!(
            output.file(),
            b"abcd\n[fold cut 18 bytes of the output here]\nwxyz"
        );
    }

    fn log(lines: u64) -> Vec<u8> {
        (1..=lines)
            .map(|n| format!("line {n}\n"))
            .collect::<String>()
            .into_bytes()
    }

    #[test]
    fn a_range_gives_its_lines_with_their_numbers() {
        let query = LogQuery {
            from: Some(3),
            to: Some(5),
            pattern: None,
        };
        let Selected {
            total_lines: total,
            lines,
            matches,
            more,
        } = select_lines(&log(10), &query);
        assert_eq!(total, 10);
        assert_eq!(
            lines,
            vec![
                (3, "line 3".into()),
                (4, "line 4".into()),
                (5, "line 5".into())
            ]
        );
        assert_eq!(matches, None);
        assert!(!more);
    }

    #[test]
    fn a_range_without_an_end_gives_at_most_the_range_limit() {
        let Selected { lines, more, .. } = select_lines(&log(500), &LogQuery::default());
        assert_eq!(lines.len() as u64, RANGE_LINES);
        assert_eq!(lines[0].0, 1);
        assert!(more);
        let Selected { lines, more, .. } = select_lines(&log(50), &LogQuery::default());
        assert_eq!(lines.len(), 50);
        assert!(!more);
    }

    #[test]
    fn a_range_past_the_end_gives_no_lines() {
        let query = LogQuery {
            from: Some(20),
            to: None,
            pattern: None,
        };
        let selected = select_lines(&log(10), &query);
        assert_eq!(selected.total_lines, 10);
        assert!(selected.lines.is_empty());
        assert!(!selected.more);
    }

    #[test]
    fn a_search_gives_the_matching_lines_in_the_range_and_counts_them() {
        let text = b"ok\nerror: one\nok\nerror: two\nerror: three\n";
        let query = LogQuery {
            from: Some(3),
            to: None,
            pattern: Some("error".into()),
        };
        let Selected {
            total_lines: total,
            lines,
            matches,
            more,
        } = select_lines(text, &query);
        assert_eq!(total, 5);
        assert_eq!(
            lines,
            vec![(4, "error: two".into()), (5, "error: three".into())]
        );
        assert_eq!(matches, Some(2));
        assert!(!more);
        let none = LogQuery {
            pattern: Some("panic".into()),
            ..LogQuery::default()
        };
        assert_eq!(select_lines(text, &none).matches, Some(0));
    }

    #[test]
    fn a_search_with_many_matches_gives_the_first_and_the_count() {
        let query = LogQuery {
            pattern: Some("line".into()),
            ..LogQuery::default()
        };
        let Selected {
            lines,
            matches,
            more,
            ..
        } = select_lines(&log(300), &query);
        assert_eq!(lines.len(), MATCH_LINES);
        assert_eq!(matches, Some(300));
        assert!(more);
    }

    #[test]
    fn long_lines_are_cut_and_the_characters_are_limited() {
        let long = "é".repeat(LINE_CHARS + 5);
        let text = format!("{long}\n").repeat(40);
        let Selected { lines, more, .. } = select_lines(text.as_bytes(), &LogQuery::default());
        assert!(lines[0].1.ends_with('…'));
        assert_eq!(lines[0].1.chars().count(), LINE_CHARS + 1);
        assert_eq!(lines.len(), LINES_CHARS / (LINE_CHARS + 1));
        assert!(more);
    }

    #[test]
    fn a_query_refuses_a_bad_range_and_an_empty_pattern() {
        let bad = [
            LogQuery {
                from: Some(0),
                ..LogQuery::default()
            },
            LogQuery {
                to: Some(0),
                ..LogQuery::default()
            },
            LogQuery {
                from: Some(5),
                to: Some(4),
                pattern: None,
            },
            LogQuery {
                pattern: Some(String::new()),
                ..LogQuery::default()
            },
            LogQuery {
                pattern: Some("x".repeat(PATTERN_CHARS + 1)),
                ..LogQuery::default()
            },
        ];
        for query in bad {
            assert_eq!(
                query.check().unwrap_err().code(),
                codes::INVALID_REQUEST,
                "{query:?}"
            );
        }
        assert!(
            LogQuery {
                from: Some(2),
                to: Some(2),
                pattern: Some("x".into())
            }
            .check()
            .is_ok()
        );
    }
}
