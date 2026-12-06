use std::ffi::OsString;
use std::path::Path;

use fold_cli::claude_files::SETTINGS_FILE;
use fold_cli::claude_user::UserFiles;
use fold_core::layout::LOCAL_SETTINGS_FILE;
use fold_core::roles::HandoffAt;
use serde_json::Value;

/// The windows Claude Code's models have, which the hand-off check falls back to when nothing the session reads names its window.
pub const SMALL_WINDOW: u64 = 200_000;
pub const LARGE_WINDOW: u64 = 1_000_000;

/// Claude Code's auto-compact window setting, which takes precedence over every settings file.
const WINDOW_ENV: &str = "CLAUDE_CODE_AUTO_COMPACT_WINDOW";
/// The model Claude Code starts with when no `--model` names one; it comes before the `model` key of the settings files.
const MODEL_ENV: &str = "ANTHROPIC_MODEL";
/// The settings key of the model Claude Code starts with.
const MODEL_KEY: &str = "model";
/// The settings key of the auto-compact window, at the top level and in `modelSettings.<model id>`.
const WINDOW_KEY: &str = "autoCompactWindow";
const MODEL_SETTINGS_KEY: &str = "modelSettings";
/// The suffix of a model name that selects the model's 1M-token window, such as `opus[1m]`.
const LARGE_MARKER: &str = "[1m]";
/// The aliases of Claude Code that name a model family, which is one `-` part of the family's model ids (`opus` in `claude-opus-5-5`). `default`, `best` and `opusplan` name no one family, so they name no id here.
const FAMILY_ALIASES: [&str; 4] = ["sonnet", "opus", "haiku", "fable"];
/// Claude Code refuses an auto-compact window below 100k tokens.
const MIN_WINDOW: u64 = 100_000;

/// What the session's Claude Code reads about its context window outside the transcript: its environment and its settings files.
#[derive(Debug, Default)]
pub struct WindowSources {
    /// The value of [`WINDOW_ENV`].
    pub env_window: Option<String>,
    /// The value of [`MODEL_ENV`].
    pub env_model: Option<String>,
    /// The settings files that exist and parse, the most specific first: the project's local settings, its shared settings, then the user's.
    pub settings: Vec<Value>,
}

impl WindowSources {
    /// The sources of a session in the project at `root`, with the environment `var`. A settings file that is missing or does not parse is left out.
    pub fn read(root: &Path, var: impl Fn(&str) -> Option<OsString>) -> Self {
        let text = |name: &str| var(name).map(|value| value.to_string_lossy().into_owned());
        let user = UserFiles::from_vars(&var).map(|files| files.settings);
        let settings = [
            Some(root.join(LOCAL_SETTINGS_FILE)),
            Some(root.join(SETTINGS_FILE)),
            user,
        ]
        .into_iter()
        .flatten()
        .filter_map(|path| {
            let text = std::fs::read_to_string(path).ok()?;
            serde_json::from_str::<Value>(&text).ok()
        })
        .collect();
        Self {
            env_window: text(WINDOW_ENV),
            env_model: text(MODEL_ENV),
            settings,
        }
    }
}

/// The context window of a session whose newest model call used `model` and `context` tokens: the window its sources name, else [`assumed_window`].
pub fn session_window(sources: &WindowSources, model: Option<&str>, context: u64) -> u64 {
    named_window(sources, model).unwrap_or_else(|| assumed_window(context))
}

/// The window the sources name. The auto-compact window setting comes first, as Claude Code picks it: the environment's, else the first settings file that sets one, with the model's own `autoCompactWindow` under `modelSettings` before the file's top-level one. fold takes it as written, while Claude Code caps it at the model's own window. A setting of `auto`, or one Claude Code would refuse, names no window; then, as when nothing sets one, a 1M model of [`runs_large_model`] names [`LARGE_WINDOW`].
fn named_window(sources: &WindowSources, model: Option<&str>) -> Option<u64> {
    let set = |value: &Value| (!value.is_null()).then(|| value.clone());
    let setting = match &sources.env_window {
        Some(text) => Some(Value::from(text.as_str())),
        None => sources.settings.iter().find_map(|settings| {
            model
                .and_then(|model| set(&settings[MODEL_SETTINGS_KEY][model][WINDOW_KEY]))
                .or_else(|| set(&settings[WINDOW_KEY]))
        }),
    };
    setting
        .and_then(|value| compact_window(&value))
        .or_else(|| runs_large_model(sources, model?).then_some(LARGE_WINDOW))
}

/// Whether the session runs `model` with its 1M window: the model name ends in `[1m]`, or the model Claude Code starts with does and names `model`. That start model is [`MODEL_ENV`], else the `model` key of the first settings file that sets one. A `--model` flag overrides it and the hook cannot see the flag, so a start model that does not name the transcript's model says nothing: a wrong 1M window would hold the note back for good.
fn runs_large_model(sources: &WindowSources, model: &str) -> bool {
    let start = sources.env_model.as_deref().or_else(|| {
        sources
            .settings
            .iter()
            .find_map(|settings| settings[MODEL_KEY].as_str())
    });
    model.ends_with(LARGE_MARKER)
        || start
            .and_then(|start| start.strip_suffix(LARGE_MARKER))
            .is_some_and(|base| names_model(base, model))
}

/// Whether `name`, a model id or a family alias such as `opus`, names the model id `model`, such as `claude-opus-5-5`: it is the id, the id without its `-YYYYMMDD` date, or the alias of one of its `-` parts.
fn names_model(name: &str, model: &str) -> bool {
    let dated = model.strip_prefix(name).is_some_and(|rest| {
        rest.strip_prefix('-')
            .is_some_and(|date| date.len() == 8 && date.bytes().all(|byte| byte.is_ascii_digit()))
    });
    let family = FAMILY_ALIASES.contains(&name) && model.split('-').any(|part| part == name);
    model == name || dated || family
}

/// An auto-compact window as Claude Code takes it: a number of tokens, a bare number below 1000 as thousands (`200`), or a token count with a `k` or `m` suffix (`"500k"`). `None` for `auto`, any other value and a window below [`MIN_WINDOW`].
fn compact_window(value: &Value) -> Option<u64> {
    let thousands = |number: u64| {
        if number < 1000 {
            number.checked_mul(1000)
        } else {
            Some(number)
        }
    };
    let tokens = match value {
        Value::Number(number) => thousands(number.as_u64()?)?,
        Value::String(text) => {
            let text = text.trim();
            match text.parse::<u64>() {
                Ok(number) => thousands(number)?,
                Err(_) => HandoffAt::parse_tokens(text)?,
            }
        }
        _ => return None,
    };
    (tokens >= MIN_WINDOW).then_some(tokens)
}

/// The window of a session whose sources name none: [`SMALL_WINDOW`] while the context fits in it, else [`LARGE_WINDOW`].
pub fn assumed_window(context: u64) -> u64 {
    if context <= SMALL_WINDOW {
        SMALL_WINDOW
    } else {
        LARGE_WINDOW
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const OPUS: &str = "claude-opus-5-5";

    fn sources(settings: &[Value]) -> WindowSources {
        WindowSources {
            settings: settings.to_vec(),
            ..WindowSources::default()
        }
    }

    #[test]
    fn the_window_is_the_smallest_that_holds_the_context() {
        assert_eq!(assumed_window(1), SMALL_WINDOW);
        assert_eq!(assumed_window(SMALL_WINDOW), SMALL_WINDOW);
        assert_eq!(assumed_window(SMALL_WINDOW + 1), LARGE_WINDOW);
    }

    #[test]
    fn without_a_named_window_the_window_is_assumed_from_the_context() {
        let none = WindowSources::default();
        for context in [1, 170_000, SMALL_WINDOW, SMALL_WINDOW + 1, 900_000] {
            assert_eq!(
                session_window(&none, Some(OPUS), context),
                assumed_window(context)
            );
            assert_eq!(
                session_window(&none, None, context),
                assumed_window(context)
            );
        }
        let unrelated = sources(&[
            json!({"theme": "dark", "modelSettings": {"claude-sonnet-5-5": {"autoCompactWindow": 1_000_000}}}),
            json!({"autoCompactWindow": "auto"}),
            json!("not an object"),
        ]);
        assert_eq!(
            session_window(&unrelated, Some(OPUS), 200_000),
            SMALL_WINDOW
        );
        assert_eq!(session_window(&unrelated, None, 200_000), SMALL_WINDOW);
    }

    #[test]
    fn the_models_own_window_comes_before_the_top_level_one() {
        let user = json!({
            "autoCompactWindow": 300_000,
            "modelSettings": {OPUS: {"effortLevel": "high", "autoCompactWindow": 700_000}},
        });
        let user_only = sources(std::slice::from_ref(&user));
        assert_eq!(session_window(&user_only, Some(OPUS), 1), 700_000);
        assert_eq!(
            session_window(&user_only, Some("claude-haiku-5-5"), 1),
            300_000
        );
        assert_eq!(session_window(&user_only, None, 1), 300_000);
        let local = json!({"autoCompactWindow": "500k"});
        assert_eq!(
            session_window(&sources(&[local.clone(), user.clone()]), Some(OPUS), 1),
            500_000,
            "the first file that sets a window decides"
        );
        let auto = json!({"modelSettings": {OPUS: {"autoCompactWindow": "auto"}}});
        assert_eq!(
            session_window(&sources(&[auto, user.clone()]), Some(OPUS), 1),
            SMALL_WINDOW,
            "auto in a more specific file hides the user's window"
        );
        let local_model = json!({"modelSettings": {OPUS: {"autoCompactWindow": "1m"}}});
        assert_eq!(
            session_window(&sources(&[local_model, local, user]), Some(OPUS), 1),
            1_000_000,
            "the most specific file comes first"
        );
    }

    #[test]
    fn the_environment_comes_before_every_setting() {
        let mut both = sources(&[json!({"modelSettings": {OPUS: {"autoCompactWindow": 700_000}}})]);
        both.env_window = Some("400k".to_owned());
        assert_eq!(session_window(&both, Some(OPUS), 1), 400_000);
        both.env_window = Some("auto".to_owned());
        assert_eq!(session_window(&both, Some(OPUS), 1), SMALL_WINDOW);
        assert_eq!(session_window(&both, Some("opus[1m]"), 1), LARGE_WINDOW);
    }

    #[test]
    fn a_1m_model_name_names_the_large_window() {
        let none = WindowSources::default();
        assert_eq!(session_window(&none, Some("opus[1m]"), 1), LARGE_WINDOW);
        let env = WindowSources {
            env_model: Some("claude-opus-5-5[1m]".to_owned()),
            ..WindowSources::default()
        };
        assert_eq!(session_window(&env, Some(OPUS), 1), LARGE_WINDOW);
        let set = sources(&[json!({"autoCompactWindow": 500_000})]);
        assert_eq!(session_window(&set, Some("opus[1m]"), 1), 500_000);
    }

    #[test]
    fn a_1m_start_model_counts_only_when_it_names_the_sessions_model() {
        let settings = sources(&[json!({"model": "opus[1m]"})]);
        assert_eq!(session_window(&settings, Some(OPUS), 1), LARGE_WINDOW);
        assert_eq!(
            session_window(&settings, Some("claude-sonnet-5-5"), 1),
            SMALL_WINDOW,
            "a --model flag chose another model"
        );
        assert_eq!(session_window(&settings, None, 1), SMALL_WINDOW);
        let full = sources(&[json!({"model": "claude-opus-5-5[1m]"})]);
        assert_eq!(session_window(&full, Some(OPUS), 1), LARGE_WINDOW);
        let plain = sources(&[json!({"model": "opus"}), json!({"model": "opus[1m]"})]);
        assert_eq!(
            session_window(&plain, Some(OPUS), 1),
            SMALL_WINDOW,
            "the first file that sets a model decides"
        );
        let mut env = sources(&[json!({"model": "opus[1m]"})]);
        env.env_model = Some("opus".to_owned());
        assert_eq!(
            session_window(&env, Some(OPUS), 1),
            SMALL_WINDOW,
            "the environment comes before the settings"
        );
    }

    #[test]
    fn a_model_name_names_an_id_by_its_parts() {
        assert!(names_model("opus", OPUS));
        assert!(names_model(OPUS, OPUS));
        assert!(names_model("claude-opus-5-5", "claude-opus-5-5-20261101"));
        assert!(!names_model("opus", "claude-sonnet-5-5"));
        assert!(!names_model("op", OPUS));
        assert!(!names_model("claude-opus-5", OPUS), "another version");
        assert!(!names_model("", OPUS));
        assert!(!names_model("claude", OPUS));
        assert!(!names_model("5", OPUS));
        assert!(!names_model("default", OPUS));
        assert!(!names_model("claude-opus-5-5", "claude-opus-5-5-preview"));
    }

    #[test]
    fn a_window_takes_claude_codes_forms() {
        for (value, window) in [
            (json!(200_000), Some(200_000)),
            (json!(200), Some(200_000)),
            (json!("200"), Some(200_000)),
            (json!(" 500000 "), Some(500_000)),
            (json!("500k"), Some(500_000)),
            (json!("1m"), Some(1_000_000)),
            (json!("auto"), None),
            (json!(99), None),
            (json!(99_999), None),
            (json!("50k"), None),
            (json!(-1), None),
            (json!(1.5), None),
            (json!(true), None),
            (json!(null), None),
            (json!("big"), None),
            (json!(u64::MAX), Some(u64::MAX)),
        ] {
            assert_eq!(compact_window(&value), window, "{value}");
        }
    }

    #[test]
    fn the_sources_are_read_from_the_environment_and_the_settings_files() {
        let root = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join(".claude")).unwrap();
        std::fs::create_dir_all(home.path().join(".claude")).unwrap();
        std::fs::write(
            root.path().join(LOCAL_SETTINGS_FILE),
            r#"{"autoCompactWindow": 400000}"#,
        )
        .unwrap();
        std::fs::write(root.path().join(SETTINGS_FILE), "{not json").unwrap();
        std::fs::write(
            home.path().join(".claude/settings.json"),
            r#"{"autoCompactWindow": 900000}"#,
        )
        .unwrap();
        let home_dir = home.path().as_os_str().to_owned();
        let read = WindowSources::read(root.path(), |name| match name {
            "HOME" => Some(home_dir.clone()),
            WINDOW_ENV => Some(OsString::from("300k")),
            MODEL_ENV => Some(OsString::from("sonnet[1m]")),
            _ => None,
        });
        assert_eq!(read.env_window.as_deref(), Some("300k"));
        assert_eq!(read.env_model.as_deref(), Some("sonnet[1m]"));
        assert_eq!(
            read.settings,
            [
                json!({"autoCompactWindow": 400_000}),
                json!({"autoCompactWindow": 900_000})
            ]
        );
        let empty = WindowSources::read(root.path(), |_| None);
        assert_eq!(empty.env_window, None);
        assert_eq!(empty.settings, [json!({"autoCompactWindow": 400_000})]);
    }
}
