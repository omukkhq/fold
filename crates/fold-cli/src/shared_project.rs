use std::fs::Metadata;
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::path::{Path, PathBuf};

use fold_cli::daemon_client::{ClientConfig, ClientError, DaemonClient, Response};
use fold_core::{ProjectPaths, codes};
use fold_daemon::services::projects::sharing::account_name;
use fold_daemon::shared_socket::SHARED_SOCKET_FILE;
use hyper::Method;
use serde_json::Value;
use thiserror::Error;

use crate::init;

/// The longest socket path that binds: `sun_path` holds 108 bytes on Linux, the closing NUL included.
const MAX_SOCKET_PATH: usize = 107;

/// The group-write bit of a folder's mode.
const GROUP_WRITE: u32 = 0o020;

/// The route that names the project of a shared socket.
const SHARED_PROJECT_ROUTE: &str = "/api/v1/shared-project";

/// What `lstat` says a file is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    File,
    Dir,
    Socket,
    Symlink,
    Other,
}

/// A file as `lstat` sees it: its kind and its owner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Entry {
    pub(crate) kind: Kind,
    pub(crate) uid: u32,
}

impl Entry {
    fn of(metadata: &Metadata) -> Self {
        let kind = metadata.file_type();
        Self {
            kind: if kind.is_symlink() {
                Kind::Symlink
            } else if kind.is_file() {
                Kind::File
            } else if kind.is_dir() {
                Kind::Dir
            } else if kind.is_socket() {
                Kind::Socket
            } else {
                Kind::Other
            },
            uid: metadata.uid(),
        }
    }
}

/// What fld reads of a project folder before it picks the daemon to ask.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Facts {
    pub(crate) caller_uid: u32,
    /// The owner of the project folder.
    pub(crate) root_uid: u32,
    /// `.fold`; `None` when `lstat` cannot read it.
    pub(crate) fold_dir: Option<Entry>,
    pub(crate) db: Entry,
    /// `.fold/fold.sock`; `None` when nothing is there.
    pub(crate) socket: Option<Entry>,
    /// The length in bytes of the socket's absolute path.
    pub(crate) socket_path_len: usize,
    pub(crate) group_writable: bool,
    /// Whether this host shares projects: only on Linux does an owner's daemon make the shared socket.
    pub(crate) host_shares: bool,
}

/// Which daemon serves a project for the caller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Route {
    /// The caller owns the project: its own daemon, found as for every project.
    Own,
    /// The daemon of `owner_uid`, through the project's own socket.
    Shared {
        owner_uid: u32,
    },
    Refused {
        owner_uid: u32,
        reason: Refusal,
    },
}

/// Why fld does not use a project's socket.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Refusal {
    /// This host is not Linux, where fold shares no project, so the owner's daemon made no socket for the caller.
    HostNotLinux,
    /// The project folder is not group-writable.
    NotShared,
    /// The socket path is too long to bind, so the owner's daemon made none.
    PathTooLong,
    /// The folder is group-writable but holds no socket: the owner's daemon does not run, or its settings leave the project out.
    NoSocket,
    /// Something other than a socket is at the socket's path, such as a symbolic link.
    NotASocket,
    /// The socket belongs to `uid`, not to the owner of the database, so another member of the group may have made it.
    ForeignSocket { uid: u32 },
    /// The database is not a plain file of its owner.
    DatabaseNotAFile,
    /// The project folder or its `.fold` belongs to another user than the database, or `.fold` is no folder, such as a symbolic link: a member of the group may have put another `.fold` there.
    ForeignFolder,
}

/// Picks the daemon for a project from what `lstat` says of its files. The caller's own project keeps its usual daemon. A project of another uid is reached only through its `.fold/fold.sock`, and only when the project folder, `.fold` and that socket all belong to the database's owner, as the owner's daemon requires of a folder it shares. A member of the group can rename `.fold` in the group-writable folder, so a `.fold` of another user or a symbolic link is refused too.
pub(crate) fn route(facts: &Facts) -> Route {
    if facts.db.uid == facts.caller_uid {
        return Route::Own;
    }
    let owner_uid = facts.db.uid;
    let refused = |reason| Route::Refused { owner_uid, reason };
    if facts.db.kind != Kind::File {
        return refused(Refusal::DatabaseNotAFile);
    }
    let own_dir = Entry {
        kind: Kind::Dir,
        uid: owner_uid,
    };
    if facts.root_uid != owner_uid || facts.fold_dir != Some(own_dir) {
        return refused(Refusal::ForeignFolder);
    }
    if !facts.host_shares {
        return refused(Refusal::HostNotLinux);
    }
    if !facts.group_writable {
        return refused(Refusal::NotShared);
    }
    if facts.socket_path_len > MAX_SOCKET_PATH {
        return refused(Refusal::PathTooLong);
    }
    match facts.socket {
        None => refused(Refusal::NoSocket),
        Some(Entry {
            kind: Kind::Socket,
            uid,
        }) if uid == owner_uid => Route::Shared { owner_uid },
        Some(Entry {
            kind: Kind::Socket,
            uid,
        }) => refused(Refusal::ForeignSocket { uid }),
        Some(_) => refused(Refusal::NotASocket),
    }
}

/// Why a command in another user's project failed. Each message names the owner by account name.
#[derive(Debug, Error)]
pub(crate) enum SharedError {
    #[error("only {owner}, who owns the project in {}, runs fld {command} there", root.display())]
    HostCommand {
        owner: String,
        root: PathBuf,
        command: &'static str,
    },
    #[error("{}", refused_message(owner, *reason, root, socket))]
    Refused {
        owner: String,
        root: PathBuf,
        socket: PathBuf,
        reason: Refusal,
    },
    #[error("{owner}'s daemon does not run, so nothing answers on {}", socket.display())]
    DaemonNotRunning { owner: String, socket: PathBuf },
    #[error("{owner} does not share the project with your account: {message}")]
    NotSharedWithYou {
        owner: String,
        message: String,
        hint: Option<String>,
    },
    #[error("you cannot run this command in a project that {owner} shares with you: {message}")]
    CommandRefused { owner: String, message: String },
    #[error("cannot reach {owner}'s daemon: {source}")]
    Client {
        owner: String,
        #[source]
        source: ClientError,
    },
    #[error("{owner}'s daemon refused the request: {message}")]
    Daemon {
        owner: String,
        code: String,
        message: String,
        hint: Option<String>,
    },
    #[error("{owner}'s daemon answered with a body fold cannot read")]
    Answer { owner: String },
    #[error("{owner}'s daemon gave no answer on {} in time", socket.display())]
    Silent { owner: String, socket: PathBuf },
}

fn refused_message(owner: &str, reason: Refusal, root: &Path, socket: &Path) -> String {
    let (root, socket) = (root.display(), socket.display());
    match reason {
        Refusal::HostNotLinux => format!(
            "fold shares a project only on Linux, so fld on this host cannot use the project of {owner} in {root}"
        ),
        Refusal::NotShared => {
            format!(
                "{owner} does not share the project in {root}: its folder is not group-writable"
            )
        }
        Refusal::PathTooLong => format!(
            "{owner}'s daemon cannot serve the project in {root} to other users: the socket path {socket} is longer than {MAX_SOCKET_PATH} bytes"
        ),
        Refusal::NoSocket => format!(
            "{owner}'s daemon does not serve the project in {root}: it does not run, or {owner}'s sharing settings leave the project out"
        ),
        Refusal::NotASocket => format!(
            "fld does not connect to {socket}: it is not a socket, and {owner} owns the project in {root}"
        ),
        Refusal::ForeignSocket { uid } => format!(
            "fld does not connect to {socket}: it belongs to {}, not to {owner}, who owns the project in {root}",
            user_name(uid)
        ),
        Refusal::DatabaseNotAFile => format!(
            "fld does not use the project in {root}: its .fold/fold.db belongs to {owner} but is not a plain file"
        ),
        Refusal::ForeignFolder => format!(
            "fld does not use the project in {root}: its .fold/fold.db belongs to {owner}, but the folder or its .fold does not, or .fold is not a folder"
        ),
    }
}

impl SharedError {
    pub(crate) fn code(&self) -> Option<&str> {
        match self {
            Self::Daemon { code, .. } => Some(code),
            Self::HostCommand { .. } | Self::CommandRefused { .. } => {
                Some(codes::SHARED_COMMAND_REFUSED)
            }
            Self::Refused {
                reason: Refusal::NoSocket,
                ..
            }
            | Self::DaemonNotRunning { .. } => Some(codes::DAEMON_UNREACHABLE),
            Self::Refused { .. } | Self::NotSharedWithYou { .. } => Some(codes::PROJECT_NOT_SHARED),
            Self::Client { .. } | Self::Answer { .. } | Self::Silent { .. } => None,
        }
    }

    /// The account name of the project's owner, which every failure names.
    pub(crate) fn owner(&self) -> &str {
        match self {
            Self::HostCommand { owner, .. }
            | Self::Refused { owner, .. }
            | Self::DaemonNotRunning { owner, .. }
            | Self::NotSharedWithYou { owner, .. }
            | Self::CommandRefused { owner, .. }
            | Self::Client { owner, .. }
            | Self::Daemon { owner, .. }
            | Self::Answer { owner }
            | Self::Silent { owner, .. } => owner,
        }
    }

    pub(crate) fn hint(&self) -> Option<&str> {
        match self {
            Self::HostCommand { .. } => {
                Some("run the command as the owner, or outside the owner's project folder")
            }
            Self::Refused { reason, .. } => Some(match reason {
                Refusal::HostNotLinux => {
                    "use the project on a Linux host, or ask the owner for a copy"
                }
                Refusal::NotShared => {
                    "ask the owner to make the project folder group-writable, such as with chmod g+w"
                }
                Refusal::PathTooLong => "ask the owner to move the project to a shorter path",
                Refusal::NoSocket => {
                    "ask the owner to start fold and to check [sharing] in daemon.toml"
                }
                Refusal::NotASocket | Refusal::ForeignSocket { .. } => {
                    "ask the owner to remove the file and run fld restart"
                }
                Refusal::DatabaseNotAFile | Refusal::ForeignFolder => {
                    "ask the owner to run fld doctor"
                }
            }),
            Self::DaemonNotRunning { .. } => {
                Some("ask the owner to start fold, such as with fld setup")
            }
            Self::NotSharedWithYou { hint, .. } | Self::Daemon { hint, .. } => hint.as_deref(),
            Self::CommandRefused { .. } => Some("ask the owner of the project to run it"),
            Self::Client { .. } | Self::Answer { .. } | Self::Silent { .. } => None,
        }
    }
}

/// The account name of `uid`, else `uid <n>`.
pub(crate) fn user_name(uid: u32) -> String {
    account_name(uid).unwrap_or_else(|| format!("uid {uid}"))
}

/// What the shared socket says of its project and of the caller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SharedView {
    pub(crate) slug: String,
    pub(crate) name: String,
    pub(crate) owner: String,
    /// The human the caller acts as: the caller's account name.
    pub(crate) human: String,
}

/// A project of another user that its owner's daemon serves through the project's socket.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SharedProject {
    pub(crate) root: PathBuf,
    pub(crate) socket: PathBuf,
    pub(crate) owner: String,
    /// The uid the daemon on `socket` must run as.
    pub(crate) owner_uid: u32,
}

/// The project at or above `dir`, with the daemon that serves it for the user `caller_uid`. `None` when `dir` is in no project. A `dir` that does not exist yet, as for `fld init`, is looked up from its absolute path.
pub(crate) fn inspect(dir: &Path, caller_uid: u32) -> Option<(PathBuf, Route)> {
    let absolute = std::path::absolute(dir).unwrap_or_else(|_| dir.to_owned());
    let dir = std::fs::canonicalize(&absolute).unwrap_or(absolute);
    let root = init::project_root_at_or_above(&dir)?;
    let paths = ProjectPaths::new(&root);
    let db = Entry::of(&std::fs::symlink_metadata(paths.db()).ok()?);
    let root_metadata = std::fs::symlink_metadata(&root).ok()?;
    let fold_dir = std::fs::symlink_metadata(paths.fold_dir())
        .ok()
        .map(|metadata| Entry::of(&metadata));
    let socket_path = socket_of(&root);
    let socket = std::fs::symlink_metadata(&socket_path)
        .ok()
        .map(|metadata| Entry::of(&metadata));
    let facts = Facts {
        caller_uid,
        root_uid: root_metadata.uid(),
        fold_dir,
        db,
        socket,
        socket_path_len: socket_path.as_os_str().len(),
        group_writable: root_metadata.mode() & GROUP_WRITE != 0,
        host_shares: cfg!(target_os = "linux"),
    };
    Some((root, route(&facts)))
}

fn socket_of(root: &Path) -> PathBuf {
    ProjectPaths::new(root).fold_dir().join(SHARED_SOCKET_FILE)
}

/// The shared project at or above `dir` for the user `caller_uid`: `Ok(None)` when `dir` is in no project or in the caller's own, and the refusal when fld must not use the project's socket.
pub(crate) fn locate_as(dir: &Path, caller_uid: u32) -> Result<Option<SharedProject>, SharedError> {
    let Some((root, route)) = inspect(dir, caller_uid) else {
        return Ok(None);
    };
    match route {
        Route::Own => Ok(None),
        Route::Shared { owner_uid } => Ok(Some(SharedProject {
            socket: socket_of(&root),
            owner: user_name(owner_uid),
            owner_uid,
            root,
        })),
        Route::Refused { owner_uid, reason } => Err(refusal(root, owner_uid, reason)),
    }
}

/// [`locate_as`] for the user this process runs as.
pub(crate) fn locate(dir: &Path) -> Result<Option<SharedProject>, SharedError> {
    locate_as(dir, caller_uid())
}

pub(crate) fn caller_uid() -> u32 {
    rustix::process::getuid().as_raw()
}

/// Refuses the host command `command` in a project that another user owns, before any request: only the owner runs it there.
pub(crate) fn refuse_host_command_as(
    command: &'static str,
    dir: &Path,
    caller_uid: u32,
) -> Result<(), SharedError> {
    match inspect(dir, caller_uid) {
        None | Some((_, Route::Own)) => Ok(()),
        Some((root, Route::Shared { owner_uid } | Route::Refused { owner_uid, .. })) => {
            Err(SharedError::HostCommand {
                owner: user_name(owner_uid),
                root,
                command,
            })
        }
    }
}

/// The refusal of a project of another user that fld does not reach through its socket.
fn refusal(root: PathBuf, owner_uid: u32, reason: Refusal) -> SharedError {
    SharedError::Refused {
        owner: user_name(owner_uid),
        socket: socket_of(&root),
        root,
        reason,
    }
}

/// What fld knows of a project of another user: what its socket says, or why fld does not reach it there. `None` in the caller's own project and outside projects. `limit` bounds the wait for the socket's answer.
pub(crate) fn served_at(
    dir: &Path,
    caller_uid: u32,
    limit: std::time::Duration,
) -> Option<(SharedProject, Result<SharedView, SharedError>)> {
    let (root, route) = inspect(dir, caller_uid)?;
    let owner_uid = match route {
        Route::Own => return None,
        Route::Shared { owner_uid } | Route::Refused { owner_uid, .. } => owner_uid,
    };
    let shared = SharedProject {
        socket: socket_of(&root),
        owner: user_name(owner_uid),
        owner_uid,
        root: root.clone(),
    };
    let view = match route {
        Route::Refused { reason, .. } => Err(refusal(root, owner_uid, reason)),
        _ => match crate::serve::current_thread_runtime() {
            Ok(runtime) => runtime
                .block_on(async { tokio::time::timeout(limit, shared.describe()).await })
                .unwrap_or_else(|_| {
                    Err(SharedError::Silent {
                        owner: shared.owner.clone(),
                        socket: shared.socket.clone(),
                    })
                }),
            Err(error) => Err(SharedError::Client {
                owner: shared.owner.clone(),
                source: ClientError::io("start the async runtime")(error),
            }),
        },
    };
    Some((shared, view))
}

impl SharedProject {
    /// A client that never starts a daemon, sends no human and talks only to a daemon of the owner: the owner's daemon takes the human from the kernel's peer uid.
    fn client(&self) -> DaemonClient {
        DaemonClient::peer(ClientConfig::running(self.socket.clone()), self.owner_uid)
    }

    async fn send(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<Response, SharedError> {
        let response =
            self.client()
                .request(method, path, body)
                .await
                .map_err(|error| match error {
                    ClientError::NoDaemon { path, .. } => SharedError::DaemonNotRunning {
                        owner: self.owner.clone(),
                        socket: path,
                    },
                    ClientError::ForeignPeer { uid, .. } => SharedError::Refused {
                        owner: self.owner.clone(),
                        root: self.root.clone(),
                        socket: self.socket.clone(),
                        reason: Refusal::ForeignSocket { uid },
                    },
                    source => SharedError::Client {
                        owner: self.owner.clone(),
                        source,
                    },
                })?;
        if response.is_success() {
            return Ok(response);
        }
        let refusal = response.refusal();
        let message = refusal.message.clone().unwrap_or_default();
        match refusal.code.as_deref() {
            Some(codes::PROJECT_NOT_SHARED) => Err(SharedError::NotSharedWithYou {
                owner: self.owner.clone(),
                message,
                hint: refusal.hint,
            }),
            Some(codes::SHARED_COMMAND_REFUSED) => Err(SharedError::CommandRefused {
                owner: self.owner.clone(),
                message,
            }),
            _ => Ok(response),
        }
    }

    /// The project the socket serves and the human the caller acts as. A refusal with a fold error keeps the daemon's code, message and hint; only an answer that is no fold error is [`SharedError::Answer`].
    pub(crate) async fn describe(&self) -> Result<SharedView, SharedError> {
        let response = self.send(Method::GET, SHARED_PROJECT_ROUTE, None).await?;
        if !response.is_success() {
            let refusal = response.refusal();
            return Err(match refusal.code {
                Some(code) => SharedError::Daemon {
                    owner: self.owner.clone(),
                    code,
                    message: refusal.message.unwrap_or_default(),
                    hint: refusal.hint,
                },
                None => SharedError::Answer {
                    owner: self.owner.clone(),
                },
            });
        }
        let body = &response.body;
        let text = |key: &str| body[key].as_str().map(str::to_owned);
        match (text("slug"), text("name"), text("human")) {
            (Some(slug), Some(name), Some(human)) => Ok(SharedView {
                slug,
                name,
                owner: text("owner").unwrap_or_else(|| self.owner.clone()),
                human,
            }),
            _ => Err(SharedError::Answer {
                owner: self.owner.clone(),
            }),
        }
    }

    /// Sends `<method> /api/v1/projects/<slug>/<action>` for the project the socket serves.
    pub(crate) async fn request_project(
        &self,
        method: Method,
        action: &str,
        body: Option<&Value>,
    ) -> Result<Response, SharedError> {
        let view = self.describe().await?;
        let path = format!("/api/v1/projects/{}/{action}", view.slug);
        self.send(method, &path, body).await
    }

    /// Asks the owner's daemon for a one-time sign-in link for the caller.
    pub(crate) async fn sign_in_link(&self) -> Result<Response, SharedError> {
        self.send(Method::POST, "/api/v1/sign-in-links", None).await
    }

    /// The line that names who serves the project and as whom the caller acts.
    pub(crate) fn served_line(&self, view: &SharedView) -> String {
        format!(
            "shared: {}'s daemon serves this project through {}; you act as {}",
            view.owner,
            self.socket.display(),
            view.human
        )
    }
}

#[cfg(test)]
mod tests;
