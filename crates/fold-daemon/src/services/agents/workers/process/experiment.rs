use fold_core::ProjectConfig;
use fold_core::config::Runtime;
use fold_core::experiments::{Setting, Variable, listed_efforts, same_effort};
use fold_core::{Role, Timestamp};
use fold_store::StoreError;
use fold_store::agents::WorkerProcessRow;
use fold_store::agents::experiments::{self, ArmSubject, LaunchArm};

use super::{Launcher, Supervisor};
use crate::services::agents::claude::effort_supported;
use crate::services::agents::workers::account::omp_levels;

/// What decides whether one launch can run either arm of an experiment.
pub(super) struct ArmLaunch<'a> {
    pub runtime: Runtime,
    pub model: Option<&'a str>,
}

/// Whether a launch carries both values of `variable`, so a task in either arm really runs with its arm's value. A Claude Code too old for a setting, a variable that fold does not apply, such as `advisor`, an omp model that does not list an effort (`levels`, what omp lists for the launch's model), or `default` against fold's default effort would run both arms alike.
pub(super) fn carries(
    launcher: &Launcher,
    launch: &ArmLaunch<'_>,
    variable: Variable,
    values: [&str; 2],
    levels: Option<&[String]>,
) -> bool {
    let runtime = launch.runtime;
    variable.applies(runtime)
        && !same_effort(variable, runtime, values)
        && listed_efforts(variable, runtime, values)
            .iter()
            .all(|effort| levels.is_some_and(|levels| effort.listed(levels)))
        && values
            .iter()
            .all(|value| match variable.setting(value, runtime) {
                None => false,
                Some(Setting::Effort(_)) if runtime == Runtime::Claude => {
                    effort_supported(launcher.claude_version)
                }
                Some(_) => true,
            })
}

impl Supervisor {
    /// The experiment arm this launch of `row` runs in. An assignment keeps the arm of its first launch on every restart and resume while the experiment is not decided, and a first launch takes the arm of its task in the role's running experiment. A task worker's task is its lowest-numbered one and a reviewer's the task of its first proposal. No arm when no experiment runs, the role works on no task, or the launch cannot carry the experiment's values.
    pub(super) async fn launch_arm(
        &self,
        row: &WorkerProcessRow,
        config: &ProjectConfig,
        launcher: &Launcher,
        launch: &ArmLaunch<'_>,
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
        let values = [experiment.control.as_str(), experiment.treatment.as_str()];
        let levels = if listed_efforts(experiment.variable, launch.runtime, values).is_empty() {
            None
        } else {
            self.launch_levels(config, launch.model).await
        };
        if !carries(
            launcher,
            launch,
            experiment.variable,
            values,
            levels.as_deref(),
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
            runtime: launch.runtime,
            model: launch.model.map(str::to_owned),
        };
        self.inner
            .store
            .write(async |tx| experiments::assign(tx, &experiment, &subject, now).await)
            .await
    }

    /// The thinking levels omp lists for an omp launch's model, `None` when they cannot be read: the launch then takes no arm and runs as it would without the experiment.
    async fn launch_levels(
        &self,
        config: &ProjectConfig,
        model: Option<&str>,
    ) -> Option<Vec<String>> {
        let model = model?;
        let binding = match self.omp_binding(config, Some(model)).await {
            Ok(binding) => binding,
            Err(error) => {
                tracing::info!(
                    code = crate::services::agents::workers::code_of(&error),
                    "an omp launch takes no experiment arm without its login"
                );
                return None;
            }
        };
        match omp_levels(
            self.accounts_dir().as_deref(),
            binding.profile.as_deref(),
            model,
        )
        .await
        {
            Ok(levels) => levels,
            Err(error) => {
                tracing::info!(
                    code = error.code(),
                    "an omp launch takes no experiment arm without its model's thinking levels"
                );
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn launcher(version: Option<(u32, u32, u32)>) -> Launcher {
        Launcher {
            claude_version: version.map(|(major, minor, patch)| {
                crate::services::agents::claude::ClaudeVersion::new(major, minor, patch)
            }),
            ..Launcher::default()
        }
    }

    fn launch(runtime: Runtime) -> ArmLaunch<'static> {
        ArmLaunch {
            runtime,
            model: Some("model"),
        }
    }

    #[test]
    fn an_omp_launch_carries_an_effort_experiment_only_at_levels_its_model_lists() {
        let current = launcher(Some((2, 1, 352)));
        let omp = launch(Runtime::Omp);
        let listed = ["low".to_owned(), "medium".to_owned(), "high".to_owned()];
        let effort = |values, levels| carries(&current, &omp, Variable::Effort, values, levels);
        assert!(effort(["low", "high"], Some(&listed[..])));
        assert!(effort(["default", "high"], Some(&listed[..])));
        assert!(
            !effort(["default", "medium"], Some(&listed[..])),
            "default is fold's default, medium"
        );
        assert!(!effort(["default", "max"], Some(&listed[..])));
        assert!(!effort(["low", "high"], None));
        // `default` runs at fold's default, which the model must list too.
        assert!(!effort(
            ["default", "high"],
            Some(&["low".to_owned(), "high".to_owned()][..])
        ));
        // A Claude Code effort needs no catalog, only a Claude Code new enough for `--effort`.
        let claude = launch(Runtime::Claude);
        assert!(carries(
            &current,
            &claude,
            Variable::Effort,
            ["high", "max"],
            None
        ));
        assert!(!carries(
            &launcher(Some((2, 1, 351))),
            &claude,
            Variable::Effort,
            ["high", "max"],
            None
        ));
        assert!(!carries(
            &current,
            &claude,
            Variable::Effort,
            ["high", "minimal"],
            None
        ));
        // `default` passes fold's default as `--effort`, so it needs that Claude Code too, and it is no other arm than medium.
        assert!(carries(
            &current,
            &claude,
            Variable::Effort,
            ["default", "high"],
            None
        ));
        assert!(!carries(
            &launcher(Some((2, 1, 351))),
            &claude,
            Variable::Effort,
            ["default", "high"],
            None
        ));
        assert!(!carries(
            &current,
            &claude,
            Variable::Effort,
            ["medium", "default"],
            None
        ));
    }

    #[test]
    fn a_running_advisor_experiment_assigns_no_launch_an_arm() {
        let current = launcher(Some((2, 1, 352)));
        for runtime in [Runtime::Claude, Runtime::Omp] {
            assert!(!carries(
                &current,
                &launch(runtime),
                Variable::Advisor,
                ["on", "off"],
                None
            ));
        }
        assert!(carries(
            &current,
            &launch(Runtime::Claude),
            Variable::CacheTtl,
            ["1h", "5m"],
            None
        ));
    }
}
