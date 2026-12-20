use std::path::Path;

use fold_core::Timestamp;
use fold_core::recovery::RESET_UNKNOWN;
use serde_json::Value;

use super::Check;
use super::push::get_json;
use crate::output;

const NAME: &str = "workers";

/// The words in which Claude Code's own messages and the API's errors say that it is not signed in, such as `Not logged in · Please run /login` or `"type":"authentication_error"`, in lower case. Each is a phrase, so a path such as `src/routes/login.tsx` or another program's token in a process's stderr does not match.
const SIGN_IN_WORDS: [&str; 10] = [
    "run /login",
    "not logged in",
    "invalid api key",
    "oauth token has expired",
    "oauth token revoked",
    "oauth token has been revoked",
    "oauth access token is invalid",
    "failed to authenticate",
    "authentication_error",
    "invalid x-api-key",
];

/// What a person does about a login that the API refuses.
const LOGIN_FIX: &str = "for default, run `claude auth login`. For a native login on Linux, run `fld account login <new-name>`, then `fld account use <new-name>` in the project. For a setup token, use `fld account update <name>`";

/// Which workers of the project cannot work for a reason outside fold, as the running daemon knows them. `socket` is the socket of a daemon that answers, `slug` the project's registered slug and `started_at` the daemon's start, when it reports one.
pub(super) fn workers_check(
    socket: Option<&Path>,
    slug: Option<&str>,
    started_at: Option<Timestamp>,
) -> Check {
    let Some(slug) = slug else {
        return Check::ok(NAME, "the project is not registered, so it has no workers");
    };
    let Some(socket) = socket else {
        return Check::ok(NAME, "the daemon does not answer, so fold reads no workers");
    };
    workers_verdict(
        get_json(socket, &format!("/api/v1/projects/{slug}/workers")).as_ref(),
        started_at,
    )
}

/// Whether Claude Code's error of a turn says that it is not signed in.
pub(crate) fn is_sign_in_error(text: &str) -> bool {
    let text = text.to_lowercase();
    SIGN_IN_WORDS.iter().any(|words| text.contains(words))
}

/// The workers of one kind of failure: those whose error came after the daemon's start, and those whose error came before it. A worker keeps its error over a restart until a turn ends without one, so an error from before the start may already be fixed.
#[derive(Default)]
struct Failures {
    current: Vec<String>,
    before: Vec<String>,
}

impl Failures {
    fn push(&mut self, name: String, before_start: bool) {
        if before_start {
            self.before.push(name);
        } else {
            self.current.push(name);
        }
    }
}

/// `list` is the daemon's worker list, `None` when the daemon gave none. A stopped worker runs no turn, so it is left out. A worker whose turn waits for a working login (`waits_for` is `login`) is named as waiting, whatever its error says. An error from before `started_at` is stated with that time and gives no fix, since a daemon start runs the worker again. Only the workers' names are shown, never Claude Code's error text.
pub(crate) fn workers_verdict(list: Option<&Value>, started_at: Option<Timestamp>) -> Check {
    let Some(list) = list else {
        return Check::ok(NAME, "the daemon gave no worker list");
    };
    let mut waiting = Vec::new();
    let mut limited = Vec::new();
    let mut signed_out = Failures::default();
    let mut unreachable = Failures::default();
    for worker in list["workers"].as_array().into_iter().flatten() {
        if worker["state"].as_str() == Some("stopped") {
            continue;
        }
        let Some(name) = worker["name"].as_str().map(output::escape_control) else {
            continue;
        };
        let before_start = started_at.is_some_and(|start| {
            worker["last_error_at"]
                .as_i64()
                .is_some_and(|at| at < start.as_millis())
        });
        if worker["waits_for"].as_str() == Some("login") {
            waiting.push(name);
        } else if worker["waits_for"].as_str() == Some("usage_limit") {
            let reset = match (
                worker["wait_reset"].as_str(),
                worker["wait_resets_at"]
                    .as_i64()
                    .and_then(|at| Timestamp::from_millis(at).ok()),
            ) {
                (Some(reset), _) => format!("resets {}", output::escape_control(reset)),
                (None, Some(at)) => format!("resets at {}", output::local_time(at)),
                (None, None) => RESET_UNKNOWN.to_owned(),
            };
            limited.push(format!("{name} ({reset})"));
        } else if worker["last_error"].as_str().is_some_and(is_sign_in_error) {
            signed_out.push(name, before_start);
        } else if worker["model_unreachable"].as_bool() == Some(true) {
            unreachable.push(name, before_start);
        }
    }
    let mut parts = Vec::new();
    let mut fixes = Vec::new();
    if !limited.is_empty() {
        parts.push(format!(
            "the turns of {} wait at a usage limit, and fold runs them again after the reset",
            limited.join(", ")
        ));
    }
    if !waiting.is_empty() {
        parts.push(format!(
            "the turns of {} wait for a working login, because the API refused it",
            waiting.join(", ")
        ));
        fixes.push(LOGIN_FIX);
    }
    if !signed_out.current.is_empty() {
        parts.push(format!(
            "the last turn of {} failed because Claude Code is not signed in",
            signed_out.current.join(", ")
        ));
        if fixes.is_empty() {
            fixes.push(LOGIN_FIX);
        }
    }
    if !unreachable.current.is_empty() {
        parts.push(format!(
            "the turns of {} fail before they reach the model",
            unreachable.current.join(", ")
        ));
        fixes.push("check the Claude Code sign-in, model and usage limit");
    }
    let mut before = Vec::new();
    if !signed_out.before.is_empty() {
        before.push(format!(
            "the last turn of {} failed because Claude Code was not signed in",
            signed_out.before.join(", ")
        ));
    }
    if !unreachable.before.is_empty() {
        before.push(format!(
            "the turns of {} failed before they reached the model",
            unreachable.before.join(", ")
        ));
    }
    if let (false, Some(start)) = (before.is_empty(), started_at) {
        parts.push(format!(
            "before the daemon started at {start}, {}",
            before.join(", and ")
        ));
    }
    if parts.is_empty() {
        return Check::ok(
            NAME,
            "no worker's last turn failed to sign in or to reach the model",
        );
    }
    if fixes.is_empty() {
        return Check::ok(NAME, parts.join("; "));
    }
    Check::warn(NAME, parts.join("; "), fixes.join("; "))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::super::Status;
    use super::*;

    fn at(millis: i64) -> Timestamp {
        Timestamp::from_millis(millis).unwrap()
    }

    #[test]
    fn claude_codes_sign_in_messages_count_as_sign_in_errors() {
        for text in [
            "Not logged in · Please run /login",
            "Invalid API key · Please run /login",
            "OAuth token revoked · Please run /login",
            "OAuth token has expired. Please obtain a new token or refresh your existing token.",
            "Failed to authenticate. API Error: 401 OAuth access token is invalid.",
            "Failed to authenticate: OAuth token revoked",
            r#"API Error: 401 {"type":"error","error":{"type":"authentication_error","message":"invalid x-api-key"}}"#,
        ] {
            assert!(is_sign_in_error(text), "{text}");
        }
        for text in [
            "API Error: 529 Overloaded",
            "Error: Cannot find module './src/routes/login.tsx'",
            "fetch failed: https://app.example.com/login returned 500",
            "[github] the GitHub OAuth token in GITHUB_TOKEN is missing; run gh auth login",
        ] {
            assert!(!is_sign_in_error(text), "{text}");
        }
    }

    #[test]
    fn workers_that_cannot_sign_in_or_reach_the_model_are_named_without_their_error() {
        assert_eq!(workers_verdict(None, None).status, Status::Ok);
        assert_eq!(
            workers_verdict(None, None).message,
            "the daemon gave no worker list"
        );
        let list = json!({"workers": [
            {"name": "web-worker", "state": "idle", "last_error": "Not logged in · Please run /login", "last_error_at": 2_000, "model_unreachable": true},
            {"name": "api-worker", "state": "failed", "last_error": "API Error: 529", "last_error_at": 2_000, "model_unreachable": true},
            {"name": "old-worker", "state": "stopped", "last_error": "Not logged in · Please run /login", "last_error_at": 2_000, "model_unreachable": false},
            {"name": "fine", "state": "working", "last_error": null, "last_error_at": null, "model_unreachable": false},
        ]});
        let check = workers_verdict(Some(&list), Some(at(1_000)));
        assert_eq!(check.status, Status::Warn);
        assert_eq!(
            check.message,
            "the last turn of web-worker failed because Claude Code is not signed in; the turns of api-worker fail before they reach the model"
        );
        assert!(!check.message.contains("/login"));
        let fix = check.fix.unwrap();
        assert!(
            fix.contains("`fld account update <name>`")
                && fix.contains("`claude auth login`")
                && fix.contains("`fld account login <new-name>`")
                && fix.contains("`fld account use <new-name>`")
                && fix.contains("usage limit"),
            "{fix}"
        );
        assert_eq!(workers_verdict(Some(&list), None).status, Status::Warn);
        let calm = json!({"workers": [{"name": "fine", "state": "idle", "last_error": null, "model_unreachable": false}]});
        assert_eq!(workers_verdict(Some(&calm), None).status, Status::Ok);
        assert_eq!(workers_check(None, None, None).status, Status::Ok);
        assert_eq!(
            workers_check(None, Some("demo"), None).message,
            "the daemon does not answer, so fold reads no workers"
        );
    }

    #[test]
    fn an_error_from_before_the_daemons_start_names_that_time_and_gives_no_fix() {
        let start = at(1_790_000_000_000);
        let list = json!({"workers": [
            {"name": "web-worker", "state": "idle", "last_error": "Not logged in · Please run /login", "last_error_at": 1_789_999_999_000_i64, "model_unreachable": true},
            {"name": "api-worker", "state": "idle", "last_error": "API Error: 529", "last_error_at": 1_789_999_999_000_i64, "model_unreachable": true},
        ]});
        let check = workers_verdict(Some(&list), Some(start));
        assert_eq!(check.status, Status::Ok);
        assert_eq!(
            check.message,
            format!(
                "before the daemon started at {start}, the last turn of web-worker failed because Claude Code was not signed in, and the turns of api-worker failed before they reached the model"
            )
        );
        assert_eq!(check.fix, None);

        let mixed = json!({"workers": [
            {"name": "web-worker", "state": "idle", "last_error": "Not logged in · Please run /login", "last_error_at": 1_789_999_999_000_i64, "model_unreachable": false},
            {"name": "api-worker", "state": "idle", "last_error": "Invalid API key · Please run /login", "last_error_at": 1_790_000_000_500_i64, "model_unreachable": false},
        ]});
        let check = workers_verdict(Some(&mixed), Some(start));
        assert_eq!(check.status, Status::Warn);
        assert_eq!(
            check.message,
            format!(
                "the last turn of api-worker failed because Claude Code is not signed in; before the daemon started at {start}, the last turn of web-worker failed because Claude Code was not signed in"
            )
        );
        assert_eq!(check.fix.as_deref(), Some(LOGIN_FIX));
    }

    #[test]
    fn a_worker_at_a_usage_limit_names_its_reset_or_says_it_is_unknown() {
        let list = json!({"workers": [
            {"name": "web-lead", "state": "idle", "waits_for": "usage_limit", "wait_reset": "Mon 12:00am", "wait_resets_at": null, "model_unreachable": false},
            {"name": "reviewer-1", "state": "idle", "waits_for": "usage_limit", "wait_reset": null, "wait_resets_at": null, "model_unreachable": false},
        ]});
        let check = workers_verdict(Some(&list), None);
        assert_eq!(check.status, Status::Ok, "a wait is no fault");
        assert_eq!(
            check.message,
            "the turns of web-lead (resets Mon 12:00am), reviewer-1 (Reset time unknown) wait at a usage limit, and fold runs them again after the reset"
        );
        let known = json!({"workers": [
            {"name": "reviewer-1", "state": "idle", "waits_for": "usage_limit", "wait_reset": null, "wait_resets_at": 1_790_000_000_000_i64, "model_unreachable": false},
        ]});
        let check = workers_verdict(Some(&known), None);
        assert!(
            check.message.contains(&format!(
                "reviewer-1 (resets at {})",
                output::local_time(at(1_790_000_000_000))
            )),
            "{}",
            check.message
        );
    }

    #[test]
    fn a_worker_that_waits_for_a_working_login_is_named_as_waiting() {
        let start = at(1_790_000_000_000);
        let list = json!({"workers": [
            {"name": "web-lead", "state": "idle", "last_error": "Failed to authenticate. API Error: 401 OAuth access token is invalid.", "last_error_at": 1_789_999_999_000_i64, "model_unreachable": false, "waits_for": "login"},
            {"name": "api-lead", "state": "idle", "last_error": "Some wording fold does not know", "last_error_at": 1_790_000_000_500_i64, "model_unreachable": false, "waits_for": "login"},
            {"name": "web-worker", "state": "idle", "last_error": "Not logged in · Please run /login", "last_error_at": 1_790_000_000_500_i64, "model_unreachable": false, "waits_for": null},
        ]});
        let check = workers_verdict(Some(&list), Some(start));
        assert_eq!(check.status, Status::Warn);
        assert_eq!(
            check.message,
            "the turns of web-lead, api-lead wait for a working login, because the API refused it; the last turn of web-worker failed because Claude Code is not signed in"
        );
        assert_eq!(check.fix.as_deref(), Some(LOGIN_FIX), "one fix for both");
    }
}
