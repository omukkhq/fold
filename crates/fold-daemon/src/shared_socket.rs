use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;
use std::sync::Arc;

use fold_core::{FoldError, codes, policy};
use serde::Serialize;
use tokio::io::AsyncWriteExt;
use tokio::net::UnixStream;
use tokio::sync::watch;
use utoipa::ToSchema;

use crate::daemon::AppState;
use crate::http;
use crate::mcp::handshake::Answer;
use crate::projects::ProjectHandle;
use crate::services::projects::sharing::folder_facts;
use crate::socket::{HandshakeHandler, SocketPeer, SocketServer};
use crate::support::{blocking, unpoisoned};

/// The file name of a shared project's socket in its `.fold/` folder.
pub const SHARED_SOCKET_FILE: &str = "fold.sock";

/// What became of a project's shared socket when the project opened.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum SharedSocketState {
    /// The project folder is not shared: it is not group-writable, belongs to another user, or the sharing settings leave it out.
    NotShared,
    /// The socket serves the folder's group.
    Serving,
    /// The socket's absolute path is longer than the platform allows, so no socket was made.
    PathTooLong,
    /// Another daemon answers at the socket's path, so this daemon left it alone.
    AnotherDaemon,
    /// The platform is not Linux, where fold cannot remove inherited ACL entries from the socket, so no socket was made.
    Unsupported,
    /// The socket could not be made; `reason` is the kind of the I/O error.
    Failed { reason: String },
}

/// A project's shared socket and what became of it. The project's stop closes it.
#[derive(Debug)]
pub struct SharedSocketSlot {
    socket: tokio::sync::Mutex<Option<SharedSocket>>,
    state: std::sync::Mutex<SharedSocketState>,
}

impl Default for SharedSocketSlot {
    fn default() -> Self {
        Self {
            socket: tokio::sync::Mutex::new(None),
            state: std::sync::Mutex::new(SharedSocketState::NotShared),
        }
    }
}

#[derive(Debug)]
struct SharedSocket {
    server: SocketServer,
    stop: watch::Sender<bool>,
    path: PathBuf,
    /// The device and inode of the socket file this daemon made, so the close never removes a file another daemon put there since.
    file: Option<(u64, u64)>,
}

impl SharedSocketSlot {
    pub fn state(&self) -> SharedSocketState {
        unpoisoned(self.state.lock()).clone()
    }

    fn set_state(&self, state: SharedSocketState) {
        *unpoisoned(self.state.lock()) = state;
    }

    /// Stops accepting, ends the open connections as the daemon's own socket does, and removes the socket file while it is still the one this daemon made.
    pub async fn close(&self) {
        let Some(socket) = self.socket.lock().await.take() else {
            return;
        };
        socket.stop.send_replace(true);
        socket.server.stopped().await;
        let (path, file) = (socket.path, socket.file);
        let removed = blocking(move || {
            let current = std::fs::symlink_metadata(&path)
                .ok()
                .map(|meta| (meta.dev(), meta.ino()));
            if current.is_some() && current == file {
                std::fs::remove_file(&path).map_err(|error| io_error(&error))?;
            }
            Ok(())
        })
        .await;
        if let Err(error) = removed {
            tracing::warn!(
                code = error.code(),
                "could not remove a shared project socket"
            );
        }
        self.set_state(SharedSocketState::NotShared);
    }
}

/// Opens the shared socket of `handle`'s project when its folder is shared, as [`policy::is_shared`] decides, and records what became of it in the handle. The socket serves only that project, through [`http::shared_router`], and refuses every MCP handshake. Only Linux opens one.
pub async fn open(state: &AppState, handle: &Arc<ProjectHandle>) {
    open_on(state, handle, cfg!(target_os = "linux")).await;
}

/// As [`open`], with `linux` telling whether the platform is Linux. On another platform a shared folder gets no socket and the state [`SharedSocketState::Unsupported`], because the inherited ACL entries of a new file there cannot be removed.
pub async fn open_on(state: &AppState, handle: &Arc<ProjectHandle>, linux: bool) {
    let sharing = state.projects.sharing().clone();
    let root = handle.paths.root().to_owned();
    let facts = blocking(move || folder_facts(&root).map_err(|error| io_error(&error))).await;
    let shared = match &facts {
        Ok(facts) => policy::is_shared(facts, sharing.owner_uid(), &sharing.settings),
        Err(_) => false,
    };
    let (Ok(facts), true) = (facts, shared) else {
        handle.shared_socket.set_state(SharedSocketState::NotShared);
        return;
    };
    if !linux {
        tracing::info!(project = %handle.slug, "the shared project socket needs Linux, so none was opened");
        handle
            .shared_socket
            .set_state(SharedSocketState::Unsupported);
        return;
    }
    let path = handle.paths.fold_dir().join(SHARED_SOCKET_FILE);
    let (stop, shutdown) = watch::channel(false);
    let bound = SocketServer::bind_shared(
        &path,
        facts.gid,
        http::shared_router(state.clone(), &handle.slug),
        refuse_handshake(),
        shutdown,
    )
    .await;
    let outcome = match bound {
        Ok(server) => {
            let at = path.clone();
            let file = blocking(move || {
                Ok(std::fs::symlink_metadata(&at)
                    .ok()
                    .map(|meta| (meta.dev(), meta.ino())))
            })
            .await
            .ok()
            .flatten();
            *handle.shared_socket.socket.lock().await = Some(SharedSocket {
                server,
                stop,
                path,
                file,
            });
            SharedSocketState::Serving
        }
        Err(error) => failed(&error),
    };
    if outcome != SharedSocketState::Serving {
        tracing::warn!(project = %handle.slug, state = ?outcome, "the shared project socket was not opened");
    }
    handle.shared_socket.set_state(outcome);
}

fn failed(error: &io::Error) -> SharedSocketState {
    match error.kind() {
        io::ErrorKind::InvalidInput => SharedSocketState::PathTooLong,
        io::ErrorKind::AddrInUse => SharedSocketState::AnotherDaemon,
        kind => SharedSocketState::Failed {
            reason: kind.to_string(),
        },
    }
}

fn io_error(error: &io::Error) -> FoldError {
    FoldError::new(
        codes::WORKSPACE_IO,
        format!("shared socket file: {}", error.kind()),
    )
}

/// A shared socket serves humans only, so the MCP handshake of an agent adapter gets a refusal line and the connection ends.
fn refuse_handshake() -> HandshakeHandler {
    Arc::new(|mut stream: UnixStream, _peer: SocketPeer| {
        Box::pin(async move {
            let refused = FoldError::new(
                codes::SHARED_COMMAND_REFUSED,
                "a shared project socket serves humans only, not agent sessions",
            )
            .with_hint("start agent sessions as the owner of the project");
            if stream
                .write_all(&Answer::refused(&refused).line())
                .await
                .is_ok()
            {
                let _ = stream.shutdown().await;
            }
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bind_failure_names_its_reason() {
        let failed_with = |kind| failed(&io::Error::from(kind));
        assert_eq!(
            failed_with(io::ErrorKind::InvalidInput),
            SharedSocketState::PathTooLong
        );
        assert_eq!(
            failed_with(io::ErrorKind::AddrInUse),
            SharedSocketState::AnotherDaemon
        );
        assert_eq!(
            failed_with(io::ErrorKind::PermissionDenied),
            SharedSocketState::Failed {
                reason: io::ErrorKind::PermissionDenied.to_string()
            }
        );
    }
}
