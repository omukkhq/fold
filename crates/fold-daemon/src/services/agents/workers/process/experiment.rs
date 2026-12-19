use fold_core::config::Runtime;
use fold_core::experiments::{Setting, Variable};
use fold_core::{Role, Timestamp};
use fold_store::StoreError;
use fold_store::agents::WorkerProcessRow;
use fold_store::agents::experiments::{self, ArmSubject, LaunchArm};

use super::{Launcher, Supervisor};
use crate::services::agents::claude::{advisor_off, advisor_supported, effort_supported};

/// Whether a launch on `runtime` with `launcher` carries both values of `variable`, so a task in either arm really runs with its arm's value. A Claude Code too old for a setting, or a host that turns the advisor off, would run both arms alike.
pub(super) fn carries(
    launcher: &Launcher,
    runtime: Runtime,
    variable: Variable,
    values: [&str; 2],
) -> bool {
    variable.applies(runtime)
        && values
            .iter()
            .all(|value| match variable.setting(value, runtime) {
                None => false,
                Some(Setting::Effort(Some(_))) if runtime == Runtime::Claude => {
                    effort_supported(launcher.claude_version)
                }
                Some(Setting::Advisor(_)) => {
                    advisor_supported(launcher.claude_version) && !advisor_off(&launcher.env)
                }
                Some(_) => true,
            })
}

impl Supervisor {
    /// The experiment arm this launch of `row` runs in. An assignment keeps the arm of its first launch on every restart and resume while the experiment is not decided, and a first launch takes the arm of its task in the role's running experiment. A task worker's task is its lowest-numbered one and a reviewer's the task of its first proposal. No arm when no experiment runs, the role works on no task, or the launch cannot carry the experiment's values.
    pub(super) async fn launch_arm(
        &self,
        row: &WorkerProcessRow,
        launcher: &Launcher,
        runtime: Runtime,
        model: Option<&str>,
        now: Timestamp,
    ) -> Result<Option<LaunchArm>, StoreError> {
        let read = self.inner.store.read();
        if let Some(first) = experiments::first_launch_arm(read, row.id).await? {
            return Ok(first.filter(|arm| arm.open));
        }
        if !matches!(row.role, Role::TaskWorker | Role::Reviewer) {
            return Ok(None);
        }
        let Some(experiment) = experiments::running(read, row.role).await? else {
            return Ok(None);
        };
        if !carries(
            launcher,
            runtime,
            experiment.variable,
            [&experiment.control, &experiment.treatment],
        ) {
            return Ok(None);
        }
        let subject = match row.role {
            Role::TaskWorker => match row.tasks.iter().min_by_key(|task| task.number()) {
                Some(task) => experiments::task_subject(read, *task).await?,
                None => None,
            },
            _ => match row.proposals.first() {
                Some(proposal) => experiments::proposal_subject(read, *proposal).await?,
                None => None,
            },
        };
        let Some((task_id, task_kind, human_review)) = subject else {
            return Ok(None);
        };
        let subject = ArmSubject {
            task_id,
            task_kind,
            human_review,
            area: row.area.clone(),
            runtime,
            model: model.map(str::to_owned),
        };
        let arm = self
            .inner
            .store
            .write(async |tx| experiments::assign(tx, &experiment, &subject, now).await)
            .await?;
        Ok(Some(arm))
    }
}
