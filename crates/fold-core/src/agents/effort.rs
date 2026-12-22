use serde::{Deserialize, Serialize};

use crate::config::{RoleSettings, Runtime};

crate::tasks::define_names!(
    /// A reasoning effort as fold passes it at launch: Claude Code's `--effort` or omp's `--thinking`. omp's `off`, `persistent` and `auto` are not efforts fold sets.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
    #[serde(rename_all = "lowercase")]
    pub enum Effort {
        Minimal = "minimal",
        Low = "low",
        Medium = "medium",
        High = "high",
        Xhigh = "xhigh",
        Max = "max",
    }
);

impl Effort {
    /// The effort an omp worker runs at when its role and its experiment arm name none. Without a level that fold sets, omp runs a reasoning model at its own default, `high`, which costs more than a worker needs by default.
    pub const OMP_DEFAULT: Self = Self::Medium;

    /// omp's thinking level for this effort, which fold sets with omp's `set_thinking_level`. fold's efforts are named as omp's levels, so each maps to the level of the same name.
    pub fn omp_level(self) -> &'static str {
        self.as_str()
    }

    /// Whether `runtime` takes this effort at all. Claude Code has no `minimal`. omp takes every effort here, but each omp model lists its own levels and omp lowers a level above the model's highest without an error, so a launch also checks the model's list (see [`Self::listed`]).
    pub fn accepted(self, runtime: Runtime) -> bool {
        match runtime {
            Runtime::Claude => self != Self::Minimal,
            Runtime::Omp => true,
        }
    }

    /// Whether a model whose catalog entry lists `levels` runs at this effort.
    pub fn listed<S: AsRef<str>>(self, levels: &[S]) -> bool {
        levels.iter().any(|level| level.as_ref() == self.as_str())
    }

    /// The efforts `runtime` takes, lowest first.
    pub fn for_runtime(runtime: Runtime) -> impl Iterator<Item = Self> {
        Self::ALL
            .into_iter()
            .filter(move |effort| effort.accepted(runtime))
    }

    /// The values `runtime` takes, for a refusal that names them.
    pub fn choices(runtime: Runtime) -> String {
        Self::for_runtime(runtime)
            .map(Self::as_str)
            .collect::<Vec<_>>()
            .join(", ")
    }
}

/// The role's effort for an assignment pinned to `runtime` and `model`. The effort was checked against the role's own runtime and, for omp, its model, so an assignment pinned to another one runs at its runtime's default.
pub fn for_assignment(
    role: &RoleSettings,
    runtime: Runtime,
    model: Option<&str>,
) -> Option<Effort> {
    let same =
        role.runtime == runtime && (runtime == Runtime::Claude || role.model.as_deref() == model);
    role.effort
        .filter(|effort| same && effort.accepted(runtime))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_assignment_pinned_to_another_runtime_or_omp_model_runs_at_the_default() {
        let config = crate::ProjectConfig::from_toml(
            "[roles.reviewer]\nruntime = \"omp\"\nmodel = \"anthropic/claude-haiku-4-5\"\neffort = \"minimal\"\n[roles.task_worker]\nmodel = \"opus\"\neffort = \"high\"\n",
        )
        .unwrap();
        let reviewer = config.role(crate::Role::Reviewer);
        assert_eq!(
            for_assignment(&reviewer, Runtime::Omp, Some("anthropic/claude-haiku-4-5")),
            Some(Effort::Minimal)
        );
        assert_eq!(
            for_assignment(&reviewer, Runtime::Omp, Some("anthropic/claude-sonnet-5-5")),
            None
        );
        assert_eq!(
            for_assignment(&reviewer, Runtime::Claude, Some("sonnet")),
            None
        );
        let worker = config.role(crate::Role::TaskWorker);
        // A Claude Code model takes every Claude Code effort, so another model keeps it.
        assert_eq!(
            for_assignment(&worker, Runtime::Claude, Some("sonnet")),
            Some(Effort::High)
        );
    }

    #[test]
    fn claude_code_takes_every_effort_but_minimal() {
        assert_eq!(
            Effort::choices(Runtime::Claude),
            "low, medium, high, xhigh, max"
        );
        assert_eq!(
            Effort::choices(Runtime::Omp),
            "minimal, low, medium, high, xhigh, max"
        );
        assert!(!Effort::Minimal.accepted(Runtime::Claude));
        assert!(Effort::Max.accepted(Runtime::Omp));
    }

    #[test]
    fn a_model_runs_only_at_a_level_it_lists() {
        let levels = ["low", "medium", "high", "xhigh"];
        assert!(Effort::Xhigh.listed(&levels));
        assert!(!Effort::Max.listed(&levels));
        assert!(!Effort::Minimal.listed::<&str>(&[]));
    }

    #[test]
    fn each_effort_is_the_omp_thinking_level_of_its_name_and_the_omp_default_is_medium() {
        let levels = ["minimal", "low", "medium", "high", "xhigh", "max"];
        let mapped: Vec<&str> = Effort::ALL.into_iter().map(Effort::omp_level).collect();
        assert_eq!(mapped, levels);
        assert_eq!(Effort::OMP_DEFAULT.omp_level(), "medium");
        assert!(Effort::OMP_DEFAULT.accepted(Runtime::Omp));
    }

    #[test]
    fn parses_only_the_six_efforts() {
        for effort in Effort::ALL {
            assert_eq!(Effort::parse(effort.as_str()), Some(effort));
        }
        for text in ["off", "auto", "persistent", "High", ""] {
            assert_eq!(Effort::parse(text), None, "{text}");
        }
    }
}
