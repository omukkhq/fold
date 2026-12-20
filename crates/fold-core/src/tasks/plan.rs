use std::collections::{BTreeMap, BTreeSet};

use serde_json::json;

use super::areas::{check_one_area, in_main_area};
use super::dag::{Dag, EdgeRefusal};
use super::overlap::ExpectedPath;
use super::plan_keys::{key_rule, valid_key};
use super::{ChecklistName, HoldReason, LabelName, StepText, TaskDescription, TaskKind, TaskTitle};
use crate::reviews::human_review_reason;
use crate::{AreaName, FoldError, HumanName, TaskId, codes};

/// A single command bounds the work inside the project's writer transaction.
pub const MAX_PLAN_TASKS: usize = 100;

/// A draft is written in many parts and checked as a whole only when it is published, so it holds many more tasks than one plan command.
pub const MAX_DRAFT_TASKS: usize = 1000;

/// An existing task id or a key of another task in the same plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlanRef {
    Existing(TaskId),
    Key(String),
}

impl PlanRef {
    pub fn parse(value: &str) -> Self {
        match value.parse::<TaskId>() {
            Ok(id) => Self::Existing(id),
            Err(_) => Self::Key(value.to_owned()),
        }
    }
}

#[derive(Debug, Clone)]
pub struct PlannedReview {
    pub reviewer: Option<HumanName>,
    pub reason: String,
}

/// A plain checklist step a plan creates with its task. Both fields are checked by [`check_task_plan`] with the rules of `add_checklist_item`.
#[derive(Debug, Clone)]
pub struct PlannedChecklistItem {
    pub text: String,
    /// The checklist name; chosen by the same rule as `add_checklist_item` when `None`: `Subtasks` for a task without a checklist, the only checklist when there is one, a refusal when there are several.
    pub checklist: Option<String>,
}

/// A task and all inputs that must exist before workers can see it.
#[derive(Debug, Clone)]
pub struct PlannedTask {
    pub key: String,
    pub title: TaskTitle,
    pub description: TaskDescription,
    pub labels: Vec<LabelName>,
    pub kind: TaskKind,
    pub needs: Vec<PlanRef>,
    pub parent: Option<PlanRef>,
    pub human_review: Option<PlannedReview>,
    /// The reason of a hold the task carries from its creation, so no agent sees it ready before the hold exists.
    pub hold: Option<String>,
    /// Plain steps created with the task, in order, before any worker sees it.
    pub checklist: Vec<PlannedChecklistItem>,
    /// The user's word, agreed with the plan, that the main agent approves the proposal of this task of Main itself, so fold leaves the task's human review mark off, except while the project setting `human_review_all` is on, which marks the task first. Only a task with the label of Main and without `human_review` takes it.
    pub main_approves: bool,
    /// The task is a feature parent: its acceptance is a whole user flow, so it completes by its children only after a passed flow test.
    pub feature: bool,
    /// The files or folders the task is expected to change, a scheduling input that a start compares with the live assignments.
    pub expected_paths: Vec<ExpectedPath>,
}

/// Checks plan-local names and review reasons. Edges use the same DAG rules as individual task commands after references resolve.
pub fn check_task_plan(tasks: &[PlannedTask]) -> Result<(), FoldError> {
    check_count(tasks, PLAN)?;
    let mut keys = BTreeSet::new();
    for (index, task) in tasks.iter().enumerate() {
        let position = index + 1;
        check_key(task, position, PLAN)?;
        if !keys.insert(task.key.as_str()) {
            return Err(invalid(PLAN, "duplicate_key", position));
        }
        check_fields(task, position)?;
    }
    for (index, task) in tasks.iter().enumerate() {
        if task.references().any(|key| !keys.contains(key)) {
            return Err(invalid(PLAN, "unknown_key", index + 1));
        }
    }
    Ok(())
}

/// The project state a whole draft is checked against, read in the transaction that publishes it.
#[derive(Debug, Clone, Default)]
pub struct DraftFacts {
    /// Every task of the project, archived ones included.
    pub tasks: BTreeSet<TaskId>,
    /// The archived tasks among `tasks`: they take no dependency and no linked child.
    pub archived: BTreeSet<TaskId>,
    /// Every dependency edge of the project as `(task, needs)`.
    pub edges: Vec<(TaskId, TaskId)>,
    pub labels: BTreeSet<LabelName>,
    /// Each area with the label that puts a task in it.
    pub areas: Vec<(AreaName, LabelName)>,
}

/// Checks a whole draft before it is published and gives its problems in plan order, so one dry run lists them together. Of the cycles it names at least one while any exists, the shortest through each edge that breaks the order, so another cycle can show after a fix. Each task gets the rules of [`check_task_plan`]; on top, every existing task it names must exist and be open, every label must exist, a task has at most one area label, and the draft's needs and parent links must not close a cycle, through the project's edges too. A parent link counts as the parent needing its child, as the linked checklist item does. Each problem names the task's `position` and, when the key is valid, its `key`. An empty list means the draft can be published.
pub fn check_draft_plan(tasks: &[PlannedTask], facts: &DraftFacts) -> Vec<FoldError> {
    let mut problems = Vec::new();
    if let Err(error) = check_count(tasks, DRAFT) {
        problems.push(error);
    }
    let all_keys: BTreeSet<&str> = tasks.iter().map(|task| task.key.as_str()).collect();
    let mut keys = BTreeSet::new();
    for (index, task) in tasks.iter().enumerate() {
        let position = index + 1;
        let key_check = check_key(task, position, DRAFT);
        let valid = key_check.is_ok();
        let keyed = |error: FoldError| {
            if valid {
                error.with_detail("key", json!(task.key))
            } else {
                error
            }
        };
        if let Err(error) = key_check {
            problems.push(error);
        } else if !keys.insert(task.key.as_str()) {
            problems.push(keyed(invalid(DRAFT, "duplicate_key", position)));
        }
        if let Err(error) = check_fields(task, position) {
            problems.push(keyed(error.with_detail("position", json!(position))));
        }
        let missing: Vec<&str> = task
            .labels
            .iter()
            .filter(|label| !facts.labels.contains(*label))
            .map(LabelName::as_str)
            .collect();
        if !missing.is_empty() {
            problems.push(keyed(
                FoldError::new(codes::LABEL_NOT_FOUND, "a label does not exist")
                    .with_details([("labels", json!(missing)), ("position", json!(position))])
                    .with_hint("call create_label for each missing label, or take the label off the draft's task"),
            ));
        }
        if let Err(error) = check_one_area(&task.labels, &facts.areas) {
            problems.push(keyed(error.with_detail("position", json!(position))));
        }
        if task.references().any(|key| !all_keys.contains(key)) {
            problems.push(keyed(invalid(DRAFT, "unknown_key", position)));
        }
        for reference in task.needs.iter().chain(task.parent.iter()) {
            if let PlanRef::Existing(id) = reference
                && let Some(error) = existing_refusal(*id, facts)
            {
                problems.push(keyed(error.with_detail("position", json!(position))));
            }
        }
    }
    problems.extend(cycles(tasks, facts));
    problems
}

impl PlannedTask {
    /// The plan-local keys the task's needs and parent name.
    fn references(&self) -> impl Iterator<Item = &str> {
        self.needs
            .iter()
            .chain(self.parent.iter())
            .filter_map(|reference| match reference {
                PlanRef::Key(key) => Some(key.as_str()),
                PlanRef::Existing(_) => None,
            })
    }
}

/// The size of a plan or a draft and the hint of its refusals.
#[derive(Clone, Copy)]
struct Limits {
    max: usize,
    hint: &'static str,
}

const PLAN: Limits = Limits {
    max: MAX_PLAN_TASKS,
    hint: concat!(
        "give 1 to 100 tasks, each with a unique key such as p1: ",
        key_rule!(),
        "; references name an existing task id or a key in this plan, then call create_task_plan again"
    ),
};

const DRAFT: Limits = Limits {
    max: MAX_DRAFT_TASKS,
    hint: concat!(
        "a draft holds 1 to 1000 tasks, each with a unique key such as p1: ",
        key_rule!(),
        "; references name an existing task id or a key in the same draft; change the draft's tasks, then check the draft again"
    ),
};

fn check_count(tasks: &[PlannedTask], limits: Limits) -> Result<(), FoldError> {
    if tasks.is_empty() || tasks.len() > limits.max {
        return Err(invalid(limits, "task_count", 0));
    }
    Ok(())
}

fn check_key(task: &PlannedTask, position: usize, limits: Limits) -> Result<(), FoldError> {
    if !valid_key(&task.key) {
        return Err(invalid(limits, "invalid_key", position));
    }
    Ok(())
}

/// The review reason, `main_approves`, the hold and the checklist of one task.
fn check_fields(task: &PlannedTask, position: usize) -> Result<(), FoldError> {
    if let Some(review) = &task.human_review {
        human_review_reason(&review.reason)?;
    }
    if task.main_approves && (task.human_review.is_some() || !in_main_area(&task.labels)) {
        return Err(FoldError::new(
            codes::INVALID_REQUEST,
            "only a task of main without a human review mark takes main_approves",
        )
        .with_details([("reason", json!("main_approves")), ("position", json!(position))])
        .with_hint("give main_approves only to a task with the label main and without human_review, and only when the user said that you approve it yourself, then call create_task_plan again"));
    }
    if let Some(reason) = &task.hold {
        HoldReason::parse(reason).map_err(|error| {
            FoldError::from(error)
                .with_details([("field", json!("hold.reason")), ("position", json!(position))])
                .with_hint("say in a line or two why the task must wait for a person, then call create_task_plan again")
        })?;
    }
    for (index, item) in task.checklist.iter().enumerate() {
        let refuse = |error: super::TaskValueError, field: &'static str| {
            FoldError::from(error)
                .with_details([
                    ("field", json!(field)),
                    ("position", json!(position)),
                    ("item", json!(index + 1)),
                ])
                .with_hint("give each checklist item a text of one line and an optional checklist name of one line, then call create_task_plan again")
        };
        StepText::parse(&item.text).map_err(|error| refuse(error, "checklist.text"))?;
        if let Some(name) = &item.checklist {
            ChecklistName::parse(name).map_err(|error| refuse(error, "checklist.checklist"))?;
        }
    }
    Ok(())
}

/// A need or parent that names a task the project does not have, or an archived one, which takes no edge.
fn existing_refusal(id: TaskId, facts: &DraftFacts) -> Option<FoldError> {
    if !facts.tasks.contains(&id) {
        return Some(
            FoldError::new(codes::TASK_NOT_FOUND, format!("{id} does not exist"))
                .with_details([("task", json!(id.to_string()))])
                .with_hint("call get_task_graph to see the tasks, then name an existing task or a key of the draft"),
        );
    }
    facts.archived.contains(&id).then(|| {
        FoldError::new(codes::TASK_CLOSED, format!("{id} is archived"))
            .with_details([
                ("reason", json!("archived")),
                ("task", json!(id.to_string())),
            ])
            .with_hint(
                "an archived task takes no dependencies; call get_task_graph to pick an open task",
            )
    })
}

/// The self-dependencies and cycles that the draft's edges close, in plan order: for each draft edge that breaks the topological order, the shortest cycle through it, once for each set of tasks. The list is empty exactly when the draft adds no cycle; a cycle that shares its breaking edge with a reported one shows only after that one is fixed. Each key stands in the graph as an id above every id of the project, so the draft's edges and the project's edges form one [`Dag`] and its rules decide.
fn cycles(tasks: &[PlannedTask], facts: &DraftFacts) -> Vec<FoldError> {
    let base = facts
        .tasks
        .iter()
        .chain(facts.edges.iter().flat_map(|(task, needs)| [task, needs]))
        .map(|id| id.number())
        .max()
        .unwrap_or(0);
    // The first task of a key stands for it; a duplicate is refused on its own and adds no edges.
    let mut ids: BTreeMap<&str, (usize, TaskId)> = BTreeMap::new();
    let mut names: BTreeMap<TaskId, &str> = BTreeMap::new();
    for (index, task) in tasks.iter().enumerate() {
        let id = u32::try_from(index + 1)
            .ok()
            .and_then(|offset| base.checked_add(offset))
            .and_then(TaskId::from_number);
        if let Some(id) = id
            && !ids.contains_key(task.key.as_str())
        {
            ids.insert(task.key.as_str(), (index, id));
            names.insert(id, task.key.as_str());
        }
    }
    let resolve = |reference: &PlanRef| match reference {
        PlanRef::Key(key) => ids.get(key.as_str()).map(|&(_, id)| id),
        PlanRef::Existing(id) => facts.tasks.contains(id).then_some(*id),
    };
    let mut draft_edges = Vec::new();
    for (index, task) in tasks.iter().enumerate() {
        let Some(&(first, id)) = ids.get(task.key.as_str()) else {
            continue;
        };
        if first != index {
            continue;
        }
        let key = check_key(task, index + 1, DRAFT)
            .is_ok()
            .then_some(task.key.as_str());
        for needs in task.needs.iter().filter_map(resolve) {
            draft_edges.push((index + 1, key, id, needs));
        }
        if let Some(parent) = task.parent.as_ref().and_then(resolve) {
            draft_edges.push((index + 1, key, parent, id));
        }
    }
    let dag = Dag::from_edges(
        facts
            .edges
            .iter()
            .copied()
            .chain(draft_edges.iter().map(|&(_, _, task, needs)| (task, needs))),
    );
    let nodes: BTreeSet<TaskId> = facts
        .edges
        .iter()
        .flat_map(|&(task, needs)| [task, needs])
        .chain(
            draft_edges
                .iter()
                .flat_map(|&(_, _, task, needs)| [task, needs]),
        )
        .collect();
    let order: BTreeMap<TaskId, usize> = dag
        .topological_order(nodes)
        .into_iter()
        .enumerate()
        .map(|(place, id)| (id, place))
        .collect();
    let name = |id: TaskId| {
        names
            .get(&id)
            .map_or_else(|| id.to_string(), |key| (*key).to_owned())
    };
    let mut seen: BTreeSet<BTreeSet<TaskId>> = BTreeSet::new();
    let mut problems = Vec::new();
    for (position, key, task, needs) in draft_edges {
        // A prerequisite placed before its dependent is on no cycle; only the edges the order breaks need the search.
        if order.get(&needs) < order.get(&task) {
            continue;
        }
        let keyed = |error: FoldError| match key {
            Some(key) => error.with_detail("key", json!(key)),
            None => error,
        };
        match dag.check_edge(task, needs) {
            Ok(()) => {}
            Err(EdgeRefusal::SelfDependency) => {
                if seen.insert(BTreeSet::from([task])) {
                    problems.push(keyed(invalid(DRAFT, "self_dependency", position)));
                }
            }
            Err(EdgeRefusal::Cycle(path)) => {
                if seen.insert(path.iter().copied().collect()) {
                    let path: Vec<String> = path.into_iter().map(name).collect();
                    problems.push(keyed(
                        FoldError::new(codes::DEPENDENCY_CYCLE, "the draft's needs and parent links close a cycle")
                            .with_details([("path", json!(path)), ("position", json!(position))])
                            .with_hint("take a need or a parent on the path out of the draft; a parent counts as needing its child"),
                    ));
                }
            }
        }
    }
    problems
}

fn invalid(limits: Limits, reason: &'static str, position: usize) -> FoldError {
    FoldError::new(codes::INVALID_REQUEST, "the task plan is invalid")
        .with_details([("reason", json!(reason)), ("position", json!(position))])
        .with_hint(limits.hint)
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn task(key: &str) -> PlannedTask {
        PlannedTask {
            key: key.to_owned(),
            title: TaskTitle::parse("Build").unwrap(),
            description: TaskDescription::new("Acceptance: check the result"),
            labels: Vec::new(),
            kind: TaskKind::Proposal,
            needs: Vec::new(),
            parent: None,
            human_review: None,
            hold: None,
            checklist: Vec::new(),
            main_approves: false,
            feature: false,
            expected_paths: Vec::new(),
        }
    }

    #[test]
    fn only_a_task_of_main_without_a_mark_takes_main_approves() {
        let mut own = task("own");
        own.labels = vec![LabelName::main()];
        own.main_approves = true;
        assert!(check_task_plan(&[own.clone()]).is_ok());
        let mut marked = own.clone();
        marked.human_review = Some(PlannedReview {
            reviewer: None,
            reason: "Check".to_owned(),
        });
        let mut elsewhere = own.clone();
        elsewhere.labels = vec![LabelName::parse("ui").unwrap()];
        for bad in [marked, elsewhere] {
            let error = check_task_plan(&[bad]).unwrap_err();
            assert_eq!(error.code(), codes::INVALID_REQUEST);
            assert_eq!(error.details().unwrap()["reason"], "main_approves");
        }
    }

    #[test]
    fn references_distinguish_existing_ids_and_plan_local_keys() {
        let mut child = task("child");
        child.parent = Some(PlanRef::parse("root"));
        child.needs = vec![PlanRef::parse("T-12"), PlanRef::parse("base")];
        child.human_review = Some(PlannedReview {
            reviewer: None,
            reason: " Check UI ".to_owned(),
        });
        child.hold = Some(" Wait for the Meta review ".to_owned());
        assert!(check_task_plan(&[child.clone(), task("root"), task("base")]).is_ok());
        assert_eq!(
            child.needs[0],
            PlanRef::Existing(TaskId::from_number(12).unwrap())
        );
        assert_eq!(child.parent, Some(PlanRef::Key("root".to_owned())));
        assert!(
            check_task_plan(
                &(0..MAX_PLAN_TASKS)
                    .map(|n| task(&format!("t{n}")))
                    .collect::<Vec<_>>()
            )
            .is_ok()
        );
    }

    #[test]
    fn invalid_names_references_counts_and_review_reasons_are_refused() {
        for tasks in [
            Vec::new(),
            vec![task("x"); MAX_PLAN_TASKS + 1],
            vec![task("x"), task("x")],
        ] {
            assert_eq!(
                check_task_plan(&tasks).unwrap_err().code(),
                codes::INVALID_REQUEST
            );
        }
        for key in ["", "a b", "é", "T-12", &"a".repeat(33)] {
            assert_eq!(
                check_task_plan(&[task(key)]).unwrap_err().code(),
                codes::INVALID_REQUEST
            );
        }
        let mut bad = task("x");
        bad.needs = vec![PlanRef::parse("missing")];
        assert!(check_task_plan(&[bad.clone()]).is_err());
        bad.needs.clear();
        bad.parent = Some(PlanRef::parse("missing"));
        assert!(check_task_plan(&[bad.clone()]).is_err());
        bad.parent = None;
        for reason in [" ".to_owned(), "a".repeat(501)] {
            bad.human_review = Some(PlannedReview {
                reviewer: None,
                reason,
            });
            assert!(check_task_plan(&[bad.clone()]).is_err());
        }
        assert_eq!(human_review_reason(" Check ").unwrap(), "Check");
        bad.human_review = None;
        for reason in [" ".to_owned(), "a".repeat(501)] {
            bad.hold = Some(reason);
            let error = check_task_plan(&[task("ok"), bad.clone()]).unwrap_err();
            assert_eq!(error.code(), codes::INVALID_HOLD_REASON);
            assert_eq!(error.details().unwrap()["position"], 2);
        }
    }

    #[test]
    fn an_invalid_checklist_item_refuses_the_plan_with_its_position() {
        let item = |text: &str, checklist: Option<&str>| PlannedChecklistItem {
            text: text.to_owned(),
            checklist: checklist.map(str::to_owned),
        };
        let mut good = task("ok");
        good.checklist = vec![item("Write tests", None), item("Ship", Some("QA"))];
        assert!(check_task_plan(&[good.clone()]).is_ok());
        for (bad_item, field, code) in [
            (item(" ", None), "checklist.text", codes::INVALID_STEP_TEXT),
            (
                item("two\nlines", None),
                "checklist.text",
                codes::INVALID_STEP_TEXT,
            ),
            (
                item("Fine", Some("")),
                "checklist.checklist",
                codes::INVALID_CHECKLIST_NAME,
            ),
        ] {
            let mut bad = task("bad");
            bad.checklist = vec![item("Fine", None), bad_item];
            let error = check_task_plan(&[good.clone(), bad]).unwrap_err();
            assert_eq!(error.code(), code);
            let details = error.details().unwrap();
            assert_eq!(details["position"], 2);
            assert_eq!(details["item"], 2);
            assert_eq!(details["field"], field);
        }
    }

    fn id(number: u32) -> TaskId {
        TaskId::from_number(number).unwrap()
    }

    fn needing(key: &str, needs: &[&str]) -> PlannedTask {
        let mut planned = task(key);
        planned.needs = needs.iter().map(|name| PlanRef::parse(name)).collect();
        planned
    }

    fn facts() -> DraftFacts {
        DraftFacts {
            tasks: BTreeSet::from([id(1), id(2), id(3)]),
            archived: BTreeSet::from([id(3)]),
            edges: vec![(id(2), id(1))],
            labels: ["core", "web", "docs"]
                .into_iter()
                .map(|name| LabelName::parse(name).unwrap())
                .collect(),
            areas: [("core", "core"), ("web", "web")]
                .into_iter()
                .map(|(area, label)| {
                    (
                        AreaName::parse(area).unwrap(),
                        LabelName::parse(label).unwrap(),
                    )
                })
                .collect(),
        }
    }

    fn reasons(problems: &[FoldError]) -> Vec<(&'static str, String, serde_json::Value)> {
        problems
            .iter()
            .map(|error| {
                let details = error.details().unwrap();
                let reason = details
                    .get("reason")
                    .and_then(|reason| reason.as_str())
                    .unwrap_or_default()
                    .to_owned();
                (error.code(), reason, details["position"].clone())
            })
            .collect()
    }

    #[test]
    fn a_plan_and_a_draft_refuse_only_a_key_in_the_form_of_a_task_id() {
        let refused = check_task_plan(&[task("T-5")]).unwrap_err();
        assert_eq!(refused.code(), codes::INVALID_REQUEST);
        assert_eq!(refused.details().unwrap()["reason"], "invalid_key");
        assert!(refused.hint().unwrap().contains("form of a task id"));
        let problems = check_draft_plan(&[task("T-5")], &facts());
        assert_eq!(
            reasons(&problems),
            vec![(codes::INVALID_REQUEST, "invalid_key".to_owned(), json!(1))]
        );
        assert!(problems[0].hint().unwrap().contains("form of a task id"));
        for key in ["t-5", "T-0", "t5", "d1", "c-1"] {
            assert!(check_task_plan(&[task(key)]).is_ok(), "{key}");
            assert!(check_draft_plan(&[task(key)], &facts()).is_empty(), "{key}");
        }
    }

    #[test]
    fn a_draft_holds_up_to_its_own_cap_of_tasks() {
        let many: Vec<PlannedTask> = (0..MAX_DRAFT_TASKS)
            .map(|n| {
                let mut planned = task(&format!("t{n}"));
                if n > 0 {
                    planned.needs = vec![PlanRef::parse(&format!("t{}", n - 1))];
                }
                planned
            })
            .collect();
        assert!(check_task_plan(&many).is_err());
        assert!(check_draft_plan(&many, &facts()).is_empty());
        let mut over = many;
        over.push(task("last"));
        let problems = check_draft_plan(&over, &facts());
        assert_eq!(
            reasons(&problems),
            vec![(codes::INVALID_REQUEST, "task_count".to_owned(), json!(0))]
        );
        assert!(problems[0].hint().unwrap().contains("1 to 1000"));
        assert_eq!(
            reasons(&check_draft_plan(&[], &facts())),
            vec![(codes::INVALID_REQUEST, "task_count".to_owned(), json!(0))]
        );
    }

    #[test]
    fn a_draft_check_reports_every_problem_with_its_position_and_key() {
        let label = |name: &str| LabelName::parse(name).unwrap();
        let mut two_areas = task("two-areas");
        two_areas.labels = vec![label("core"), label("web"), label("docs")];
        let mut unknown_label = task("unknown-label");
        unknown_label.labels = vec![label("core"), label("nope"), label("gone")];
        let mut bad_hold = task("bad-hold");
        bad_hold.hold = Some(" ".to_owned());
        let mut bad_key = task("é");
        bad_key.hold = Some(" ".to_owned());
        let mut bad_parent = task("bad-parent");
        bad_parent.parent = Some(PlanRef::parse("T-9"));
        let tasks = vec![
            needing("ok", &["T-1", "T-2"]),
            task("ok"),
            bad_key,
            two_areas,
            unknown_label,
            bad_hold,
            needing("missing-key", &["nowhere"]),
            needing("missing-task", &["T-7"]),
            needing("archived", &["T-3"]),
            bad_parent,
        ];
        let problems = check_draft_plan(&tasks, &facts());
        assert_eq!(
            reasons(&problems),
            vec![
                (codes::INVALID_REQUEST, "duplicate_key".to_owned(), json!(2)),
                (codes::INVALID_REQUEST, "invalid_key".to_owned(), json!(3)),
                (codes::INVALID_HOLD_REASON, String::new(), json!(3)),
                (codes::INVALID_REQUEST, "two_areas".to_owned(), json!(4)),
                (codes::LABEL_NOT_FOUND, String::new(), json!(5)),
                (codes::INVALID_HOLD_REASON, String::new(), json!(6)),
                (codes::INVALID_REQUEST, "unknown_key".to_owned(), json!(7)),
                (codes::TASK_NOT_FOUND, String::new(), json!(8)),
                (codes::TASK_CLOSED, "archived".to_owned(), json!(9)),
                (codes::TASK_NOT_FOUND, String::new(), json!(10)),
            ]
        );
        let keys: Vec<Option<&str>> = problems
            .iter()
            .map(|error| {
                error
                    .details()
                    .unwrap()
                    .get("key")
                    .and_then(|key| key.as_str())
            })
            .collect();
        assert_eq!(
            keys,
            vec![
                Some("ok"),
                None,
                None,
                Some("two-areas"),
                Some("unknown-label"),
                Some("bad-hold"),
                Some("missing-key"),
                Some("missing-task"),
                Some("archived"),
                Some("bad-parent"),
            ]
        );
        assert_eq!(
            problems[4].details().unwrap()["labels"],
            json!(["nope", "gone"])
        );
        assert_eq!(problems[7].details().unwrap()["task"], "T-7");
    }

    #[test]
    fn a_bad_review_reason_in_a_draft_names_its_position_and_key() {
        let mut marked = task("marked");
        marked.human_review = Some(PlannedReview {
            reviewer: None,
            reason: " ".to_owned(),
        });
        let problems = check_draft_plan(&[task("plain"), marked], &facts());
        assert_eq!(problems.len(), 1);
        let details = problems[0].details().unwrap();
        assert_eq!(problems[0].code(), codes::INVALID_REQUEST);
        assert_eq!(details["field"], "reason");
        assert_eq!(details["position"], 2);
        assert_eq!(details["key"], "marked");
    }

    #[test]
    fn a_task_that_needs_itself_or_is_its_own_parent_is_refused_once() {
        let mut own_parent = task("b");
        own_parent.parent = Some(PlanRef::parse("b"));
        let problems = check_draft_plan(&[needing("a", &["a", "a"]), own_parent], &facts());
        assert_eq!(
            reasons(&problems),
            vec![
                (
                    codes::INVALID_REQUEST,
                    "self_dependency".to_owned(),
                    json!(1)
                ),
                (
                    codes::INVALID_REQUEST,
                    "self_dependency".to_owned(),
                    json!(2)
                ),
            ]
        );
        assert_eq!(problems[1].details().unwrap()["key"], "b");
    }

    #[test]
    fn a_parent_counts_as_needing_its_child_and_cycles_run_through_existing_edges() {
        // The parent needs its child, so a child that needs its parent closes a cycle.
        let mut child = needing("child", &["parent"]);
        child.parent = Some(PlanRef::parse("parent"));
        let problems = check_draft_plan(&[task("parent"), child], &facts());
        assert_eq!(problems.len(), 1);
        assert_eq!(problems[0].code(), codes::DEPENDENCY_CYCLE);
        assert_eq!(
            problems[0].details().unwrap()["path"],
            json!(["parent", "child", "parent"])
        );
        // T-2 needs T-1 in the project; a draft task under T-1 that needs T-2 closes T-1 -> new -> T-2 -> T-1.
        let mut under = needing("new", &["T-2"]);
        under.parent = Some(PlanRef::parse("T-1"));
        let problems = check_draft_plan(&[under], &facts());
        assert_eq!(problems.len(), 1);
        let details = problems[0].details().unwrap();
        assert_eq!(details["path"], json!(["T-1", "new", "T-2", "T-1"]));
        assert_eq!(details["position"], 1);
        assert_eq!(details["key"], "new");
        // Without the project edge the same draft is acyclic.
        let mut alone = facts();
        alone.edges.clear();
        let mut under = needing("new", &["T-2"]);
        under.parent = Some(PlanRef::parse("T-1"));
        assert!(check_draft_plan(&[under], &alone).is_empty());
    }

    /// The number of parts and the tasks in the order every edge follows, with extra edges as pairs of places in that order.
    fn draft_shape() -> impl Strategy<Value = (usize, Vec<usize>, Vec<(usize, usize)>)> {
        (2usize..40, 2usize..6).prop_flat_map(|(n, parts)| {
            (
                Just(parts),
                Just((0..n).collect::<Vec<_>>()).prop_shuffle(),
                proptest::collection::vec((0..n, 0..n), 0..60),
            )
        })
    }

    fn part_of(key: &str) -> &str {
        key.split('-').next().unwrap_or_default()
    }

    proptest! {
        #[test]
        fn cycles_across_parts_are_found_and_acyclic_drafts_pass((parts, order, extra) in draft_shape()) {
            let n = order.len();
            // The places of the order fall into `parts` blocks, so the first and the last task are in different parts.
            let mut keys = vec![String::new(); n];
            for (place, &task) in order.iter().enumerate() {
                keys[task] = format!("p{}-t{task}", place * parts / n);
            }
            let mut draft: Vec<PlannedTask> = keys.iter().map(|key| task(key)).collect();
            // Each task needs the next one in the order: a chain through every part.
            for pair in order.windows(2) {
                draft[pair[0]].needs.push(PlanRef::Key(keys[pair[1]].clone()));
            }
            for (from, to) in extra {
                if from < to {
                    draft[order[from]].needs.push(PlanRef::Key(keys[order[to]].clone()));
                }
            }
            prop_assert!(check_draft_plan(&draft, &DraftFacts::default()).is_empty());

            // The last task needs the first: every cycle now runs through this edge, from the last part to the first.
            draft[order[n - 1]].needs.push(PlanRef::Key(keys[order[0]].clone()));
            let problems = check_draft_plan(&draft, &DraftFacts::default());
            prop_assert!(!problems.is_empty());
            let mut graph: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
            for planned in &draft {
                graph.entry(planned.key.as_str()).or_default().extend(planned.references());
            }
            for problem in &problems {
                prop_assert_eq!(problem.code(), codes::DEPENDENCY_CYCLE);
                let path: Vec<String> =
                    serde_json::from_value(problem.details().unwrap()["path"].clone()).unwrap();
                prop_assert_eq!(path.first(), path.last());
                for step in path.windows(2) {
                    prop_assert!(graph[step[0].as_str()].contains(step[1].as_str()));
                }
                prop_assert!(path.windows(2).any(|step| part_of(&step[0]) != part_of(&step[1])));
            }
        }
    }
}
