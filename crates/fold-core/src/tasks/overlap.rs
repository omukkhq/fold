use std::collections::{BTreeMap, BTreeSet};

use serde_json::json;

use crate::{FoldError, ProposalId, TaskId, Timestamp, WorkspaceId, codes};

/// The most expected paths one task holds, so a start compares a short list.
pub const MAX_EXPECTED_PATHS: usize = 20;

/// The longest expected path, in bytes.
pub const MAX_EXPECTED_PATH_BYTES: usize = 200;

/// The most paths the conflict report lists, the most conflicted first.
pub const REPORT_PATHS: usize = 20;

/// The most pairs of live assignments the conflict report lists.
pub const REPORT_PAIRS: usize = 50;

/// The most paths one overlap names.
pub const OVERLAP_PATHS: usize = 10;

/// The newest proposals whose history the overlap warning and the conflict report read, so a read stays bounded as a project's history grows.
pub const HISTORY_PROPOSALS: usize = 500;

/// A file or folder that a task is expected to change, relative to the project root: a planning input that a start compares with the live assignments. A folder covers every path inside it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ExpectedPath(String);

/// The step of a refused expected path for a client that sent it in a request; an agent's tool names itself instead through [`expected_paths_again`].
pub const SEND_AGAIN: &str = "send the request again";

impl ExpectedPath {
    /// A path of `/`-separated names, without a leading `/`, an empty name, `.`, `..`, a backslash or a control character, of at most [`MAX_EXPECTED_PATH_BYTES`] bytes. One trailing `/` is dropped, so `crates/fold-core/` names the folder `crates/fold-core`.
    pub fn parse(value: &str) -> Result<Self, FoldError> {
        Self::parse_again(value, SEND_AGAIN)
    }

    /// [`ExpectedPath::parse`] whose refusal hint starts with the step `again`, such as `call update_task again`.
    pub fn parse_again(value: &str, again: &str) -> Result<Self, FoldError> {
        let trimmed = value.strip_suffix('/').unwrap_or(value);
        let valid = !trimmed.is_empty()
            && trimmed.len() <= MAX_EXPECTED_PATH_BYTES
            && !trimmed.contains('\\')
            && !trimmed.chars().any(char::is_control)
            && trimmed
                .split('/')
                .all(|name| !name.is_empty() && name != "." && name != "..");
        if valid {
            Ok(Self(trimmed.to_owned()))
        } else {
            Err(FoldError::new(codes::INVALID_PATH, "an expected path is not a relative path")
                .with_details([("reason", json!("expected_path"))])
                .with_hint(format!("{again} with each expected path relative to the project root, such as crates/fold-core/src/tasks or web/src/board.ts: names separated by /, without a leading /, . or .., at most {MAX_EXPECTED_PATH_BYTES} bytes")))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// The expected paths of one task from its planning input, in the given order with repeats dropped. More than [`MAX_EXPECTED_PATHS`] different paths is `invalid_request`.
pub fn expected_paths(values: &[String]) -> Result<Vec<ExpectedPath>, FoldError> {
    expected_paths_again(values, SEND_AGAIN)
}

/// [`expected_paths`] whose refusal hints start with the step `again`.
pub fn expected_paths_again(
    values: &[String],
    again: &str,
) -> Result<Vec<ExpectedPath>, FoldError> {
    let mut paths: Vec<ExpectedPath> = Vec::new();
    for value in values {
        let path = ExpectedPath::parse_again(value, again)?;
        if !paths.contains(&path) {
            paths.push(path);
        }
    }
    if paths.len() > MAX_EXPECTED_PATHS {
        return Err(FoldError::new(codes::INVALID_REQUEST, "a task has too many expected paths")
            .with_details([("field", json!("expected_paths")), ("limit", json!(MAX_EXPECTED_PATHS))])
            .with_hint(format!("{again} with at most {MAX_EXPECTED_PATHS} expected paths; name a folder for a module instead of each file")));
    }
    Ok(paths)
}

/// Whether `a` and `b` name the same path, or one is a folder that holds the other.
pub fn paths_overlap(a: &str, b: &str) -> bool {
    let inside = |inner: &str, outer: &str| {
        inner
            .strip_prefix(outer)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    };
    inside(a, b) || inside(b, a)
}

/// How an assignment touches a path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Touch {
    /// Its planner expects it to change the path.
    Expected,
    /// The newest version of its open proposal changes the path, or its live workspace holds a conflict there.
    Recorded,
}

impl Touch {
    pub fn as_str(self) -> &'static str {
        match self {
            Touch::Expected => "expected",
            Touch::Recorded => "recorded",
        }
    }
}

/// A task with an unreleased implementation claim, and what it touches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveAssignment {
    pub task: TaskId,
    /// When its claim was acquired.
    pub since: Timestamp,
    pub proposal: Option<ProposalId>,
    pub workspace: Option<WorkspaceId>,
    /// How many revisions main moved past the base of its live workspace: the longer it waits, the more the paths can drift.
    pub behind: Option<u32>,
    pub expected: Vec<String>,
    pub recorded: Vec<String>,
}

impl LiveAssignment {
    fn touches(&self) -> impl Iterator<Item = (&str, Touch)> {
        self.expected
            .iter()
            .map(|path| (path.as_str(), Touch::Expected))
            .chain(
                self.recorded
                    .iter()
                    .map(|path| (path.as_str(), Touch::Recorded)),
            )
    }
}

/// A conflicted integration of a proposal version, with the paths its stored report names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConflictEvent {
    pub proposal: ProposalId,
    pub at: Timestamp,
    pub paths: Vec<String>,
}

/// An integrated proposal: when the work under its claim started and when it reached main.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Landing {
    pub proposal: ProposalId,
    pub started: Timestamp,
    pub integrated: Timestamp,
}

/// The stored history the overlap estimates read. Every path is a changed file of a proposal version or a conflicting file of a conflicted integration; no content.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PathHistory {
    /// Each proposal with the files any of its versions changed.
    pub touches: BTreeMap<ProposalId, BTreeSet<String>>,
    pub conflicts: Vec<ConflictEvent>,
    pub landings: Vec<Landing>,
    /// How many versions of each proposal only resolved an integration conflict onto a newer main.
    pub conflict_only_versions: BTreeMap<ProposalId, u64>,
}

/// How often the paths in `scope` changed and conflicted before, and what waiting for work on them cost.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Denominator {
    /// Proposals whose versions changed a path in scope.
    pub touched: u64,
    /// Of `touched`, those with a conflicted integration on a path in scope.
    pub conflicted: u64,
    /// The median time, in milliseconds, from the start of the claim to integration of the integrated proposals among `touched`: about what waiting for the overlapping work to land costs. `None` when none of them integrated.
    pub wait_ms: Option<i64>,
}

impl PathHistory {
    /// The [`Denominator`] of the paths that overlap one of `scope`.
    pub fn denominator(&self, scope: &[&str]) -> Denominator {
        let in_scope = |path: &str| scope.iter().any(|other| paths_overlap(path, other));
        let touched: BTreeSet<ProposalId> = self
            .touches
            .iter()
            .filter(|(_, paths)| paths.iter().any(|path| in_scope(path)))
            .map(|(proposal, _)| *proposal)
            .collect();
        let conflicted = self
            .conflicts
            .iter()
            .filter(|event| touched.contains(&event.proposal))
            .filter(|event| event.paths.iter().any(|path| in_scope(path)))
            .map(|event| event.proposal)
            .collect::<BTreeSet<_>>()
            .len();
        let waits: Vec<i64> = self
            .landings
            .iter()
            .filter(|landing| touched.contains(&landing.proposal))
            .map(|landing| (landing.integrated.as_millis() - landing.started.as_millis()).max(0))
            .collect();
        Denominator {
            touched: count(touched.len()),
            conflicted: count(conflicted),
            wait_ms: median(waits),
        }
    }
}

fn count(value: usize) -> u64 {
    u64::try_from(value).unwrap_or(u64::MAX)
}

fn median(mut values: Vec<i64>) -> Option<i64> {
    if values.is_empty() {
        return None;
    }
    values.sort_unstable();
    let middle = values.len() / 2;
    Some(if values.len().is_multiple_of(2) {
        values[middle - 1].midpoint(values[middle])
    } else {
        values[middle]
    })
}

/// One path of a new assignment that a live assignment touches too.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct SharedPath {
    /// The new task's expected path.
    pub expected: String,
    /// The live assignment's path.
    pub theirs: String,
    pub touch: Touch,
}

/// A live assignment that touches paths a new assignment expects to change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Overlap {
    pub task: TaskId,
    pub proposal: Option<ProposalId>,
    pub workspace: Option<WorkspaceId>,
    pub since: Timestamp,
    /// See [`LiveAssignment::behind`].
    pub behind: Option<u32>,
    /// At most [`OVERLAP_PATHS`], in path order.
    pub paths: Vec<SharedPath>,
    /// How many shared paths there are in all.
    pub path_count: usize,
}

/// A scheduling preference for the starter of a new assignment, never a refusal, a dependency or a lock: live work touches the paths the new task expects to change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OverlapWarning {
    pub task: TaskId,
    /// In task order.
    pub with: Vec<Overlap>,
    /// Over the new task's expected paths that overlap.
    pub history: Denominator,
}

/// The warning for starting `task` with `expected` while `live` runs, or `None` when no live assignment of another task touches an expected path. Paths match when one equals the other or is a folder that holds it.
pub fn overlap_warning(
    task: TaskId,
    expected: &[String],
    live: &[LiveAssignment],
    history: &PathHistory,
) -> Option<OverlapWarning> {
    let mut with = Vec::new();
    let mut scope: BTreeSet<&str> = BTreeSet::new();
    for assignment in live.iter().filter(|assignment| assignment.task != task) {
        let mut shared: BTreeSet<SharedPath> = BTreeSet::new();
        for mine in expected {
            for (theirs, touch) in assignment.touches() {
                if paths_overlap(mine, theirs) {
                    scope.insert(mine.as_str());
                    shared.insert(SharedPath {
                        expected: mine.clone(),
                        theirs: theirs.to_owned(),
                        touch,
                    });
                }
            }
        }
        if shared.is_empty() {
            continue;
        }
        let path_count = shared.len();
        with.push(Overlap {
            task: assignment.task,
            proposal: assignment.proposal,
            workspace: assignment.workspace,
            since: assignment.since,
            behind: assignment.behind,
            paths: shared.into_iter().take(OVERLAP_PATHS).collect(),
            path_count,
        });
    }
    if with.is_empty() {
        return None;
    }
    with.sort_by_key(|overlap| overlap.task);
    let scope: Vec<&str> = scope.into_iter().collect();
    Some(OverlapWarning {
        task,
        with,
        history: history.denominator(&scope),
    })
}

/// How one file fared at integration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathConflicts {
    pub path: String,
    /// Conflicted integrations whose report names the file.
    pub conflicts: u64,
    /// Distinct proposals among them.
    pub proposals: u64,
    /// Proposals whose versions changed the file.
    pub touched: u64,
    /// Of `touched`, those that never conflicted on the file: how often it changed without a conflict.
    pub clean: u64,
}

/// Two live assignments that touch the same paths now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LivePair {
    pub first: LiveSide,
    pub second: LiveSide,
    /// The overlapping paths as `(first's, second's)`, at most [`OVERLAP_PATHS`], in path order.
    pub paths: Vec<(String, String)>,
    pub path_count: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LiveSide {
    pub task: TaskId,
    pub proposal: Option<ProposalId>,
    pub workspace: Option<WorkspaceId>,
}

/// The read-only conflict report of a project, from stored rows only.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConflictReport {
    /// Conflicted integrations, early test-merges included.
    pub conflicts: u64,
    /// Distinct proposals with a conflicted integration.
    pub proposals: u64,
    /// Proposals with at least one recorded changed file: the denominator of `proposals`.
    pub touched: u64,
    /// The most conflicted files first, then by name; at most [`REPORT_PATHS`].
    pub paths: Vec<PathConflicts>,
    /// Versions that only resolved an integration conflict onto a newer main, each of which a reviewer reviewed again.
    pub conflict_only_versions: u64,
    /// The median time from the start of a claim to integration, over every integrated proposal.
    pub wait_ms: Option<i64>,
    /// Pairs of live assignments that touch the same paths, in task order; at most [`REPORT_PAIRS`].
    pub live: Vec<LivePair>,
    pub live_pair_count: usize,
}

/// Builds the [`ConflictReport`] of `history` and the `live` assignments.
pub fn conflict_report(history: &PathHistory, live: &[LiveAssignment]) -> ConflictReport {
    let mut by_path: BTreeMap<&str, (u64, BTreeSet<ProposalId>)> = BTreeMap::new();
    for event in &history.conflicts {
        let paths: BTreeSet<&str> = event.paths.iter().map(String::as_str).collect();
        for path in paths {
            let entry = by_path.entry(path).or_default();
            entry.0 += 1;
            entry.1.insert(event.proposal);
        }
    }
    let mut paths: Vec<PathConflicts> = by_path
        .into_iter()
        .map(|(path, (conflicts, proposals))| {
            let touched: BTreeSet<ProposalId> = history
                .touches
                .iter()
                .filter(|(_, files)| files.contains(path))
                .map(|(proposal, _)| *proposal)
                .collect();
            let clean = touched.difference(&proposals).count();
            PathConflicts {
                path: path.to_owned(),
                conflicts,
                proposals: count(proposals.len()),
                touched: count(touched.union(&proposals).count()),
                clean: count(clean),
            }
        })
        .collect();
    paths.sort_by(|a, b| {
        b.conflicts
            .cmp(&a.conflicts)
            .then_with(|| b.proposals.cmp(&a.proposals))
            .then_with(|| a.path.cmp(&b.path))
    });
    paths.truncate(REPORT_PATHS);
    let mut pairs = Vec::new();
    let mut ordered: Vec<&LiveAssignment> = live.iter().collect();
    ordered.sort_by_key(|assignment| assignment.task);
    for (index, first) in ordered.iter().enumerate() {
        for second in &ordered[index + 1..] {
            let mut shared: BTreeSet<(String, String)> = BTreeSet::new();
            for (mine, _) in first.touches() {
                for (theirs, _) in second.touches() {
                    if paths_overlap(mine, theirs) {
                        shared.insert((mine.to_owned(), theirs.to_owned()));
                    }
                }
            }
            if shared.is_empty() {
                continue;
            }
            let side = |assignment: &LiveAssignment| LiveSide {
                task: assignment.task,
                proposal: assignment.proposal,
                workspace: assignment.workspace,
            };
            pairs.push(LivePair {
                first: side(first),
                second: side(second),
                path_count: shared.len(),
                paths: shared.into_iter().take(OVERLAP_PATHS).collect(),
            });
        }
    }
    let live_pair_count = pairs.len();
    pairs.truncate(REPORT_PAIRS);
    ConflictReport {
        conflicts: count(history.conflicts.len()),
        proposals: count(
            history
                .conflicts
                .iter()
                .map(|event| event.proposal)
                .collect::<BTreeSet<_>>()
                .len(),
        ),
        touched: count(
            history
                .touches
                .values()
                .filter(|files| !files.is_empty())
                .count(),
        ),
        paths,
        conflict_only_versions: history.conflict_only_versions.values().sum(),
        wait_ms: median(
            history
                .landings
                .iter()
                .map(|landing| {
                    (landing.integrated.as_millis() - landing.started.as_millis()).max(0)
                })
                .collect(),
        ),
        live: pairs,
        live_pair_count,
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn task(number: u32) -> TaskId {
        format!("T-{number}").parse().unwrap()
    }

    fn proposal(number: u32) -> ProposalId {
        format!("P-{number}").parse().unwrap()
    }

    fn at(millis: i64) -> Timestamp {
        Timestamp::from_millis(millis).unwrap()
    }

    fn strings(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    fn live(number: u32, expected: &[&str], recorded: &[&str]) -> LiveAssignment {
        LiveAssignment {
            task: task(number),
            since: at(1_000),
            proposal: None,
            workspace: None,
            behind: None,
            expected: strings(expected),
            recorded: strings(recorded),
        }
    }

    #[test]
    fn an_expected_path_is_relative_and_normalised() {
        assert_eq!(
            ExpectedPath::parse("crates/fold-core/").unwrap().as_str(),
            "crates/fold-core"
        );
        assert_eq!(ExpectedPath::parse("web").unwrap().as_str(), "web");
        for bad in [
            "", "/", "/etc", "a//b", "a/./b", "../x", "a/..", "a\\b", "a\nb", "a//",
        ] {
            let error = ExpectedPath::parse(bad).unwrap_err();
            assert_eq!(error.code(), codes::INVALID_PATH, "{bad:?}");
        }
        assert!(ExpectedPath::parse(&"a".repeat(MAX_EXPECTED_PATH_BYTES)).is_ok());
        assert!(ExpectedPath::parse(&"a".repeat(MAX_EXPECTED_PATH_BYTES + 1)).is_err());
    }

    #[test]
    fn a_refusal_names_the_step_of_its_caller() {
        let error = ExpectedPath::parse("/etc").unwrap_err();
        assert!(
            error
                .hint()
                .unwrap()
                .starts_with("send the request again with each expected path")
        );
        let error =
            expected_paths_again(&strings(&["../x"]), "call update_task again").unwrap_err();
        assert!(
            error
                .hint()
                .unwrap()
                .starts_with("call update_task again with each expected path")
        );
        let many: Vec<String> = (0..=MAX_EXPECTED_PATHS).map(|n| format!("p{n}")).collect();
        let error = expected_paths_again(&many, "call create_task_plan again").unwrap_err();
        assert!(
            error
                .hint()
                .unwrap()
                .starts_with("call create_task_plan again with at most 20 expected paths")
        );
    }

    #[test]
    fn a_task_takes_a_bounded_list_without_repeats() {
        let paths = expected_paths(&strings(&["web/", "web", "crates"])).unwrap();
        let names: Vec<&str> = paths.iter().map(ExpectedPath::as_str).collect();
        assert_eq!(names, ["web", "crates"]);
        let many: Vec<String> = (0..=MAX_EXPECTED_PATHS).map(|n| format!("p{n}")).collect();
        let error = expected_paths(&many).unwrap_err();
        assert_eq!(error.code(), codes::INVALID_REQUEST);
        assert!(expected_paths(&many[..MAX_EXPECTED_PATHS]).is_ok());
    }

    #[test]
    fn paths_overlap_at_whole_names_only() {
        assert!(paths_overlap("web/src", "web/src/board.ts"));
        assert!(paths_overlap("web/src/board.ts", "web/src"));
        assert!(paths_overlap("web", "web"));
        assert!(!paths_overlap("web/src", "web/srcs/board.ts"));
        assert!(!paths_overlap("web/a.ts", "web/b.ts"));
    }

    proptest! {
        #[test]
        fn overlap_is_symmetric_and_a_folder_holds_its_files(
            a in "[a-c]{1,2}(/[a-c]{1,2}){0,3}",
            b in "[a-c]{1,2}(/[a-c]{1,2}){0,3}",
            child in "[a-c]{1,2}",
        ) {
            prop_assert_eq!(paths_overlap(&a, &b), paths_overlap(&b, &a));
            let inner = format!("{a}/{child}");
            prop_assert!(paths_overlap(&a, &inner));
        }
    }

    #[test]
    fn no_warning_without_a_shared_path_or_for_the_task_itself() {
        let history = PathHistory::default();
        let running = [live(1, &["web"], &[]), live(2, &[], &["crates/a.rs"])];
        assert_eq!(
            overlap_warning(task(3), &strings(&["docs"]), &running, &history),
            None
        );
        assert_eq!(
            overlap_warning(task(1), &strings(&["web/x.ts"]), &running, &history),
            None
        );
        assert_eq!(overlap_warning(task(3), &[], &running, &history), None);
    }

    #[test]
    fn a_warning_names_each_live_assignment_and_how_it_touches_the_path() {
        let mut first = live(4, &["web/src"], &[]);
        first.proposal = Some(proposal(9));
        first.behind = Some(3);
        let second = live(2, &[], &["web/src/board.ts", "crates/x.rs"]);
        let warning = overlap_warning(
            task(7),
            &strings(&["web/src/board.ts", "docs"]),
            &[first, second],
            &PathHistory::default(),
        )
        .unwrap();
        assert_eq!(warning.task, task(7));
        let tasks: Vec<TaskId> = warning.with.iter().map(|o| o.task).collect();
        assert_eq!(tasks, [task(2), task(4)]);
        assert_eq!(
            warning.with[0].paths,
            [SharedPath {
                expected: "web/src/board.ts".to_owned(),
                theirs: "web/src/board.ts".to_owned(),
                touch: Touch::Recorded,
            }]
        );
        assert_eq!(warning.with[1].paths[0].touch, Touch::Expected);
        assert_eq!(warning.with[1].proposal, Some(proposal(9)));
        assert_eq!(warning.with[1].behind, Some(3));
        assert_eq!(warning.with[0].behind, None);
        assert_eq!(warning.history, Denominator::default());
    }

    fn history() -> PathHistory {
        let mut touches = BTreeMap::new();
        touches.insert(proposal(1), ["web/a.ts".to_owned()].into());
        touches.insert(
            proposal(2),
            ["web/a.ts".to_owned(), "web/b.ts".to_owned()].into(),
        );
        touches.insert(proposal(3), ["crates/c.rs".to_owned()].into());
        touches.insert(proposal(4), ["web/b.ts".to_owned()].into());
        PathHistory {
            touches,
            conflicts: vec![
                ConflictEvent {
                    proposal: proposal(2),
                    at: at(10),
                    paths: strings(&["web/a.ts"]),
                },
                ConflictEvent {
                    proposal: proposal(2),
                    at: at(20),
                    paths: strings(&["web/a.ts", "web/b.ts"]),
                },
                ConflictEvent {
                    proposal: proposal(3),
                    at: at(30),
                    paths: strings(&["crates/c.rs"]),
                },
            ],
            landings: vec![
                Landing {
                    proposal: proposal(1),
                    started: at(0),
                    integrated: at(100),
                },
                Landing {
                    proposal: proposal(2),
                    started: at(0),
                    integrated: at(300),
                },
                Landing {
                    proposal: proposal(3),
                    started: at(0),
                    integrated: at(1_000),
                },
            ],
            conflict_only_versions: [(proposal(2), 2), (proposal(3), 1)].into(),
        }
    }

    #[test]
    fn the_denominator_counts_proposals_that_touched_the_scope_and_their_wait() {
        let denominator = history().denominator(&["web"]);
        assert_eq!(
            denominator,
            Denominator {
                touched: 3,
                conflicted: 1,
                wait_ms: Some(200),
            }
        );
        let only_b = history().denominator(&["web/b.ts"]);
        assert_eq!(only_b.touched, 2);
        assert_eq!(only_b.conflicted, 1);
        assert_eq!(only_b.wait_ms, Some(300));
        assert_eq!(history().denominator(&["docs"]), Denominator::default());
    }

    #[test]
    fn the_warning_carries_the_denominator_of_the_overlapping_paths() {
        let running = [live(5, &["web"], &[])];
        let warning = overlap_warning(
            task(6),
            &strings(&["web/a.ts", "crates"]),
            &running,
            &history(),
        )
        .unwrap();
        assert_eq!(
            warning.history,
            Denominator {
                touched: 2,
                conflicted: 1,
                wait_ms: Some(200),
            }
        );
    }

    #[test]
    fn the_report_counts_conflicts_by_file_with_clean_changes() {
        let report = conflict_report(&history(), &[]);
        assert_eq!(report.conflicts, 3);
        assert_eq!(report.proposals, 2);
        assert_eq!(report.touched, 4);
        assert_eq!(report.conflict_only_versions, 3);
        assert_eq!(report.wait_ms, Some(300));
        assert_eq!(
            report.paths,
            [
                PathConflicts {
                    path: "web/a.ts".to_owned(),
                    conflicts: 2,
                    proposals: 1,
                    touched: 2,
                    clean: 1,
                },
                PathConflicts {
                    path: "crates/c.rs".to_owned(),
                    conflicts: 1,
                    proposals: 1,
                    touched: 1,
                    clean: 0,
                },
                PathConflicts {
                    path: "web/b.ts".to_owned(),
                    conflicts: 1,
                    proposals: 1,
                    touched: 2,
                    clean: 1,
                },
            ]
        );
        assert!(report.live.is_empty());
    }

    #[test]
    fn the_report_pairs_live_assignments_that_touch_the_same_paths() {
        let mut first = live(3, &["web"], &[]);
        first.workspace = Some("ws-4".parse().unwrap());
        let running = [first, live(1, &[], &["web/a.ts"]), live(2, &["docs"], &[])];
        let report = conflict_report(&PathHistory::default(), &running);
        assert_eq!(report.live_pair_count, 1);
        let pair = &report.live[0];
        assert_eq!(pair.first.task, task(1));
        assert_eq!(pair.second.task, task(3));
        assert_eq!(pair.second.workspace, Some("ws-4".parse().unwrap()));
        assert_eq!(pair.paths, [("web/a.ts".to_owned(), "web".to_owned())]);
        assert_eq!(report.wait_ms, None);
    }

    #[test]
    fn the_history_window_is_the_one_the_docs_name() {
        assert_eq!(
            HISTORY_PROPOSALS, 500,
            "get_conflict_report, GET /conflicts and fld conflicts name 500"
        );
    }

    #[test]
    fn the_median_of_an_even_count_is_the_mean_of_the_middle_two() {
        assert_eq!(median(vec![]), None);
        assert_eq!(median(vec![5]), Some(5));
        assert_eq!(median(vec![1, 3]), Some(2));
        assert_eq!(median(vec![3, 1, 4, 10]), Some(3));
        assert_eq!(median(vec![i64::MAX, i64::MAX]), Some(i64::MAX));
    }
}
