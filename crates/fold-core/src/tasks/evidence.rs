use std::collections::{BTreeMap, BTreeSet};

use super::goals::GoalDraft;
use crate::{FoldError, MilestoneId, RevisionId, TaskId, TaskStatus, codes};

/// The completion ordinal identifies the current, unreversed completion even with a fixed clock.
/// Only its contribution to the scope hash leaves the calculation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkRow {
    pub milestone: MilestoneId,
    pub task: TaskId,
    /// Prerequisites affect freshness without acquiring another owner or its cost.
    pub owned: bool,
    pub complete: bool,
    pub completion: Option<i64>,
    pub revision: Option<RevisionId>,
    pub plan_revision: u32,
    /// The task's cached board status; `None` once the task is archived or deleted. It never enters the scope hash, so a task moving between columns leaves the evidence current.
    pub status: Option<TaskStatus>,
}

impl WorkRow {
    /// An archived or deleted task has no work left that anyone could finish, so it never holds a criterion back.
    fn outstanding(&self) -> bool {
        self.status.is_some() && !(self.complete && self.completion.is_some())
    }

    /// A milestone needs one own task that is on the board or was completed before it was archived: without it, archiving every task would leave nothing outstanding and nothing done.
    fn plans_milestone(&self) -> bool {
        self.owned && (self.status.is_some() || self.completion.is_some())
    }
}

/// How many of a milestone's own tasks stand in each board column. A count of work, never a share of an outcome: only the criteria tell how far the milestone is. Each owned task that is not archived counts once; `blocked` holds the Backlog column, the unstarted tasks that wait for an unfinished prerequisite; a started task that waits for a new prerequisite stays in its own column, as on the board. A prerequisite owned elsewhere counts only in its own milestone.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WorkCounts {
    pub todo: u32,
    pub in_progress: u32,
    pub review: u32,
    pub done: u32,
    pub blocked: u32,
}

impl WorkCounts {
    fn add(&mut self, status: TaskStatus) {
        let count = match status {
            TaskStatus::Backlog => &mut self.blocked,
            TaskStatus::Todo => &mut self.todo,
            TaskStatus::InProgress => &mut self.in_progress,
            TaskStatus::Review => &mut self.review,
            TaskStatus::Done => &mut self.done,
        };
        *count += 1;
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Missing,
    Passed,
    Failed,
    Invalidated,
    Stale,
    Regressed,
}

impl Verdict {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Missing => "missing",
            Self::Passed => "passed",
            Self::Failed => "failed",
            Self::Invalidated => "invalidated",
            Self::Stale => "stale",
            Self::Regressed => "regressed",
        }
    }
}

#[derive(Debug)]
pub struct Latest<'a> {
    pub number: u32,
    pub verdict: Verdict,
    pub scope: &'a str,
    pub revision: RevisionId,
}

#[derive(Debug)]
pub struct Criterion {
    pub state: Verdict,
    pub ready: bool,
    pub scope: String,
    pub revision: Option<RevisionId>,
    pub owners: BTreeSet<MilestoneId>,
    pub waits: Waits,
}

/// What keeps a criterion from being ready: the unfinished tasks, also those of prerequisite milestones, and the milestones that have no work planned.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Waits {
    pub tasks: BTreeSet<TaskId>,
    pub unplanned: BTreeSet<MilestoneId>,
}

impl Waits {
    fn is_empty(&self) -> bool {
        self.tasks.is_empty() && self.unplanned.is_empty()
    }

    fn include(&mut self, other: &Self) {
        self.tasks.extend(&other.tasks);
        self.unplanned.extend(&other.unplanned);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    Blocked,
    NeedsPlan,
    Working,
    Verifying,
    Verified,
}

impl Stage {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Blocked => "blocked",
            Self::NeedsPlan => "needs_plan",
            Self::Working => "working",
            Self::Verifying => "verifying",
            Self::Verified => "verified",
        }
    }
}

#[derive(Debug)]
pub struct Milestone {
    pub stage: Stage,
    pub tasks: Vec<TaskId>,
    pub work: WorkCounts,
    pub missing: Vec<String>,
    pub scope: String,
}

#[derive(Debug)]
pub struct Progress {
    pub criteria: BTreeMap<String, Criterion>,
    pub milestones: BTreeMap<MilestoneId, Milestone>,
    pub achieved: bool,
}

pub fn check_note(note: &str) -> Result<(), FoldError> {
    if note.trim().is_empty() || note.chars().nth(1000).is_some() || note.contains('\0') {
        return Err(FoldError::new(
            codes::GOAL_EVIDENCE_INVALID,
            "invalid evidence justification",
        )
        .with_hint(
            "explain why this result applies, or why it is invalid, in 1 to 1000 characters",
        ));
    }
    Ok(())
}

#[derive(Default)]
struct Scope {
    tasks: Vec<TaskId>,
    work: WorkCounts,
    revision: Option<RevisionId>,
    planned: bool,
    waits: Waits,
    hash: blake3::Hasher,
}

/// A new head is not necessarily a change to this criterion. Hash the approved milestone's
/// work and its prerequisite scopes, not the clock, descriptive target or project head.
pub fn evaluate(
    draft: &GoalDraft,
    ids: &BTreeMap<String, MilestoneId>,
    work: &[WorkRow],
    latest: &BTreeMap<&str, Latest<'_>>,
    active: bool,
) -> Result<Progress, FoldError> {
    let checked = draft.validate()?;
    if draft.milestones.iter().any(|m| !ids.contains_key(&m.key)) {
        return Err(missing_milestone());
    }
    let mut scopes = BTreeMap::new();
    let mut links = BTreeMap::<&str, BTreeSet<MilestoneId>>::new();
    for milestone in &draft.milestones {
        let id = ids[&milestone.key];
        let mut scope = Scope::default();
        scope.hash.update(&id.number().to_le_bytes());
        scopes.insert(id, scope);
        for key in &milestone.criteria {
            links.entry(key).or_default().insert(id);
        }
    }
    for row in work {
        let scope = scopes
            .get_mut(&row.milestone)
            .ok_or_else(missing_milestone)?;
        if row.owned {
            scope.tasks.push(row.task);
            if let Some(status) = row.status {
                scope.work.add(status);
            }
        }
        scope.planned |= row.plans_milestone();
        if row.outstanding() {
            scope.waits.tasks.insert(row.task);
        }
        scope.revision = scope.revision.max(row.revision);
        scope.hash.update(&row.task.number().to_le_bytes());
        scope
            .hash
            .update(&[u8::from(row.owned), u8::from(row.complete)]);
        scope.hash.update(&row.plan_revision.to_le_bytes());
        scope
            .hash
            .update(&row.completion.unwrap_or_default().to_le_bytes());
    }
    for m in checked.prerequisites_first() {
        let id = ids[&m.key];
        let mut scope = scopes.remove(&id).ok_or_else(missing_milestone)?;
        if !scope.planned {
            scope.waits.unplanned.insert(id);
        }
        for key in &m.needs {
            let needed = &scopes[&ids[key]];
            scope.waits.include(&needed.waits);
            scope.revision = scope.revision.max(needed.revision);
            scope.hash.update(needed.hash.finalize().as_bytes());
        }
        scopes.insert(id, scope);
    }
    let mut criteria = BTreeMap::new();
    let mut achieved = active && !scopes.is_empty() && draft.criteria.iter().any(|c| c.required);
    for criterion in &draft.criteria {
        let linked = links.remove(criterion.key.as_str());
        let global = linked.is_none();
        let owners = linked.unwrap_or_else(|| scopes.keys().copied().collect());
        let mut hash = blake3::Hasher::new_derive_key("fold criterion scope v1");
        let mut revision = None;
        let mut waits = Waits::default();
        let mut planned = false;
        for owner in &owners {
            let scope = &scopes[owner];
            // A shared criterion can prove the first milestone before later work is planned.
            // Publishing another linked plan changes the scope and requires fresh evidence.
            if !global && !scope.planned {
                continue;
            }
            planned |= scope.planned;
            waits.include(&scope.waits);
            revision = revision.max(scope.revision);
            hash.update(scope.hash.finalize().as_bytes());
        }
        if !planned {
            waits.unplanned.extend(&owners);
        }
        let ready = waits.is_empty() && planned;
        let scope = hash.finalize().to_hex().to_string();
        let state = match latest.get(criterion.key.as_str()) {
            None => Verdict::Missing,
            Some(row) if matches!(row.verdict, Verdict::Regressed | Verdict::Invalidated) => {
                row.verdict
            }
            Some(row)
                if !ready || scope != row.scope || revision.is_some_and(|r| r > row.revision) =>
            {
                Verdict::Stale
            }
            Some(row) => row.verdict,
        };
        achieved &= !criterion.required || state == Verdict::Passed;
        criteria.insert(
            criterion.key.clone(),
            Criterion {
                state,
                scope,
                owners,
                ready: active && ready,
                revision,
                waits,
            },
        );
    }
    let required: BTreeSet<_> = draft
        .criteria
        .iter()
        .filter(|c| c.required)
        .map(|c| &c.key)
        .collect();
    let mut milestones = BTreeMap::<MilestoneId, Milestone>::new();
    for m in checked.prerequisites_first() {
        let id = ids[&m.key];
        let scope = scopes.remove(&id).ok_or_else(missing_milestone)?;
        let mut missing = Vec::new();
        let mut fingerprint = scope.hash;
        for key in &m.criteria {
            if required.contains(key) {
                if criteria[key].state != Verdict::Passed {
                    missing.push(key.clone());
                }
                if let Some(row) = latest.get(key.as_str()) {
                    fingerprint.update(&row.number.to_le_bytes());
                }
            }
        }
        let stage = if m
            .needs
            .iter()
            .any(|k| milestones[&ids[k]].stage != Stage::Verified)
        {
            Stage::Blocked
        } else if !scope.planned {
            Stage::NeedsPlan
        } else if !scope.waits.is_empty() {
            Stage::Working
        } else if !missing.is_empty() {
            Stage::Verifying
        } else {
            Stage::Verified
        };
        achieved &= stage == Stage::Verified;
        milestones.insert(
            id,
            Milestone {
                stage,
                tasks: scope.tasks,
                work: scope.work,
                missing,
                scope: fingerprint.finalize().to_hex().to_string(),
            },
        );
    }
    Ok(Progress {
        criteria,
        milestones,
        achieved,
    })
}

fn missing_milestone() -> FoldError {
    FoldError::new(
        codes::NOT_FOUND,
        "milestone is absent from the selected version",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tasks::goals::{CriterionDraft, MilestoneDraft, ProofKind};
    use proptest::prelude::*;

    fn draft() -> GoalDraft {
        GoalDraft {
            outcome: "Restore edits".into(),
            rationale: String::new(),
            constraints: vec![],
            exclusions: vec![],
            criteria: vec![CriterionDraft {
                key: "C1".into(),
                required: true,
                proof: ProofKind::Flow,
                expect: "Recover after restart".into(),
                target: "an arbitrary description".into(),
            }],
            milestones: vec![
                MilestoneDraft {
                    key: "second".into(),
                    outcome: "Show status".into(),
                    criteria: vec![],
                    needs: vec!["first".into()],
                },
                MilestoneDraft {
                    key: "first".into(),
                    outcome: "Save offline".into(),
                    criteria: vec!["C1".into()],
                    needs: vec![],
                },
            ],
            delegation: None,
        }
    }

    fn work(number: u32) -> WorkRow {
        WorkRow {
            milestone: MilestoneId::from_number(number).unwrap(),
            task: TaskId::from_number(number).unwrap(),
            owned: true,
            complete: true,
            completion: Some(i64::from(number)),
            revision: RevisionId::from_number(number),
            plan_revision: 1,
            status: Some(TaskStatus::Done),
        }
    }

    proptest! {
        #[test]
        fn only_current_passes_and_complete_work_achieve_an_active_goal(
            active in any::<bool>(), done in any::<bool>(), passed in any::<bool>(),
            covered in any::<bool>(), changed in any::<bool>(), linked in any::<bool>(), reverse in any::<bool>(),
        ) {
            let mut draft = draft();
            let mut work = [work(1),work(2)];
            let ids = BTreeMap::from([("first".into(),work[0].milestone),("second".into(),work[1].milestone)]);
            let before = evaluate(&draft,&ids,&work,&BTreeMap::new(),true).unwrap();
            prop_assert!(!before.achieved);
            prop_assert_eq!(before.milestones[&work[1].milestone].stage,Stage::Blocked);
            let mut facts = BTreeMap::new();
            if linked {
                facts.insert("C1",Latest {number:1,scope:&before.criteria["C1"].scope,
                    verdict:if passed {Verdict::Passed} else {Verdict::Failed},revision:RevisionId::from_number(u32::from(covered)).unwrap()});
            }
            if reverse {draft.milestones.reverse();}
            if changed {work[0].completion=Some(3);}
            work[1].complete=done;
            let after = evaluate(&draft,&ids,&work,&facts,active).unwrap();
            prop_assert_eq!(after.achieved,active && linked && done && passed && covered && !changed);
        }
    }

    #[test]
    fn unrelated_work_does_not_invalidate_scoped_proof_but_a_new_prerequisite_completion_does() {
        let mut draft = draft();
        draft.milestones[0].criteria = vec!["C1".into()];
        draft.milestones[1].criteria.clear();
        let mut rows = [work(1), work(2)];
        let ids = BTreeMap::from([
            ("first".into(), rows[0].milestone),
            ("second".into(), rows[1].milestone),
        ]);
        let before = evaluate(&draft, &ids, &rows, &BTreeMap::new(), true).unwrap();
        let facts = BTreeMap::from([(
            "C1",
            Latest {
                number: 1,
                verdict: Verdict::Passed,
                scope: &before.criteria["C1"].scope,
                revision: RevisionId::from_number(2).unwrap(),
            },
        )]);
        assert!(
            evaluate(&draft, &ids, &rows, &facts, true)
                .unwrap()
                .achieved
        );
        rows[0].completion = Some(9);
        let after = evaluate(&draft, &ids, &rows, &facts, true).unwrap();
        assert_eq!(after.criteria["C1"].state, Verdict::Stale);
        assert!(!after.achieved);
    }

    fn two_milestones() -> (GoalDraft, BTreeMap<String, MilestoneId>) {
        let ids = BTreeMap::from([
            ("first".into(), work(1).milestone),
            ("second".into(), work(2).milestone),
        ]);
        (draft(), ids)
    }

    #[test]
    fn a_retired_task_holds_nothing_back_while_open_work_does() {
        let (draft, ids) = two_milestones();
        let first = ids["first"];
        let own = |number: u32, status: Option<TaskStatus>| WorkRow {
            milestone: first,
            complete: status == Some(TaskStatus::Done),
            completion: (status == Some(TaskStatus::Done)).then_some(i64::from(number)),
            status,
            ..work(number)
        };
        let mut rows = vec![
            own(1, Some(TaskStatus::Done)),
            own(3, None),
            own(4, Some(TaskStatus::Todo)),
        ];
        let open = evaluate(&draft, &ids, &rows, &BTreeMap::new(), true).unwrap();
        assert!(!open.criteria["C1"].ready);
        assert_eq!(open.criteria["C1"].waits.tasks, [rows[2].task].into());
        assert!(open.criteria["C1"].waits.unplanned.is_empty());
        assert_eq!(open.milestones[&first].stage, Stage::Working);

        rows[2].status = None;
        let settled = evaluate(&draft, &ids, &rows, &BTreeMap::new(), true).unwrap();
        assert!(settled.criteria["C1"].ready);
        assert_eq!(settled.criteria["C1"].waits, Waits::default());
        assert_eq!(settled.milestones[&first].stage, Stage::Verifying);
        assert_eq!(settled.milestones[&first].tasks.len(), 3);
    }

    #[test]
    fn a_milestone_whose_tasks_all_retired_unfinished_needs_a_plan() {
        let (draft, ids) = two_milestones();
        let first = ids["first"];
        let mut row = WorkRow {
            complete: false,
            completion: None,
            status: None,
            ..work(1)
        };
        let empty = evaluate(&draft, &ids, &[row.clone()], &BTreeMap::new(), true).unwrap();
        assert!(!empty.criteria["C1"].ready);
        assert_eq!(empty.criteria["C1"].waits.unplanned, [first].into());
        assert_eq!(empty.milestones[&first].stage, Stage::NeedsPlan);

        row.completion = Some(1);
        let delivered = evaluate(&draft, &ids, &[row], &BTreeMap::new(), true).unwrap();
        assert!(delivered.criteria["C1"].ready);
        assert_eq!(delivered.milestones[&first].stage, Stage::Verifying);
    }

    #[test]
    fn a_criterion_waits_for_the_open_tasks_of_a_prerequisite_milestone() {
        let (mut draft, ids) = two_milestones();
        draft.milestones[0].criteria = vec!["C1".into()];
        draft.milestones[1].criteria.clear();
        let mut rows = [work(1), work(2)];
        rows[0].complete = false;
        rows[0].completion = None;
        rows[0].status = Some(TaskStatus::Review);
        let progress = evaluate(&draft, &ids, &rows, &BTreeMap::new(), true).unwrap();
        assert_eq!(progress.criteria["C1"].waits.tasks, [rows[0].task].into());
    }

    #[test]
    fn work_counts_hold_each_own_task_once_and_leave_the_scope_alone() {
        let draft = draft();
        let first = MilestoneId::from_number(1).unwrap();
        let second = MilestoneId::from_number(2).unwrap();
        let ids = BTreeMap::from([("first".into(), first), ("second".into(), second)]);
        let row =
            |milestone: MilestoneId, task: u32, owned: bool, status: Option<TaskStatus>| WorkRow {
                milestone,
                task: TaskId::from_number(task).unwrap(),
                owned,
                complete: status == Some(TaskStatus::Done),
                completion: (status == Some(TaskStatus::Done)).then_some(i64::from(task)),
                revision: None,
                plan_revision: if owned { 1 } else { 0 },
                status,
            };
        let mut rows = vec![
            row(first, 1, true, Some(TaskStatus::Done)),
            row(first, 2, true, Some(TaskStatus::Backlog)),
            row(first, 3, true, Some(TaskStatus::InProgress)),
            row(first, 4, true, Some(TaskStatus::Review)),
            row(first, 5, true, Some(TaskStatus::Todo)),
            row(first, 6, true, None),
            // A prerequisite of the second milestone that the first one owns.
            row(second, 1, false, Some(TaskStatus::Done)),
            row(second, 7, true, Some(TaskStatus::Todo)),
        ];
        let before = evaluate(&draft, &ids, &rows, &BTreeMap::new(), true).unwrap();
        assert_eq!(
            before.milestones[&first].work,
            WorkCounts {
                todo: 1,
                in_progress: 1,
                review: 1,
                done: 1,
                blocked: 1
            }
        );
        assert_eq!(
            before.milestones[&second].work,
            WorkCounts {
                todo: 1,
                ..WorkCounts::default()
            }
        );
        rows[2].status = Some(TaskStatus::Review);
        let after = evaluate(&draft, &ids, &rows, &BTreeMap::new(), true).unwrap();
        assert_eq!(after.milestones[&first].work.review, 2);
        assert_eq!(after.criteria["C1"].scope, before.criteria["C1"].scope);
        assert_eq!(
            after.milestones[&first].scope,
            before.milestones[&first].scope
        );
    }
}
