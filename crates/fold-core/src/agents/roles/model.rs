use super::Role;
use super::profile::AreaProfile;
use crate::config::RoleSettings;
use crate::ids::TaskId;

/// The model a task worker gets when no level above the default sets one.
pub const DEFAULT_TASK_WORKER_MODEL: &str = "claude-sonnet-5-5";

/// The model a reviewer, an area lead or the review lead gets when no level above the default sets one.
pub const DEFAULT_LEAD_MODEL: &str = "claude-opus-5-5";

/// The built-in model of `role`. The supervised main has none: it runs with Claude Code's own choice.
pub fn default_model(role: Role) -> Option<&'static str> {
    match role {
        Role::TaskWorker => Some(DEFAULT_TASK_WORKER_MODEL),
        Role::Reviewer | Role::AreaLead | Role::ReviewLead => Some(DEFAULT_LEAD_MODEL),
        Role::Main => None,
    }
}

/// The first value that is set: the one place that decides which level of a model wins, from the highest level to the lowest.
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

    fn profile(model: Option<&str>) -> AreaProfile {
        AreaProfile {
            model: model.map(str::to_owned),
            ..AreaProfile::default()
        }
    }

    fn task(number: u32) -> TaskId {
        TaskId::try_from_db(i64::from(number)).unwrap()
    }

    #[test]
    fn each_level_wins_over_the_ones_below_it() {
        let role = settings(Role::TaskWorker, "[roles.task_worker]\nmodel = \"role\"\n");
        let area = profile(Some("area"));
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
            let area = profile(levels[2].as_deref());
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
