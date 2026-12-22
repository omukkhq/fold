use std::ffi::OsString;
use std::io;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use http_body_util::{BodyExt, Full};
use hyper::body::Bytes;
use hyper::header::{CONTENT_TYPE, HOST, HeaderValue};
use hyper::{Method, Request};
use hyper_util::rt::TokioIo;
use serde::Serialize;
use serde_json::Value;
use thiserror::Error;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};

use fold_core::layout::DAEMON_CHILD_ENV;
pub use fold_daemon::http::actor::HUMAN_HEADER;
use fold_daemon::mcp::handshake::{Answer, Hello, HelloOptions, MAX_LINE};

const START_LOCK_FILE: &str = "start.lock";
/// How long a client waits for the daemon it started to answer: longer than the 10 seconds the daemon gives the login shell at its start, so a shell that hangs delays the start but does not fail it.
const START_TIMEOUT: Duration = Duration::from_secs(20);
const FIRST_BACKOFF: Duration = Duration::from_millis(10);
const MAX_BACKOFF: Duration = Duration::from_millis(200);

#[derive(Debug, Error)]
pub enum ClientError {
    #[error("cannot tell who you are: set FOLD_HUMAN")]
    HumanUnknown,
    #[error("no daemon listens on {}{}", path.display(), if *daemon_child { DAEMON_CHILD_HINT } else { "" })]
    NoDaemon {
        path: PathBuf,
        /// The process runs where a daemon started it (see [`DAEMON_CHILD_ENV`]), so it started none.
        daemon_child: bool,
    },
    #[error("the name in FOLD_HUMAN or USER cannot go in a header")]
    HumanInvalid,
    #[error("the daemon did not open {} within 10 seconds", path.display())]
    StartTimeout { path: PathBuf },
    #[error("the daemon stopped while it started; run fld serve to see why")]
    StartFailed,
    #[error(
        "XDG_RUNTIME_DIR is not set, so fold cannot start the daemon; set it, or pass --socket of a running daemon"
    )]
    RuntimeDirMissing,
    #[error("{context}: {source}")]
    Io {
        context: &'static str,
        #[source]
        source: io::Error,
    },
    #[error("the HTTP exchange with the daemon failed: {0}")]
    Http(#[from] hyper::Error),
    #[error("the daemon answered with a body that is not JSON")]
    Body,
    #[error("the process that listens on {} runs as uid {uid}, not as uid {expected}, so fold sent it nothing", path.display())]
    ForeignPeer {
        path: PathBuf,
        uid: u32,
        expected: u32,
    },
}

impl ClientError {
    /// Wraps an I/O error with what the client was doing, for `map_err`.
    pub fn io(context: &'static str) -> impl FnOnce(io::Error) -> Self {
        move |source| Self::Io { context, source }
    }
}

fn io_error(context: &'static str) -> impl FnOnce(io::Error) -> ClientError {
    ClientError::io(context)
}

/// What an `fld` that a daemon started tells about a daemon that is gone: the worker or the check it runs in cannot start one, and a person can.
const DAEMON_CHILD_HINT: &str = "; the daemon that started this worker or check has ended, and fold starts no daemon from inside one: ask a person to run `fld restart` in the project folder, which starts the daemon and resumes its workers";

/// Whether this process runs where a daemon started it: in a worker, the supervised main or a check command, or a command one of them runs.
pub fn daemon_child() -> bool {
    std::env::var_os(DAEMON_CHILD_ENV).is_some_and(|value| !value.is_empty())
}

/// The binary a client starts as the daemon: this `fld`, except in a process a daemon started, which never starts one (see [`DAEMON_CHILD_ENV`]).
pub fn daemon_exe() -> io::Result<Option<PathBuf>> {
    if daemon_child() {
        return Ok(None);
    }
    std::env::current_exe().map(Some)
}

/// Where the daemon is, and how to start it when it is not running.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientConfig {
    pub socket: PathBuf,
    /// `$XDG_RUNTIME_DIR/fold`, which holds the start lock. Without it a client reaches a running daemon but cannot start one.
    pub runtime_dir: Option<PathBuf>,
    /// The binary started as `fld serve --socket <socket>`. `None` makes a client that never starts a daemon: an absent socket is [`ClientError::NoDaemon`].
    pub fold_exe: Option<PathBuf>,
}

impl ClientConfig {
    /// A client that only reaches a daemon that already runs.
    pub fn running(socket: PathBuf) -> Self {
        Self {
            socket,
            runtime_dir: None,
            fold_exe: None,
        }
    }
}

/// The first of `FOLD_HUMAN`, `USER` and `LOGNAME` that is set and not empty.
pub fn human_from(
    fold_human: Option<OsString>,
    user: Option<OsString>,
    logname: Option<OsString>,
) -> Result<String, ClientError> {
    [fold_human, user, logname]
        .into_iter()
        .flatten()
        .find(|name| !name.is_empty())
        .map(|name| name.to_string_lossy().into_owned())
        .ok_or(ClientError::HumanUnknown)
}

/// The `/etc/passwd` entry of this process's user, else, on macOS, the account the directory service knows: macOS keeps people's accounts there and only system accounts in `/etc/passwd`.
pub fn os_account() -> Option<String> {
    let uid = rustix::process::getuid().as_raw();
    std::fs::read_to_string("/etc/passwd")
        .ok()
        .and_then(|passwd| account_name(&passwd, uid))
        .or_else(directory_account)
}

#[cfg(target_os = "macos")]
fn directory_account() -> Option<String> {
    let output = Command::new("/usr/bin/id")
        .arg("-un")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()
        .filter(|output| output.status.success())?;
    let name = String::from_utf8(output.stdout).ok()?;
    let name = name.trim();
    (!name.is_empty()).then(|| name.to_owned())
}

#[cfg(not(target_os = "macos"))]
fn directory_account() -> Option<String> {
    None
}

/// The name of the `passwd` entry for `uid`: the first field of the line whose third field is `uid`.
pub fn account_name(passwd: &str, uid: u32) -> Option<String> {
    passwd.lines().find_map(|line| {
        let mut fields = line.split(':');
        let name = fields.next()?;
        let id = fields.nth(1)?;
        (!name.is_empty() && id.parse() == Ok(uid)).then(|| name.to_owned())
    })
}

/// Connects to the daemon socket, and starts the daemon first when the socket is absent. The start lock makes clients that find no socket at the same time start one daemon: the first one starts it, and the others find its socket once they hold the lock.
pub async fn connect(config: &ClientConfig) -> Result<UnixStream, ClientError> {
    match UnixStream::connect(&config.socket).await {
        Ok(stream) => return Ok(stream),
        Err(error) if absent(&error) => {}
        Err(error) => return Err(io_error("connect to the daemon socket")(error)),
    }
    let Some(fold_exe) = config.fold_exe.clone() else {
        return Err(ClientError::NoDaemon {
            path: config.socket.clone(),
            daemon_child: daemon_child(),
        });
    };
    let config = config.clone();
    let stream = tokio::task::spawn_blocking(move || start_and_connect(&config, &fold_exe))
        .await
        .map_err(|error| io_error("start the daemon")(io::Error::other(error)))??;
    stream
        .set_nonblocking(true)
        .map_err(io_error("connect to the daemon socket"))?;
    UnixStream::from_std(stream).map_err(io_error("connect to the daemon socket"))
}

/// A socket file without a listener is a daemon that did not stop cleanly; the next daemon removes it, as it removes any other file at the socket path, which Linux refuses as a connection and macOS as `ENOTSOCK`. A path the platform cannot take as a socket address, such as one longer than the 104 bytes macOS allows, has no daemon either: none could bind it.
fn absent(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused | io::ErrorKind::InvalidInput
    ) || error.raw_os_error() == Some(rustix::io::Errno::NOTSOCK.raw_os_error())
}

fn start_and_connect(
    config: &ClientConfig,
    fold_exe: &Path,
) -> Result<std::os::unix::net::UnixStream, ClientError> {
    let runtime_dir = config
        .runtime_dir
        .as_ref()
        .ok_or(ClientError::RuntimeDirMissing)?;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(runtime_dir)
        .map_err(io_error("create the runtime directory"))?;
    std::fs::set_permissions(runtime_dir, std::fs::Permissions::from_mode(0o700))
        .map_err(io_error("restrict the runtime directory"))?;
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .mode(0o600)
        .open(runtime_dir.join(START_LOCK_FILE))
        .map_err(io_error("open the start lock"))?;
    lock.lock().map_err(io_error("take the start lock"))?;
    if let Some(stream) = try_connect(config)? {
        return Ok(stream);
    }
    let mut daemon = Command::new(fold_exe)
        .arg("serve")
        .arg("--socket")
        .arg(&config.socket)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        // The daemon outlives this session, so it must not keep a task workspace as its working directory.
        .current_dir("/")
        .process_group(0)
        .spawn()
        .map_err(io_error("start the daemon"))?;
    let deadline = Instant::now() + START_TIMEOUT;
    let mut backoff = FIRST_BACKOFF;
    loop {
        if let Some(stream) = try_connect(config)? {
            reap(daemon);
            return Ok(stream);
        }
        if daemon
            .try_wait()
            .map_err(io_error("watch the daemon"))?
            .is_some()
        {
            return Err(ClientError::StartFailed);
        }
        if Instant::now() >= deadline {
            reap(daemon);
            return Err(ClientError::StartTimeout {
                path: config.socket.clone(),
            });
        }
        std::thread::sleep(backoff);
        backoff = (backoff * 2).min(MAX_BACKOFF);
    }
}

fn try_connect(
    config: &ClientConfig,
) -> Result<Option<std::os::unix::net::UnixStream>, ClientError> {
    match std::os::unix::net::UnixStream::connect(&config.socket) {
        Ok(stream) => Ok(Some(stream)),
        Err(error) if absent(&error) => Ok(None),
        Err(error) => Err(io_error("connect to the daemon socket")(error)),
    }
}

/// The daemon outlives this process; a thread waits for it so it is not a zombie while this process runs. `fld claude` replaces itself with `claude`, which ends that thread: a daemon that stops during that session is a zombie of `claude` until the session ends and init reaps it, one at most, because the session starts no second daemon this way. An intermediate starter process would avoid it, but then the client could not tell a daemon that failed at start from one that is slow to listen.
fn reap(mut daemon: Child) {
    std::thread::spawn(move || daemon.wait());
}

#[derive(Debug, Error)]
pub enum HandshakeError {
    #[error("the handshake with the daemon failed: {0}")]
    Io(io::Error),
    #[error("the daemon sent no valid handshake answer")]
    NoAnswer,
    #[error("{code}: {message}{}", hint.as_ref().map(|hint| format!(" ({hint})")).unwrap_or_default())]
    Refused {
        code: String,
        message: String,
        hint: Option<String>,
    },
}

/// The adapter's first line: the [`Hello`] with its options beside its fields in one JSON object, as the daemon reads them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HelloLine {
    #[serde(flatten)]
    pub hello: Hello,
    #[serde(flatten)]
    pub options: HelloOptions,
}

impl HelloLine {
    /// The same line with the replay mark, which `fld mcp` sends on every reconnect after the first connect, so the daemon never takes over a main session on it.
    pub fn replay(&self) -> Self {
        Self {
            hello: self.hello.clone(),
            options: HelloOptions {
                reconnect: true,
                ..self.options.clone()
            },
        }
    }
}

impl From<Hello> for HelloLine {
    fn from(hello: Hello) -> Self {
        Self {
            hello,
            options: HelloOptions::default(),
        }
    }
}

/// Sends `hello` as the first line of a daemon socket that speaks MCP and reads the daemon's one-line answer. The halves it returns carry the MCP session that follows; the read half may already hold bytes of it.
pub async fn handshake(
    stream: UnixStream,
    hello: &HelloLine,
) -> Result<(BufReader<OwnedReadHalf>, OwnedWriteHalf), HandshakeError> {
    let (read, mut write) = stream.into_split();
    let mut line = serde_json::to_vec(hello).map_err(|_| HandshakeError::NoAnswer)?;
    line.push(b'\n');
    write.write_all(&line).await.map_err(HandshakeError::Io)?;
    let mut read = BufReader::new(read);
    let mut answer = Vec::new();
    (&mut read)
        .take(MAX_LINE as u64)
        .read_until(b'\n', &mut answer)
        .await
        .map_err(HandshakeError::Io)?;
    let answer: Answer = serde_json::from_slice(&answer).map_err(|_| HandshakeError::NoAnswer)?;
    if answer.ok {
        return Ok((read, write));
    }
    Err(match answer.error {
        Some(error) => HandshakeError::Refused {
            code: error.code,
            message: error.message,
            hint: error.hint,
        },
        None => HandshakeError::NoAnswer,
    })
}

/// An answer from the daemon's HTTP API.
#[derive(Debug, Clone, PartialEq)]
pub struct Response {
    pub status: u16,
    /// `Value::Null` for an empty body.
    pub body: Value,
}

/// What the error envelope `{"error": {"code", "message", "details": {"hint"}}}` of a refused request holds. A field is `None` when the body lacks it, as it does for an answer that is not from fold.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Refusal {
    pub code: Option<String>,
    pub message: Option<String>,
    pub hint: Option<String>,
}

impl Response {
    /// Whether the status is in the 2xx range.
    pub fn is_success(&self) -> bool {
        (200..300).contains(&self.status)
    }

    /// The error envelope of the body, whatever the status.
    pub fn refusal(&self) -> Refusal {
        let error = &self.body["error"];
        let text = |value: &Value| value.as_str().map(str::to_owned);
        Refusal {
            code: text(&error["code"]),
            message: text(&error["message"]),
            hint: text(&error["details"]["hint"]),
        }
    }
}

/// Sends the CLI's HTTP/1.1 requests over the socket, one connection per request.
#[derive(Debug, Clone)]
pub struct DaemonClient {
    config: ClientConfig,
    caller: Caller,
}

/// How the daemon learns the human behind a request.
#[derive(Debug, Clone)]
enum Caller {
    /// The human header names the human, on the daemon owner's own socket.
    Named(Option<String>),
    /// A shared project's socket takes the human from the kernel's peer uid, so the client names none. The client talks only to a listener of `server_uid`, the owner of the project, which the kernel names for the connected socket: a check of the socket file before the connect cannot rule out a file that another member of the group put there in between.
    Peer { server_uid: u32 },
}

impl DaemonClient {
    /// The human is checked only once a daemon answers the connection, so a command that finds no daemon never needs one.
    pub fn new(config: ClientConfig, human: Option<String>) -> Self {
        Self {
            config,
            caller: Caller::Named(human),
        }
    }

    /// A client of a shared project's socket: it sends no human header and so never claims a name, and it sends nothing to a listener that does not run as `server_uid`.
    pub fn peer(config: ClientConfig, server_uid: u32) -> Self {
        Self {
            config,
            caller: Caller::Peer { server_uid },
        }
    }

    pub async fn request(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<Response, ClientError> {
        let stream = connect(&self.config).await?;
        let human = match &self.caller {
            Caller::Named(human) => {
                let human = human.as_deref().ok_or(ClientError::HumanUnknown)?;
                Some(
                    HeaderValue::from_bytes(human.as_bytes())
                        .map_err(|_| ClientError::HumanInvalid)?,
                )
            }
            Caller::Peer { server_uid } => {
                let uid = stream
                    .peer_cred()
                    .map_err(io_error("read the owner of the daemon socket"))?
                    .uid();
                if uid != *server_uid {
                    return Err(ClientError::ForeignPeer {
                        path: self.config.socket.clone(),
                        uid,
                        expected: *server_uid,
                    });
                }
                None
            }
        };
        send(stream, method, path, human, body).await
    }
}

/// Sends `GET path` without a human to a daemon that already runs, and never starts one: `None` when no daemon listens on `socket`.
pub async fn probe(socket: &Path, path: &str) -> Result<Option<Response>, ClientError> {
    let stream = match UnixStream::connect(socket).await {
        Ok(stream) => stream,
        Err(error) if absent(&error) => return Ok(None),
        Err(error) => return Err(io_error("connect to the daemon socket")(error)),
    };
    send(stream, Method::GET, path, None, None).await.map(Some)
}

/// One HTTP/1.1 exchange over `stream`, as `human` when one is given.
async fn send(
    stream: UnixStream,
    method: Method,
    path: &str,
    human: Option<HeaderValue>,
    body: Option<&Value>,
) -> Result<Response, ClientError> {
    let (mut sender, connection) =
        hyper::client::conn::http1::handshake(TokioIo::new(stream)).await?;
    let driver = tokio::spawn(connection);
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .header(HOST, "fold");
    if let Some(human) = human {
        request = request.header(HUMAN_HEADER, human);
    }
    let bytes = match body {
        Some(body) => {
            request = request.header(CONTENT_TYPE, "application/json");
            Bytes::from(body.to_string())
        }
        None => Bytes::new(),
    };
    let request = request
        .body(Full::new(bytes))
        .map_err(|error| io_error("build the request")(io::Error::other(error)))?;
    let response = sender.send_request(request).await?;
    let status = response.status().as_u16();
    let bytes = response.into_body().collect().await?.to_bytes();
    driver.abort();
    let body = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).map_err(|_| ClientError::Body)?
    };
    Ok(Response { status, body })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os(text: &str) -> Option<OsString> {
        Some(OsString::from(text))
    }

    #[test]
    fn fold_human_wins_then_user_then_logname() {
        assert_eq!(
            human_from(os("lead"), os("ana"), os("ana2")).unwrap(),
            "lead"
        );
        assert_eq!(human_from(None, os("ana"), os("ana2")).unwrap(), "ana");
        assert_eq!(human_from(os(""), os("ana"), None).unwrap(), "ana");
        assert_eq!(human_from(None, os(""), os("ana2")).unwrap(), "ana2");
        assert!(matches!(
            human_from(None, None, os("")),
            Err(ClientError::HumanUnknown)
        ));
    }

    #[test]
    fn a_refusal_reads_code_message_and_the_hint_below_details() {
        let refused = Response {
            status: 409,
            body: serde_json::json!({"error": {
                "code": "main_tag_denied", "message": "taken", "details": {"hint": "run fld claude"},
            }}),
        };
        assert!(!refused.is_success());
        assert_eq!(
            refused.refusal(),
            Refusal {
                code: Some("main_tag_denied".to_owned()),
                message: Some("taken".to_owned()),
                hint: Some("run fld claude".to_owned()),
            }
        );
        let bare = Response {
            status: 200,
            body: Value::Null,
        };
        assert!(bare.is_success());
        assert_eq!(bare.refusal(), Refusal::default());
    }

    #[test]
    fn the_account_name_comes_from_the_passwd_line_of_the_uid() {
        let passwd = "root:x:0:0:root:/root:/bin/sh\n:x:7:7::/:/bin/sh\nbroken\nana:x:1000:1000:Ana:/home/ana:/bin/zsh\n";
        assert_eq!(account_name(passwd, 0).as_deref(), Some("root"));
        assert_eq!(account_name(passwd, 1000).as_deref(), Some("ana"));
        assert_eq!(account_name(passwd, 7), None);
        assert_eq!(account_name(passwd, 42), None);
    }

    #[tokio::test]
    async fn the_human_is_checked_only_when_a_daemon_answers() {
        let dir = tempfile::TempDir::new().unwrap();
        let config = |socket: &str| ClientConfig {
            socket: dir.path().join(socket),
            runtime_dir: None,
            fold_exe: None,
        };
        let request = |client: DaemonClient| async move {
            client.request(Method::GET, "/", None).await.unwrap_err()
        };
        let error = request(DaemonClient::new(config("none.sock"), None)).await;
        assert!(matches!(error, ClientError::NoDaemon { .. }), "{error}");
        // A run inside a fold check carries the daemon's marker, which adds the hint after the path.
        assert!(error.to_string().contains("none.sock"), "{error}");
        let child = ClientError::NoDaemon {
            path: "/run/fold.sock".into(),
            daemon_child: true,
        };
        assert!(
            child
                .to_string()
                .starts_with("no daemon listens on /run/fold.sock; ")
                && child.to_string().contains("`fld restart`"),
            "{child}"
        );
        let person = ClientError::NoDaemon {
            path: "/run/fold.sock".into(),
            daemon_child: false,
        };
        assert_eq!(person.to_string(), "no daemon listens on /run/fold.sock");

        let _listener =
            std::os::unix::net::UnixListener::bind(dir.path().join("live.sock")).unwrap();
        let error = request(DaemonClient::new(config("live.sock"), None)).await;
        assert!(matches!(error, ClientError::HumanUnknown), "{error}");
        let error = request(DaemonClient::new(config("live.sock"), Some("a\nb".into()))).await;
        assert!(matches!(error, ClientError::HumanInvalid), "{error}");
    }
}
