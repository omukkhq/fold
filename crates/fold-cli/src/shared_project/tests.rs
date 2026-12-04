use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixListener;
use std::sync::{Arc, Mutex};

use tempfile::TempDir;

use super::*;

const OWNER: u32 = 1000;
const PEER: u32 = 1001;

fn file(uid: u32) -> Entry {
    Entry {
        kind: Kind::File,
        uid,
    }
}

fn socket(uid: u32) -> Entry {
    Entry {
        kind: Kind::Socket,
        uid,
    }
}

fn dir(uid: u32) -> Entry {
    Entry {
        kind: Kind::Dir,
        uid,
    }
}

fn facts(socket: Option<Entry>) -> Facts {
    Facts {
        caller_uid: PEER,
        root_uid: OWNER,
        fold_dir: Some(dir(OWNER)),
        db: file(OWNER),
        socket,
        socket_path_len: 40,
        group_writable: true,
        host_shares: true,
    }
}

fn refused(reason: Refusal) -> Route {
    Route::Refused {
        owner_uid: OWNER,
        reason,
    }
}

#[test]
fn the_callers_own_project_keeps_its_own_daemon() {
    let own = Facts {
        caller_uid: OWNER,
        socket: None,
        group_writable: false,
        ..facts(None)
    };
    assert_eq!(route(&own), Route::Own);
    assert_eq!(
        route(&Facts {
            db: Entry {
                kind: Kind::Symlink,
                uid: OWNER,
            },
            ..own
        }),
        Route::Own
    );
}

#[test]
fn a_project_of_another_uid_goes_through_the_owners_socket() {
    assert_eq!(
        route(&facts(Some(socket(OWNER)))),
        Route::Shared { owner_uid: OWNER }
    );
}

#[test]
fn a_socket_that_the_owner_of_the_database_does_not_own_is_refused() {
    assert_eq!(
        route(&facts(Some(socket(PEER)))),
        refused(Refusal::ForeignSocket { uid: PEER })
    );
    assert_eq!(
        route(&facts(Some(socket(0)))),
        refused(Refusal::ForeignSocket { uid: 0 })
    );
}

#[test]
fn anything_but_a_socket_at_the_socket_path_is_refused() {
    for kind in [Kind::Symlink, Kind::File, Kind::Other] {
        assert_eq!(
            route(&facts(Some(Entry { kind, uid: OWNER }))),
            refused(Refusal::NotASocket),
            "{kind:?}"
        );
    }
}

#[test]
fn a_host_that_is_not_linux_refuses_a_project_of_another_uid_but_not_the_callers_own() {
    let elsewhere = Facts {
        host_shares: false,
        ..facts(Some(socket(OWNER)))
    };
    assert_eq!(route(&elsewhere), refused(Refusal::HostNotLinux));
    assert_eq!(
        route(&Facts {
            socket: None,
            group_writable: false,
            socket_path_len: MAX_SOCKET_PATH + 1,
            ..elsewhere
        }),
        refused(Refusal::HostNotLinux)
    );
    assert_eq!(
        route(&Facts {
            caller_uid: OWNER,
            ..elsewhere
        }),
        Route::Own
    );
    assert_eq!(
        route(&Facts {
            db: Entry {
                kind: Kind::Symlink,
                uid: OWNER,
            },
            ..elsewhere
        }),
        refused(Refusal::DatabaseNotAFile)
    );
    assert_eq!(
        route(&Facts {
            fold_dir: None,
            ..elsewhere
        }),
        refused(Refusal::ForeignFolder)
    );
}

#[test]
fn a_folder_without_group_write_is_not_shared() {
    let closed = Facts {
        group_writable: false,
        ..facts(Some(socket(OWNER)))
    };
    assert_eq!(route(&closed), refused(Refusal::NotShared));
}

#[test]
fn a_socket_path_longer_than_107_bytes_is_refused() {
    assert_eq!(MAX_SOCKET_PATH, 107);
    let long = |len| Facts {
        socket_path_len: len,
        ..facts(None)
    };
    assert_eq!(route(&long(MAX_SOCKET_PATH)), refused(Refusal::NoSocket));
    assert_eq!(
        route(&long(MAX_SOCKET_PATH + 1)),
        refused(Refusal::PathTooLong)
    );
}

#[test]
fn a_shared_folder_without_a_socket_has_no_daemon_that_serves_it() {
    assert_eq!(route(&facts(None)), refused(Refusal::NoSocket));
}

#[test]
fn a_database_that_is_no_plain_file_of_another_uid_is_refused() {
    for kind in [Kind::Symlink, Kind::Socket, Kind::Other] {
        let odd = Facts {
            db: Entry { kind, uid: OWNER },
            ..facts(Some(socket(OWNER)))
        };
        assert_eq!(route(&odd), refused(Refusal::DatabaseNotAFile), "{kind:?}");
    }
}

#[test]
fn a_project_folder_or_fold_folder_of_another_uid_than_the_database_is_refused() {
    let shared = facts(Some(socket(OWNER)));
    for odd in [
        Facts {
            root_uid: PEER,
            ..shared
        },
        Facts {
            fold_dir: Some(dir(PEER)),
            ..shared
        },
        Facts {
            fold_dir: Some(Entry {
                kind: Kind::Symlink,
                uid: OWNER,
            }),
            ..shared
        },
        Facts {
            fold_dir: None,
            ..shared
        },
    ] {
        assert_eq!(route(&odd), refused(Refusal::ForeignFolder), "{odd:?}");
    }
}

fn shown(error: &SharedError) -> (String, Option<&str>, Option<String>) {
    (
        error.to_string(),
        error.code(),
        error.hint().map(str::to_owned),
    )
}

fn refusal_error(reason: Refusal) -> SharedError {
    SharedError::Refused {
        owner: "omukk".to_owned(),
        root: PathBuf::from("/srv/app"),
        socket: PathBuf::from("/srv/app/.fold/fold.sock"),
        reason,
    }
}

#[test]
fn each_refusal_names_the_owner_with_its_code_and_hint() {
    assert_eq!(
        shown(&refusal_error(Refusal::NotShared)),
        (
            "omukk does not share the project in /srv/app: its folder is not group-writable"
                .to_owned(),
            Some("project_not_shared"),
            Some(
                "ask the owner to make the project folder group-writable, such as with chmod g+w"
                    .to_owned()
            ),
        )
    );
    assert_eq!(
        shown(&refusal_error(Refusal::HostNotLinux)),
        (
            "fold shares a project only on Linux, so fld on this host cannot use the project of omukk in /srv/app".to_owned(),
            Some("project_not_shared"),
            Some("use the project on a Linux host, or ask the owner for a copy".to_owned()),
        )
    );
    assert_eq!(
        shown(&refusal_error(Refusal::PathTooLong)),
        (
            format!(
                "omukk's daemon cannot serve the project in /srv/app to other users: the socket path /srv/app/.fold/fold.sock is longer than {MAX_SOCKET_PATH} bytes"
            ),
            Some("project_not_shared"),
            Some("ask the owner to move the project to a shorter path".to_owned()),
        )
    );
    assert_eq!(
        shown(&refusal_error(Refusal::NoSocket)),
        (
            "omukk's daemon does not serve the project in /srv/app: it does not run, or omukk's sharing settings leave the project out".to_owned(),
            Some("daemon_unreachable"),
            Some("ask the owner to start fold and to check [sharing] in daemon.toml".to_owned()),
        )
    );
    assert_eq!(
        shown(&refusal_error(Refusal::NotASocket)),
        (
            "fld does not connect to /srv/app/.fold/fold.sock: it is not a socket, and omukk owns the project in /srv/app".to_owned(),
            Some("project_not_shared"),
            Some("ask the owner to remove the file and run fld restart".to_owned()),
        )
    );
    let foreign_socket = refusal_error(Refusal::ForeignSocket { uid: u32::MAX - 7 });
    let foreign = shown(&foreign_socket);
    assert_eq!(
        foreign.0,
        format!(
            "fld does not connect to /srv/app/.fold/fold.sock: it belongs to uid {}, not to omukk, who owns the project in /srv/app",
            u32::MAX - 7
        )
    );
    assert_eq!(foreign.1, Some("project_not_shared"));
    assert_eq!(
        shown(&refusal_error(Refusal::DatabaseNotAFile)).0,
        "fld does not use the project in /srv/app: its .fold/fold.db belongs to omukk but is not a plain file"
    );
    assert_eq!(
        shown(&refusal_error(Refusal::ForeignFolder)),
        (
            "fld does not use the project in /srv/app: its .fold/fold.db belongs to omukk, but the folder or its .fold does not, or .fold is not a folder".to_owned(),
            Some("project_not_shared"),
            Some("ask the owner to run fld doctor".to_owned()),
        )
    );
}

#[test]
fn the_daemon_and_command_errors_name_the_owner() {
    let host = SharedError::HostCommand {
        owner: "omukk".to_owned(),
        root: PathBuf::from("/srv/app"),
        command: "serve",
    };
    assert_eq!(
        shown(&host),
        (
            "only omukk, who owns the project in /srv/app, runs fld serve there".to_owned(),
            Some("shared_command_refused"),
            Some("run the command as the owner, or outside the owner's project folder".to_owned()),
        )
    );
    let down = SharedError::DaemonNotRunning {
        owner: "omukk".to_owned(),
        socket: PathBuf::from("/srv/app/.fold/fold.sock"),
    };
    assert_eq!(
        shown(&down),
        (
            "omukk's daemon does not run, so nothing answers on /srv/app/.fold/fold.sock"
                .to_owned(),
            Some("daemon_unreachable"),
            Some("ask the owner to start fold, such as with fld setup".to_owned()),
        )
    );
    let not_you = SharedError::NotSharedWithYou {
        owner: "omukk".to_owned(),
        message: "this project is not shared with this account".to_owned(),
        hint: Some("ask the owner".to_owned()),
    };
    assert_eq!(
        shown(&not_you),
        (
            "omukk does not share the project with your account: this project is not shared with this account".to_owned(),
            Some("project_not_shared"),
            Some("ask the owner".to_owned()),
        )
    );
    let command = SharedError::CommandRefused {
        owner: "omukk".to_owned(),
        message: "a human on a shared project socket cannot run this command".to_owned(),
    };
    assert_eq!(
        shown(&command),
        (
            "you cannot run this command in a project that omukk shares with you: a human on a shared project socket cannot run this command".to_owned(),
            Some("shared_command_refused"),
            Some("ask the owner of the project to run it".to_owned()),
        )
    );
}

/// A project folder in a temporary folder whose database this process's uid owns, so a caller of another uid sees it as another user's project.
fn project(mode: u32) -> TempDir {
    let dir = TempDir::new().unwrap();
    std::fs::create_dir(dir.path().join(".fold")).unwrap();
    std::fs::write(dir.path().join(".fold/fold.db"), b"").unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(mode)).unwrap();
    dir
}

fn me() -> u32 {
    caller_uid()
}

/// A daemon stand-in on the project's socket: it answers each request by its request line and keeps every request head it read.
struct FakeDaemon {
    heads: Arc<Mutex<Vec<String>>>,
    _thread: std::thread::JoinHandle<()>,
}

impl FakeDaemon {
    fn serve(listener: UnixListener, answers: Vec<(&'static str, u16, &'static str)>) -> Self {
        let heads = Arc::new(Mutex::new(Vec::new()));
        let kept = Arc::clone(&heads);
        let thread = std::thread::spawn(move || {
            for stream in listener.incoming().take(answers.len()) {
                let mut stream = stream.unwrap();
                let mut head = Vec::new();
                let mut byte = [0u8; 1];
                while !head.ends_with(b"\r\n\r\n") && stream.read(&mut byte).unwrap() == 1 {
                    head.push(byte[0]);
                }
                let head = String::from_utf8(head).unwrap();
                let line = head.lines().next().unwrap_or_default().to_owned();
                let (status, body) = answers
                    .iter()
                    .find(|(start, _, _)| line.starts_with(start))
                    .map_or((404, "{}"), |(_, status, body)| (*status, *body));
                kept.lock().unwrap().push(head);
                write!(
                    stream,
                    "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
            }
        });
        Self {
            heads,
            _thread: thread,
        }
    }

    fn heads(&self) -> Vec<String> {
        self.heads.lock().unwrap().clone()
    }
}

const SHARED_PROJECT: (&str, u16, &str) = (
    "GET /api/v1/shared-project ",
    200,
    r#"{"slug":"app","name":"App","owner":"omukk","human":"pptx704"}"#,
);

#[test]
fn a_project_of_another_uid_is_asked_on_its_socket_without_a_human_header() {
    let dir = project(0o775);
    let listener = UnixListener::bind(dir.path().join(".fold/fold.sock")).unwrap();
    let daemon = FakeDaemon::serve(
        listener,
        vec![
            SHARED_PROJECT,
            ("GET /api/v1/projects/app/folder ", 200, r#"{"head":"r9"}"#),
        ],
    );
    let inside = dir.path().join("src");
    std::fs::create_dir(&inside).unwrap();
    let shared = locate_as(&inside, me() + 1).unwrap().unwrap();
    assert_eq!(
        shared.socket,
        std::fs::canonicalize(dir.path())
            .unwrap()
            .join(".fold/fold.sock")
    );
    let runtime = crate::serve::current_thread_runtime().unwrap();
    let response = runtime
        .block_on(shared.request_project(Method::GET, "folder", None))
        .unwrap();
    assert_eq!(response.body["head"], "r9");
    let heads = daemon.heads();
    assert_eq!(heads.len(), 2);
    assert!(heads[0].starts_with("GET /api/v1/shared-project "));
    assert!(heads[1].starts_with("GET /api/v1/projects/app/folder "));
    for head in heads {
        assert!(
            !head.to_ascii_lowercase().contains("x-fold-human"),
            "{head}"
        );
    }
}

#[test]
fn the_shared_line_names_the_owner_the_socket_and_the_human() {
    let dir = project(0o775);
    let listener = UnixListener::bind(dir.path().join(".fold/fold.sock")).unwrap();
    let _daemon = FakeDaemon::serve(listener, vec![SHARED_PROJECT]);
    let shared = locate_as(dir.path(), me() + 1).unwrap().unwrap();
    let runtime = crate::serve::current_thread_runtime().unwrap();
    let view = runtime.block_on(shared.describe()).unwrap();
    assert_eq!(
        view,
        SharedView {
            slug: "app".to_owned(),
            name: "App".to_owned(),
            owner: "omukk".to_owned(),
            human: "pptx704".to_owned(),
        }
    );
    assert_eq!(
        shared.served_line(&view),
        format!(
            "shared: omukk's daemon serves this project through {}; you act as pptx704",
            shared.socket.display()
        )
    );
}

#[test]
fn the_refusals_of_the_owners_daemon_keep_their_codes() {
    let dir = project(0o775);
    let listener = UnixListener::bind(dir.path().join(".fold/fold.sock")).unwrap();
    let _daemon = FakeDaemon::serve(
        listener,
        vec![
            (
                "GET /api/v1/shared-project ",
                403,
                r#"{"error":{"code":"project_not_shared","message":"not for you","details":{"hint":"ask"}}}"#,
            ),
            (
                "POST /api/v1/sign-in-links ",
                403,
                r#"{"error":{"code":"shared_command_refused","message":"no"}}"#,
            ),
        ],
    );
    let shared = locate_as(dir.path(), me() + 1).unwrap().unwrap();
    let runtime = crate::serve::current_thread_runtime().unwrap();
    let error = runtime
        .block_on(shared.request_project(Method::POST, "pause", None))
        .unwrap_err();
    assert!(
        matches!(&error, SharedError::NotSharedWithYou { hint: Some(hint), .. } if hint == "ask"),
        "{error:?}"
    );
    let error = runtime.block_on(shared.sign_in_link()).unwrap_err();
    assert!(
        matches!(error, SharedError::CommandRefused { .. }),
        "{error:?}"
    );
}

#[test]
fn describe_keeps_the_code_message_and_hint_of_every_fold_error() {
    let dir = project(0o775);
    let listener = UnixListener::bind(dir.path().join(".fold/fold.sock")).unwrap();
    let _daemon = FakeDaemon::serve(
        listener,
        vec![(
            "GET /api/v1/shared-project ",
            403,
            r#"{"error":{"code":"worker_peer_refused","message":"a worker's process cannot use this socket","details":{"hint":"run it outside the worker"}}}"#,
        )],
    );
    let shared = locate_as(dir.path(), me() + 1).unwrap().unwrap();
    let runtime = crate::serve::current_thread_runtime().unwrap();
    let error = runtime.block_on(shared.describe()).unwrap_err();
    assert_eq!(
        shown(&error),
        (
            format!(
                "{}'s daemon refused the request: a worker's process cannot use this socket",
                shared.owner
            ),
            Some(codes::WORKER_PEER_REFUSED),
            Some("run it outside the worker".to_owned()),
        )
    );
    assert_eq!(error.owner(), shared.owner);
}

#[test]
fn describe_keeps_the_code_and_message_of_a_project_that_fails_to_open() {
    let dir = project(0o775);
    let listener = UnixListener::bind(dir.path().join(".fold/fold.sock")).unwrap();
    let _daemon = FakeDaemon::serve(
        listener,
        vec![(
            "GET /api/v1/shared-project ",
            503,
            r#"{"error":{"code":"project_unavailable","message":"the project failed to open"}}"#,
        )],
    );
    let shared = locate_as(dir.path(), me() + 1).unwrap().unwrap();
    let runtime = crate::serve::current_thread_runtime().unwrap();
    let error = runtime.block_on(shared.describe()).unwrap_err();
    assert!(
        matches!(
            &error,
            SharedError::Daemon { code, message, hint: None, .. }
                if code == codes::PROJECT_UNAVAILABLE && message == "the project failed to open"
        ),
        "{error:?}"
    );
    assert_eq!(error.code(), Some(codes::PROJECT_UNAVAILABLE));
    assert_eq!(error.hint(), None);
}

#[test]
fn describe_gives_the_cannot_read_text_only_for_an_answer_that_is_no_fold_error() {
    for (status, body) in [
        (502, r#"{"detail":"bad gateway"}"#),
        (500, r#"{"error":"boom"}"#),
        (200, r#"{"slug":"app"}"#),
    ] {
        let dir = project(0o775);
        let listener = UnixListener::bind(dir.path().join(".fold/fold.sock")).unwrap();
        let _daemon = FakeDaemon::serve(
            listener,
            vec![("GET /api/v1/shared-project ", status, body)],
        );
        let shared = locate_as(dir.path(), me() + 1).unwrap().unwrap();
        let runtime = crate::serve::current_thread_runtime().unwrap();
        let error = runtime.block_on(shared.describe()).unwrap_err();
        assert!(
            matches!(error, SharedError::Answer { .. }),
            "{body}: {error:?}"
        );
        assert_eq!(
            error.to_string(),
            format!(
                "{}'s daemon answered with a body fold cannot read",
                shared.owner
            )
        );
        assert_eq!(error.code(), None);
    }
}

#[test]
fn a_socket_without_a_daemon_is_the_owners_stopped_daemon_and_starts_none() {
    let dir = project(0o775);
    drop(UnixListener::bind(dir.path().join(".fold/fold.sock")).unwrap());
    let shared = locate_as(dir.path(), me() + 1).unwrap().unwrap();
    let runtime = crate::serve::current_thread_runtime().unwrap();
    let error = runtime
        .block_on(shared.request_project(Method::GET, "folder", None))
        .unwrap_err();
    assert!(
        matches!(error, SharedError::DaemonNotRunning { .. }),
        "{error:?}"
    );
    assert_eq!(error.code(), Some("daemon_unreachable"));
}

#[test]
fn the_callers_own_project_and_a_folder_outside_projects_are_not_shared() {
    let dir = project(0o775);
    assert_eq!(locate_as(dir.path(), me()).unwrap(), None);
    let outside = TempDir::new().unwrap();
    assert_eq!(locate_as(outside.path(), me() + 1).unwrap(), None);
}

#[test]
fn a_project_of_another_uid_without_a_usable_socket_is_refused() {
    let closed = project(0o755);
    let error = locate_as(closed.path(), me() + 1).unwrap_err();
    assert!(
        matches!(
            error,
            SharedError::Refused {
                reason: Refusal::NotShared,
                ..
            }
        ),
        "{error:?}"
    );
    let empty = project(0o775);
    let error = locate_as(empty.path(), me() + 1).unwrap_err();
    assert!(
        matches!(
            error,
            SharedError::Refused {
                reason: Refusal::NoSocket,
                ..
            }
        ),
        "{error:?}"
    );
    let linked = project(0o775);
    let elsewhere = TempDir::new().unwrap();
    let _listener = UnixListener::bind(elsewhere.path().join("real.sock")).unwrap();
    std::os::unix::fs::symlink(
        elsewhere.path().join("real.sock"),
        linked.path().join(".fold/fold.sock"),
    )
    .unwrap();
    let error = locate_as(linked.path(), me() + 1).unwrap_err();
    assert!(
        matches!(
            error,
            SharedError::Refused {
                reason: Refusal::NotASocket,
                ..
            }
        ),
        "{error:?}"
    );
}

#[test]
fn a_symlinked_fold_folder_is_refused_even_with_the_owners_socket_behind_it() {
    let linked = TempDir::new().unwrap();
    std::fs::set_permissions(linked.path(), std::fs::Permissions::from_mode(0o775)).unwrap();
    let elsewhere = project(0o775);
    let _listener = UnixListener::bind(elsewhere.path().join(".fold/fold.sock")).unwrap();
    std::os::unix::fs::symlink(elsewhere.path().join(".fold"), linked.path().join(".fold"))
        .unwrap();
    let error = locate_as(linked.path(), me() + 1).unwrap_err();
    assert!(
        matches!(
            error,
            SharedError::Refused {
                reason: Refusal::ForeignFolder,
                ..
            }
        ),
        "{error:?}"
    );
    assert_eq!(error.code(), Some("project_not_shared"));
}

#[test]
fn a_daemon_that_does_not_run_as_the_owner_gets_no_request() {
    let dir = project(0o775);
    let listener = UnixListener::bind(dir.path().join(".fold/fold.sock")).unwrap();
    listener.set_nonblocking(true).unwrap();
    let mut shared = locate_as(dir.path(), me() + 1).unwrap().unwrap();
    assert_eq!(shared.owner_uid, me());
    shared.owner_uid = me() + 2;
    let runtime = crate::serve::current_thread_runtime().unwrap();
    let error = runtime.block_on(shared.describe()).unwrap_err();
    assert!(
        matches!(
            error,
            SharedError::Refused {
                reason: Refusal::ForeignSocket { uid },
                ..
            } if uid == me()
        ),
        "{error:?}"
    );
    assert_eq!(error.code(), Some("project_not_shared"));
    let (mut stream, _) = listener.accept().unwrap();
    stream.set_nonblocking(false).unwrap();
    let mut sent = Vec::new();
    stream.read_to_end(&mut sent).unwrap();
    assert!(sent.is_empty(), "{}", String::from_utf8_lossy(&sent));
}

#[test]
fn a_host_command_in_a_project_of_another_uid_is_refused() {
    let dir = project(0o775);
    let error = refuse_host_command_as("pause", dir.path(), me() + 1).unwrap_err();
    assert!(
        error.to_string().ends_with(", runs fld pause there"),
        "{error}"
    );
    assert_eq!(error.code(), Some("shared_command_refused"));
    refuse_host_command_as("pause", dir.path(), me()).unwrap();
    let new = dir.path().join("not-yet");
    assert!(refuse_host_command_as("init", &new, me() + 1).is_err());
    let outside = TempDir::new().unwrap();
    refuse_host_command_as("serve", outside.path(), me() + 1).unwrap();
}
