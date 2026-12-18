use std::io::Cursor;
use std::path::{Component, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use fold_core::{AgentName, FoldError, Tag, codes};
use rmcp::ServiceExt;
use rmcp::service::ServerInitializeError;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::UnixStream;

use super::FoldServer;
use super::agents::NeedsYouFooter;
use super::error::{ErrorBody, from_agent, from_project};
use crate::daemon::AppState;
use crate::services::agents::{AgentService, MainConnection, MainLink, SessionContext, peers};
use crate::services::events::EventService;
use crate::services::messages::MessageService;
use crate::services::projects;
use crate::services::reviews::ReviewService;
use crate::services::tasks::TaskService;
use crate::services::workspaces::WorkspaceService;
use crate::socket::{HandshakeHandler, SocketPeer};

/// The value of `fold` in the adapter's line. A daemon answers any other value with `protocol_version_unsupported`.
pub const PROTOCOL_VERSION: u64 = 1;

/// The longest handshake line, newline included.
pub const MAX_LINE: usize = 4096;

pub const LINE_TIMEOUT: Duration = Duration::from_secs(5);

/// The adapter's first line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hello {
    pub fold: u64,
    /// The canonical working directory of the session.
    pub cwd: PathBuf,
    /// The adapter's own pid. The session records the kernel's peer pid instead whenever the transport reports one.
    pub pid: u32,
    /// `FOLD_AGENT`; an empty name counts as unset.
    pub agent: Option<String>,
    /// `FOLD_AGENT_TAGS`, split at commas: the tags the session's agent registers with, such as `main` from `fld claude`. They need `agent`, and an adapter that sends none omits the field.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    /// The session's Claude Code inbox, when Claude Code gave the adapter one. It needs `agent`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inbox: Option<SessionInbox>,
}

/// The options of the adapter's first line, next to the fields of [`Hello`] in the same JSON object. An adapter adds them with `#[serde(flatten)]` beside its `Hello`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HelloOptions {
    /// `true` keeps the live connections of an earlier session of the same main agent open next to this one, and both get notices. Without it, a session that registers with the `main` tag from outside every worker's process tree takes over: fold closes the connection of each earlier session of another Claude Code process and then posts the takeover notice to its inbox; a connection of the same process, with the same inbox, is closed without a notice. It changes nothing for any other session, and an adapter that sends `false` omits the field.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub keep_others: bool,
    /// `true` marks the line as a replay: `fld mcp` sends it again when it reconnects to the same session, such as after a daemon restart. A main handshake with the mark never takes over and connects next to the live connections as `keep_others` does, so a replay never ends a session that started after this one; it is still refused with `main_session_taken_over` when a newer session took this adapter over. An adapter that sends `false` omits the field.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub reconnect: bool,
}

/// `CLAUDE_CODE_MESSAGING_SOCKET` and `CLAUDE_CODE_MESSAGING_TOKEN` of the session. Its `Debug` leaves the token out, so a logged handshake never shows it.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionInbox {
    pub socket: PathBuf,
    pub token: String,
}

impl std::fmt::Debug for SessionInbox {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionInbox")
            .field("socket", &self.socket)
            .finish_non_exhaustive()
    }
}

/// The daemon's answer line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Answer {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<ErrorBody>,
}

impl Answer {
    pub fn accepted(project: &str) -> Self {
        Self {
            ok: true,
            project: Some(project.to_owned()),
            error: None,
        }
    }

    pub fn refused(error: &FoldError) -> Self {
        Self {
            ok: false,
            project: None,
            error: Some(error.into()),
        }
    }

    /// The answer as one line, newline included.
    pub fn line(&self) -> Vec<u8> {
        let mut line = serde_json::to_vec(self).unwrap_or_default();
        line.push(b'\n');
        line
    }
}

/// The handler the socket server runs for a connection that starts with `{`.
pub fn handler(state: AppState) -> HandshakeHandler {
    Arc::new(move |stream: UnixStream, peer: SocketPeer| {
        Box::pin(accept(state.clone(), stream, peer))
    })
}

/// Serves one adapter connection: reads the handshake line, opens the session, answers, serves MCP on the rest of the stream and ends the session when the stream closes. `peer` is the kernel's view of the client, which decides the agents the session may bind to.
pub async fn accept<S>(state: AppState, stream: S, peer: SocketPeer)
where
    S: AsyncRead + AsyncWrite + Send + 'static,
{
    let (mut read, mut write) = tokio::io::split(stream);
    let opened = match tokio::time::timeout(LINE_TIMEOUT, read_line(&mut read)).await {
        Ok(Ok((line, rest))) => open(&state, &line, peer).await.map(|opened| (opened, rest)),
        Ok(Err(error)) => Err(error),
        Err(_) => Err(invalid("no handshake line arrived within 5 seconds")),
    };
    let (
        Opened {
            agents,
            events,
            workspaces,
            tasks,
            messages,
            reviews,
            session,
            project,
            handle,
            main,
        },
        rest,
    ) = match opened {
        Ok(opened) => opened,
        Err(error) => {
            if write
                .write_all(&Answer::refused(&error).line())
                .await
                .is_ok()
            {
                let _ = write.shutdown().await;
            }
            return;
        }
    };
    if write
        .write_all(&Answer::accepted(&project).line())
        .await
        .is_ok()
    {
        let server = FoldServer::new(
            agents.clone(),
            events,
            workspaces,
            tasks,
            messages,
            session.clone(),
        )
        .with_reviews(reviews)
        .with_footer_source(Arc::new(NeedsYouFooter::new(
            agents.clone(),
            handle.clone(),
            state.projects.notify().cloned(),
        )))
        .with_project(handle)
        .with_notify(state.projects.notify().cloned());
        // Bytes the client sent after its line belong to MCP.
        let read = Cursor::new(rest).chain(read);
        match server.serve((read, write)).await {
            Ok(running) => {
                let cancel = running.cancellation_token();
                let waiting = running.waiting();
                tokio::pin!(waiting);
                let closed = async {
                    match &main {
                        Some(link) => link.close.notified().await,
                        None => std::future::pending().await,
                    }
                };
                tokio::select! {
                    _ = &mut waiting => {}
                    () = closed => {
                        tracing::info!(project, "a new main session took over this connection");
                        cancel.cancel();
                        let _ = waiting.await;
                    }
                }
            }
            Err(error) => tracing::debug!(
                project,
                reason = init_failure(&error),
                "an MCP session ended during initialisation"
            ),
        }
    }
    if let Err(error) = agents.end_session(&session).await {
        tracing::error!(
            project,
            code = from_agent(error).code(),
            "could not end a session"
        );
    }
}

/// The kind of a failed MCP initialisation. The error's own text can quote the client's first message, which may carry content.
fn init_failure(error: &ServerInitializeError) -> &'static str {
    match error {
        ServerInitializeError::ConnectionClosed(_) | ServerInitializeError::Cancelled => "closed",
        ServerInitializeError::ExpectedInitializeRequest(_) => "no initialize request",
        _ => "protocol error",
    }
}

/// The line without its newline, and the bytes read after it.
async fn read_line<R>(read: &mut R) -> Result<(Vec<u8>, Vec<u8>), FoldError>
where
    R: AsyncRead + Unpin,
{
    let mut line = Vec::with_capacity(512);
    let mut chunk = [0_u8; 1024];
    loop {
        let room = (MAX_LINE - line.len()).min(chunk.len());
        if room == 0 {
            return Err(invalid("the handshake line is longer than 4 KiB"));
        }
        let read = read
            .read(&mut chunk[..room])
            .await
            .map_err(|_| invalid("the connection failed during the handshake"))?;
        if read == 0 {
            return Err(invalid(
                "the connection closed before the handshake line ended",
            ));
        }
        let start = line.len();
        line.extend_from_slice(&chunk[..read]);
        if let Some(offset) = line[start..].iter().position(|byte| *byte == b'\n') {
            let rest = line.split_off(start + offset + 1);
            line.pop();
            return Ok((line, rest));
        }
    }
}

/// Checks the version before the shape, so an adapter of another version always learns that the versions differ.
pub fn parse_hello(line: &[u8]) -> Result<Hello, FoldError> {
    parse_line(line).map(|(hello, _)| hello)
}

/// [`parse_hello`] with the line's options.
pub fn parse_line(line: &[u8]) -> Result<(Hello, HelloOptions), FoldError> {
    let value: Value =
        serde_json::from_slice(line).map_err(|_| invalid("the handshake line is not JSON"))?;
    match value.get("fold").and_then(Value::as_u64) {
        Some(PROTOCOL_VERSION) => {}
        Some(_) => {
            return Err(FoldError::new(
                codes::PROTOCOL_VERSION_UNSUPPORTED,
                format!("this daemon speaks handshake version {PROTOCOL_VERSION}"),
            )
            .with_hint("run the fld binary of the running daemon, or restart the daemon"));
        }
        None => return Err(invalid("the handshake line has no protocol version")),
    }
    let options: HelloOptions = serde_json::from_value(value.clone())
        .map_err(|_| invalid("keep_others and reconnect must be true or false"))?;
    let mut hello: Hello = serde_json::from_value(value)
        .map_err(|_| invalid("the handshake line needs fold, cwd, pid and agent"))?;
    let canonical = hello.cwd.is_absolute()
        && hello
            .cwd
            .components()
            .all(|component| matches!(component, Component::RootDir | Component::Normal(_)));
    if !canonical {
        return Err(invalid("cwd must be a canonical absolute path"));
    }
    if hello.agent.as_deref() == Some("") {
        hello.agent = None;
    }
    Ok((hello, options))
}

/// What an accepted handshake serves.
struct Opened {
    agents: AgentService,
    events: EventService,
    workspaces: WorkspaceService,
    tasks: TaskService,
    messages: MessageService,
    reviews: ReviewService,
    session: SessionContext,
    project: String,
    handle: std::sync::Weak<crate::projects::ProjectHandle>,
    /// For an interactive main session: the link that a newer session closes when it takes this one over. It lives until the connection has ended.
    main: Option<MainLink>,
}

async fn open(state: &AppState, line: &[u8], peer: SocketPeer) -> Result<Opened, FoldError> {
    let (hello, options) = parse_line(line)?;
    let agent = hello.agent.as_deref().map(AgentName::parse).transpose()?;
    let tags = hello
        .tags
        .iter()
        .map(|tag| Tag::parse(tag))
        .collect::<Result<Vec<_>, _>>()?;
    let handle = projects::open_for_dir(state, &hello.cwd)
        .await
        .map_err(from_project)?;
    let agents = handle.agents();
    let events = EventService::new(handle.store.clone(), handle.bus.clone());
    let workspaces = WorkspaceService::for_project(&handle);
    let messages = handle.messages(&state.registry);
    let worker = peers::peer_worker(&state.projects, peer.pid)
        .await
        .map_err(from_agent)?;
    // The kernel's pid when the transport has one; an in-process stream has no peer and records the pid it sent.
    let pid = peer.pid.unwrap_or(hello.pid);
    let inbox_socket = hello.inbox.as_ref().map(|inbox| inbox.socket.clone());
    agents
        .refuse_taken_over(agent.as_ref(), pid, inbox_socket.as_ref())
        .await
        .map_err(from_agent)?;
    let mut session = agents
        .start_session_in(pid, &hello.cwd)
        .await
        .map_err(from_agent)?;
    session.peer = peers::session_peer(worker, &handle.slug);
    if let (Some(agent), Some(inbox)) = (&agent, hello.inbox)
        && let Err(error) = agents.keep_session_inbox(&session, agent, inbox.socket, &inbox.token)
    {
        tracing::debug!(
            project = handle.slug,
            code = from_agent(error).code(),
            "the adapter's inbox socket was refused"
        );
    }
    if let Some(agent) = &agent
        && let Err(error) = agents.register_agent(&mut session, agent, &tags).await
    {
        let _ = agents.end_session(&session).await;
        return Err(from_agent(error));
    }
    let connection = MainConnection {
        pid,
        inbox: inbox_socket,
        keep_others: options.keep_others,
        reconnect: options.reconnect,
    };
    let main = match agents
        .enter_main_connection(&session, &tags, &connection)
        .await
    {
        Ok(main) => main,
        Err(error) => {
            let _ = agents.end_session(&session).await;
            return Err(from_agent(error));
        }
    };
    // Only the kernel's pid: a pid that the line claims could name the user's own terminal.
    if main.is_some()
        && let Some(adapter) = peer.pid
    {
        match peers::register_main_session(&state.registry, state.clock.now(), adapter).await {
            Ok(Some(_)) => {}
            Ok(None) => tracing::warn!(
                project = handle.slug,
                pid = adapter,
                "found no Claude Code process above a main session's adapter"
            ),
            Err(error) => {
                let _ = agents.end_session(&session).await;
                return Err(from_agent(error));
            }
        }
    }
    Ok(Opened {
        agents,
        events,
        workspaces,
        tasks: handle.tasks.clone().with_main_link(main.as_ref()),
        messages,
        reviews: handle.reviews(&state.registry),
        session,
        project: handle.slug.clone(),
        handle: Arc::downgrade(&handle),
        main,
    })
}

fn invalid(message: &str) -> FoldError {
    FoldError::new(codes::INVALID_HANDSHAKE, message)
}
