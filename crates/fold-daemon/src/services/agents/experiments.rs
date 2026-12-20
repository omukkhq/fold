use fold_core::events::types;
use fold_core::experiments::{
    self, Decision, ExperimentReport, Variable, adoption_diff, check_start, experiment_report,
};
use fold_core::{Actor, ExperimentId, FoldError, NewEvent, Role, codes, policy};
use fold_store::StoreError;
use fold_store::agents::experiments::{self as store, ExperimentRow, NewExperiment};
use serde_json::json;

use super::{AgentError, AgentService};
use crate::services::events::EventBuffer;

/// One experiment and its report from the stored rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExperimentView {
    pub row: ExperimentRow,
    pub report: ExperimentReport,
}

/// A decision and the change to `[roles.<role>]` that adoption needs, which the human applies: fold never writes the config.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decided {
    pub view: ExperimentView,
    /// `None` for a rejection.
    pub diff: Option<String>,
}

pub struct StartExperiment<'a> {
    pub role: Role,
    pub variable: Variable,
    pub control: &'a str,
    pub treatment: &'a str,
    pub min_tasks: Option<u32>,
}

fn not_found(number: ExperimentId) -> FoldError {
    FoldError::new(
        codes::EXPERIMENT_NOT_FOUND,
        format!("no experiment {number} in this project"),
    )
    .with_hint("run `fld experiment show` to list the project's experiments")
}

/// The name a decision records; [`policy::can_run_experiments`] admits only humans.
fn human_name(actor: &Actor) -> Result<String, FoldError> {
    match actor {
        Actor::Human { name } => Ok(name.to_string()),
        _ => Err(FoldError::new(
            codes::HUMAN_REQUIRED,
            "only a human runs experiments",
        )),
    }
}

impl AgentService {
    async fn may_run_experiments(&self, actor: &Actor) -> Result<(), AgentError> {
        let starter = self.starter(actor).await?;
        policy::can_run_experiments(&starter).map_err(FoldError::from)?;
        Ok(())
    }

    /// Starts an experiment of `start.role` on the runtime the role's config names now. Refused while another experiment of the role runs, so one variable changes at a time, and for an omp role while its model does not list an arm's effort.
    pub async fn start_experiment(
        &self,
        actor: &Actor,
        start: StartExperiment<'_>,
    ) -> Result<ExperimentView, AgentError> {
        self.may_run_experiments(actor).await?;
        let by = human_name(actor)?;
        let config = self.worker_config().await.unwrap_or_default();
        let role = config.role(start.role);
        let runtime = role.runtime;
        let min_tasks = start.min_tasks.unwrap_or(experiments::DEFAULT_MIN_TASKS);
        check_start(
            start.role,
            runtime,
            start.variable,
            start.control,
            start.treatment,
            min_tasks,
        )?;
        let values = [start.control, start.treatment];
        if !experiments::listed_efforts(start.variable, runtime, values).is_empty() {
            let model = role.model.as_deref().unwrap_or_default();
            let levels = self.omp_model_levels(&config, model).await?;
            experiments::check_listed(start.variable, runtime, values, model, levels.as_deref())?;
        }
        let now = self.clock.now();
        let mut buffer = EventBuffer::new();
        let row = self
            .store
            .write(async |tx| {
                if let Some(running) = store::running(tx.conn(), start.role).await? {
                    return Err(AgentError::from(
                        FoldError::new(
                            codes::EXPERIMENT_RUNNING,
                            format!("experiment {} of {} still runs", running.number, start.role),
                        )
                        .with_hint(format!(
                            "decide {} with `fld experiment decide {} adopt|reject --reason ...` first",
                            running.number, running.number
                        )),
                    ));
                }
                let row = store::insert(
                    tx,
                    &NewExperiment {
                        role: start.role,
                        variable: start.variable,
                        control: start.control,
                        treatment: start.treatment,
                        min_tasks,
                        started_by: &by,
                    },
                    now,
                )
                .await?;
                let event = NewEvent::new(types::EXPERIMENT_STARTED, actor.event_actor())?.data(
                    json!({
                        "experiment": row.number.to_string(), "role": row.role.as_str(),
                        "variable": row.variable.as_str(),
                    }),
                )?;
                buffer.append(tx, &event, now).await?;
                Ok::<_, AgentError>(row)
            })
            .await?;
        self.bus.publish(buffer);
        self.experiment_view(row).await
    }

    /// Every experiment of the project with its report, newest first.
    pub async fn experiments(&self, actor: &Actor) -> Result<Vec<ExperimentView>, AgentError> {
        self.may_run_experiments(actor).await?;
        let rows = store::list(self.store.read()).await?;
        let mut views = Vec::with_capacity(rows.len());
        for row in rows {
            views.push(self.experiment_view(row).await?);
        }
        Ok(views)
    }

    pub async fn experiment(
        &self,
        actor: &Actor,
        number: ExperimentId,
    ) -> Result<ExperimentView, AgentError> {
        self.may_run_experiments(actor).await?;
        let row = store::find(self.store.read(), number)
            .await?
            .ok_or_else(|| not_found(number))?;
        self.experiment_view(row).await
    }

    async fn experiment_view(&self, row: ExperimentRow) -> Result<ExperimentView, AgentError> {
        let tasks = store::arm_tasks(self.store.read(), row.id).await?;
        let report = experiment_report(&tasks, u64::from(row.min_tasks));
        Ok(ExperimentView { row, report })
    }

    /// Records the human's decision and ends the experiment. Adoption returns the exact change to `[roles.<role>]` against the config file as it is now, for the human to apply.
    pub async fn decide_experiment(
        &self,
        actor: &Actor,
        number: ExperimentId,
        decision: Decision,
        reason: &str,
    ) -> Result<Decided, AgentError> {
        self.may_run_experiments(actor).await?;
        let by = human_name(actor)?;
        if reason.trim().is_empty() {
            return Err(FoldError::new(
                codes::INVALID_REQUEST,
                "a decision needs its reason, also a negative result",
            )
            .with_hint("give --reason with what the report showed")
            .into());
        }
        let now = self.clock.now();
        let mut buffer = EventBuffer::new();
        let row = self
            .store
            .write(async |tx| {
                let row = store::find(tx.conn(), number)
                    .await?
                    .ok_or_else(|| AgentError::from(not_found(number)))?;
                if !store::decide(tx, row.id, decision, &by, reason, now).await? {
                    return Err(FoldError::new(
                        codes::EXPERIMENT_DECIDED,
                        format!("experiment {number} is decided already"),
                    )
                    .with_hint("start a new experiment to test the setting again")
                    .into());
                }
                let event =
                    NewEvent::new(types::EXPERIMENT_DECIDED, actor.event_actor())?.data(json!({
                        "experiment": number.to_string(), "role": row.role.as_str(),
                        "decision": decision.as_str(),
                    }))?;
                buffer.append(tx, &event, now).await?;
                Ok::<_, AgentError>(
                    store::find(tx.conn(), number)
                        .await?
                        .ok_or(StoreError::Corrupt("experiments"))?,
                )
            })
            .await?;
        self.bus.publish(buffer);
        let diff = if decision == Decision::Adopt {
            let config = self.worker_config().await;
            Some(adoption_diff(
                row.role,
                row.variable,
                &row.treatment,
                config
                    .as_ref()
                    .and_then(|config| config.roles.get(row.role.as_str())),
            ))
        } else {
            None
        };
        Ok(Decided {
            view: self.experiment_view(row).await?,
            diff,
        })
    }
}
