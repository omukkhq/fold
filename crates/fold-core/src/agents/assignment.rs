use crate::agents::roles::{Role, WorkerState};
use crate::agents::{AgentName, AreaName};
use crate::ids::{CheckRunId, CommentId, MilestoneId, ProposalId, RevisionId, TaskId, WorkspaceId};
use crate::reviews::checks::{RunState, Stage};
use crate::reviews::{ReviewScope, Verdict};
use crate::tasks::TaskKind;
use crate::tasks::decisions::{DecisionLine, parse_decisions};
use crate::tasks::evidence::Stage as MilestoneStage;
use crate::tasks::status::TaskStatus;
use crate::text::shorten;
use crate::workspaces::stall::ProposalTurn;

/// How many decisions of a task the summary repeats, newest first.
pub const ASSIGNMENT_DECISIONS: usize = 3;

/// The longest decision text the summary repeats, in characters.
pub const ASSIGNMENT_DECISION_CHARS: usize = 120;

/// The longest task title the summary repeats, in characters.
const TITLE_CHARS: usize = 80;

/// How many ids one list of the summary names before it only counts the rest.
const LIST_IDS: usize = 12;

/// How many failed check names one run line names before it only counts the rest.
const RUN_CHECKS: usize = 5;

/// What fold knows of the work assigned to one supervised worker, read from its records at one time. Every item names public ids only: no file content, diff text, message body or review body, so a summary never carries what the agent reads through a tool.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AssignmentFacts {
    TaskWorker(Vec<AssignedTask>),
    Reviewer(Vec<AssignedReview>),
    Lead(LeadFacts),
    Main(MainFacts),
}

/// One task of a task worker: its claim, its task workspace, its open proposal and its newest decisions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssignedTask {
    pub id: TaskId,
    pub title: String,
    pub kind: TaskKind,
    /// Whole minutes since the worker took its implementation claim; `None` when it holds none.
    pub claim_minutes: Option<u64>,
    pub workspace: Option<AssignedWorkspace>,
    pub proposal: Option<AssignedProposal>,
    /// The failed check runs of the task that still apply: the newest ended run of its workspace and the runs of its open proposal's newest version, newest first.
    pub failed_runs: Vec<FailedRun>,
    /// The newest entries of the task's `Decisions` section, newest first.
    pub decisions: Vec<DecisionFact>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssignedWorkspace {
    pub id: WorkspaceId,
    pub base: RevisionId,
    /// Whether the newest tree fold recorded of the workspace after the open proposal's newest version, from its latest checkpoint or the tree its latest check run read, differs from that version; `None` without an open proposal. Edits that fold has not recorded yet do not count.
    pub recorded_after_version: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssignedProposal {
    pub id: ProposalId,
    pub version: u32,
    /// The latest verdict on the newest version that is not a comment.
    pub verdict: Option<Verdict>,
    pub checks_failed: bool,
    pub conflicted: bool,
    pub turn: ProposalTurn,
    /// The reviews of the newest version that requested changes, in the order they were given.
    pub findings: Vec<Finding>,
    /// The same turn tells the requested changes or failed integration checks of this proposal in full, so the summary leaves out its proposal and finding lines.
    pub told: bool,
}

/// A review that requested changes on a version: who gave it and the ids of its comments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    pub version: u32,
    pub reviewer: String,
    pub comments: Vec<CommentId>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FailedRun {
    pub id: CheckRunId,
    pub stage: Stage,
    /// The required checks that failed or timed out; empty when the run failed before a check did, such as in its setup.
    pub checks: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecisionFact {
    /// `YYYY-MM-DD`.
    pub date: String,
    /// The decision, at most [`ASSIGNMENT_DECISION_CHARS`] characters.
    pub text: String,
}

/// One proposal of a reviewer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssignedReview {
    pub proposal: ProposalId,
    pub task: TaskId,
    /// The newest version, the one to review.
    pub version: u32,
    /// The reviewer's own latest verdict on the proposal that is not a comment, with the version it was given on.
    pub own_verdict: Option<(u32, Verdict)>,
    /// The scope the review lead chose for the newest version, if it chose one.
    pub scope: Option<ReviewScope>,
    /// The stored check runs of the newest version, newest first.
    pub runs: Vec<(CheckRunId, Stage, RunState)>,
    /// The reviewer's active review checkout of the newest version.
    pub checkout: Option<WorkspaceId>,
}

/// What a lead oversees: the ready, blocked and other open tasks of an area lead's area, the proposals that wait for a reviewer of the review lead, the workers it started and the starts that wait in the queue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeadFacts {
    pub role: Role,
    pub area: Option<AreaName>,
    pub ready: Vec<TaskId>,
    pub blocked: Vec<TaskId>,
    /// The open tasks of the area that are neither ready nor blocked, with their status.
    pub others: Vec<(TaskId, TaskStatus)>,
    /// Open proposals with no review claim and no verdict on the newest version, with that version.
    pub unreviewed: Vec<(ProposalId, u32)>,
    pub workers: Vec<AssignedWorker>,
    pub queued: Vec<QueuedStart>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssignedWorker {
    pub name: AgentName,
    pub role: Role,
    pub state: WorkerState,
    pub tasks: Vec<TaskId>,
    pub proposals: Vec<ProposalId>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueuedStart {
    pub role: Role,
    pub tasks: Vec<TaskId>,
    pub proposals: Vec<ProposalId>,
}

/// The supervised main reads what waits for a person with `get_needs_you`, whose list adds live stalls and project folder items that no snapshot of the records holds, so its summary names no count of them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MainFacts {
    /// The milestones of the approved goals that are not verified yet, in id order.
    pub milestones: Vec<(MilestoneId, MilestoneStage)>,
}

/// The newest `limit` entries of the `Decisions` section of `description`, newest date first and the later entry first on the same date, each text cut to [`ASSIGNMENT_DECISION_CHARS`]. An item without the entry form has no date to order by, so it is left out.
pub fn newest_decisions(description: &str, limit: usize) -> Vec<DecisionFact> {
    let mut entries: Vec<(usize, DecisionFact)> = parse_decisions(description)
        .into_iter()
        .enumerate()
        .filter_map(|(at, line)| match line {
            DecisionLine::Entry(entry) => Some((
                at,
                DecisionFact {
                    date: entry.date,
                    text: shorten(entry.decision.trim(), ASSIGNMENT_DECISION_CHARS),
                },
            )),
            DecisionLine::Text(_) => None,
        })
        .collect();
    entries.sort_by(|(a_at, a), (b_at, b)| b.date.cmp(&a.date).then(b_at.cmp(a_at)));
    entries
        .into_iter()
        .take(limit)
        .map(|(_, fact)| fact)
        .collect()
}

/// The summary text of `facts`, at most `budget` characters: lines in a fixed order, tasks and proposals by id, each line whole. When the lines do not all fit, the last line counts the ones left out.
pub fn render(facts: &AssignmentFacts, budget: usize) -> String {
    fit(&lines(facts), budget)
}

fn lines(facts: &AssignmentFacts) -> Vec<String> {
    match facts {
        AssignmentFacts::TaskWorker(tasks) => task_lines(tasks),
        AssignmentFacts::Reviewer(reviews) => review_lines(reviews),
        AssignmentFacts::Lead(lead) => lead_lines(lead),
        AssignmentFacts::Main(main) => main_lines(main),
    }
}

fn task_lines(tasks: &[AssignedTask]) -> Vec<String> {
    if tasks.is_empty() {
        return vec!["Your tasks, from fold records: none.".to_owned()];
    }
    let mut tasks: Vec<&AssignedTask> = tasks.iter().collect();
    tasks.sort_by_key(|task| task.id);
    let mut lines = vec!["Your tasks, from fold records:".to_owned()];
    for task in tasks {
        let claim = match task.claim_minutes {
            Some(minutes) => format!("claimed by you {} ago", minutes_text(minutes)),
            None => "no claim of yours".to_owned(),
        };
        lines.push(format!(
            "{} {} ({} task), {claim}",
            task.id,
            shorten(&task.title, TITLE_CHARS),
            task.kind
        ));
        match &task.workspace {
            Some(workspace) => {
                let edits = match (workspace.recorded_after_version, &task.proposal) {
                    (Some(true), Some(proposal)) => format!(
                        ", recorded edits after {} v{}",
                        proposal.id, proposal.version
                    ),
                    (Some(false), Some(proposal)) => format!(
                        ", no recorded edits after {} v{}",
                        proposal.id, proposal.version
                    ),
                    _ => String::new(),
                };
                lines.push(format!(
                    "- workspace {} on {}{edits}",
                    workspace.id, workspace.base
                ));
            }
            None if task.kind == TaskKind::Proposal => {
                lines.push("- no task workspace".to_owned());
            }
            None => {}
        }
        match &task.proposal {
            Some(proposal) if proposal.told => {}
            Some(proposal) => {
                lines.push(proposal_line(proposal));
                for finding in &proposal.findings {
                    lines.push(format!(
                        "- changes requested on v{} by {}: {}",
                        finding.version,
                        finding.reviewer,
                        comments_text(&finding.comments)
                    ));
                }
            }
            None if task.kind == TaskKind::Proposal => {
                lines.push("- no open proposal".to_owned());
            }
            None => {}
        }
        for run in &task.failed_runs {
            let checks = if run.checks.is_empty() {
                "before any check, such as in its setup".to_owned()
            } else {
                id_list(&run.checks, RUN_CHECKS)
            };
            lines.push(format!(
                "- check run {} ({}) failed: {checks}",
                run.id, run.stage
            ));
        }
        for decision in &task.decisions {
            lines.push(format!("- decision {}: {}", decision.date, decision.text));
        }
    }
    lines
}

fn proposal_line(proposal: &AssignedProposal) -> String {
    let mut states = Vec::new();
    match proposal.verdict {
        Some(Verdict::RequestChanges) => states.push("changes requested".to_owned()),
        Some(Verdict::Approve) => states.push("approved".to_owned()),
        Some(verdict) => states.push(verdict.as_str().to_owned()),
        None => states.push("no verdict yet".to_owned()),
    }
    if proposal.checks_failed {
        states.push("integration checks failed".to_owned());
    }
    if proposal.conflicted {
        states.push("conflicts with main".to_owned());
    }
    let next = match proposal.turn {
        ProposalTurn::Author { .. } => "yours",
        ProposalTurn::Others => "reviewers or the integration",
    };
    format!(
        "- {} v{}: {}; next move: {next}",
        proposal.id,
        proposal.version,
        states.join(", ")
    )
}

fn review_lines(reviews: &[AssignedReview]) -> Vec<String> {
    if reviews.is_empty() {
        return vec!["Your proposals to review, from fold records: none.".to_owned()];
    }
    let mut reviews: Vec<&AssignedReview> = reviews.iter().collect();
    reviews.sort_by_key(|review| review.proposal);
    let mut lines = vec!["Your proposals to review, from fold records:".to_owned()];
    for review in reviews {
        let mut line = format!("{} for {}: ", review.proposal, review.task);
        match review.own_verdict {
            Some((version, verdict)) if version == review.version => {
                line.push_str(&format!("v{version} has your verdict {verdict}"));
            }
            Some((version, verdict)) => line.push_str(&format!(
                "review v{} since v{version}, where your verdict was {verdict}",
                review.version
            )),
            None => line.push_str(&format!("review v{}", review.version)),
        }
        if let Some(scope) = review.scope {
            line.push_str(&format!("; scope {scope}"));
        }
        match review.checkout {
            Some(checkout) => line.push_str(&format!("; checkout {checkout}")),
            None => line.push_str("; no review checkout yet"),
        }
        lines.push(line);
        let runs: Vec<String> = review
            .runs
            .iter()
            .map(|(id, stage, state)| format!("{id} {state} ({stage})"))
            .collect();
        if runs.is_empty() {
            lines.push("- stored check runs: none".to_owned());
        } else {
            lines.push(format!(
                "- stored check runs: {}",
                id_list(&runs, RUN_CHECKS)
            ));
        }
    }
    lines
}

fn lead_lines(lead: &LeadFacts) -> Vec<String> {
    let mut lines = vec![match (&lead.role, &lead.area) {
        (Role::AreaLead, Some(area)) => format!("Area {area}, from fold records:"),
        _ => "Your work, from fold records:".to_owned(),
    }];
    if lead.role == Role::ReviewLead {
        let waiting: Vec<String> = lead
            .unreviewed
            .iter()
            .map(|(proposal, version)| format!("{proposal} v{version}"))
            .collect();
        lines.push(counted("Proposals that wait for a reviewer", &waiting));
    } else {
        lines.push(counted("Ready tasks", &strings(&lead.ready)));
        lines.push(counted("Blocked tasks", &strings(&lead.blocked)));
        let others: Vec<String> = lead
            .others
            .iter()
            .map(|(task, status)| format!("{task} {status}"))
            .collect();
        lines.push(counted("Other open tasks", &others));
    }
    if lead.workers.is_empty() {
        lines.push("Your workers: none.".to_owned());
    } else {
        lines.push("Your workers:".to_owned());
        for worker in &lead.workers {
            let mut work = strings(&worker.tasks);
            work.extend(strings(&worker.proposals));
            let work = if work.is_empty() {
                String::new()
            } else {
                format!(": {}", id_list(&work, LIST_IDS))
            };
            lines.push(format!(
                "- {} ({}, {}){work}",
                worker.name, worker.role, worker.state
            ));
        }
    }
    if lead.queued.is_empty() {
        lines.push("Queued starts: none.".to_owned());
    } else {
        lines.push("Queued starts:".to_owned());
        for start in &lead.queued {
            let mut work = strings(&start.tasks);
            work.extend(strings(&start.proposals));
            let work = if work.is_empty() {
                String::new()
            } else {
                format!(" for {}", id_list(&work, LIST_IDS))
            };
            lines.push(format!("- {}{work}", start.role));
        }
    }
    lines
}

fn main_lines(main: &MainFacts) -> Vec<String> {
    let milestones: Vec<String> = main
        .milestones
        .iter()
        .map(|(id, stage)| format!("{id} {}", stage.as_str()))
        .collect();
    vec![
        "The project, from fold records:".to_owned(),
        counted("Open milestones", &milestones),
    ]
}

fn strings<T: ToString>(ids: &[T]) -> Vec<String> {
    ids.iter().map(ToString::to_string).collect()
}

/// `heading (count): a, b and N more`, or `heading: none.`.
fn counted(heading: &str, items: &[String]) -> String {
    if items.is_empty() {
        format!("{heading}: none.")
    } else {
        format!("{heading} ({}): {}", items.len(), id_list(items, LIST_IDS))
    }
}

/// The first `limit` items joined with commas, then `and N more` for the rest.
fn id_list(items: &[String], limit: usize) -> String {
    let named = items
        .iter()
        .take(limit)
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join(", ");
    match items.len().saturating_sub(limit) {
        0 => named,
        more => format!("{named} and {more} more"),
    }
}

fn comments_text(comments: &[CommentId]) -> String {
    match comments.len() {
        0 => "no comments".to_owned(),
        1 => format!("1 comment ({})", comments[0]),
        count => format!("{count} comments ({})", id_list(&strings(comments), 5)),
    }
}

fn minutes_text(minutes: u64) -> String {
    match minutes {
        1 => "1 minute".to_owned(),
        minutes => format!("{minutes} minutes"),
    }
}

/// The trailer that counts the lines left out.
fn trailer(left_out: usize) -> String {
    format!("- and {left_out} more")
}

/// The lines joined with newlines, as many as fit in `budget` characters with whole lines only; when some do not fit, a trailer that counts them takes the last place. Lines are kept in their order, so the same facts always give the same text.
fn fit(lines: &[String], budget: usize) -> String {
    let mut text = String::new();
    let mut used = 0;
    for (at, line) in lines.iter().enumerate() {
        let separator = usize::from(at > 0);
        let length = separator + line.chars().count();
        let left_after = lines.len() - at - 1;
        let reserve = if left_after == 0 {
            0
        } else {
            1 + trailer(left_after).chars().count()
        };
        if used + length + reserve > budget {
            let tail = trailer(lines.len() - at);
            let tail_length = separator + tail.chars().count();
            if used + tail_length <= budget {
                if at > 0 {
                    text.push('\n');
                }
                text.push_str(&tail);
            }
            return text;
        }
        if at > 0 {
            text.push('\n');
        }
        text.push_str(line);
        used += length;
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::time::Timestamp;

    fn task(number: u32) -> TaskId {
        TaskId::from_number(number).unwrap()
    }

    fn proposal(number: u32) -> ProposalId {
        ProposalId::from_number(number).unwrap()
    }

    fn worked_task() -> AssignedTask {
        AssignedTask {
            id: task(12),
            title: "Add the login form".to_owned(),
            kind: TaskKind::Proposal,
            claim_minutes: Some(42),
            workspace: Some(AssignedWorkspace {
                id: WorkspaceId::from_number(9).unwrap(),
                base: RevisionId::from_number(17).unwrap(),
                recorded_after_version: Some(true),
            }),
            proposal: Some(AssignedProposal {
                id: proposal(3),
                version: 2,
                verdict: Some(Verdict::RequestChanges),
                checks_failed: true,
                conflicted: false,
                turn: ProposalTurn::Author {
                    since: Timestamp::from_millis(5).unwrap(),
                },
                findings: vec![Finding {
                    version: 2,
                    reviewer: "reviewer".to_owned(),
                    comments: (4..=6)
                        .map(|number| CommentId::from_number(number).unwrap())
                        .collect(),
                }],
                told: false,
            }),
            failed_runs: vec![FailedRun {
                id: CheckRunId::from_number(5).unwrap(),
                stage: Stage::Integration,
                checks: vec!["clippy".to_owned(), "test".to_owned()],
            }],
            decisions: vec![DecisionFact {
                date: "2026-12-01".to_owned(),
                text: "Status comes from the cache.".to_owned(),
            }],
        }
    }

    #[test]
    fn a_task_worker_reads_its_claim_workspace_proposal_findings_runs_and_decisions() {
        let text = render(&AssignmentFacts::TaskWorker(vec![worked_task()]), 2000);
        assert_eq!(
            text,
            "Your tasks, from fold records:\n\
             T-12 Add the login form (proposal task), claimed by you 42 minutes ago\n\
             - workspace ws-9 on r17, recorded edits after P-3 v2\n\
             - P-3 v2: changes requested, integration checks failed; next move: yours\n\
             - changes requested on v2 by reviewer: 3 comments (rc-4, rc-5, rc-6)\n\
             - check run cr-5 (integration) failed: clippy, test\n\
             - decision 2026-12-01: Status comes from the cache."
        );
    }

    #[test]
    fn tasks_render_in_id_order_whatever_order_they_were_read_in() {
        let bare = |number| AssignedTask {
            id: task(number),
            title: format!("Task {number}"),
            kind: TaskKind::NoProposal,
            claim_minutes: None,
            workspace: None,
            proposal: None,
            failed_runs: Vec::new(),
            decisions: Vec::new(),
        };
        let one = render(
            &AssignmentFacts::TaskWorker(vec![bare(3), bare(1), bare(2)]),
            2000,
        );
        let other = render(
            &AssignmentFacts::TaskWorker(vec![bare(2), bare(3), bare(1)]),
            2000,
        );
        assert_eq!(one, other);
        assert_eq!(
            one,
            "Your tasks, from fold records:\n\
             T-1 Task 1 (no_proposal task), no claim of yours\n\
             T-2 Task 2 (no_proposal task), no claim of yours\n\
             T-3 Task 3 (no_proposal task), no claim of yours"
        );
        assert_eq!(
            render(&AssignmentFacts::TaskWorker(Vec::new()), 2000),
            "Your tasks, from fold records: none."
        );
    }

    #[test]
    fn a_proposal_task_without_workspace_or_proposal_says_so() {
        let mut fresh = worked_task();
        fresh.workspace = None;
        fresh.proposal = None;
        fresh.failed_runs.clear();
        fresh.decisions.clear();
        fresh.claim_minutes = Some(1);
        assert_eq!(
            render(&AssignmentFacts::TaskWorker(vec![fresh]), 2000),
            "Your tasks, from fold records:\n\
             T-12 Add the login form (proposal task), claimed by you 1 minute ago\n\
             - no task workspace\n\
             - no open proposal"
        );
    }

    #[test]
    fn a_proposal_the_turn_tells_in_full_keeps_only_its_task_workspace_runs_and_decisions() {
        let mut told = worked_task();
        if let Some(proposal) = told.proposal.as_mut() {
            proposal.told = true;
        }
        assert_eq!(
            render(&AssignmentFacts::TaskWorker(vec![told]), 2000),
            "Your tasks, from fold records:\n\
             T-12 Add the login form (proposal task), claimed by you 42 minutes ago\n\
             - workspace ws-9 on r17, recorded edits after P-3 v2\n\
             - check run cr-5 (integration) failed: clippy, test\n\
             - decision 2026-12-01: Status comes from the cache."
        );
    }

    #[test]
    fn the_summary_keeps_whole_lines_within_the_budget_and_counts_the_rest() {
        let facts = AssignmentFacts::TaskWorker(vec![worked_task(), {
            let mut other = worked_task();
            other.id = task(13);
            other
        }]);
        let full = render(&facts, 10_000);
        let full_lines = full.lines().count();
        for budget in [0, 5, 12, 13, 40, 100, 250, 400, 700] {
            let text = render(&facts, budget);
            assert!(
                text.chars().count() <= budget,
                "{budget}: {} chars in {text:?}",
                text.chars().count()
            );
            let lines: Vec<&str> = text.lines().collect();
            if let Some(last) = lines.last().filter(|last| last.starts_with("- and ")) {
                let shown = lines.len() - 1;
                assert_eq!(*last, format!("- and {} more", full_lines - shown));
                for line in &lines[..shown] {
                    assert!(full.lines().any(|whole| whole == *line), "{line}");
                }
            } else {
                assert!(text.is_empty() || text == full, "{budget}: {text:?}");
            }
        }
        assert_eq!(render(&facts, 0), "");
        assert_eq!(render(&facts, 12), "");
        assert_eq!(render(&facts, 13), "- and 13 more");
        let cut = render(&facts, 250);
        assert!(cut.starts_with("Your tasks, from fold records:\nT-12 "));
        assert_eq!(
            render(&facts, 250),
            cut,
            "the same facts give the same text"
        );
    }

    #[test]
    fn the_newest_decisions_come_first_and_text_items_are_left_out() {
        let description = "Build it.\n\n**Decisions**\n\
            - 2026-11-30: First call. By: ana. Source: chat.\n\
            - 2026-12-02: Third call. By: ana. Source: chat.\n\
            - a note without a date\n\
            - 2026-12-01: Second call. By: ana. Source: chat.\n\
            - 2026-12-02: Fourth call, made later the same day. By: ana. Source: chat.\n";
        let newest = newest_decisions(description, ASSIGNMENT_DECISIONS);
        let texts: Vec<(&str, &str)> = newest
            .iter()
            .map(|fact| (fact.date.as_str(), fact.text.as_str()))
            .collect();
        assert_eq!(
            texts,
            [
                ("2026-12-02", "Fourth call, made later the same day"),
                ("2026-12-02", "Third call"),
                ("2026-12-01", "Second call"),
            ]
        );
        let long = format!(
            "**Decisions**\n- 2026-12-01: {}. By: ana. Source: chat.\n",
            "x".repeat(300)
        );
        let cut = newest_decisions(&long, 1);
        assert_eq!(cut[0].text.chars().count(), ASSIGNMENT_DECISION_CHARS);
        assert!(cut[0].text.ends_with('…'));
        assert!(newest_decisions("No decisions here.", 3).is_empty());
    }

    #[test]
    fn a_reviewer_reads_the_version_to_review_its_earlier_verdict_scope_runs_and_checkout() {
        let reviews = vec![
            AssignedReview {
                proposal: proposal(5),
                task: task(8),
                version: 1,
                own_verdict: None,
                scope: None,
                runs: Vec::new(),
                checkout: None,
            },
            AssignedReview {
                proposal: proposal(3),
                task: task(12),
                version: 2,
                own_verdict: Some((1, Verdict::RequestChanges)),
                scope: Some(ReviewScope::Change),
                runs: vec![
                    (
                        CheckRunId::from_number(7).unwrap(),
                        Stage::Integration,
                        RunState::Failed,
                    ),
                    (
                        CheckRunId::from_number(6).unwrap(),
                        Stage::Proposal,
                        RunState::Passed,
                    ),
                ],
                checkout: Some(WorkspaceId::from_number(11).unwrap()),
            },
        ];
        assert_eq!(
            render(&AssignmentFacts::Reviewer(reviews), 2000),
            "Your proposals to review, from fold records:\n\
             P-3 for T-12: review v2 since v1, where your verdict was request_changes; scope change; checkout ws-11\n\
             - stored check runs: cr-7 failed (integration), cr-6 passed (proposal)\n\
             P-5 for T-8: review v1; no review checkout yet\n\
             - stored check runs: none"
        );
        let done = AssignedReview {
            proposal: proposal(2),
            task: task(4),
            version: 3,
            own_verdict: Some((3, Verdict::Approve)),
            scope: None,
            runs: Vec::new(),
            checkout: None,
        };
        assert!(
            render(&AssignmentFacts::Reviewer(vec![done]), 2000)
                .contains("P-2 for T-4: v3 has your verdict approve;")
        );
    }

    #[test]
    fn a_lead_reads_its_ready_and_blocked_tasks_workers_and_queue() {
        let lead = LeadFacts {
            role: Role::AreaLead,
            area: Some(AreaName::parse("web").unwrap()),
            ready: (1..=14).map(task).collect(),
            blocked: vec![task(20)],
            others: vec![
                (task(21), TaskStatus::Backlog),
                (task(22), TaskStatus::Review),
            ],
            unreviewed: Vec::new(),
            workers: vec![AssignedWorker {
                name: AgentName::parse("web-worker").unwrap(),
                role: Role::TaskWorker,
                state: WorkerState::Working,
                tasks: vec![task(15), task(16)],
                proposals: Vec::new(),
            }],
            queued: vec![QueuedStart {
                role: Role::TaskWorker,
                tasks: vec![task(17)],
                proposals: Vec::new(),
            }],
        };
        assert_eq!(
            render(&AssignmentFacts::Lead(lead.clone()), 2000),
            "Area web, from fold records:\n\
             Ready tasks (14): T-1, T-2, T-3, T-4, T-5, T-6, T-7, T-8, T-9, T-10, T-11, T-12 and 2 more\n\
             Blocked tasks (1): T-20\n\
             Other open tasks (2): T-21 backlog, T-22 review\n\
             Your workers:\n\
             - web-worker (task_worker, working): T-15, T-16\n\
             Queued starts:\n\
             - task_worker for T-17"
        );
        let review_lead = LeadFacts {
            role: Role::ReviewLead,
            area: None,
            ready: Vec::new(),
            blocked: Vec::new(),
            others: Vec::new(),
            unreviewed: vec![(proposal(4), 2)],
            workers: Vec::new(),
            queued: Vec::new(),
        };
        assert_eq!(
            render(&AssignmentFacts::Lead(review_lead), 2000),
            "Your work, from fold records:\n\
             Proposals that wait for a reviewer (1): P-4 v2\n\
             Your workers: none.\n\
             Queued starts: none."
        );
    }

    #[test]
    fn the_main_agent_reads_its_open_milestones() {
        let main = MainFacts {
            milestones: vec![
                (
                    MilestoneId::from_number(1).unwrap(),
                    MilestoneStage::Working,
                ),
                (
                    MilestoneId::from_number(4).unwrap(),
                    MilestoneStage::Verifying,
                ),
            ],
        };
        assert_eq!(
            render(&AssignmentFacts::Main(main), 2000),
            "The project, from fold records:\n\
             Open milestones (2): MS-1 working, MS-4 verifying"
        );
    }
}
