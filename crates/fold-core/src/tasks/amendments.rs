use std::collections::{BTreeMap, BTreeSet};

use serde_json::json;

use super::delegation::{DelegatedOp, Delegation, is_payer, is_resource, is_spend};
use super::{PlanRef, PlannedTask, TaskKind};
use crate::{AreaName, FoldError, MilestoneId, TaskId, codes};

super::define_names!(
    /// What a milestone revision does. A plan creates new tasks; an amendment changes published work of the milestone through named operations; an adoption makes existing tasks the milestone's own and creates none.
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    pub enum CandidateKind {
        Plan = "plan",
        Amendment = "amendment",
        Adoption = "adoption",
    }
);

/// One changed fact of a revision. New tasks are named by their key in the command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Operation {
    /// The source gets the new tasks as linked children and so becomes a container: it completes by the container rule once they are done. Its dependents, receipt and cost owner stay, and no edge is rewired.
    Split {
        task: TaskId,
        into: Vec<String>,
    },
    /// `task` needs `after`. This is the only meaning of reordering work.
    Order {
        task: TaskId,
        after: TaskId,
    },
    AddPrerequisite {
        task: TaskId,
        needs: PlanRef,
    },
    /// A corrective task for a failure the goal recorded.
    Retry {
        failure: Failure,
        task: String,
    },
    Adopt {
        task: TaskId,
    },
}

impl Operation {
    /// The delegated permission the operation needs; an adoption is never delegated.
    pub fn delegated_op(&self) -> Option<DelegatedOp> {
        match self {
            Operation::Split { .. } => Some(DelegatedOp::Split),
            Operation::Order { .. } => Some(DelegatedOp::Order),
            Operation::AddPrerequisite { .. } => Some(DelegatedOp::AddPrerequisite),
            Operation::Retry { .. } => Some(DelegatedOp::Retry),
            Operation::Adopt { .. } => None,
        }
    }

    /// The command keys of the new tasks this operation names.
    pub fn new_keys(&self) -> Vec<&str> {
        match self {
            Operation::Split { into, .. } => into.iter().map(String::as_str).collect(),
            Operation::AddPrerequisite {
                needs: PlanRef::Key(key),
                ..
            }
            | Operation::Retry { task: key, .. } => vec![key.as_str()],
            _ => Vec::new(),
        }
    }
}

/// A failure a retry answers: the latest evidence of a criterion, or the newest flow test of a feature parent.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Failure {
    Criterion { key: String, evidence: u32 },
    Flow { feature: TaskId },
}

impl Failure {
    pub fn subject(&self) -> RetrySubject {
        match self {
            Failure::Criterion { key, .. } => RetrySubject::Criterion(key.clone()),
            Failure::Flow { feature } => RetrySubject::Flow(*feature),
        }
    }
}

/// What a retry limit counts against: each criterion, and each feature parent whose flow test failed.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum RetrySubject {
    Criterion(String),
    Flow(TaskId),
}

/// The state of an existing task an operation names, read in the transaction that checks the change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubjectFacts {
    pub task: TaskId,
    /// The milestone whose receipt names the task, if any.
    pub owner: Option<MilestoneId>,
    pub area: Option<AreaName>,
    pub kind: TaskKind,
    pub live_claim: bool,
    pub ever_had_workspace: bool,
    pub done: bool,
    pub archived: bool,
    pub human_review: bool,
    pub hold: bool,
    /// The task has plain checklist steps not yet ticked, which a split would leave with no owner.
    pub plain_unticked_steps: bool,
    pub needs: Vec<TaskId>,
    /// The nearest parent-linked ancestor that is a feature parent.
    pub parent_feature: Option<TaskId>,
}

impl SubjectFacts {
    fn unstarted(&self) -> bool {
        !self.live_claim && !self.ever_had_workspace && !self.done
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FailureFacts {
    /// The failure is the newest evidence of its criterion, or the newest flow test of its feature.
    pub latest: bool,
    pub passed: bool,
    /// The task whose result failed, when the evidence names one.
    pub work: Option<TaskId>,
}

/// What a revision declares it brings in beyond the project's work itself: the providers, payers, spending and external resources a person authorizes. A provider is also named by each new task whose model has the omp form `provider/id`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Exposure {
    pub providers: BTreeSet<String>,
    pub payers: BTreeSet<String>,
    pub spend_micro_usd: Option<u64>,
    pub external_resources: BTreeSet<String>,
}

impl Exposure {
    pub fn is_empty(&self) -> bool {
        self.providers.is_empty()
            && self.payers.is_empty()
            && self.spend_micro_usd.is_none()
            && self.external_resources.is_empty()
    }

    /// The declared exposure with the provider of each model the change names.
    pub fn with_models<'a>(&self, models: impl IntoIterator<Item = &'a String>) -> Self {
        let mut all = self.clone();
        all.providers.extend(
            models
                .into_iter()
                .filter_map(|model| crate::config::omp_provider(model))
                .map(str::to_owned),
        );
        all
    }

    /// The form of each name and amount, the same rules as the delegation terms.
    pub fn check(&self) -> Result<(), FoldError> {
        let refuse = |field: &'static str, hint: &'static str| {
            FoldError::new(codes::INVALID_REQUEST, format!("invalid {field}"))
                .with_details([("field", json!(field)), ("reason", json!("invalid"))])
                .with_hint(hint)
        };
        if !self.providers.iter().all(|p| crate::config::is_provider(p)) {
            return Err(refuse(
                "exposure.providers",
                "name each provider as omp does, such as openai-codex",
            ));
        }
        if !self.payers.iter().all(|p| is_payer(p)) {
            return Err(refuse(
                "exposure.payers",
                "name each payer by its fold account name, such as work",
            ));
        }
        if self.spend_micro_usd.is_some_and(|spend| !is_spend(spend)) {
            return Err(refuse(
                "exposure.spend_micro_usd",
                "declare 1 to 10^15 micro-dollars of spending, or leave it out",
            ));
        }
        if !self.external_resources.iter().all(|r| is_resource(r)) {
            return Err(refuse(
                "exposure.external_resources",
                "name each external resource with 1 to 128 bytes of text",
            ));
        }
        Ok(())
    }
}

/// Everything a revision is checked against, read in one transaction. `plan` and `areas_of_new` are parallel: the area each new task's labels put it in.
#[derive(Clone, Debug)]
pub struct ChangeFacts {
    pub kind: CandidateKind,
    /// `None` for a stand-alone plan, which belongs to no milestone.
    pub milestone: Option<MilestoneId>,
    pub expected_revision: u32,
    pub plan: Vec<PlannedTask>,
    pub models: BTreeMap<String, String>,
    pub areas_of_new: Vec<Option<AreaName>>,
    pub operations: Vec<Operation>,
    pub subjects: BTreeMap<TaskId, SubjectFacts>,
    pub criteria: Vec<String>,
    pub milestone_criteria: BTreeSet<String>,
    pub failures: BTreeMap<Failure, FailureFacts>,
    /// What the change declares it brings in; the providers of `models` count too.
    pub exposure: Exposure,
}

/// The delegated revisions and retries a goal version has used so far.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DelegationUsage {
    pub revisions: u32,
    pub retries: BTreeMap<RetrySubject, u32>,
    /// The spending the delegated revisions of the goal version declared together, in micro-dollars.
    pub spend_micro_usd: u64,
}

super::define_names!(
    /// Why a change falls outside a delegation, so a person decides it.
    #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
    pub enum EscalationReason {
        OperationNotPermitted = "operation_not_permitted",
        AdditionalPlan = "additional_plan",
        AreaNotPermitted = "area_not_permitted",
        KindNotPermitted = "kind_not_permitted",
        ModelNotPermitted = "model_not_permitted",
        MainApprovesNotPermitted = "main_approves_not_permitted",
        ReviewObligationMissing = "review_obligation_missing",
        TaskLimit = "task_limit",
        RevisionLimit = "revision_limit",
        RetryLimit = "retry_limit",
        CriterionOutsideMilestone = "criterion_outside_milestone",
        TargetOutsideMilestone = "target_outside_milestone",
        StandalonePlan = "standalone_plan",
        Unclassified = "unclassified",
        ParentNotPermitted = "parent_not_permitted",
        /// The change names a provider the terms do not list.
        ProviderNotPermitted = "provider_not_permitted",
        /// The change names a payer the terms do not list.
        PayerNotPermitted = "payer_not_permitted",
        /// The change's declared spending goes past the terms' ceiling, or the terms have none.
        SpendCeiling = "spend_ceiling",
        /// The change names an external resource the terms do not list.
        ExternalResourceNotPermitted = "external_resource_not_permitted",
        /// A person paused the goal, so main publishes none of its work under the delegation.
        GoalPaused = "goal_paused",
    }
);

impl EscalationReason {
    /// A boundary of who pays and what the work reaches outside the project, which a person who may authorize it decides.
    pub fn is_boundary(self) -> bool {
        matches!(
            self,
            Self::ProviderNotPermitted
                | Self::PayerNotPermitted
                | Self::SpendCeiling
                | Self::ExternalResourceNotPermitted
        )
    }
}

/// One reason a change escalates. `operation` is the 1-based position of the operation at fault and `task` the command key of the new task at fault; both are `None` for the change as a whole.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Escalation {
    pub reason: EscalationReason,
    pub operation: Option<usize>,
    pub task: Option<String>,
}

impl Escalation {
    fn whole(reason: EscalationReason) -> Self {
        Self {
            reason,
            operation: None,
            task: None,
        }
    }

    fn at(reason: EscalationReason, position: usize) -> Self {
        Self {
            reason,
            operation: Some(position),
            task: None,
        }
    }

    fn of(reason: EscalationReason, key: &str) -> Self {
        Self {
            reason,
            operation: None,
            task: Some(key.to_owned()),
        }
    }
}

/// The shape rules every route keeps, a person's included, in operation order. A live claim on a target refuses on every route, so no work is silently replaced; so does any other started, finished or closed target. An empty list means the change can be published or staged.
pub fn check_amendment(change: &ChangeFacts) -> Vec<FoldError> {
    let mut problems = Vec::new();
    let keys: BTreeMap<&str, &PlannedTask> = change
        .plan
        .iter()
        .map(|task| (task.key.as_str(), task))
        .collect();
    let mut named: BTreeMap<&str, usize> = BTreeMap::new();
    let mut split_sources = BTreeSet::new();
    for (index, operation) in change.operations.iter().enumerate() {
        let position = index + 1;
        let at = |error: FoldError| error.with_detail("operation", json!(position));
        let allowed = match change.kind {
            CandidateKind::Plan => false,
            CandidateKind::Amendment => !matches!(operation, Operation::Adopt { .. }),
            CandidateKind::Adoption => matches!(operation, Operation::Adopt { .. }),
        };
        if !allowed {
            problems.push(at(shape(
                "operation_not_for_kind",
                "use operations only in an amendment, and only adopt in an adoption; a plan has no operations",
            )));
            continue;
        }
        for key in operation.new_keys() {
            *named.entry(key).or_default() += 1;
            if !keys.contains_key(key) {
                problems.push(at(shape(
                    "unknown_key",
                    "name a task of this command by its key",
                )
                .with_detail("key", json!(key))));
            }
        }
        match operation {
            Operation::Split { task, into } => {
                if !split_sources.insert(*task) {
                    problems.push(at(shape(
                        "duplicate_split",
                        "split a task once and list all its new children in that operation",
                    )));
                    continue;
                }
                if into.is_empty() {
                    problems.push(at(shape(
                        "empty_split",
                        "name at least one new child in into",
                    )));
                }
                let Some(source) = owned_subject(change, *task, &mut problems, position) else {
                    continue;
                };
                if source.archived {
                    problems.push(at(closed(*task)));
                } else if !source.unstarted() {
                    problems.push(at(started(*task)));
                } else if source.plain_unticked_steps {
                    problems.push(at(shape(
                        "unticked_steps",
                        "tick or remove the task's plain checklist steps before splitting it",
                    )
                    .with_detail("task", json!(task.to_string()))));
                }
                for key in into {
                    let Some(index) = change.plan.iter().position(|t| &t.key == key) else {
                        continue;
                    };
                    if let Some(reason) = child_mismatch(change, index, source) {
                        problems.push(at(shape(
                            reason,
                            "give each child the source as parent, its area and kind, at least its review mark and hold, and all its needs",
                        )
                        .with_detail("key", json!(key))));
                    }
                }
            }
            Operation::Order { task, after } => {
                if task == after {
                    problems.push(at(shape("self_order", "order a task after another task")));
                    continue;
                }
                for id in [task, after] {
                    let Some(subject) = owned_subject(change, *id, &mut problems, position) else {
                        continue;
                    };
                    if subject.archived {
                        problems.push(at(closed(*id)));
                    } else if !subject.unstarted() {
                        problems.push(at(started(*id)));
                    }
                }
            }
            Operation::AddPrerequisite { task, needs } => {
                if let Some(subject) = owned_subject(change, *task, &mut problems, position) {
                    if subject.archived {
                        problems.push(at(closed(*task)));
                    } else if !subject.unstarted() {
                        problems.push(at(started(*task)));
                    }
                }
                if let PlanRef::Existing(needs) = needs {
                    if needs == task {
                        problems.push(at(shape(
                            "self_order",
                            "name a prerequisite other than the task itself",
                        )));
                    } else {
                        match change.subjects.get(needs) {
                            None => problems.push(at(not_found(*needs))),
                            Some(prerequisite) if prerequisite.archived => {
                                problems.push(at(closed(*needs)));
                            }
                            Some(_) => {}
                        }
                    }
                }
            }
            Operation::Retry { failure, task } => {
                problems.extend(check_retry(change, failure, task).into_iter().map(at));
            }
            Operation::Adopt { task } => match change.subjects.get(task) {
                None => problems.push(at(not_found(*task))),
                Some(subject) if subject.owner.is_some() => problems.push(at(FoldError::new(
                    codes::ADOPTION_CONFLICT,
                    format!("{task} already belongs to a milestone"),
                )
                .with_detail("task", json!(task.to_string())))),
                Some(subject) if subject.archived => problems.push(at(closed(*task))),
                Some(_) => {}
            },
        }
    }
    for (key, count) in &named {
        if *count > 1 {
            problems.push(
                shape(
                    "key_in_several_operations",
                    "name each new task in exactly one operation",
                )
                .with_detail("key", json!(key)),
            );
        }
    }
    if change.kind == CandidateKind::Amendment {
        for task in &change.plan {
            if !named.contains_key(task.key.as_str()) {
                problems.push(
                    shape(
                        "unclassified",
                        "name each new task in one operation, or send the change as a plan for a person to decide",
                    )
                    .with_detail("key", json!(task.key)),
                );
            }
        }
    }
    if change.kind == CandidateKind::Amendment && change.operations.is_empty() {
        problems.push(shape(
            "no_operations",
            "name at least one operation in an amendment",
        ));
    }
    let mut adopted = std::collections::BTreeSet::new();
    let twice = change
        .operations
        .iter()
        .any(|operation| matches!(operation, Operation::Adopt { task } if !adopted.insert(*task)));
    if change.kind == CandidateKind::Adoption
        && (!change.plan.is_empty() || change.operations.is_empty() || twice)
    {
        problems.push(shape(
            "adoption_shape",
            "adopt at least one existing task, each once, and create none",
        ));
    }
    problems
}

/// A failed criterion must be one of this milestone's, and its failure the latest; a failed flow test must be the newest of a feature parent of this milestone. The corrective task goes under the feature when there is one, and otherwise into the area of the failed work.
fn check_retry(change: &ChangeFacts, failure: &Failure, key: &str) -> Vec<FoldError> {
    let mut problems = Vec::new();
    let facts = change.failures.get(failure);
    if !facts.is_some_and(|f| f.latest && !f.passed) {
        problems.push(
            FoldError::new(
                codes::GOAL_EVIDENCE_STALE,
                "a retry answers only the latest failed result",
            )
            .with_hint("read the latest result with get_goal_progress and retry that failure"),
        );
        return problems;
    }
    let corrective = change.plan.iter().position(|task| task.key == key);
    let mut parent = None;
    let mut area = None;
    match failure {
        Failure::Criterion { key: criterion, .. } => {
            if !change.milestone_criteria.contains(criterion) {
                problems.push(shape(
                    "criterion_outside_milestone",
                    "retry a criterion this milestone serves",
                ));
            }
            if !change.criteria.contains(criterion) {
                problems.push(shape(
                    "criterion_not_served",
                    "list the failed criterion in criteria",
                ));
            }
            if let Some(work) = facts
                .and_then(|f| f.work)
                .and_then(|work| change.subjects.get(&work))
            {
                parent = work.parent_feature;
                area = Some(work.area.clone());
            }
        }
        Failure::Flow { feature } => {
            let mut sink = Vec::new();
            if owned_subject(change, *feature, &mut sink, 0).is_some() {
                parent = Some(*feature);
            }
            problems.extend(sink);
        }
    }
    if let Some(index) = corrective {
        let task = &change.plan[index];
        let fits = match (parent, area) {
            (Some(feature), _) => task.parent == Some(PlanRef::Existing(feature)),
            (None, Some(area)) => change.areas_of_new.get(index) == Some(&area),
            (None, None) => true,
        };
        if !fits {
            problems.push(
                shape(
                    "corrective_placement",
                    "put the corrective task under the failed feature, or in the area of the failed work",
                )
                .with_detail("key", json!(key)),
            );
        }
    }
    problems
}

/// The first rule a split child breaks, if any.
fn child_mismatch(
    change: &ChangeFacts,
    index: usize,
    source: &SubjectFacts,
) -> Option<&'static str> {
    let child = &change.plan[index];
    if child.parent != Some(PlanRef::Existing(source.task)) {
        return Some("child_parent");
    }
    if change.areas_of_new.get(index) != Some(&source.area) {
        return Some("child_area");
    }
    if child.kind != source.kind {
        return Some("child_kind");
    }
    if (source.human_review && child.human_review.is_none())
        || (source.hold && child.hold.is_none())
    {
        return Some("child_marks");
    }
    if !source
        .needs
        .iter()
        .all(|needed| child.needs.contains(&PlanRef::Existing(*needed)))
    {
        return Some("child_needs");
    }
    None
}

fn owned_subject<'a>(
    change: &'a ChangeFacts,
    task: TaskId,
    problems: &mut Vec<FoldError>,
    position: usize,
) -> Option<&'a SubjectFacts> {
    let Some(subject) = change.subjects.get(&task) else {
        problems.push(not_found(task).with_detail("operation", json!(position)));
        return None;
    };
    if change.milestone.is_none() || subject.owner != change.milestone {
        problems.push(
            shape(
                "target_outside_milestone",
                "change only tasks this milestone's receipts name; adopt other tasks first",
            )
            .with_detail("task", json!(task.to_string()))
            .with_detail("operation", json!(position)),
        );
        return None;
    }
    Some(subject)
}

/// The step depends on the actor, so `policy::amendment_hint` chooses it, as it does for `adoption_conflict`.
fn started(task: TaskId) -> FoldError {
    FoldError::new(
        codes::AMENDMENT_TARGET_STARTED,
        format!("{task} has started, so this change would replace live work"),
    )
    .with_detail("task", json!(task.to_string()))
}

fn closed(task: TaskId) -> FoldError {
    FoldError::new(codes::TASK_CLOSED, format!("{task} is archived"))
        .with_detail("task", json!(task.to_string()))
        .with_hint("leave the archived task out of the change")
}

fn not_found(task: TaskId) -> FoldError {
    FoldError::new(codes::TASK_NOT_FOUND, format!("{task} does not exist"))
        .with_detail("task", json!(task.to_string()))
        .with_hint("call get_milestone to see the milestone's tasks")
}

fn shape(reason: &'static str, hint: &'static str) -> FoldError {
    FoldError::new(
        codes::INVALID_REQUEST,
        "the change breaks an amendment rule",
    )
    .with_detail("reason", json!(reason))
    .with_hint(hint)
}

/// Each way the change goes beyond the granted terms, in the order of the command. An empty list means main may publish it under the delegation.
///
/// An adoption creates no task and changes no published work, so the standing grant covers it whatever operations, areas and limits the terms name; only the criteria it serves and what it declares bringing in are bounded, as for every change.
pub fn covered(d: &Delegation, change: &ChangeFacts, usage: &DelegationUsage) -> Vec<Escalation> {
    use EscalationReason as R;
    let mut out = Vec::new();
    let Some(milestone) = change.milestone else {
        return vec![Escalation::whole(R::StandalonePlan)];
    };
    if change.kind == CandidateKind::Adoption {
        if change.operations.is_empty() {
            out.push(Escalation::whole(R::OperationNotPermitted));
        }
        if outside_milestone(change) {
            out.push(Escalation::whole(R::CriterionOutsideMilestone));
        }
        out.extend(boundaries(d, change, usage));
        return out;
    }
    if change.kind == CandidateKind::Plan {
        if !d.permits(DelegatedOp::Publish) {
            out.push(Escalation::whole(R::OperationNotPermitted));
        }
        if change.expected_revision > 0 {
            out.push(Escalation::whole(R::AdditionalPlan));
        }
    }
    let mut retries: BTreeMap<RetrySubject, u32> = BTreeMap::new();
    let mut named = BTreeSet::new();
    let placed = placed_parents(change);
    for (index, operation) in change.operations.iter().enumerate() {
        let position = index + 1;
        named.extend(operation.new_keys());
        if !operation.delegated_op().is_some_and(|op| d.permits(op)) {
            out.push(Escalation::at(R::OperationNotPermitted, position));
        }
        match operation {
            Operation::AddPrerequisite {
                needs: PlanRef::Existing(needs),
                ..
            } if change
                .subjects
                .get(needs)
                .is_none_or(|s| s.owner != Some(milestone)) =>
            {
                out.push(Escalation::at(R::TargetOutsideMilestone, position));
            }
            Operation::Retry { failure, .. } => {
                let subject = failure.subject();
                let used = usage.retries.get(&subject).copied().unwrap_or(0);
                let mine = retries.entry(subject).or_default();
                *mine += 1;
                if used + *mine > d.limits.max_retries {
                    out.push(Escalation::at(R::RetryLimit, position));
                }
            }
            _ => {}
        }
    }
    for (index, task) in change.plan.iter().enumerate() {
        let key = task.key.as_str();
        let area = change.areas_of_new.get(index).cloned().flatten();
        if !area.as_ref().is_some_and(|a| d.areas.contains(a.as_str())) {
            out.push(Escalation::of(R::AreaNotPermitted, key));
        }
        if !d.kinds.contains(task.kind.as_str()) {
            out.push(Escalation::of(R::KindNotPermitted, key));
        }
        if change
            .models
            .get(key)
            .is_some_and(|m| !d.models.contains(m))
        {
            out.push(Escalation::of(R::ModelNotPermitted, key));
        }
        if task.main_approves && !d.allow_main_approves {
            out.push(Escalation::of(R::MainApprovesNotPermitted, key));
        }
        if area.is_some_and(|a| d.human_review_areas.contains(a.as_str()))
            && task.human_review.is_none()
        {
            out.push(Escalation::of(R::ReviewObligationMissing, key));
        }
        if change.kind == CandidateKind::Amendment && !named.contains(key) {
            out.push(Escalation::of(R::Unclassified, key));
        }
        if let Some(PlanRef::Existing(parent)) = &task.parent
            && placed.get(key) != Some(parent)
        {
            out.push(Escalation::of(R::ParentNotPermitted, key));
        }
    }
    if change.plan.len() > d.limits.max_tasks_per_revision as usize {
        out.push(Escalation::whole(R::TaskLimit));
    }
    if usage.revisions >= d.limits.max_revisions {
        out.push(Escalation::whole(R::RevisionLimit));
    }
    if outside_milestone(change) {
        out.push(Escalation::whole(R::CriterionOutsideMilestone));
    }
    out.extend(boundaries(d, change, usage));
    out
}

fn outside_milestone(change: &ChangeFacts) -> bool {
    change
        .criteria
        .iter()
        .any(|criterion| !change.milestone_criteria.contains(criterion))
}

/// The boundaries a delegation never stretches: a provider, payer or external resource the terms do not list, or spending past the ceiling. Model fallback never stands in for a provider the terms leave out, so each model's provider counts as named.
fn boundaries(d: &Delegation, change: &ChangeFacts, usage: &DelegationUsage) -> Vec<Escalation> {
    use EscalationReason as R;
    let exposure = change.exposure.with_models(change.models.values());
    let mut out = Vec::new();
    if !exposure.providers.is_subset(&d.providers) {
        out.push(Escalation::whole(R::ProviderNotPermitted));
    }
    if !exposure.payers.is_subset(&d.payers) {
        out.push(Escalation::whole(R::PayerNotPermitted));
    }
    if let Some(spend) = exposure.spend_micro_usd {
        let total = usage.spend_micro_usd.saturating_add(spend);
        if d.max_spend_micro_usd.is_none_or(|ceiling| total > ceiling) {
            out.push(Escalation::whole(R::SpendCeiling));
        }
    }
    if !exposure.external_resources.is_subset(&d.external_resources) {
        out.push(Escalation::whole(R::ExternalResourceNotPermitted));
    }
    out
}

/// The existing task each new task may go under without a person: the source of the split that names it, or the feature of the failure its retry answers. A linked child makes its parent wait for it, so any other existing parent would change published work that no operation names.
fn placed_parents(change: &ChangeFacts) -> BTreeMap<&str, TaskId> {
    let mut placed = BTreeMap::new();
    for operation in &change.operations {
        match operation {
            Operation::Split { task, into } => {
                for key in into {
                    placed.insert(key.as_str(), *task);
                }
            }
            Operation::Retry { failure, task } => {
                let feature = match failure {
                    Failure::Flow { feature } => Some(*feature),
                    Failure::Criterion { .. } => change
                        .failures
                        .get(failure)
                        .and_then(|facts| facts.work)
                        .and_then(|work| change.subjects.get(&work))
                        .and_then(|work| work.parent_feature),
                };
                if let Some(feature) = feature {
                    placed.insert(task.as_str(), feature);
                }
            }
            _ => {}
        }
    }
    placed
}

#[cfg(test)]
pub(crate) mod tests;
