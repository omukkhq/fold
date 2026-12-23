use std::collections::{BTreeMap, BTreeSet};

use fold_core::policy::{self, MainMode, PlanRoute, RouteInput, Starter};
use fold_core::tasks::PlannedTask;
use fold_core::tasks::amendments::{
    CandidateKind, ChangeFacts, DelegationUsage, Escalation, EscalationReason, Exposure, Failure,
    FailureFacts, Operation, SubjectFacts, covered,
};
use fold_core::tasks::delegation::{Delegation, DelegationStanding, standing};
use fold_core::{
    AreaName, DependencyOrigin, FoldError, LabelName, TaskId, TaskStatus, Timestamp, codes,
};
use fold_store::tasks::candidates::{self, MilestoneScope};
use fold_store::tasks::evidence::{self, EvidenceRow};
use fold_store::tasks::{self, flow_tests, goals};
use fold_store::{SqliteConnection, StoreError};
use serde_json::json;

use super::TaskError;

/// One milestone revision as its author wrote it.
pub(super) struct Change<'a> {
    pub kind: CandidateKind,
    pub scope: MilestoneScope,
    pub plan: &'a [PlannedTask],
    pub models: &'a BTreeMap<String, String>,
    pub operations: &'a [Operation],
    pub criteria: &'a [String],
    pub exposure: &'a Exposure,
}

fn area_of(labels: &[LabelName], areas: &[(AreaName, LabelName)]) -> Option<AreaName> {
    areas
        .iter()
        .find(|(_, label)| labels.contains(label))
        .map(|(name, _)| name.clone())
}

/// Reads every fact the amendment rules and the delegation check need, on the connection of the caller's transaction, so the route and the write see one state.
pub(super) async fn facts(
    conn: &mut SqliteConnection,
    change: &Change<'_>,
    areas: &[(AreaName, LabelName)],
) -> Result<ChangeFacts, TaskError> {
    let scope = change.scope;
    let version = goals::get(conn, scope.goal, Some(scope.goal_version))
        .await?
        .ok_or(StoreError::Corrupt("goal_versions.version"))?;
    let key = version
        .milestone_ids
        .iter()
        .find(|(_, id)| **id == scope.milestone)
        .map(|(key, _)| key.as_str());
    let milestone_criteria: BTreeSet<String> = version
        .draft
        .milestones
        .iter()
        .filter(|milestone| Some(milestone.key.as_str()) == key)
        .flat_map(|milestone| milestone.criteria.iter().cloned())
        .collect();
    if let Some(unknown) = change.criteria.iter().find(|criterion| {
        !version
            .draft
            .criteria
            .iter()
            .any(|known| &known.key == *criterion)
    }) {
        return Err(FoldError::new(
            codes::INVALID_REQUEST,
            "a served criterion is not a criterion of the goal version",
        )
        .with_details([
            ("reason", json!("unknown_criterion")),
            ("criterion", json!(unknown)),
        ])
        .with_hint("name criteria of the goal version; call get_goal to see them")
        .into());
    }
    let mut failures = BTreeMap::new();
    let mut named: BTreeSet<TaskId> = BTreeSet::new();
    let mut history: Option<Vec<EvidenceRow>> = None;
    for operation in change.operations {
        match operation {
            Operation::Split { task, .. } | Operation::Adopt { task } => {
                named.insert(*task);
            }
            Operation::Order { task, after } => {
                named.extend([*task, *after]);
            }
            Operation::AddPrerequisite { task, needs } => {
                named.insert(*task);
                if let fold_core::tasks::PlanRef::Existing(needs) = needs {
                    named.insert(*needs);
                }
            }
            Operation::Retry { failure, .. } => {
                let facts = match failure {
                    Failure::Criterion { key, evidence } => {
                        if history.is_none() {
                            history = Some(
                                evidence::history(conn, scope.goal, scope.goal_version).await?,
                            );
                        }
                        let rows = history.as_deref().unwrap_or_default();
                        rows.iter()
                            .find(|row| &row.key == key && row.number == *evidence)
                            .map(|row| FailureFacts {
                                latest: !rows
                                    .iter()
                                    .any(|other| &other.key == key && other.number > row.number),
                                passed: row.passed,
                                work: row.task,
                            })
                    }
                    Failure::Flow { feature } => flow_tests::list(conn, *feature, None)
                        .await?
                        .first()
                        .map(|newest| FailureFacts {
                            latest: true,
                            passed: newest.passed,
                            work: Some(*feature),
                        }),
                };
                if let Some(facts) = facts {
                    named.extend(facts.work);
                    failures.insert(failure.clone(), facts);
                }
            }
        }
    }
    let edges = if named.is_empty() {
        Vec::new()
    } else {
        tasks::edges_conn(conn).await?
    };
    let mut subjects = BTreeMap::new();
    for task in named {
        let Some(row) = tasks::fetch(conn, task).await? else {
            continue;
        };
        let Some(stored) = candidates::subject(conn, task).await? else {
            continue;
        };
        let labels: Vec<LabelName> = tasks::labels_for_conn(conn, task)
            .await?
            .into_iter()
            .map(|label| label.name)
            .collect();
        subjects.insert(
            task,
            SubjectFacts {
                task,
                owner: stored.owner,
                area: area_of(&labels, areas),
                kind: row.kind,
                live_claim: stored.live_claim,
                ever_had_workspace: stored.ever_had_workspace,
                done: row.status == TaskStatus::Done,
                archived: row.archived_at.is_some(),
                human_review: row.human_review.is_some(),
                hold: row.hold.is_some(),
                plain_unticked_steps: stored.plain_unticked_steps,
                needs: edges
                    .iter()
                    .filter(|edge| edge.task == task && edge.origin == DependencyOrigin::Direct)
                    .map(|edge| edge.needs)
                    .collect(),
                parent_feature: stored.parent_feature,
            },
        );
    }
    Ok(ChangeFacts {
        kind: change.kind,
        milestone: Some(scope.milestone),
        expected_revision: scope.expected_plan_revision,
        plan: change.plan.to_vec(),
        models: change.models.clone(),
        areas_of_new: change
            .plan
            .iter()
            .map(|task| area_of(&task.labels, areas))
            .collect(),
        operations: change.operations.to_vec(),
        subjects,
        criteria: change.criteria.to_vec(),
        milestone_criteria,
        failures,
        exposure: change.exposure.clone(),
    })
}

/// The delegation of the goal version a revision names, as it stands at `now`, with what earlier delegated revisions used of it.
pub(super) struct Terms {
    pub active: Option<u32>,
    pub standing: DelegationStanding,
    pub terms: Option<Delegation>,
    pub digest: Option<String>,
    pub usage: DelegationUsage,
    /// A person paused the goal, so its delegation publishes nothing.
    pub paused: bool,
}

impl Terms {
    /// Each way the change goes beyond a granted delegation, and `goal_paused` for a change it covers while a person paused the goal; empty when the version has no granted delegation, since then there are no terms to go beyond.
    pub(super) fn escalations(&self, facts: &ChangeFacts) -> Vec<Escalation> {
        match (&self.terms, self.standing) {
            (Some(terms), DelegationStanding::Granted) => {
                let escalations = covered(terms, facts, &self.usage);
                if escalations.is_empty() && self.paused {
                    return vec![Escalation {
                        reason: EscalationReason::GoalPaused,
                        operation: None,
                        task: None,
                    }];
                }
                escalations
            }
            _ => Vec::new(),
        }
    }
}

pub(super) async fn terms(
    conn: &mut SqliteConnection,
    scope: MilestoneScope,
    now: Timestamp,
) -> Result<Terms, TaskError> {
    let active = goals::active_version(conn, scope.goal).await?;
    let record = goals::delegation(conn, scope.goal, scope.goal_version).await?;
    let (revisions, retries) =
        candidates::delegation_usage(conn, scope.goal, scope.goal_version).await?;
    let spend = candidates::delegated_spend(conn, scope.goal, scope.goal_version).await?;
    let standing = standing(
        record.is_some(),
        record.as_ref().is_some_and(|r| r.grant.is_some()),
        record.as_ref().is_some_and(|r| r.revocation.is_some()),
        record.as_ref().and_then(|r| r.terms.expires_at),
        scope.goal_version,
        active,
        now,
    );
    let (terms, digest) = match record {
        Some(record) => (Some(record.terms), Some(record.digest)),
        None => (None, None),
    };
    let paused = fold_store::tasks::goal_controls::latest(conn, scope.goal)
        .await?
        .is_some_and(|row| row.action == fold_core::tasks::goal_control::ControlAction::Pause);
    Ok(Terms {
        paused,
        active,
        standing,
        terms,
        digest,
        usage: DelegationUsage {
            revisions,
            retries: retries.into_iter().collect(),
            spend_micro_usd: spend,
        },
    })
}

/// How a revision reaches the board, and each way it goes beyond a granted delegation.
pub(super) struct Routing {
    pub route: PlanRoute,
    pub escalations: Vec<Escalation>,
}

pub(super) fn route(
    starter: &Starter,
    mode: MainMode,
    scope: MilestoneScope,
    facts: &ChangeFacts,
    terms: &Terms,
    terminal_words: bool,
) -> Result<Routing, FoldError> {
    let route = policy::plan_route(&RouteInput {
        starter,
        mode,
        requested_version: scope.goal_version,
        active_version: terms.active,
        // The scope check refuses an achieved version before any revision is routed.
        achieved: false,
        standing: terms.standing,
        terms: terms.terms.as_ref(),
        change: facts,
        usage: &terms.usage,
        terminal_words,
        goal_paused: terms.paused,
    })?;
    let escalations = match &route {
        PlanRoute::Human { escalations } => escalations.clone(),
        PlanRoute::Delegated => Vec::new(),
        PlanRoute::Terminal => terms.escalations(facts),
    };
    Ok(Routing { route, escalations })
}

/// The reason a delegated decision records: why the revision fits the granted terms.
pub(super) fn fit_reason(change: &Change<'_>) -> String {
    let scope = change.scope;
    let what = match change.kind {
        CandidateKind::Plan => format!("the first plan of {}", scope.milestone),
        CandidateKind::Adoption => format!("an adoption into {}", scope.milestone),
        CandidateKind::Amendment => {
            let mut names: Vec<&str> = Vec::new();
            for op in change.operations.iter().filter_map(Operation::delegated_op) {
                if !names.contains(&op.as_str()) {
                    names.push(op.as_str());
                }
            }
            format!("an amendment of {} ({})", scope.milestone, names.join(", "))
        }
    };
    format!(
        "The delegation of {} v{} covers {what}.",
        scope.goal, scope.goal_version
    )
}
