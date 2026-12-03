use std::os::unix::fs::MetadataExt;
use std::path::Path;

use serde_json::Value;

use super::Check;
use super::push::get_json;
use crate::shared_project::{SharedError, SharedProject, SharedView};

const SOCKET_NAME: &str = "shared socket";
const SHARING_NAME: &str = "sharing";

/// Whether the daemon serves an own project to the folder's group, as the daemon reports what became of the project's `.fold/fold.sock`. `socket` is the daemon's socket, `slug` the project's registered slug.
pub(super) fn shared_socket_check(root: &Path, socket: Option<&Path>, slug: Option<&str>) -> Check {
    let group_writable = std::fs::metadata(root).is_ok_and(|metadata| metadata.mode() & 0o020 != 0);
    let state = match (socket, slug) {
        (Some(socket), Some(slug)) if group_writable => {
            get_json(socket, &format!("/api/v1/projects/{slug}/shared-socket"))
        }
        _ => None,
    };
    shared_socket_verdict(group_writable, state.as_ref())
}

/// `state` is the daemon's answer, `None` when no daemon answered or the project is not registered.
pub(super) fn shared_socket_verdict(group_writable: bool, state: Option<&Value>) -> Check {
    if !group_writable {
        return Check::ok(
            SOCKET_NAME,
            "not shared: the project folder is not group-writable",
        );
    }
    let Some(state) = state else {
        return Check::ok(
            SOCKET_NAME,
            "the daemon does not answer for the project, so it serves no shared socket now",
        );
    };
    let restart = "run fld restart";
    match state["state"].as_str() {
        Some("serving") => Check::ok(
            SOCKET_NAME,
            "the daemon serves the project to the folder's group through .fold/fold.sock",
        ),
        Some("not_shared") => Check::warn(
            SOCKET_NAME,
            "the folder is group-writable, but [sharing] in daemon.toml leaves the project out, so no other user reaches it",
            "change [sharing] in daemon.toml and run fld restart, or remove group write from the folder",
        ),
        Some("path_too_long") => Check::warn(
            SOCKET_NAME,
            "the path of .fold/fold.sock is too long for a socket, so no other user reaches the project",
            "move the project to a shorter path",
        ),
        Some("another_daemon") => Check::warn(
            SOCKET_NAME,
            "another daemon answers on .fold/fold.sock, so this daemon serves no shared socket",
            format!("stop the other daemon, then {restart}"),
        ),
        Some("unsupported") => Check::warn(
            SOCKET_NAME,
            "the folder is group-writable, but fold shares a project only on Linux, so no other user reaches it",
            "use a Linux host to share the project, or remove group write from the folder",
        ),
        Some("failed") => Check::warn(
            SOCKET_NAME,
            format!(
                "the daemon could not make .fold/fold.sock: {}",
                state["reason"].as_str().unwrap_or("unknown error")
            ),
            format!("check the permissions of the folder .fold, then {restart}"),
        ),
        _ => Check::warn(
            SOCKET_NAME,
            "the daemon gave no state of the shared socket that this fld knows",
            format!("{restart}, so the daemon runs this fld"),
        ),
    }
}

/// The project of another user: which user's daemon serves it, through which socket and as which human, or why fld does not reach it.
pub(super) fn sharing_verdict(
    shared: &SharedProject,
    view: &Result<SharedView, SharedError>,
) -> Check {
    match view {
        Ok(view) => Check::ok(SHARING_NAME, shared.served_line(view)),
        Err(error) => Check::fail(
            SHARING_NAME,
            error.to_string(),
            error
                .hint()
                .unwrap_or("ask the owner of the project to run fld doctor"),
        ),
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use serde_json::json;

    use super::super::Status;
    use super::*;

    #[test]
    fn the_shared_socket_check_names_why_a_group_writable_project_has_none() {
        let shown = |writable, state: Option<Value>| {
            let check = shared_socket_verdict(writable, state.as_ref());
            (check.status, check.message, check.fix)
        };
        assert_eq!(
            shown(false, Some(json!({"state": "serving"}))),
            (
                Status::Ok,
                "not shared: the project folder is not group-writable".to_owned(),
                None
            )
        );
        assert_eq!(shown(true, None).0, Status::Ok);
        assert_eq!(
            shown(true, Some(json!({"state": "serving"}))),
            (
                Status::Ok,
                "the daemon serves the project to the folder's group through .fold/fold.sock"
                    .to_owned(),
                None
            )
        );
        assert_eq!(
            shown(true, Some(json!({"state": "not_shared"}))),
            (
                Status::Warn,
                "the folder is group-writable, but [sharing] in daemon.toml leaves the project out, so no other user reaches it".to_owned(),
                Some("change [sharing] in daemon.toml and run fld restart, or remove group write from the folder".to_owned())
            )
        );
        assert_eq!(
            shown(true, Some(json!({"state": "path_too_long"}))),
            (
                Status::Warn,
                "the path of .fold/fold.sock is too long for a socket, so no other user reaches the project".to_owned(),
                Some("move the project to a shorter path".to_owned())
            )
        );
        assert_eq!(
            shown(true, Some(json!({"state": "unsupported"}))),
            (
                Status::Warn,
                "the folder is group-writable, but fold shares a project only on Linux, so no other user reaches it".to_owned(),
                Some("use a Linux host to share the project, or remove group write from the folder".to_owned())
            )
        );
        assert_eq!(
            shown(true, Some(json!({"state": "another_daemon"}))).2,
            Some("stop the other daemon, then run fld restart".to_owned())
        );
        assert_eq!(
            shown(
                true,
                Some(json!({"state": "failed", "reason": "permission denied"}))
            )
            .1,
            "the daemon could not make .fold/fold.sock: permission denied"
        );
        assert_eq!(shown(true, Some(json!({"state": "new"}))).0, Status::Warn);
    }

    #[test]
    fn the_sharing_check_names_the_owner_socket_and_human_or_fails_with_the_reason() {
        let shared = SharedProject {
            root: PathBuf::from("/srv/app"),
            socket: PathBuf::from("/srv/app/.fold/fold.sock"),
            owner: "omukk".to_owned(),
            owner_uid: 1000,
        };
        let view = SharedView {
            slug: "app".to_owned(),
            name: "App".to_owned(),
            owner: "omukk".to_owned(),
            human: "pptx704".to_owned(),
        };
        let check = sharing_verdict(&shared, &Ok(view));
        assert_eq!(check.status, Status::Ok);
        assert_eq!(
            check.message,
            "shared: omukk's daemon serves this project through /srv/app/.fold/fold.sock; you act as pptx704"
        );
        let missing = sharing_verdict(
            &shared,
            &Err(SharedError::DaemonNotRunning {
                owner: "omukk".to_owned(),
                socket: shared.socket.clone(),
            }),
        );
        assert_eq!(missing.status, Status::Fail);
        assert_eq!(
            missing.message,
            "omukk's daemon does not run, so nothing answers on /srv/app/.fold/fold.sock"
        );
        assert_eq!(
            missing.fix.as_deref(),
            Some("ask the owner to start fold, such as with fld setup")
        );
    }
}
