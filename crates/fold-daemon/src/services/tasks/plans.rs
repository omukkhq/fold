use std::collections::{BTreeMap, BTreeSet};

use fold_core::events::types;
use fold_core::policy::Starter;
use fold_core::reviews::{HumanReviewMark, human_review_reason};
use fold_core::tasks::areas::in_main_area;
use fold_core::tasks::{PlanRef, PlannedTask, check_task_plan, replace_plan_keys};
use fold_core::{
    Actor, ChecklistName, DependencyOrigin, FoldError, HoldMark, HoldReason, HumanName, NewEvent,
    StepText, TaskDescription, TaskId, TaskKind, Timestamp, codes, policy,
};
use fold_store::{Store, StoreError, WriteTx, projects, tasks};
use serde_json::json;

use super::{
    CreateTask, CreatedAs, ItemContent, NewChecklistItem, ReviewAll, TaskError, TaskService,
    TaskView, add_edge_in_tx, areas_of, checklists, insert_in_tx, mark_main_task, mark_new_task,
    recompute, task_not_found,
};
use crate::services::agents::starter_of;
use crate::services::events::EventBuffer;

impl TaskService {
    /// Creates a plan's tasks, edges, parent links, review marks, holds and plain checklist items in one transaction, so a planned hold is on before any lead can start the task. A task that names the same prerequisite twice gets one edge. Notices are published only after all task statuses have been calculated. `registry` names the humans eligible for a named review mark. `models` maps the key of a planned task to the model that task stores for its task worker, each a name the caller checked with `check_model`.
    pub async fn create_task_plan(
        &self,
        actor: &Actor,
        plan: Vec<PlannedTask>,
        models: &BTreeMap<String, String>,
        registry: Option<&Store>,
    ) -> Result<Vec<(String, TaskView)>, TaskError> {
        check_task_plan(&plan)?;
        if let Some((_, refusal)) = unknown_reviewers(&plan, registry).await?.into_iter().next() {
            return Err(refusal.into());
        }
        let review_all = self.human_review_all().await;
        let now = self.clock.now();
        let mut buffer = EventBuffer::new();
        let created = self
            .store
            .write(async |tx| {
                self.require_direct_authority(tx, actor).await?;
                let starter = starter_of(tx, actor).await?;
                let created = insert_plan_in_tx(
                    tx,
                    &mut buffer,
                    actor,
                    PlanGate::Publisher(&starter),
                    &plan,
                    review_all,
                    now,
                )
                .await?;
                set_plan_models(tx, &created, models, now).await?;
                Ok::<_, TaskError>(created)
            })
            .await?;
        self.bus.publish(buffer);
        let mut views = Vec::with_capacity(created.len());
        for (key, id) in created {
            views.push((key, self.get(id).await?));
        }
        Ok(views)
    }
}

/// Stores on each created task of a plan the model `models` gives for its key, each a name the caller checked with `check_model`.
pub(crate) async fn set_plan_models(
    tx: &mut WriteTx,
    created: &[(String, TaskId)],
    models: &BTreeMap<String, String>,
    now: Timestamp,
) -> Result<(), StoreError> {
    for (key, id) in created {
        if let Some(model) = models.get(key) {
            tasks::set_model(tx, *id, Some(model), now).await?;
        }
    }
    Ok(())
}

/// The `unknown_human` refusal of each task, by its position from 1, whose review mark names a human the registry does not know. Without a registry no human is known.
pub(crate) async fn unknown_reviewers(
    plan: &[PlannedTask],
    registry: Option<&Store>,
) -> Result<Vec<(usize, FoldError)>, TaskError> {
    let mut refusals = Vec::new();
    for (index, task) in plan.iter().enumerate() {
        if let Some(review) = &task.human_review
            && let Some(name) = &review.reviewer
        {
            let known = match registry {
                Some(registry) => projects::find_human(registry.read(), name).await?.is_some(),
                None => false,
            };
            if !known {
                refusals.push((index + 1, FoldError::new(codes::UNKNOWN_HUMAN, format!("{name} is not a known human"))
                    .with_details([("reviewer", json!(name.as_str()))])
                    .with_hint("use a registered human as reviewer or omit reviewer, then call create_task_plan again")));
            }
        }
    }
    Ok(refusals)
}

/// Who admitted a plan's tasks before they are inserted.
#[derive(Clone, Copy)]
pub(crate) enum PlanGate<'a> {
    /// A published plan: each task's area, kind and hold is checked against the publisher.
    Publisher(&'a Starter),
    /// An approved request draft: the author of the version passed the kind gate when it wrote the cards, and the requester's approval accepts them as written.
    ApprovedDraft,
}

/// Inserts a plan's tasks, checklist items, review marks, holds, parent links and edges inside the caller's transaction, then recomputes the new tasks and their parents. A task's marks go on in this order, each only when the task has none yet: the plan's own `human_review`, the mark of the project setting `human_review_all` (`review_all`, read by the caller before its transaction), then fold's mark of Main. The setting wins over `main_approves`: while it is on, a task of Main that the plan gives `main_approves` gets the setting's mark, so a human approves its proposal. A `#<key>` of another task of the plan in a description or a checklist step becomes that task's `#T-n`, so a plan can name its own tasks before they have ids. An existing task that a need or parent names must exist, else `task_not_found`; every edge goes through the DAG rules of `add_dependency`.
pub(crate) async fn insert_plan_in_tx(
    tx: &mut WriteTx,
    buffer: &mut EventBuffer,
    actor: &Actor,
    gate: PlanGate<'_>,
    plan: &[PlannedTask],
    review_all: ReviewAll,
    now: Timestamp,
) -> Result<Vec<(String, TaskId)>, TaskError> {
    for task in plan {
        let areas = areas_of(tx, &task.labels).await?;
        if let PlanGate::Publisher(starter) = gate {
            policy::can_publish_task_plan(starter, &areas).map_err(FoldError::from)?;
        }
        for reference in task.needs.iter().chain(task.parent.iter()) {
            if let PlanRef::Existing(id) = reference
                && tasks::fetch(tx.conn(), *id).await?.is_none()
            {
                return Err(task_not_found(*id));
            }
        }
        if let Some(PlanRef::Existing(parent)) = &task.parent {
            let labels = tasks::labels_for_conn(tx.conn(), *parent).await?;
            let names: Vec<_> = labels.into_iter().map(|label| label.name).collect();
            let areas = areas_of(tx, &names).await?;
            if let PlanGate::Publisher(starter) = gate {
                policy::can_publish_task_plan(starter, &areas).map_err(FoldError::from)?;
            }
        }
    }
    let mut by_key = BTreeMap::new();
    let mut created = Vec::with_capacity(plan.len());
    for task in plan {
        let input = CreateTask {
            title: task.title.clone(),
            description: task.description.clone(),
            labels: task.labels.clone(),
        };
        if task.kind != TaskKind::Proposal {
            let areas = areas_of(tx, &task.labels).await?;
            if let PlanGate::Publisher(starter) = gate {
                policy::can_choose_no_proposal(starter, &areas).map_err(FoldError::from)?;
            }
        }
        if task.feature
            && let PlanGate::Publisher(starter) = gate
        {
            let areas = areas_of(tx, &task.labels).await?;
            policy::can_change_feature_mark(starter, true, &areas).map_err(FoldError::from)?;
        }
        let planned_as = CreatedAs {
            kind: task.kind,
            feature: task.feature,
        };
        let id = insert_in_tx(tx, buffer, actor, &input, planned_as, now).await?;
        tasks::set_expected_paths(tx, id, &task.expected_paths).await?;
        by_key.insert(task.key.as_str(), id);
        created.push((task.key.clone(), id));
        if let Some(review) = &task.human_review {
            let reason = human_review_reason(&review.reason)?;
            policy::can_set_human_review(actor, None, review.reviewer.as_ref(), &reason)
                .map_err(FoldError::from)?;
            let mark = HumanReviewMark {
                reviewer: review.reviewer.clone(),
                reason,
                set_by: actor.event_actor(),
            };
            tasks::set_human_review(tx, id, &mark, now).await?;
            let event = NewEvent::new(types::TASK_HUMAN_REVIEW_SET, actor.event_actor())?
                        .task(id).data(json!({"reviewer": mark.reviewer.as_ref().map(HumanName::as_str), "reason": mark.reason, "set_by": mark.set_by.as_str()}))?;
            buffer.append(tx, &event, now).await?;
        }
        mark_new_task(tx, buffer, id, task.kind, review_all, now).await?;
        let main_marks = in_main_area(&task.labels) && !task.main_approves;
        mark_main_task(tx, buffer, id, main_marks, now).await?;
        if let Some(reason) = &task.hold {
            let reason = HoldReason::parse(reason).map_err(FoldError::from)?;
            let areas = areas_of(tx, &task.labels).await?;
            if let PlanGate::Publisher(starter) = gate {
                policy::can_set_hold(starter, &areas).map_err(FoldError::from)?;
            }
            let mark = HoldMark {
                reason,
                set_by: actor.event_actor(),
                set_at: now,
            };
            tasks::set_hold(tx, id, &mark, now).await?;
            let event = NewEvent::new(types::TASK_HOLD_SET, actor.event_actor())?
                .task(id)
                .data(json!({"reason": mark.reason.as_str()}))?;
            buffer.append(tx, &event, now).await?;
        }
    }
    for (task, (_, id)) in plan.iter().zip(&created) {
        if let Some(description) = replace_plan_keys(task.description.as_str(), &by_key) {
            let description = TaskDescription::new(description);
            tasks::update_text(tx, *id, &task.title, &description, now).await?;
        }
        for planned in &task.checklist {
            let text = replace_plan_keys(&planned.text, &by_key);
            let text = text.as_deref().unwrap_or(&planned.text);
            let item = NewChecklistItem {
                content: ItemContent::Step(StepText::parse(text).map_err(FoldError::from)?),
                checklist: planned
                    .checklist
                    .as_deref()
                    .map(ChecklistName::parse)
                    .transpose()
                    .map_err(FoldError::from)?,
            };
            checklists::add_item_in_tx(tx, buffer, actor, *id, &item, now).await?;
        }
    }
    #[cfg(feature = "failpoints")]
    fail::fail_point!("create_task_plan_in_transaction", |_| Err(
        crate::services::fired("create_task_plan_in_transaction").into()
    ));
    let mut seeds: Vec<TaskId> = created.iter().map(|(_, id)| *id).collect();
    for (task, (_, id)) in plan.iter().zip(&created) {
        if let Some(parent) = &task.parent {
            let parent = resolve(parent, &by_key)?;
            let item = NewChecklistItem {
                content: ItemContent::Linked(*id),
                checklist: Some(ChecklistName::subtasks()),
            };
            checklists::add_item_in_tx(tx, buffer, actor, parent, &item, now).await?;
            seeds.push(parent);
        }
        let mut seen = BTreeSet::new();
        for needs in &task.needs {
            let needs = resolve(needs, &by_key)?;
            if seen.insert(needs) {
                add_edge_in_tx(tx, buffer, *id, needs, DependencyOrigin::Direct, actor, now)
                    .await?;
            }
        }
    }
    buffer.extend(recompute(tx, &seeds, now).await?.events);
    Ok(created)
}

fn resolve(reference: &PlanRef, by_key: &BTreeMap<&str, TaskId>) -> Result<TaskId, TaskError> {
    match reference {
        PlanRef::Existing(id) => Ok(*id),
        PlanRef::Key(key) => by_key
            .get(key.as_str())
            .copied()
            .ok_or(StoreError::Corrupt("task_plan.key").into()),
    }
}
