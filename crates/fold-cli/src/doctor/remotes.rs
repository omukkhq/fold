use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::time::Duration;

use fold_cli::daemon_client::{ClientConfig, DaemonClient, Response};
use fold_core::{ProjectConfig, ProjectPaths};
use hyper::Method;
use serde_json::json;

use super::Check;
use crate::commands::remote::{Reached, is_git_failure, remote_check_answer};
use crate::output;
use crate::shared_project::user_name;

const NAME: &str = "remote";

/// How long doctor waits for the daemon's test of one remote; Git's own limit on the network is longer, so a slow remote shows as one that does not answer.
const REMOTE_TIMEOUT: Duration = Duration::from_secs(30);

/// What the daemon's test of one remote gave.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Tested {
    /// The daemon's answer.
    Answer(Response),
    /// The daemon did not answer within [`REMOTE_TIMEOUT`].
    TimedOut,
    /// The connection to the daemon failed.
    NoAnswer,
}

/// One check for each remote of the project at `root`, which the daemon that answers on `socket` reads with `git ls-remote` as the user it runs as, whose SSH key, `known_hosts` file and Git configuration push and pull use. A project without remotes gets no check. `human` names the caller to the daemon.
pub(super) fn remote_checks(
    socket: Option<&Path>,
    slug: Option<&str>,
    root: &Path,
    human: Option<String>,
    runtime: &tokio::runtime::Runtime,
) -> Vec<Check> {
    let Ok(text) = std::fs::read_to_string(ProjectPaths::new(root).config()) else {
        return Vec::new();
    };
    let Ok(config) = ProjectConfig::from_toml(&text) else {
        return Vec::new();
    };
    if config.remotes.is_empty() {
        return Vec::new();
    }
    let Some(socket) = socket else {
        return vec![Check::ok(
            NAME,
            "no daemon answers on the socket; the remotes are tested while one does",
        )];
    };
    let Some(slug) = slug else {
        return vec![Check::ok(
            NAME,
            "the project is not registered, so the daemon does not test its remotes",
        )];
    };
    let owner = std::fs::metadata(socket)
        .ok()
        .map(|metadata| user_name(metadata.uid()));
    let client = DaemonClient::new(
        ClientConfig::running(socket.to_owned()),
        Some(human.unwrap_or_else(|| "doctor".to_owned())),
    );
    let path = format!("/api/v1/projects/{slug}/remotes/check");
    config
        .remotes
        .keys()
        .map(|name| {
            let body = json!({ "name": name });
            let tested = runtime.block_on(async {
                tokio::time::timeout(
                    REMOTE_TIMEOUT,
                    client.request(Method::POST, &path, Some(&body)),
                )
                .await
            });
            let tested = match tested {
                Ok(Ok(response)) => Tested::Answer(response),
                Ok(Err(_)) => Tested::NoAnswer,
                Err(_) => Tested::TimedOut,
            };
            remote_verdict(name, &tested, owner.as_deref())
        })
        .collect()
}

/// The check of the remote `name` for what its test gave. `owner` is the account that owns the daemon's socket, which names the daemon's user when the answer does not.
pub(crate) fn remote_verdict(name: &str, tested: &Tested, owner: Option<&str>) -> Check {
    let remote = format!("`{}`", output::escape_control(name));
    let user = |reached: Option<&str>| match reached.or(owner) {
        Some(user) => format!(
            "{}, the user the daemon runs as",
            output::escape_control(user)
        ),
        None => "the user the daemon runs as".to_owned(),
    };
    let response = match tested {
        Tested::Answer(response) => response,
        Tested::TimedOut => {
            return Check::warn(
                NAME,
                format!(
                    "{remote} did not answer within {} s; the daemon tests it as {}",
                    REMOTE_TIMEOUT.as_secs(),
                    user(None)
                ),
                format!(
                    "for {remote}: check that the daemon's machine reaches the remote; `fld push {}` shows Git's own error",
                    output::escape_control(name)
                ),
            );
        }
        Tested::NoAnswer => {
            return Check::warn(
                NAME,
                format!("the daemon stopped before it tested {remote}"),
                "run `fld doctor` again; `fld restart` starts the daemon again when it does not answer",
            );
        }
    };
    if response.is_success() {
        let Some(Reached {
            branch,
            user: found,
        }) = remote_check_answer(&response.body)
        else {
            return unreadable(&remote);
        };
        let head = match branch {
            Some(branch) => format!("its HEAD is on `{}`", output::escape_control(&branch)),
            None => "it has no HEAD branch yet".to_owned(),
        };
        return Check::ok(
            NAME,
            format!(
                "{remote} answers to {}, whose Git credentials push and pull use; {head}",
                user(found.as_deref())
            ),
        );
    }
    let refusal = response.refusal();
    let (Some(code), Some(message)) = (refusal.code, refusal.message) else {
        return unreadable(&remote);
    };
    let mut lines = message.lines().map(output::escape_control);
    let first = lines.next().unwrap_or_default();
    let fix = format!(
        "for {remote}: {}",
        refusal.hint.as_deref().map_or_else(
            || "run `fld doctor` again".to_owned(),
            output::escape_control
        )
    );
    let text = if is_git_failure(&code) {
        format!(
            "{remote} does not answer to {}: {code}: {first}",
            user(None)
        )
    } else {
        format!("the daemon did not test {remote}: {code}: {first}")
    };
    Check::warn(NAME, text, fix).with_log(lines.collect())
}

fn unreadable(remote: &str) -> Check {
    Check::warn(
        NAME,
        format!("the daemon answered the test of {remote} with a body fld cannot read"),
        "run `fld doctor` with the fld of the same version as the daemon; `fld restart` starts the daemon of this fld",
    )
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::super::Status;
    use super::*;

    fn answer(status: u16, body: Value) -> Tested {
        Tested::Answer(Response { status, body })
    }

    #[test]
    fn a_remote_the_daemon_reads_is_ok_and_names_the_daemon_user() {
        let check = remote_verdict(
            "origin",
            &answer(200, json!({"ok": true, "branch": "main", "user": "ana"})),
            Some("bob"),
        );
        assert_eq!(check.status, Status::Ok);
        assert_eq!(
            check.message,
            "`origin` answers to ana, the user the daemon runs as, whose Git credentials push and pull use; its HEAD is on `main`"
        );
        let check = remote_verdict(
            "empty",
            &answer(200, json!({"ok": true, "branch": null, "user": null})),
            Some("bob"),
        );
        assert_eq!(
            check.message,
            "`empty` answers to bob, the user the daemon runs as, whose Git credentials push and pull use; it has no HEAD branch yet"
        );
        let check = remote_verdict(
            "empty",
            &answer(200, json!({"ok": true, "branch": null, "user": null})),
            None,
        );
        assert!(
            check
                .message
                .starts_with("`empty` answers to the user the daemon runs as,"),
            "{}",
            check.message
        );
    }

    #[test]
    fn a_remote_the_daemon_cannot_read_warns_with_the_code_the_hint_and_git_output() {
        let check = remote_verdict(
            "origin",
            &answer(
                502,
                json!({"error": {
                    "code": "git_key_refused",
                    "message": "git ls-remote failed: the remote refused the SSH key:\ngit@host: Permission denied (publickey).",
                    "details": {"hint": "add the public key of bob to the remote"},
                }}),
            ),
            Some("bob"),
        );
        assert_eq!(check.status, Status::Warn);
        assert_eq!(
            check.message,
            "`origin` does not answer to bob, the user the daemon runs as: git_key_refused: git ls-remote failed: the remote refused the SSH key:"
        );
        assert_eq!(check.log, ["git@host: Permission denied (publickey)."]);
        assert_eq!(
            check.fix.as_deref(),
            Some("for `origin`: add the public key of bob to the remote")
        );
        let check = remote_verdict(
            "origin",
            &answer(
                400,
                json!({"error": {"code": "invalid_request", "message": "Git sync is off"}}),
            ),
            None,
        );
        assert_eq!(
            check.message,
            "the daemon did not test `origin`: invalid_request: Git sync is off"
        );
        assert_eq!(
            check.fix.as_deref(),
            Some("for `origin`: run `fld doctor` again")
        );
    }

    #[test]
    fn no_answer_a_slow_remote_and_an_unreadable_answer_are_warnings() {
        let check = remote_verdict("origin", &Tested::TimedOut, Some("bob"));
        assert_eq!(check.status, Status::Warn);
        assert_eq!(
            check.message,
            "`origin` did not answer within 30 s; the daemon tests it as bob, the user the daemon runs as"
        );
        assert!(check.fix.unwrap().contains("`fld push origin`"));
        let check = remote_verdict("origin", &Tested::NoAnswer, None);
        assert_eq!(check.status, Status::Warn);
        assert!(check.message.contains("stopped"), "{}", check.message);
        for tested in [
            answer(200, json!({"ok": true, "branch": 7})),
            answer(500, json!("oops")),
        ] {
            let check = remote_verdict("origin", &tested, None);
            assert_eq!(check.status, Status::Warn);
            assert!(check.message.contains("cannot read"), "{}", check.message);
        }
    }

    #[test]
    fn a_project_without_remotes_or_without_a_daemon_tests_nothing() {
        let runtime = crate::serve::current_thread_runtime().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        assert!(remote_checks(None, None, root, None, &runtime).is_empty());
        let paths = ProjectPaths::new(root);
        std::fs::create_dir_all(paths.fold_dir()).unwrap();
        std::fs::write(paths.config(), "lease_minutes = 9\n").unwrap();
        assert!(remote_checks(None, Some("app"), root, None, &runtime).is_empty());
        std::fs::write(
            paths.config(),
            "[remotes.origin]\nurl = \"/srv/a.git\"\nbranch = \"main\"\n",
        )
        .unwrap();
        for (socket, slug, words) in [
            (None, Some("app"), "no daemon answers"),
            (Some(root), None, "the project is not registered"),
        ] {
            let checks = remote_checks(socket, slug, root, None, &runtime);
            assert_eq!(checks.len(), 1);
            assert_eq!(checks[0].status, Status::Ok);
            assert!(
                checks[0].message.starts_with(words),
                "{}",
                checks[0].message
            );
        }
        // A socket that nobody listens on gives the stopped daemon's warning.
        let socket = dir.path().join("fold.sock");
        let checks = remote_checks(Some(&socket), Some("app"), root, None, &runtime);
        assert_eq!(checks.len(), 1);
        assert!(
            checks[0].message.contains("stopped"),
            "{}",
            checks[0].message
        );
    }
}
