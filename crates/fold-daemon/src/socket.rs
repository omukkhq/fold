use std::future::Future;
use std::io;
use std::os::fd::AsFd;
use std::path::Path;
use std::pin::Pin;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use axum::{Extension, Router};
use hyper::server::conn::http1;
use hyper_util::rt::TokioIo;
use hyper_util::service::TowerToHyperService;
use rustix::net::RecvFlags;
use tokio::io::Interest;
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::watch;
use tokio::task::{JoinHandle, JoinSet};

use crate::daemon::DRAIN_TIMEOUT;
use crate::support::unpoisoned;

/// Takes over a connection whose first byte is `{`. The stream is untouched: the handler reads the handshake line itself.
pub type HandshakeHandler =
    Arc<dyn Fn(UnixStream, SocketPeer) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>;

/// The process at the other end of a socket connection, as the kernel reports it when the connection is accepted. A pid the peer writes itself is never trusted. Every HTTP request of the connection carries it as an extension.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SocketPeer {
    /// `None` when the platform reports no pid; such a peer counts as outside every worker.
    pub pid: Option<u32>,
}

/// The uid the kernel reports for the peer of a shared project socket, which every HTTP request of the connection carries as an extension. It is the only source of the human on that socket.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PeerUid(pub Option<u32>);

/// Who may connect to a socket.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    /// The daemon's own socket: mode `0600`, and a peer of another user is refused.
    Owner,
    /// A shared project's socket: mode `0660` with the project folder's group, whose file mode decides who connects; the peer's uid goes with every request.
    Shared,
}

impl SocketPeer {
    /// The peer and its uid. `None` on the owner's socket for a peer that does not run as the daemon's own user: the socket file is restricted to its owner only after it is bound, so a peer of another user could connect in between; it is refused here.
    fn of(stream: &UnixStream, access: Access) -> Option<(Self, Option<u32>)> {
        let cred = stream.peer_cred().ok();
        let uid = cred.map(|cred| cred.uid());
        if access == Access::Owner && !same_user(uid, rustix::process::getuid().as_raw()) {
            return None;
        }
        let pid = cred
            .and_then(|cred| cred.pid())
            .and_then(|pid| u32::try_from(pid).ok())
            .filter(|pid| *pid != 0);
        Some((Self { pid }, uid))
    }
}

/// A peer whose user the kernel does not report is refused too.
fn same_user(peer: Option<u32>, own: u32) -> bool {
    peer == Some(own)
}

const ACCEPT_BACKOFF: Duration = Duration::from_millis(50);

/// How long a connection may wait before its first byte. An adapter sends its handshake and an HTTP client its request at once, so a silent connection is dropped.
const FIRST_BYTE_TIMEOUT: Duration = Duration::from_secs(10);

/// The Unix socket listener. One socket carries two protocols, told apart by the first byte of a connection: `{` starts the JSON handshake, anything else is HTTP/1.1.
pub struct SocketServer {
    handler: Arc<RwLock<HandshakeHandler>>,
    task: JoinHandle<()>,
    drain: watch::Sender<bool>,
}

impl std::fmt::Debug for SocketServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SocketServer").finish_non_exhaustive()
    }
}

impl SocketServer {
    /// Binds `path`, restricts it to its owner and starts accepting until `shutdown` changes. A stale file at `path` must already be gone. The handshake handler comes with the bind, so no connection is ever accepted without one.
    pub async fn bind(
        path: &Path,
        router: Router,
        handshake: HandshakeHandler,
        shutdown: watch::Receiver<bool>,
    ) -> io::Result<Self> {
        check_length(path)?;
        let listener = std::os::unix::net::UnixListener::bind(path)?;
        restrict(path).await?;
        Self::serve(listener, Access::Owner, router, handshake, shutdown)
    }

    /// Serves a shared project's socket at `path`, mode `0660` with the group `gid`. The socket is bound in a new private folder `<parent>/.sk` of mode `0700`, given its mode and group there and only then renamed to `path`, so no peer can reach it before its mode holds. A file at `path` is replaced only when no daemon answers on it; otherwise the bind fails with `AddrInUse`. The private folder is removed again.
    pub async fn bind_shared(
        path: &Path,
        gid: u32,
        router: Router,
        handshake: HandshakeHandler,
        shutdown: watch::Receiver<bool>,
    ) -> io::Result<Self> {
        check_length(path)?;
        let target = path.to_owned();
        let listener = tokio::task::spawn_blocking(move || bind_private(&target, gid))
            .await
            .map_err(io::Error::other)??;
        Self::serve(listener, Access::Shared, router, handshake, shutdown)
    }

    fn serve(
        listener: std::os::unix::net::UnixListener,
        access: Access,
        router: Router,
        handshake: HandshakeHandler,
        shutdown: watch::Receiver<bool>,
    ) -> io::Result<Self> {
        listener.set_nonblocking(true)?;
        let listener = UnixListener::from_std(listener)?;
        let handler = Arc::new(RwLock::new(handshake));
        let (drain, draining) = watch::channel(false);
        let task = tokio::spawn(accept_loop(
            listener,
            access,
            router,
            handler.clone(),
            shutdown,
            draining,
        ));
        Ok(Self {
            handler,
            task,
            drain,
        })
    }

    /// Replaces the handshake handler; connections that arrive later use it.
    pub fn on_handshake(&self, handler: HandshakeHandler) {
        *unpoisoned(self.handler.write()) = handler;
    }

    /// Aborts the accept loop and with it every open connection, for a drain that went over its limit.
    pub fn abort_handle(&self) -> tokio::task::AbortHandle {
        self.task.abort_handle()
    }

    /// Ends the open connections and waits until they are closed; the accept loop stops at the `shutdown` of [`SocketServer::bind`]. Each connection finishes what it is doing: an HTTP connection its request, an MCP session the calls in flight, whose adapter then reads the end of the stream. A connection still open after [`DRAIN_TIMEOUT`] is cut. Until this is called, the connections that were open at the shutdown keep being served, so the daemon can stop its worker processes while their sessions still answer.
    pub async fn stopped(self) {
        self.drain.send_replace(true);
        let _ = self.task.await;
    }
}

/// The longest socket path the platform binds: `sun_path` holds 104 bytes on macOS and 108 on Linux, the closing NUL included.
const MAX_SOCKET_PATH: usize = if cfg!(target_os = "linux") { 107 } else { 103 };

/// A path that does not fit is refused with its length and the limit, which the bind error of the platform does not name.
fn check_length(path: &Path) -> io::Result<()> {
    let length = path.as_os_str().len();
    if length > MAX_SOCKET_PATH {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "the socket path is {length} bytes, longer than the {MAX_SOCKET_PATH} bytes this platform allows; set a shorter path with --socket or `socket` in daemon.toml, or set XDG_RUNTIME_DIR to a shorter folder"
            ),
        ));
    }
    Ok(())
}

/// The private folder beside a shared socket in which it is bound; its path is shorter than the socket's own, so a socket path that fits fits here too.
const PRIVATE_DIR: &str = ".sk";

/// The name of the socket inside [`PRIVATE_DIR`] until it is renamed into place.
const PRIVATE_SOCKET: &str = "s";

/// Binds a shared socket as [`SocketServer::bind_shared`] describes. Blocking.
fn bind_private(path: &Path, gid: u32) -> io::Result<std::os::unix::net::UnixListener> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let private = parent.join(PRIVATE_DIR);
    match std::fs::remove_dir_all(&private) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let bound = make_private_dir(&private).and_then(|dir| publish(&dir, &private, path, gid));
    let _ = std::fs::remove_dir_all(&private);
    bound
}

/// Makes the private folder at `private` and opens it, refusing a folder that is not a directory of the daemon's own uid with mode `0700`. The project folder may give its group write access to `.fold/`, so a group member can rename `private` away and put another folder or a symbolic link in its place; the open folder is what the daemon checked, whatever the path names later.
fn make_private_dir(private: &Path) -> io::Result<rustix::fd::OwnedFd> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new().mode(0o700).create(private)?;
    open_private_dir(private)
}

/// The setgid bit, which a new folder inherits from a setgid parent such as the `.fold/` of a group-shared project. `RawMode` is the platform's `mode_t`: `u32` on Linux, `u16` on macOS.
const SETGID: rustix::fs::RawMode = 0o2000;

/// Opens the private folder and checks it as [`make_private_dir`] describes. A folder that differs from mode `0700` only by an inherited setgid bit is accepted: the bit is cleared on the open folder, so the socket bound in it gets the daemon's own group until [`publish`] gives it the project's group. The mode's group bits are also the mask of an inherited access ACL, so a folder that passes gives no ACL entry access.
fn open_private_dir(private: &Path) -> io::Result<rustix::fd::OwnedFd> {
    use rustix::fs::{Mode, OFlags};
    let dir = rustix::fs::open(
        private,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )?;
    let stat = rustix::fs::fstat(&dir)?;
    if !is_own_dir(&stat, stat.st_mode & 0o7777 & !SETGID) {
        return Err(not_own());
    }
    if stat.st_mode & SETGID != 0 {
        rustix::fs::fchmod(&dir, Mode::from_raw_mode(0o700))?;
        let cleared = rustix::fs::fstat(&dir)?;
        if !is_own_dir(&cleared, cleared.st_mode & 0o7777) {
            return Err(not_own());
        }
    }
    drop_default_acl(&dir)?;
    Ok(dir)
}

fn is_own_dir(stat: &rustix::fs::Stat, mode: rustix::fs::RawMode) -> bool {
    rustix::fs::FileType::from_raw_mode(stat.st_mode) == rustix::fs::FileType::Directory
        && stat.st_uid == rustix::process::getuid().as_raw()
        && mode == 0o700
}

fn not_own() -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        "the private folder of the shared socket is not the daemon's own",
    )
}

/// Removes the default ACL that the private folder inherits from `.fold/`. The socket bound in the folder would take its entries, and `chmod` to `0660` only lowers their mask, so a user or group that the ACL names would keep access to the socket beside the project's group. A file system without ACLs has nothing to remove.
#[cfg(target_os = "linux")]
fn drop_default_acl(dir: &rustix::fd::OwnedFd) -> io::Result<()> {
    use rustix::io::Errno;
    match rustix::fs::fremovexattr(dir, "system.posix_acl_default") {
        Ok(()) | Err(Errno::NODATA | Errno::NOTSUP) => Ok(()),
        Err(error) => Err(error.into()),
    }
}

/// Fails closed: only Linux can remove the inherited entries, so no other platform binds a shared socket.
#[cfg(not(target_os = "linux"))]
fn drop_default_acl(_dir: &rustix::fd::OwnedFd) -> io::Result<()> {
    Err(io::Error::from(io::ErrorKind::Unsupported))
}

/// Binds the socket in the private folder `dir`, opened from `private`, gives it its mode and group and renames it to `path`. Each step after the bind names the socket through `dir`, never through a path: when `private` no longer names `dir`, the bound socket is not in `dir` and the step fails, so the mode, the group and the rename never reach a file that someone else put there.
fn publish(
    dir: &rustix::fd::OwnedFd,
    private: &Path,
    path: &Path,
    gid: u32,
) -> io::Result<std::os::unix::net::UnixListener> {
    use rustix::fs::{AtFlags, Mode};
    let listener = std::os::unix::net::UnixListener::bind(private.join(PRIVATE_SOCKET))?;
    rustix::fs::chownat(
        dir,
        PRIVATE_SOCKET,
        None,
        Some(rustix::fs::Gid::from_raw(gid)),
        AtFlags::SYMLINK_NOFOLLOW,
    )?;
    rustix::fs::chmodat(
        dir,
        PRIVATE_SOCKET,
        Mode::from_raw_mode(0o660),
        AtFlags::empty(),
    )?;
    if answers(path) {
        return Err(io::Error::new(
            io::ErrorKind::AddrInUse,
            "another daemon answers on the shared socket",
        ));
    }
    rustix::fs::renameat(dir, PRIVATE_SOCKET, rustix::fs::CWD, path)?;
    Ok(listener)
}

/// True when a process accepts a connection at `path`; a stale socket file refuses it. Blocking.
fn answers(path: &Path) -> bool {
    std::os::unix::net::UnixStream::connect(path).is_ok()
}

async fn restrict(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    tokio::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).await
}

async fn accept_loop(
    listener: UnixListener,
    access: Access,
    router: Router,
    handler: Arc<RwLock<HandshakeHandler>>,
    mut shutdown: watch::Receiver<bool>,
    mut draining: watch::Receiver<bool>,
) {
    let mut connections = JoinSet::new();
    loop {
        // Finished connections leave the set so it does not grow for the daemon's lifetime.
        while connections.try_join_next().is_some() {}
        tokio::select! {
            _ = shutdown.changed() => break,
            accepted = listener.accept() => match accepted {
                Ok((stream, _)) => {
                    let handler = unpoisoned(handler.read()).clone();
                    connections.spawn(serve_connection(
                        stream,
                        access,
                        router.clone(),
                        handler,
                        draining.clone(),
                    ));
                }
                Err(error) => {
                    tracing::warn!(%error, "socket accept failed");
                    tokio::time::sleep(ACCEPT_BACKOFF).await;
                }
            },
        }
    }
    drop(listener);
    drained(&mut draining).await;
    let drained = tokio::time::timeout(DRAIN_TIMEOUT, async {
        while connections.join_next().await.is_some() {}
    })
    .await;
    if drained.is_err() {
        connections.shutdown().await;
    }
}

/// Resolves once [`SocketServer::stopped`] starts the drain, or at once when the server was dropped without it.
async fn drained(draining: &mut watch::Receiver<bool>) {
    let _ = draining.wait_for(|drain| *drain).await;
}

async fn serve_connection(
    stream: UnixStream,
    access: Access,
    router: Router,
    handler: HandshakeHandler,
    draining: watch::Receiver<bool>,
) {
    let Some((peer, uid)) = SocketPeer::of(&stream, access) else {
        tracing::warn!("refused a socket peer of another user");
        return;
    };
    let router = match access {
        Access::Owner => router.layer(Extension(peer)),
        Access::Shared => router.layer(Extension(peer)).layer(Extension(PeerUid(uid))),
    };
    match tokio::time::timeout(FIRST_BYTE_TIMEOUT, first_byte(&stream)).await {
        Ok(Some(b'{')) => serve_handshake(stream, peer, handler, draining).await,
        Ok(Some(_)) => serve_http(stream, router, draining).await,
        Ok(None) => {}
        Err(_) => tracing::debug!("a socket connection sent nothing and was dropped"),
    }
}

/// At the drain the connection stops reading: the MCP session reads the end of its input, sends the answers of the calls still in flight and ends, as it does when an adapter goes away.
async fn serve_handshake(
    stream: UnixStream,
    peer: SocketPeer,
    handler: HandshakeHandler,
    mut draining: watch::Receiver<bool>,
) {
    let reader = stream.as_fd().try_clone_to_owned();
    let session = handler(stream, peer);
    tokio::pin!(session);
    tokio::select! {
        () = &mut session => return,
        () = drained(&mut draining) => {}
    }
    if let Ok(reader) = reader {
        let _ = rustix::net::shutdown(&reader, rustix::net::Shutdown::Read);
    }
    session.await;
}

/// Looks at the first byte without consuming it; `None` when the peer closed first. The handshake handler and hyper both read the connection from its first byte.
async fn first_byte(stream: &UnixStream) -> Option<u8> {
    let mut first = [0_u8; 1];
    loop {
        stream.readable().await.ok()?;
        let peeked = stream.try_io(Interest::READABLE, || {
            rustix::net::recv(stream, &mut first, RecvFlags::PEEK)
                .map(|(received, _)| received)
                .map_err(io::Error::from)
        });
        match peeked {
            Ok(0) => return None,
            Ok(_) => return Some(first[0]),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
            Err(_) => return None,
        }
    }
}

async fn serve_http(stream: UnixStream, router: Router, mut draining: watch::Receiver<bool>) {
    let service = TowerToHyperService::new(router);
    let connection = http1::Builder::new()
        .serve_connection(TokioIo::new(stream), service)
        .with_upgrades();
    tokio::pin!(connection);
    let served = tokio::select! {
        served = &mut connection => served,
        () = drained(&mut draining) => {
            connection.as_mut().graceful_shutdown();
            connection.await
        }
    };
    if let Err(error) = served {
        tracing::debug!(%error, "socket connection ended with an error");
    }
}

#[cfg(test)]
mod tests {
    use tokio::io::AsyncReadExt as _;

    use super::*;

    #[test]
    fn only_a_peer_of_the_same_user_is_served() {
        assert!(same_user(Some(1000), 1000));
        assert!(!same_user(Some(0), 1000));
        assert!(!same_user(None, 1000));
    }

    #[tokio::test]
    async fn a_socket_path_longer_than_the_platform_allows_is_refused_with_its_length() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().as_os_str().len() + 1;
        let fits = dir.path().join("s".repeat(MAX_SOCKET_PATH - base));
        let long = dir.path().join("s".repeat(MAX_SOCKET_PATH - base + 1));
        assert!(check_length(&fits).is_ok());
        let (_stop, shutdown) = watch::channel(false);
        let handshake: HandshakeHandler = Arc::new(|_, _| Box::pin(async {}));
        let error = SocketServer::bind(&long, Router::new(), handshake, shutdown)
            .await
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        assert_eq!(
            error.to_string(),
            format!(
                "the socket path is {} bytes, longer than the {MAX_SOCKET_PATH} bytes this platform allows; set a shorter path with --socket or `socket` in daemon.toml, or set XDG_RUNTIME_DIR to a shorter folder",
                MAX_SOCKET_PATH + 1
            )
        );
        assert!(!long.exists());
    }

    fn own_gid() -> u32 {
        rustix::process::getgid().as_raw()
    }

    #[tokio::test]
    async fn a_shared_socket_replaces_a_stale_file_and_gets_its_mode_and_group() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fold.sock");
        drop(std::os::unix::net::UnixListener::bind(&path).unwrap());
        assert!(path.exists(), "a stale socket file no daemon answers on");
        let (_stop, shutdown) = watch::channel(false);
        let handshake: HandshakeHandler = Arc::new(|_, _| Box::pin(async {}));
        let server =
            SocketServer::bind_shared(&path, own_gid(), Router::new(), handshake, shutdown)
                .await
                .unwrap();
        let meta = std::fs::metadata(&path).unwrap();
        assert_eq!(meta.permissions().mode() & 0o777, 0o660);
        assert_eq!(meta.gid(), own_gid());
        assert!(!dir.path().join(PRIVATE_DIR).exists());
        assert!(UnixStream::connect(&path).await.is_ok());
        drop(server);
    }

    #[tokio::test]
    async fn a_shared_socket_leaves_a_path_where_another_daemon_answers() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fold.sock");
        let _other = std::os::unix::net::UnixListener::bind(&path).unwrap();
        let (_stop, shutdown) = watch::channel(false);
        let handshake: HandshakeHandler = Arc::new(|_, _| Box::pin(async {}));
        let error = SocketServer::bind_shared(&path, own_gid(), Router::new(), handshake, shutdown)
            .await
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AddrInUse);
        assert!(!dir.path().join(PRIVATE_DIR).exists());
        assert!(std::os::unix::net::UnixStream::connect(&path).is_ok());
    }

    #[test]
    fn a_private_folder_swapped_after_its_check_gets_no_socket_mode_or_rename() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fold.sock");
        let private = dir.path().join(PRIVATE_DIR);
        let checked = make_private_dir(&private).unwrap();
        let decoy = dir.path().join("decoy");
        std::fs::create_dir(&decoy).unwrap();
        std::fs::rename(&private, dir.path().join("moved")).unwrap();
        std::os::unix::fs::symlink(&decoy, &private).unwrap();
        let error = publish(&checked, &private, &path, own_gid()).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
        assert!(!path.exists(), "nothing is renamed into place");
        let planted = std::fs::symlink_metadata(decoy.join(PRIVATE_SOCKET)).unwrap();
        assert_ne!(
            planted.permissions().mode() & 0o777,
            0o660,
            "the file at the swapped path keeps its own mode"
        );
    }

    #[test]
    fn a_private_folder_that_is_a_link_or_not_private_is_refused() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let open = dir.path().join("open");
        std::fs::create_dir(&open).unwrap();
        std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o770)).unwrap();
        let refused = open_private_dir(&open).unwrap_err();
        assert_eq!(refused.kind(), io::ErrorKind::PermissionDenied);
        let private = dir.path().join("private");
        std::fs::create_dir(&private).unwrap();
        std::fs::set_permissions(&private, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(open_private_dir(&private).is_ok());
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&private, &link).unwrap();
        assert!(open_private_dir(&link).is_err());
        for mode in [0o2770, 0o2710, 0o4700, 0o1700] {
            let special = dir.path().join(format!("special-{mode:o}"));
            std::fs::create_dir(&special).unwrap();
            std::fs::set_permissions(&special, std::fs::Permissions::from_mode(mode)).unwrap();
            let refused = open_private_dir(&special).unwrap_err();
            assert_eq!(refused.kind(), io::ErrorKind::PermissionDenied, "{mode:o}");
            assert_eq!(
                std::fs::metadata(&special).unwrap().permissions().mode() & 0o7777,
                mode,
                "a refused folder keeps its mode"
            );
        }
    }

    #[cfg(target_os = "linux")]
    /// A folder that is setgid, as the `.fold/` of a group-shared project is, and that has a default ACL for the group when the file system supports one.
    fn shared_fold_dir() -> (tempfile::TempDir, bool) {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o2775)).unwrap();
        let acl = std::process::Command::new("setfacl")
            .args(["-d", "-m", &format!("g:{}:rwx", own_gid())])
            .arg(dir.path())
            .status()
            .is_ok_and(|status| status.success());
        if !acl {
            eprintln!(
                "setfacl is missing or the file system has no ACLs: the default ACL part of this test is skipped"
            );
        }
        let probe = dir.path().join("probe");
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&probe)
            .unwrap();
        assert_eq!(
            std::fs::metadata(&probe).unwrap().permissions().mode() & 0o7777,
            0o2700,
            "a new folder inherits the setgid bit"
        );
        if acl {
            assert!(has_xattr(&probe, "system.posix_acl_default"));
        }
        std::fs::remove_dir(&probe).unwrap();
        (dir, acl)
    }

    #[cfg(target_os = "linux")]
    fn has_xattr(path: &Path, name: &str) -> bool {
        match rustix::fs::lgetxattr(path, name, &mut [0_u8; 0]) {
            Ok(_) => true,
            Err(rustix::io::Errno::NODATA) => false,
            Err(error) => panic!("reading {name}: {error}"),
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_private_folder_in_a_setgid_folder_loses_its_setgid_bit_and_default_acl() {
        use std::os::unix::fs::PermissionsExt;
        let (dir, acl) = shared_fold_dir();
        let private = dir.path().join(PRIVATE_DIR);
        let checked = make_private_dir(&private).unwrap();
        let stat = rustix::fs::fstat(&checked).unwrap();
        assert_eq!(stat.st_mode & 0o7777, 0o700);
        assert_eq!(
            std::fs::metadata(&private).unwrap().permissions().mode() & 0o7777,
            0o700
        );
        if acl {
            assert!(!has_xattr(&private, "system.posix_acl_default"));
        }
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_shared_socket_in_a_setgid_folder_gets_its_mode_and_group_alone() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let (dir, acl) = shared_fold_dir();
        let path = dir.path().join("fold.sock");
        let (_stop, shutdown) = watch::channel(false);
        let handshake: HandshakeHandler = Arc::new(|_, _| Box::pin(async {}));
        let server =
            SocketServer::bind_shared(&path, own_gid(), Router::new(), handshake, shutdown)
                .await
                .unwrap();
        let meta = std::fs::symlink_metadata(&path).unwrap();
        assert_eq!(meta.permissions().mode() & 0o7777, 0o660);
        assert_eq!(meta.gid(), own_gid());
        if acl {
            assert!(
                !has_xattr(&path, "system.posix_acl_access"),
                "no ACL entry gives another user or group access to the socket"
            );
        }
        assert!(!dir.path().join(PRIVATE_DIR).exists());
        assert!(UnixStream::connect(&path).await.is_ok());
        drop(server);
    }

    #[tokio::test]
    async fn a_shared_socket_path_longer_than_the_platform_allows_is_not_bound() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().as_os_str().len() + 1;
        let long = dir.path().join("s".repeat(MAX_SOCKET_PATH - base + 1));
        let (_stop, shutdown) = watch::channel(false);
        let handshake: HandshakeHandler = Arc::new(|_, _| Box::pin(async {}));
        let error = SocketServer::bind_shared(&long, own_gid(), Router::new(), handshake, shutdown)
            .await
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        assert!(!long.exists());
    }

    #[tokio::test(start_paused = true)]
    async fn a_connection_that_sends_nothing_is_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fold.sock");
        let (_stop, shutdown) = watch::channel(false);
        let handshake: HandshakeHandler = Arc::new(|_, _| Box::pin(async {}));
        let server = SocketServer::bind(&path, Router::new(), handshake, shutdown)
            .await
            .unwrap();
        let mut client = UnixStream::connect(&path).await.unwrap();
        let mut buffer = [0_u8; 1];
        let read = tokio::time::timeout(FIRST_BYTE_TIMEOUT * 2, client.read(&mut buffer)).await;
        assert!(
            matches!(read, Ok(Ok(0))),
            "the daemon closes the connection"
        );
        drop(server);
    }
}
