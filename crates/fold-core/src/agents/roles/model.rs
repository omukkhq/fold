use super::Role;
use super::profile::AreaProfile;
use crate::config::RoleSettings;
use crate::ids::TaskId;

/// The model a task worker gets when no level above the default sets one.
pub const DEFAULT_TASK_WORKER_MODEL: &str = "claude-sonnet-5-5";

/// The model a reviewer, an area lead or the review lead gets when no level above the default sets one.
pub const DEFAULT_LEAD_MODEL: &str = "claude-opus-5-5";

/// The advisor of every supervised role when no level above the default sets one.
pub const DEFAULT_ADVISOR: &str = "claude-opus-5-5";

/// The built-in model of `role`. The supervised main has none: it runs with Claude Code's own choice.
pub fn default_model(role: Role) -> Option<&'static str> {
    match role {
        Role::TaskWorker => Some(DEFAULT_TASK_WORKER_MODEL),
        Role::Reviewer | Role::AreaLead | Role::ReviewLead => Some(DEFAULT_LEAD_MODEL),
        Role::Main => None,
    }
}

/// The built-in advisor of `role`; none for the supervised main.
pub fn default_advisor(role: Role) -> Option<&'static str> {
    match role {
        Role::TaskWorker | Role::Reviewer | Role::AreaLead | Role::ReviewLead => {
            Some(DEFAULT_ADVISOR)
        }
        Role::Main => None,
    }
}

/// The first value that is set: the one place that decides which level of a model or advisor wins, from the highest level to the lowest.
fn first_set<'a>(levels: impl IntoIterator<Item = Option<&'a str>>) -> Option<&'a str> {
    levels.into_iter().flatten().next()
}

/// The model to pass as `--model`: the model of the `start_worker` call, the model of the task, the model of the area's profile, `[roles.<role>].model`, then the built-in default of the role. A level that is `None` falls to the next one.
pub fn resolve_model<'a>(
    role: Role,
    request: Option<&'a str>,
    task: Option<&'a str>,
    area: Option<&'a AreaProfile>,
    role_config: &'a RoleSettings,
) -> Option<&'a str> {
    first_set([
        request,
        task,
        area.and_then(|profile| profile.model.as_deref()),
        role_config.model.as_deref(),
        default_model(role),
    ])
}

/// Unless the role disables the advisor, take the area's advisor, `[roles.<role>].advisor`, then the built-in default. A task has no advisor.
pub fn resolve_advisor<'a>(
    role: Role,
    area: Option<&'a AreaProfile>,
    role_config: &'a RoleSettings,
) -> Option<&'a str> {
    if !role_config.advisor_enabled {
        return None;
    }
    first_set([
        area.and_then(|profile| profile.advisor.as_deref()),
        role_config.advisor.as_deref(),
        default_advisor(role),
    ])
}

/// What a launch does about the advisor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LaunchAdvisor<'a> {
    /// Give the worker this advisor.
    Model(&'a str),
    /// Name no advisor and leave Claude Code's own settings alone: the supervised main without one set.
    Unset,
    /// Turn the advisor tool off, so no Claude Code settings of the user supply one: the role disables the advisor, or the advisor is the model the worker runs.
    Off,
}

impl<'a> LaunchAdvisor<'a> {
    pub fn model(self) -> Option<&'a str> {
        match self {
            Self::Model(model) => Some(model),
            Self::Unset | Self::Off => None,
        }
    }
}

/// The advisor of a launch that runs `model`: [`resolve_advisor`], but off when that advisor is the model itself. An advisor of the worker's own model doubles the input of each consultation and adds nothing, so only a worker on a weaker model keeps it.
pub fn launch_advisor<'a>(
    role: Role,
    model: Option<&str>,
    area: Option<&'a AreaProfile>,
    role_config: &'a RoleSettings,
) -> LaunchAdvisor<'a> {
    if !role_config.advisor_enabled {
        return LaunchAdvisor::Off;
    }
    match resolve_advisor(role, area, role_config) {
        None => LaunchAdvisor::Unset,
        Some(advisor) if model.is_some_and(|model| same_model(model, advisor)) => {
            LaunchAdvisor::Off
        }
        Some(advisor) => LaunchAdvisor::Model(advisor),
    }
}

/// Whether two Claude Code model names select the same model. Each name drops what does not change the model: the `[1m]` context suffix, the Bedrock or Vertex form, an `anthropic/` prefix and a `-YYYYMMDD` date. A family alias such as `opus` and a model id such as `claude-opus-5-5` never match, because the installed Claude Code and its environment decide which id the alias selects; so do two different gateway aliases.
pub fn same_model(first: &str, second: &str) -> bool {
    model_identity(first) == model_identity(second)
}

fn model_identity(name: &str) -> &str {
    let name = name.strip_suffix("[1m]").unwrap_or(name);
    let name = crate::config::cloud_claude_id(name).unwrap_or(name);
    let name = name.strip_prefix("anthropic/").unwrap_or(name);
    match name.rsplit_once('-') {
        Some((id, date))
            if id.starts_with("claude-")
                && date.len() == 8
                && date.bytes().all(|byte| byte.is_ascii_digit()) =>
        {
            id
        }
        _ => name,
    }
}

/// The model of the lowest task number that sets one, for a task worker that holds several tasks.
pub fn model_of_tasks<'a>(
    tasks: impl IntoIterator<Item = (TaskId, Option<&'a str>)>,
) -> Option<&'a str> {
    tasks
        .into_iter()
        .filter_map(|(id, model)| model.map(|model| (id.number(), model)))
        .min_by_key(|(number, _)| *number)
        .map(|(_, model)| model)
}

/// Whether two of the tasks set different models. A task that sets none never differs, so the daemon refuses a start only when the tasks name different models.
pub fn task_models_differ<'a>(models: impl IntoIterator<Item = Option<&'a str>>) -> bool {
    let mut set = models.into_iter().flatten();
    set.next()
        .is_some_and(|first| set.any(|model| model != first))
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;
    use crate::config::ProjectConfig;

    fn settings(role: Role, toml: &str) -> RoleSettings {
        ProjectConfig::from_toml(toml).unwrap().role(role)
    }

    fn profile(model: Option<&str>, advisor: Option<&str>) -> AreaProfile {
        AreaProfile {
            model: model.map(str::to_owned),
            advisor: advisor.map(str::to_owned),
            ..AreaProfile::default()
        }
    }

    fn task(number: u32) -> TaskId {
        TaskId::try_from_db(i64::from(number)).unwrap()
    }

    #[test]
    fn each_level_wins_over_the_ones_below_it() {
        let role = settings(Role::TaskWorker, "[roles.task_worker]\nmodel = \"role\"\n");
        let area = profile(Some("area"), None);
        let table = [
            (Some("request"), Some("task"), Some("request")),
            (None, Some("task"), Some("task")),
            (None, None, Some("area")),
        ];
        for (request, task, expected) in table {
            assert_eq!(
                resolve_model(Role::TaskWorker, request, task, Some(&area), &role),
                expected
            );
        }
        assert_eq!(
            resolve_model(Role::TaskWorker, None, None, None, &role),
            Some("role")
        );
        let bare = settings(Role::TaskWorker, "");
        assert_eq!(
            resolve_model(Role::TaskWorker, None, None, None, &bare),
            Some(DEFAULT_TASK_WORKER_MODEL)
        );
    }

    #[test]
    fn each_role_has_its_default_and_main_has_none() {
        for (role, expected) in [
            (Role::TaskWorker, Some("claude-sonnet-5-5")),
            (Role::Reviewer, Some("claude-opus-5-5")),
            (Role::AreaLead, Some("claude-opus-5-5")),
            (Role::ReviewLead, Some("claude-opus-5-5")),
            (Role::Main, None),
        ] {
            let role_config = settings(role, "");
            assert_eq!(
                resolve_model(role, None, None, None, &role_config),
                expected
            );
            assert_eq!(default_model(role), expected);
        }
    }

    #[test]
    fn a_project_model_beats_the_default_of_every_role() {
        for role in [
            Role::TaskWorker,
            Role::Reviewer,
            Role::AreaLead,
            Role::ReviewLead,
            Role::Main,
        ] {
            let toml = format!("[roles.{}]\nmodel = \"mine\"\n", role.as_str());
            let role_config = settings(role, &toml);
            assert_eq!(
                resolve_model(role, None, None, None, &role_config),
                Some("mine")
            );
        }
    }

    #[test]
    fn the_advisor_comes_from_the_area_then_the_role_then_the_default() {
        let role_config = settings(Role::Reviewer, "[roles.reviewer]\nadvisor = \"role\"\n");
        let bare = settings(Role::Reviewer, "");
        let area = profile(None, Some("area"));
        let no_advisor = profile(Some("opus"), None);
        assert_eq!(
            resolve_advisor(Role::Reviewer, Some(&area), &role_config),
            Some("area")
        );
        assert_eq!(
            resolve_advisor(Role::Reviewer, Some(&no_advisor), &role_config),
            Some("role")
        );
        assert_eq!(
            resolve_advisor(Role::Reviewer, None, &role_config),
            Some("role")
        );
        assert_eq!(
            resolve_advisor(Role::Reviewer, None, &bare),
            Some(DEFAULT_ADVISOR)
        );
    }

    #[test]
    fn disabling_the_advisor_ignores_the_area_and_default_but_keeps_model_precedence() {
        let area = profile(Some("area"), Some("area-advisor"));
        for role in Role::ALL {
            let config = settings(
                role,
                &format!(
                    "[roles.{}]\nadvisor_enabled = false\nmodel = \"role\"\n",
                    role.as_str()
                ),
            );
            assert_eq!(resolve_advisor(role, None, &config), None);
            assert_eq!(resolve_advisor(role, Some(&area), &config), None);
            assert_eq!(
                resolve_model(role, None, None, Some(&area), &config),
                Some("area")
            );
            let merged = config.with_area(&area);
            assert_eq!(merged.model.as_deref(), Some("area"));
            assert_eq!(merged.advisor, None);
        }
    }

    #[test]
    fn the_supervised_roles_default_to_one_advisor_and_main_has_none() {
        for role in [
            Role::TaskWorker,
            Role::Reviewer,
            Role::AreaLead,
            Role::ReviewLead,
        ] {
            let role_config = settings(role, "");
            assert_eq!(
                resolve_advisor(role, None, &role_config),
                Some("claude-opus-5-5")
            );
        }
        let main = settings(Role::Main, "");
        assert_eq!(resolve_advisor(Role::Main, None, &main), None);
        let set = settings(Role::Main, "[roles.main]\nadvisor = \"opus\"\n");
        assert_eq!(resolve_advisor(Role::Main, None, &set), Some("opus"));
    }

    #[test]
    fn a_model_name_matches_its_own_forms_but_never_an_alias_of_its_family() {
        for (first, second) in [
            ("opus", "opus"),
            ("opus[1m]", "opus"),
            ("claude-opus-5-5", "claude-opus-5-5"),
            ("claude-opus-5-5[1m]", "claude-opus-5-5"),
            ("anthropic/claude-opus-5-5", "claude-opus-5-5"),
            ("claude-opus-5-5-20261101", "claude-opus-5-5"),
            ("us.anthropic.claude-opus-5-5-v1:0", "claude-opus-5-5"),
            ("claude-opus-5-5@20261101", "claude-opus-5-5"),
            ("my-gateway", "my-gateway"),
        ] {
            assert!(same_model(first, second), "{first} {second}");
            assert!(same_model(second, first), "{second} {first}");
        }
        for (first, second) in [
            ("opus", "claude-opus-5-5"),
            ("claude-sonnet-5-5", "claude-opus-5-5"),
            ("sonnet", "opus"),
            ("claude-opus-5", "claude-opus-5-5"),
            ("my-gateway", "claude-opus-5-5"),
            ("my-gateway", "other-gateway"),
            ("gateway-20261101", "gateway"),
        ] {
            assert!(!same_model(first, second), "{first} {second}");
            assert!(!same_model(second, first), "{second} {first}");
        }
    }

    #[test]
    fn a_worker_runs_without_an_advisor_that_is_its_own_model() {
        let bare = settings(Role::AreaLead, "");
        let lead_model = resolve_model(Role::AreaLead, None, None, None, &bare);
        assert_eq!(
            launch_advisor(Role::AreaLead, lead_model, None, &bare),
            LaunchAdvisor::Off
        );
        for model in ["claude-opus-5-5[1m]", "anthropic/claude-opus-5-5"] {
            assert_eq!(
                launch_advisor(Role::Reviewer, Some(model), None, &bare),
                LaunchAdvisor::Off,
                "{model}"
            );
        }
        let aliases = settings(Role::AreaLead, "[roles.area_lead]\nadvisor = \"opus\"\n");
        assert_eq!(
            launch_advisor(Role::AreaLead, Some("opus"), None, &aliases),
            LaunchAdvisor::Off
        );
    }

    #[test]
    fn a_weaker_or_unknown_model_keeps_its_advisor() {
        let worker = settings(Role::TaskWorker, "");
        let model = resolve_model(Role::TaskWorker, None, None, None, &worker);
        assert_eq!(
            launch_advisor(Role::TaskWorker, model, None, &worker),
            LaunchAdvisor::Model(DEFAULT_ADVISOR)
        );
        let opus_worker = settings(
            Role::TaskWorker,
            "[roles.task_worker]\nmodel = \"claude-opus-5-5\"\n",
        );
        let task_model = resolve_model(Role::TaskWorker, None, Some("sonnet"), None, &opus_worker);
        assert_eq!(
            launch_advisor(Role::TaskWorker, task_model, None, &opus_worker),
            LaunchAdvisor::Model(DEFAULT_ADVISOR)
        );
        let role_model = resolve_model(Role::TaskWorker, None, None, None, &opus_worker);
        assert_eq!(
            launch_advisor(Role::TaskWorker, role_model, None, &opus_worker),
            LaunchAdvisor::Off
        );
        let lead = settings(Role::AreaLead, "");
        for model in ["opus", "my-gateway"] {
            assert_eq!(
                launch_advisor(Role::AreaLead, Some(model), None, &lead).model(),
                Some(DEFAULT_ADVISOR),
                "{model}"
            );
        }
        let area = profile(Some("claude-opus-5-5"), Some("claude-fable-5-2"));
        assert_eq!(
            launch_advisor(Role::AreaLead, Some("claude-opus-5-5"), Some(&area), &lead),
            LaunchAdvisor::Model("claude-fable-5-2")
        );
    }

    #[test]
    fn a_disabled_advisor_is_off_and_main_without_one_is_unset() {
        let off = settings(
            Role::TaskWorker,
            "[roles.task_worker]\nadvisor_enabled = false\n",
        );
        assert_eq!(
            launch_advisor(Role::TaskWorker, Some("sonnet"), None, &off),
            LaunchAdvisor::Off
        );
        let main = settings(Role::Main, "");
        assert_eq!(
            launch_advisor(Role::Main, None, None, &main),
            LaunchAdvisor::Unset
        );
        let set = settings(Role::Main, "[roles.main]\nadvisor = \"opus\"\n");
        assert_eq!(
            launch_advisor(Role::Main, None, None, &set),
            LaunchAdvisor::Model("opus")
        );
        assert_eq!(
            launch_advisor(Role::Main, Some("opus[1m]"), None, &set),
            LaunchAdvisor::Off
        );
    }

    #[test]
    fn the_lowest_task_number_that_sets_a_model_decides() {
        let tasks = [
            (task(9), Some("nine")),
            (task(3), None),
            (task(5), Some("five")),
        ];
        assert_eq!(model_of_tasks(tasks), Some("five"));
        assert_eq!(model_of_tasks([(task(1), None), (task(2), None)]), None);
        assert_eq!(model_of_tasks(std::iter::empty()), None);
        assert_eq!(model_of_tasks([(task(4), Some("four"))]), Some("four"));
    }

    #[test]
    fn models_differ_only_when_two_tasks_set_different_ones() {
        assert!(!task_models_differ([]));
        assert!(!task_models_differ([Some("a")]));
        assert!(!task_models_differ([None, None]));
        assert!(!task_models_differ([Some("a"), None, Some("a")]));
        assert!(task_models_differ([Some("a"), None, Some("b")]));
        assert!(task_models_differ([Some("a"), Some("a"), Some("b")]));
    }

    proptest! {
        #[test]
        fn a_value_at_a_higher_level_always_wins(
            levels in proptest::collection::vec(proptest::option::of("[a-z]{1,8}"), 4),
            role in prop::sample::select(vec![
                Role::TaskWorker, Role::Reviewer, Role::AreaLead, Role::ReviewLead, Role::Main,
            ]),
        ) {
            let area = profile(levels[2].as_deref(), None);
            let role_config = RoleSettings { model: levels[3].clone(), ..settings(role, "") };
            let resolved =
                resolve_model(role, levels[0].as_deref(), levels[1].as_deref(), Some(&area), &role_config);
            let expected = levels
                .iter()
                .flatten()
                .next()
                .map(String::as_str)
                .or(default_model(role));
            prop_assert_eq!(resolved, expected);
        }

        #[test]
        fn the_advisor_of_a_higher_level_always_wins(
            area in proptest::option::of("[a-z]{1,8}"),
            role_level in proptest::option::of("[a-z]{1,8}"),
            role in prop::sample::select(vec![
                Role::TaskWorker, Role::Reviewer, Role::AreaLead, Role::ReviewLead, Role::Main,
            ]),
        ) {
            let profile = profile(None, area.as_deref());
            let role_config = RoleSettings { advisor: role_level.clone(), ..settings(role, "") };
            let expected = area
                .as_deref()
                .or(role_level.as_deref())
                .or(default_advisor(role));
            prop_assert_eq!(resolve_advisor(role, Some(&profile), &role_config), expected);
        }

        #[test]
        fn the_lowest_numbered_model_wins_in_any_order(
            mut tasks in proptest::collection::btree_map(1u32..1000, proptest::option::of("[a-z]{1,8}"), 0..8),
            reverse in any::<bool>(),
        ) {
            let expected = tasks.values().flatten().next().cloned();
            let mut list: Vec<_> = std::mem::take(&mut tasks).into_iter().collect();
            if reverse {
                list.reverse();
            }
            let got = model_of_tasks(list.iter().map(|(n, m)| (task(*n), m.as_deref())));
            prop_assert_eq!(got, expected.as_deref());
        }
    }
}
