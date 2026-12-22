use std::collections::{BTreeMap, BTreeSet};

use fold_core::policy::{self, Starter};
use fold_core::tasks::areas::areas_among;
use fold_core::tasks::{
    DraftFacts, MAX_DRAFT_TASKS, PlannedTask, check_draft_plan, check_task_plan,
};
use fold_core::{Actor, AreaName, FoldError, LabelName, TaskId, TaskStatus, codes};
use fold_store::tasks::plans::{self as store, NewPlanAuthor, PlanRow, PlanState, Publication};
use fold_store::{SqliteConnection, Store, StoreError, WriteTx, agents, tasks};
use serde_json::{Value, json};

use super::plans::{PlanGate, insert_plan_in_tx, set_plan_models, unknown_reviewers};
use super::{TaskError, TaskService, area_labels};
use crate::services::agents::{starter_in, starter_of};
use crate::services::events::EventBuffer;

/// The longest plan name: a name is one line that people and agents type.
pub const MAX_PLAN_NAME_CHARS: usize = 80;

/// The result of one part added to a draft.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DraftPart {
    /// True when this part created the draft.
    pub created: bool,
    pub added: usize,
    /// The tasks the draft holds after the part.
    pub total: usize,
}

/// What a plan holds: the planned tasks of a draft with the model of each task that names one by its key, or the tasks a published plan created by key.
#[derive(Debug, Clone)]
pub enum PlanContent {
    Draft {
        tasks: Vec<PlannedTask>,
        models: BTreeMap<String, String>,
    },
    Published(Vec<(String, TaskId)>),
}

#[derive(Debug, Clone)]
pub struct PlanDetail {
    pub plan: PlanRow,
    pub content: PlanContent,
}

/// A plan in a list, with the number of its tasks.
#[derive(Debug, Clone)]
pub struct PlanSummary {
    pub plan: PlanRow,
    pub tasks: usize,
}

/// How a draft is published: a dry run checks it and creates nothing.
#[derive(Debug, Clone, Copy)]
pub enum PublishMode<'a> {
    DryRun,
    Publish { summary: &'a str, approval: &'a str },
}

#[derive(Debug)]
pub enum Published {
    /// Every problem the draft has; an empty list means a publication would create every task.
    DryRun {
        tasks: usize,
        problems: Vec<FoldError>,
    },
    Created(Vec<(String, TaskId, TaskStatus)>),
}

/// Why the publishing transaction ends without a commit: a refusal, or the result of a dry run, which never keeps its writes.
enum Stop {
    Task(TaskError),
    DryRun(Vec<FoldError>),
}

impl From<StoreError> for Stop {
    fn from(error: StoreError) -> Self {
        Self::Task(error.into())
    }
}

impl From<FoldError> for Stop {
    fn from(error: FoldError) -> Self {
        Self::Task(error.into())
    }
}

impl From<TaskError> for Stop {
    fn from(error: TaskError) -> Self {
        Self::Task(error)
    }
}

impl TaskService {
    /// Adds a part to the draft `name`, which the first part creates. The tasks go into the draft and stay out of the graph until `publish_task_plan`. A part holds 1 to 100 tasks with the fields `create_task_plan` checks; its needs and parent may name keys of other parts, which the whole-draft check resolves at publication. Each task passes the publish gate of its areas, as in `create_task_plan`. `models` maps the key of a task of the part to the model publication stores on it, each a name the caller checked with `check_model`.
    pub async fn add_to_draft(
        &self,
        actor: &Actor,
        name: &str,
        part: &[PlannedTask],
        models: &BTreeMap<String, String>,
    ) -> Result<DraftPart, TaskError> {
        check_plan_name(name)?;
        check_part(part)?;
        let now = self.clock.now();
        self.store
            .write(async |tx| {
                let starter = starter_of(tx, actor).await?;
                let areas = area_labels(tx.conn()).await?;
                for task in part {
                    publisher_gate(&starter, &task.labels, &areas)?;
                }
                let (plan, created, keys) = match store::find_plan(tx.conn(), name).await? {
                    Some(row) => {
                        let draft = visible_draft(tx.conn(), &starter, &areas, &row).await?;
                        super::candidates::require_unfrozen(tx, name).await?;
                        let keys: BTreeSet<String> =
                            draft.into_iter().map(|task| task.key).collect();
                        (row.id, false, keys)
                    }
                    None => {
                        let author = author_of(tx, actor).await?;
                        let author = match &author {
                            Author::Agent(id) => NewPlanAuthor::Agent(*id),
                            Author::Human(name) => NewPlanAuthor::Human(name),
                        };
                        let id = store::insert_draft(tx, name, author, None, now).await?;
                        (id, true, BTreeSet::new())
                    }
                };
                for (index, task) in part.iter().enumerate() {
                    if keys.contains(&task.key) {
                        return Err(FoldError::new(
                            codes::INVALID_REQUEST,
                            "a task of the draft has this key",
                        )
                        .with_details([
                            ("reason", json!("duplicate_key")),
                            ("key", json!(task.key)),
                            ("position", json!(index + 1)),
                        ])
                        .with_hint("give each task of the draft its own key; get_task_plan lists the keys of the draft")
                        .into());
                    }
                }
                let total = keys.len() + part.len();
                if total > MAX_DRAFT_TASKS {
                    return Err(FoldError::new(
                        codes::INVALID_REQUEST,
                        "the draft would hold too many tasks",
                    )
                    .with_details([
                        ("reason", json!("task_count")),
                        ("total", json!(total)),
                        ("max", json!(MAX_DRAFT_TASKS)),
                    ])
                    .with_hint("a draft holds at most 1000 tasks; publish this draft and put the rest into another one")
                    .into());
                }
                store::add_draft_tasks(tx, plan, part, models, now).await?;
                Ok(DraftPart {
                    created,
                    added: part.len(),
                    total,
                })
            })
            .await
    }

    /// Reads one plan by name. A draft is visible only to an actor that may publish each of its tasks; any other actor gets `not_found`, as for a name no plan has.
    pub async fn task_plan(&self, actor: &Actor, name: &str) -> Result<PlanDetail, TaskError> {
        let mut conn = self
            .store
            .read()
            .acquire()
            .await
            .map_err(StoreError::from)?;
        let starter = starter_in(&mut conn, actor).await?;
        let areas = area_labels(&mut conn).await?;
        let plan = store::find_plan(&mut *conn, name)
            .await?
            .ok_or_else(|| plan_missing(name))?;
        let content = match plan.state {
            PlanState::Drafting => PlanContent::Draft {
                tasks: visible_draft(&mut conn, &starter, &areas, &plan).await?,
                models: store::draft_models(&mut conn, plan.id).await?,
            },
            PlanState::Published => {
                PlanContent::Published(store::plan_tasks(&mut *conn, plan.id).await?)
            }
        };
        Ok(PlanDetail { plan, content })
    }

    /// Every plan the actor can see, oldest first: each published plan, and each draft whose tasks the actor may publish.
    pub async fn task_plans(&self, actor: &Actor) -> Result<Vec<PlanSummary>, TaskError> {
        let mut conn = self
            .store
            .read()
            .acquire()
            .await
            .map_err(StoreError::from)?;
        let starter = starter_in(&mut conn, actor).await?;
        let areas = area_labels(&mut conn).await?;
        let mut summaries = Vec::new();
        for plan in store::list_plans(&mut *conn).await? {
            let tasks = match plan.state {
                PlanState::Published => store::plan_tasks(&mut *conn, plan.id).await?.len(),
                PlanState::Drafting => {
                    let draft = store::draft_tasks(&mut conn, plan.id).await?;
                    if !may_see(&starter, &areas, &draft) {
                        continue;
                    }
                    draft.len()
                }
            };
            summaries.push(PlanSummary { plan, tasks });
        }
        Ok(summaries)
    }

    /// The published plans with the tasks each created, oldest first. A draft is no record and stays out.
    pub async fn plan_records(&self) -> Result<Vec<(PlanRow, Vec<(String, TaskId)>)>, TaskError> {
        let mut conn = self
            .store
            .read()
            .acquire()
            .await
            .map_err(StoreError::from)?;
        let mut records = Vec::new();
        for plan in store::list_plans(&mut *conn).await? {
            if plan.state == PlanState::Published {
                let created = store::plan_tasks(&mut *conn, plan.id).await?;
                records.push((plan, created));
            }
        }
        Ok(records)
    }

    /// The published plan that created `task`, with the tasks it created; `None` for a task no plan created.
    pub async fn plan_of_task(
        &self,
        task: TaskId,
    ) -> Result<Option<(PlanRow, Vec<(String, TaskId)>)>, TaskError> {
        let mut conn = self
            .store
            .read()
            .acquire()
            .await
            .map_err(StoreError::from)?;
        if tasks::fetch(&mut conn, task).await?.is_none() {
            return Err(super::task_not_found(task));
        }
        let Some(plan) = store::plan_of_task(&mut *conn, task).await? else {
            return Ok(None);
        };
        let created = store::plan_tasks(&mut *conn, plan.id).await?;
        Ok(Some((plan, created)))
    }

    /// Deletes a draft with its tasks, which frees its name. Only an actor that sees the draft discards it; a published plan stays.
    pub async fn discard_draft(&self, actor: &Actor, name: &str) -> Result<usize, TaskError> {
        self.store
            .write(async |tx| {
                let starter = starter_of(tx, actor).await?;
                let areas = area_labels(tx.conn()).await?;
                let plan = store::find_plan(tx.conn(), name)
                    .await?
                    .ok_or_else(|| plan_missing(name))?;
                let draft = visible_draft(tx.conn(), &starter, &areas, &plan).await?;
                super::candidates::require_unfrozen(tx, name).await?;
                store::discard_draft(tx, plan.id).await?;
                Ok(draft.len())
            })
            .await
    }

    /// Publishes the draft `name` in one transaction: the whole-draft check of `check_draft_plan` and the reviewer check, then the insertion of `create_task_plan` with the same publish gate and the models of the draft's tasks, then the plan record with the summary and the approval, linked to each created task. Any problem creates nothing and keeps the draft. A dry run runs the same steps and rolls them back, so it reports every problem of the check, or the first refusal of the insertion when the check passes. Notices go out only after the commit.
    pub async fn publish_task_plan(
        &self,
        actor: &Actor,
        name: &str,
        mode: PublishMode<'_>,
        registry: Option<&Store>,
    ) -> Result<Published, TaskError> {
        let review_all = self.human_review_all().await;
        let now = self.clock.now();
        let mut buffer = EventBuffer::new();
        let mut count = 0;
        let outcome = self
            .store
            .write(async |tx| -> Result<Vec<(String, TaskId)>, Stop> {
                if let PublishMode::Publish { summary, approval } = mode {
                    self.require_direct_authority(tx, actor).await?;
                    check_text(summary, "summary")?;
                    check_text(approval, "approval")?;
                }
                let starter = starter_of(tx, actor).await?;
                let areas = area_labels(tx.conn()).await?;
                let plan = store::find_plan(tx.conn(), name)
                    .await?
                    .ok_or_else(|| plan_missing(name))?;
                let draft = visible_draft(tx.conn(), &starter, &areas, &plan).await?;
                if matches!(mode, PublishMode::Publish { .. }) {
                    super::candidates::require_unfrozen(tx, name).await?;
                }
                count = draft.len();
                let facts = draft_facts(tx.conn(), &draft, areas).await?;
                let mut problems = check_draft_plan(&draft, &facts);
                for (position, problem) in unknown_reviewers(&draft, registry).await? {
                    problems.push(problem.with_detail("position", json!(position)));
                }
                let dry_run = matches!(mode, PublishMode::DryRun);
                if !problems.is_empty() {
                    return Err(if dry_run {
                        Stop::DryRun(problems)
                    } else {
                        draft_refused(name, &problems).into()
                    });
                }
                let gate = PlanGate::Publisher(&starter);
                let created =
                    match insert_plan_in_tx(tx, &mut buffer, actor, gate, &draft, review_all, now)
                        .await
                    {
                        Ok(created) => created,
                        Err(TaskError::Fold(error)) if dry_run => {
                            return Err(Stop::DryRun(vec![error]));
                        }
                        Err(error) => return Err(error.into()),
                    };
                let models = store::draft_models(tx.conn(), plan.id).await?;
                set_plan_models(tx, &created, &models, now).await?;
                let PublishMode::Publish { summary, approval } = mode else {
                    return Err(Stop::DryRun(Vec::new()));
                };
                let publication = Publication {
                    summary,
                    approval,
                    approved_at: now,
                    now,
                };
                store::publish(tx, plan.id, &publication, &created).await?;
                Ok(created)
            })
            .await;
        let created = match outcome {
            Ok(created) => created,
            Err(Stop::DryRun(problems)) => {
                return Ok(Published::DryRun {
                    tasks: count,
                    problems,
                });
            }
            Err(Stop::Task(error)) => return Err(error),
        };
        self.bus.publish(buffer);
        let statuses: BTreeMap<TaskId, TaskStatus> = tasks::list(self.store.read(), true)
            .await?
            .into_iter()
            .map(|row| (row.id, row.status))
            .collect();
        Ok(Published::Created(
            created
                .into_iter()
                .filter_map(|(key, id)| statuses.get(&id).map(|status| (key, id, *status)))
                .collect(),
        ))
    }
}

/// The plan's author as the draft stores it.
enum Author {
    Agent(i64),
    Human(fold_core::HumanName),
}

async fn author_of(tx: &mut WriteTx, actor: &Actor) -> Result<Author, TaskError> {
    match actor {
        Actor::Agent(agent) => {
            let row = agents::find_agent(tx.conn(), &agent.agent)
                .await?
                .ok_or(StoreError::Corrupt("agents.name"))?;
            Ok(Author::Agent(row.id))
        }
        Actor::Human { name } => Ok(Author::Human(name.clone())),
        Actor::System => Err(StoreError::Invalid("fold writes no draft plan").into()),
    }
}

/// The publish gate of `create_task_plan` for one task: the main agent and a human publish any task, an area lead only a task of its own area.
fn publisher_gate(
    starter: &Starter,
    labels: &[LabelName],
    areas: &[(AreaName, LabelName)],
) -> Result<(), FoldError> {
    let task_areas: Vec<AreaName> = areas_among(labels, areas)
        .into_iter()
        .map(|(area, _)| area.clone())
        .collect();
    policy::can_publish_task_plan(starter, &task_areas).map_err(FoldError::from)
}

fn may_see(starter: &Starter, areas: &[(AreaName, LabelName)], draft: &[PlannedTask]) -> bool {
    draft
        .iter()
        .all(|task| publisher_gate(starter, &task.labels, areas).is_ok())
}

/// The tasks of `plan` when it is a draft the actor may see. A draft the actor may not publish answers `not_found`, as a missing plan does.
pub(super) async fn visible_draft(
    conn: &mut SqliteConnection,
    starter: &Starter,
    areas: &[(AreaName, LabelName)],
    plan: &PlanRow,
) -> Result<Vec<PlannedTask>, TaskError> {
    if plan.state == PlanState::Published {
        return Err(
            FoldError::new(codes::INVALID_REQUEST, "the plan is published")
                .with_details([
                    ("reason", json!("plan_published")),
                    ("plan", json!(plan.name)),
                ])
                .with_hint("a published plan takes no more tasks; give a new draft another name")
                .into(),
        );
    }
    let draft = store::draft_tasks(conn, plan.id).await?;
    if !may_see(starter, areas, &draft) {
        return Err(plan_missing(&plan.name).into());
    }
    Ok(draft)
}

/// The project state the whole-draft check needs, read in the publishing transaction.
pub(super) async fn draft_facts(
    conn: &mut SqliteConnection,
    draft: &[PlannedTask],
    areas: Vec<(AreaName, LabelName)>,
) -> Result<DraftFacts, StoreError> {
    let rows = tasks::list_conn(conn, true).await?;
    let edges = tasks::edges_conn(conn)
        .await?
        .into_iter()
        .map(|edge| (edge.task, edge.needs))
        .collect();
    let named: Vec<LabelName> = draft
        .iter()
        .flat_map(|task| task.labels.iter().cloned())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let missing: BTreeSet<LabelName> = tasks::missing_labels(conn, &named)
        .await?
        .into_iter()
        .collect();
    Ok(DraftFacts {
        tasks: rows.iter().map(|row| row.id).collect(),
        archived: rows
            .iter()
            .filter(|row| row.archived_at.is_some())
            .map(|row| row.id)
            .collect(),
        edges,
        labels: named
            .into_iter()
            .filter(|label| !missing.contains(label))
            .collect(),
        areas,
    })
}

/// The checks of `create_task_plan` on one part, except that a key may name a task of another part: `check_task_plan` gives `unknown_key` only after every other check of every task passed.
fn check_part(part: &[PlannedTask]) -> Result<(), FoldError> {
    match check_task_plan(part) {
        Err(error) if reason_of(&error) == Some("unknown_key") => Ok(()),
        other => other,
    }
}

fn reason_of(error: &FoldError) -> Option<&str> {
    error.details()?.get("reason")?.as_str()
}

fn check_plan_name(name: &str) -> Result<(), FoldError> {
    let one_line = !name.contains(['\n', '\r']);
    if name.trim().is_empty() || !one_line || name.chars().count() > MAX_PLAN_NAME_CHARS {
        return Err(
            FoldError::new(codes::INVALID_REQUEST, "the plan name is invalid")
                .with_details([("reason", json!("plan_name"))])
                .with_hint("name the draft in one line of 1 to 80 characters, such as billing-v2"),
        );
    }
    Ok(())
}

fn check_text(text: &str, field: &'static str) -> Result<(), FoldError> {
    if text.trim().is_empty() {
        return Err(
            FoldError::new(codes::INVALID_REQUEST, format!("the {field} is empty"))
                .with_details([("reason", json!("missing_field")), ("field", json!(field))])
                .with_hint("give the plan's summary and the user's words that approved it, then publish again"),
        );
    }
    Ok(())
}

pub(crate) fn plan_missing(name: &str) -> FoldError {
    FoldError::new(codes::NOT_FOUND, "no task plan has this name")
        .with_details([("plan", json!(name))])
        .with_hint("call get_task_plan without a name to list the plans you can see")
}

/// One problem of a draft as a dry run and a refusal list it.
pub fn problem_json(problem: &FoldError) -> Value {
    let mut value = json!({"code": problem.code(), "message": problem.message()});
    if let Some(details) = problem.details() {
        value["details"] = Value::Object(details.clone());
    }
    value
}

pub(super) fn draft_refused(name: &str, problems: &[FoldError]) -> FoldError {
    FoldError::new(codes::INVALID_DRAFT, "the draft has problems, so nothing was created")
        .with_details([
            ("reason", json!("draft_problems")),
            ("plan", json!(name)),
            ("problems", json!(problems.iter().map(problem_json).collect::<Vec<_>>())),
        ])
        .with_hint("fix each problem: create a missing label or task, or call discard_task_plan and add the parts again; then call publish_task_plan with dry_run true")
}
