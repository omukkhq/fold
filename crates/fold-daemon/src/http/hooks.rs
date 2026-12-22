use std::path::{Path, PathBuf};

use axum::extract::State;
use axum::{Extension, Json};
use fold_core::{AgentName, FoldError, MessageId, codes};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;

use super::SocketOnly;
use super::actor::refuse_pid;
use super::error::{ApiError, ApiJson, ErrorEnvelope};
use crate::daemon::AppState;
use crate::services::agents::{ChangesAfterNote, peers};
use crate::services::projects;
use crate::socket::SocketPeer;

pub fn routes() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(session_start))
        .routes(routes!(main_role))
        .routes(routes!(main_window))
        .routes(routes!(main_handoff_text))
        .routes(routes!(main_handoff_request))
        .routes(routes!(main_session))
        .routes(routes!(stop))
        .routes(routes!(stop_delivered))
        .routes(routes!(edit))
}

/// Not `Debug`: `token` must never reach a log line.
#[derive(Deserialize, ToSchema)]
pub struct SessionStartHook {
    /// The session's canonical working directory; the project is the registered one whose root holds it.
    pub cwd: String,
    /// `FOLD_AGENT` of the session.
    pub agent: String,
    /// `CLAUDE_CODE_MESSAGING_SOCKET`, or `FOLD_OMP_INBOX` in an omp main window, the absolute path of the session's inbox socket. Used only together with `token`.
    pub socket: Option<String>,
    /// `CLAUDE_CODE_MESSAGING_TOKEN`, or `FOLD_OMP_INBOX_KEY` in an omp main window. Used only together with `socket`.
    pub token: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct SessionStartContext {
    /// The text for the session's context, at most 1500 characters. For the interactive main agent the full text of its newest hand-off note follows, with its time (UTC) and session, and the whole text has at most 10,000 characters. Every source of the session gets it.
    pub context: String,
    /// Only for the interactive main agent, not for the supervised main, a session that a newer main session took over or any other agent: the fold changes after its newest hand-off note.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub since_note: Option<SinceNote>,
}

/// The fold changes of main, a worker of main or a human after the main agent's newest hand-off note, of the types the next main session sees. `integration.succeeded` counts only for a direct change.
#[derive(Debug, Serialize, ToSchema)]
pub struct SinceNote {
    /// UTC milliseconds when the newest note was stored; `null` without a note, and then the changes count from the start of the project.
    #[schema(value_type = Option<i64>, required = true)]
    pub note_at: Option<fold_core::Timestamp>,
    /// The first 200 changes after the note, oldest first.
    pub changes: Vec<SinceNoteChange>,
    /// How many more changes follow those in `changes`.
    pub more: u64,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct SinceNoteChange {
    /// UTC milliseconds of the change.
    #[schema(value_type = i64)]
    pub at: fold_core::Timestamp,
    /// Who made the change, such as `main`, `main/ui` or `human:ana`.
    pub actor: String,
    /// The event type, such as `task.created`.
    #[serde(rename = "type")]
    pub event_type: String,
    /// The public id of the item the change is about: a task such as `T-12`, a request such as `RQ-3`, a changeset such as `C-40`, an area such as `web`, or for a recorded human change its revision such as `r17`.
    #[schema(required = true)]
    pub item: Option<String>,
    /// The task's current title; `null` for an item without a title.
    #[schema(required = true)]
    pub title: Option<String>,
}

impl From<ChangesAfterNote> for SinceNote {
    fn from(found: ChangesAfterNote) -> Self {
        Self {
            note_at: found.note_at,
            changes: found
                .changes
                .into_iter()
                .map(|change| SinceNoteChange {
                    at: change.at,
                    actor: change.actor.to_string(),
                    event_type: change.event_type.as_str().to_owned(),
                    item: change.item,
                    title: change.title,
                })
                .collect(),
            more: found.more,
        }
    }
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct StopHook {
    /// The session's canonical working directory.
    pub cwd: String,
    /// `FOLD_AGENT` of the session.
    pub agent: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct StopUnread {
    /// The unacknowledged messages of the agent's worker, without those it sent itself; 0 when the agent has seen each of them and an earlier stop already named it, so a stop keeps a turn going at most once for a message it named.
    pub unread: u64,
    /// The hook's reason to keep the turn going: the messages that no inbox, notice or wait has shown the agent yet, oldest first, up to 16 KB of text, then how many more there are. `null` when there is none.
    #[schema(required = true)]
    pub reason: Option<String>,
    /// The messages `reason` carries, such as `m-4`. They count as delivered once the hook reports them to `/api/v1/hooks/stop/delivered`.
    pub messages: Vec<String>,
    /// Every message of `unread`, such as `m-4`. Once the hook reports them to `/api/v1/hooks/stop/delivered`, no later stop keeps a turn going for them again while they stay unacknowledged and shown; empty when `unread` is 0.
    pub named: Vec<String>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct StopDelivered {
    /// The session's canonical working directory.
    pub cwd: String,
    /// `FOLD_AGENT` of the session.
    pub agent: String,
    /// The messages of the reason the hook gave to its session.
    pub messages: Vec<String>,
    /// The messages the stop's answer named, which no later stop names again; none when left out.
    #[serde(default)]
    pub named: Vec<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct StopMarked {
    /// The recipient rows this call marked delivered.
    pub delivered: u64,
}

/// The Claude Code session-start hook of an agent: stores the session's inbox socket for the session push when `socket` and `token` are both present, and keeps it in the daemon's own file of the agent, outside the project folder, for a restarted daemon; the inbox of an agent the project does not know yet waits in the daemon's memory until a session's adapter registers the agent. Then it returns the session's context. Socket only. A process under a worker names only that worker's own agent.
#[utoipa::path(
    post,
    path = "/api/v1/hooks/session-start",
    operation_id = "hook_session_start",
    request_body = SessionStartHook,
    responses(
        (status = 200, description = "The session's context", body = SessionStartContext),
        (status = 400, description = "The body, the agent name or the push target is not valid", body = ErrorEnvelope),
        (status = 403, description = "`worker_peer_refused`: a process under a worker, or under a check that fold runs, names an agent it may not act as", body = ErrorEnvelope),
        (status = 404, description = "Not on the socket, or no registered project holds `cwd`", body = ErrorEnvelope),
        (status = 503, description = "The project failed to open", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
pub async fn session_start(
    _socket: SocketOnly,
    State(state): State<AppState>,
    peer: Option<Extension<SocketPeer>>,
    ApiJson(request): ApiJson<SessionStartHook>,
) -> Result<Json<SessionStartContext>, ApiError> {
    let agent = AgentName::parse(&request.agent).map_err(FoldError::from)?;
    let handle = projects::open_for_dir(&state, Path::new(&request.cwd)).await?;
    peers::require_peer_agent(&state.projects, pid(peer), &handle.slug, &agent).await?;
    let push = match (request.socket, request.token.as_deref()) {
        (Some(socket), Some(token)) => Some((PathBuf::from(socket), token)),
        _ => None,
    };
    let answer = handle
        .agents()
        .session_start(&handle.slug, &agent, &handle.tasks, push)
        .await?;
    Ok(Json(SessionStartContext {
        context: answer.context,
        since_note: answer.changes_after_note.map(SinceNote::from),
    }))
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct MainRoleHook {
    /// The session's canonical working directory.
    pub cwd: String,
    /// `FOLD_AGENT` of the session.
    pub agent: String,
    /// `CLAUDE_CODE_MESSAGING_SOCKET`, or `FOLD_OMP_INBOX` in an omp main window, the absolute path of the window's inbox socket. Each window's process has its own, so it tells two windows of one resumed session apart.
    pub socket: String,
    /// The Claude Code session id of the hook. fold does not use it to decide: after a resume the old and the new window share it.
    #[serde(default)]
    pub session_id: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct MainRole {
    /// A newer main session took the main role over from the window with this inbox socket, and its process still holds the socket. `false` for a socket fold does not know.
    pub lost: bool,
    /// UTC milliseconds of the takeover; `null` when `lost` is `false`.
    #[schema(value_type = Option<i64>, required = true)]
    pub lost_at: Option<fold_core::Timestamp>,
}

/// Whether the window with the inbox `socket` lost the main role of `agent` to a newer main session, and when. fold keeps a lost window while its process holds the socket, for at most seven days, across daemon restarts. It reads only memory and a small file of the daemon's own, so a prompt hook may ask it before each prompt. Socket only. A process under a worker names only that worker's own agent.
#[utoipa::path(
    post,
    path = "/api/v1/hooks/main-role",
    operation_id = "hook_main_role",
    request_body = MainRoleHook,
    responses(
        (status = 200, description = "Whether the window lost the main role", body = MainRole),
        (status = 400, description = "The body, the agent name or the socket path is not valid", body = ErrorEnvelope),
        (status = 403, description = "`worker_peer_refused`: a process under a worker, or under a check that fold runs, names an agent it may not act as", body = ErrorEnvelope),
        (status = 404, description = "Not on the socket, or no registered project holds `cwd`", body = ErrorEnvelope),
        (status = 503, description = "The project failed to open", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
pub async fn main_role(
    _socket: SocketOnly,
    State(state): State<AppState>,
    peer: Option<Extension<SocketPeer>>,
    ApiJson(request): ApiJson<MainRoleHook>,
) -> Result<Json<MainRole>, ApiError> {
    let agent = AgentName::parse(&request.agent).map_err(FoldError::from)?;
    let handle = projects::open_for_dir(&state, Path::new(&request.cwd)).await?;
    peers::require_peer_agent(&state.projects, pid(peer), &handle.slug, &agent).await?;
    let lost_at = handle
        .agents()
        .main_role_lost_at(&agent, Path::new(&request.socket))
        .await?;
    Ok(Json(MainRole {
        lost: lost_at.is_some(),
        lost_at,
    }))
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct MainWindowHook {
    /// The window's canonical working directory.
    pub cwd: String,
    /// `FOLD_AGENT` of the window.
    pub agent: String,
    /// `FOLD_OMP_INBOX`, the absolute path of the inbox socket that fold's omp extension binds for the whole omp process. It tells the window apart from every other window of the agent.
    pub socket: String,
    /// `true` when `fld omp --keep-others` started the window: it takes nothing over and connects next to the agent's other live main sessions.
    #[serde(default)]
    pub keep_others: bool,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct MainWindow {
    /// A newer main session took the main role over from this window before, so it took nothing over now.
    pub lost: bool,
    /// UTC milliseconds of that takeover; `null` when `lost` is `false`.
    #[schema(value_type = Option<i64>, required = true)]
    pub lost_at: Option<fold_core::Timestamp>,
    /// How many live main sessions of other windows this window took over.
    pub taken_over: u64,
}

/// The session-start hook of an omp main window that `fld omp` starts. omp starts the window's `fld mcp` only at its first fold tool call, so the window takes the main role here, as a handshake of `fld claude`'s session does: unless `keep_others`, it takes over the agent's live main sessions of other windows, which get the takeover notice and whose reconnects and prompts fold refuses from then on. A window that a newer session already took over takes nothing back. Socket only. A process under a worker names only that worker's own agent, and an agent that fold runs as a worker is refused.
#[utoipa::path(
    post,
    path = "/api/v1/hooks/main-window",
    operation_id = "hook_main_window",
    request_body = MainWindowHook,
    responses(
        (status = 200, description = "Whether the window holds the main role and what it took over", body = MainWindow),
        (status = 400, description = "The body, the agent name or the socket path is not valid, or nothing holds the socket (`invalid_push_target`)", body = ErrorEnvelope),
        (status = 403, description = "`worker_peer_refused`: a process under a worker, or under a check that fold runs, names an agent it may not act as", body = ErrorEnvelope),
        (status = 404, description = "Not on the socket, or no registered project holds `cwd`", body = ErrorEnvelope),
        (status = 409, description = "`main_supervised`: fold runs the agent as a worker", body = ErrorEnvelope),
        (status = 503, description = "The project failed to open", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
pub async fn main_window(
    _socket: SocketOnly,
    State(state): State<AppState>,
    peer: Option<Extension<SocketPeer>>,
    ApiJson(request): ApiJson<MainWindowHook>,
) -> Result<Json<MainWindow>, ApiError> {
    let agent = AgentName::parse(&request.agent).map_err(FoldError::from)?;
    let handle = projects::open_for_dir(&state, Path::new(&request.cwd)).await?;
    peers::require_peer_agent(&state.projects, pid(peer), &handle.slug, &agent).await?;
    let entry = handle
        .agents()
        .enter_main_window(&agent, Path::new(&request.socket), request.keep_others)
        .await?;
    Ok(Json(MainWindow {
        lost: entry.lost_at.is_some(),
        lost_at: entry.lost_at,
        taken_over: entry.taken_over,
    }))
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct MainHandoffHook {
    /// The session's canonical working directory.
    pub cwd: String,
    /// `FOLD_AGENT` of the session.
    pub agent: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct MainHandoffText {
    /// The newest note with its time (UTC) and session before it, as the session-start context shows it. `null` for an agent that is not the main agent and for a main agent without a note.
    #[schema(required = true)]
    pub text: Option<String>,
    /// UTC milliseconds when the note was stored; `null` when `text` is `null`.
    #[schema(value_type = Option<i64>, required = true)]
    pub at: Option<fold_core::Timestamp>,
    /// The session that wrote the note; `null` when `text` is `null`.
    #[schema(required = true)]
    pub session: Option<String>,
}

/// The newest hand-off note of the main agent, for the hook that shows it after a compaction. The text is the note's own: it goes into no log. Socket only. A process under a worker names only that worker's own agent.
#[utoipa::path(
    post,
    path = "/api/v1/hooks/main-handoff-text",
    operation_id = "hook_main_handoff_text",
    request_body = MainHandoffHook,
    responses(
        (status = 200, description = "The newest main hand-off note", body = MainHandoffText),
        (status = 400, description = "The body or the agent name is not valid", body = ErrorEnvelope),
        (status = 403, description = "`worker_peer_refused`: a process under a worker, or under a check that fold runs, names an agent it may not act as", body = ErrorEnvelope),
        (status = 404, description = "Not on the socket, or no registered project holds `cwd`", body = ErrorEnvelope),
        (status = 503, description = "The project failed to open", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
pub async fn main_handoff_text(
    _socket: SocketOnly,
    State(state): State<AppState>,
    peer: Option<Extension<SocketPeer>>,
    ApiJson(request): ApiJson<MainHandoffHook>,
) -> Result<Json<MainHandoffText>, ApiError> {
    let agent = AgentName::parse(&request.agent).map_err(FoldError::from)?;
    let handle = projects::open_for_dir(&state, Path::new(&request.cwd)).await?;
    peers::require_peer_agent(&state.projects, pid(peer), &handle.slug, &agent).await?;
    let note = handle.agents().main_handoff_text(&agent).await?;
    Ok(Json(match note {
        Some(note) => MainHandoffText {
            text: Some(note.render()),
            at: Some(note.at),
            session: Some(note.session),
        },
        None => MainHandoffText {
            text: None,
            at: None,
            session: None,
        },
    }))
}

#[derive(Debug, Serialize, ToSchema)]
pub struct MainHandoffRequested {
    /// How the request ended: `written` (a new note was stored), `session_ended` (the old session ended without one), `timed_out` (60 s passed without one), `no_live_session` (no interactive main session is live, nobody was asked) or `unreachable` (a main session is live but fold has no inbox socket to post to, nobody was asked).
    pub outcome: String,
    /// How long the call waited, in milliseconds by the daemon's clock.
    pub waited_ms: u64,
}

/// Before a takeover: asks the live interactive main session to write its hand-off note, then waits up to 60 seconds by the daemon's clock for a new note or for that session to end, and answers. It posts the notice to the session's inbox, so a main session without an inbox socket is not asked. The takeover itself stays as it is: `fld claude` and `fld new` start it after this call. Socket only. A process under a worker names only that worker's own agent.
#[utoipa::path(
    post,
    path = "/api/v1/hooks/main-handoff-request",
    operation_id = "hook_main_handoff_request",
    request_body = MainHandoffHook,
    responses(
        (status = 200, description = "How the request ended", body = MainHandoffRequested),
        (status = 400, description = "The body or the agent name is not valid", body = ErrorEnvelope),
        (status = 403, description = "`worker_peer_refused`: a process under a worker, or under a check that fold runs, names an agent it may not act as", body = ErrorEnvelope),
        (status = 404, description = "Not on the socket, or no registered project holds `cwd`", body = ErrorEnvelope),
        (status = 503, description = "The project failed to open", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
pub async fn main_handoff_request(
    _socket: SocketOnly,
    State(state): State<AppState>,
    peer: Option<Extension<SocketPeer>>,
    ApiJson(request): ApiJson<MainHandoffHook>,
) -> Result<Json<MainHandoffRequested>, ApiError> {
    let agent = AgentName::parse(&request.agent).map_err(FoldError::from)?;
    let handle = projects::open_for_dir(&state, Path::new(&request.cwd)).await?;
    peers::require_peer_agent(&state.projects, pid(peer), &handle.slug, &agent).await?;
    let asked = handle.agents().ask_main_handoff(&agent).await?;
    Ok(Json(MainHandoffRequested {
        outcome: asked.outcome.as_str().to_owned(),
        waited_ms: asked.waited_ms,
    }))
}

#[derive(Debug, Serialize, ToSchema)]
pub struct MainSessionRecorded {
    /// The recorded pid: the kernel's peer pid of the request, which the Claude Code process that replaces the launcher keeps.
    pub pid: u32,
}

/// Records the process that sends it, `fld claude` or `fld new` just before it replaces itself with `claude`, as the Claude Code process of a personal main session. From then on, while that process runs, also across a daemon restart, a request from it or from any process it starts names a human only for a read and never decides as one, so the main agent's Bash cannot approve, delegate or sign in for the person. The pid is the kernel's peer pid, never one the request states. Socket only, and refused from the tree of a worker, a check or a main session that is already recorded.
#[utoipa::path(
    post,
    path = "/api/v1/hooks/main-session",
    operation_id = "hook_main_session",
    responses(
        (status = 200, description = "The process is recorded", body = MainSessionRecorded),
        (status = 403, description = "`worker_peer_refused`: the request comes from the process tree of a worker that fold started or of a check command that fold runs; `main_session_peer_refused`: the request comes from the process tree of a personal main session", body = ErrorEnvelope),
        (status = 404, description = "Not on the socket", body = ErrorEnvelope),
        (status = 500, description = "Internal error, or the daemon could not read the process that sent the request", body = ErrorEnvelope),
    )
)]
pub async fn main_session(
    _socket: SocketOnly,
    State(state): State<AppState>,
    peer: Option<Extension<SocketPeer>>,
) -> Result<Json<MainSessionRecorded>, ApiError> {
    let pid = pid(peer);
    refuse_pid(&state, pid, true).await?;
    let recorded = match pid {
        Some(pid) => peers::register_main_session(&state.registry, state.clock.now(), pid).await?,
        None => None,
    };
    let pid = recorded.ok_or_else(|| {
        FoldError::new(
            codes::INTERNAL_ERROR,
            "the daemon could not read the process that started the main session",
        )
        .with_hint("run the command again")
    })?;
    Ok(Json(MainSessionRecorded { pid }))
}

/// The Claude Code stop hook of an agent: how many messages from other senders the agent has not acknowledged, and the text that carries those it has not seen yet. A message the agent sent itself is in neither, so it never keeps a turn going. Nothing is marked here, because the hook may give up on the answer; the hook reports what it used to `/api/v1/hooks/stop/delivered`. Socket only. A process under a worker names only that worker's own agent.
#[utoipa::path(
    post,
    path = "/api/v1/hooks/stop",
    operation_id = "hook_stop",
    request_body = StopHook,
    responses(
        (status = 200, description = "The agent's unread count and the messages", body = StopUnread),
        (status = 400, description = "The body or the agent name is not valid", body = ErrorEnvelope),
        (status = 403, description = "`worker_peer_refused`: a process under a worker, or under a check that fold runs, names an agent it may not act as", body = ErrorEnvelope),
        (status = 404, description = "Not on the socket, no registered project holds `cwd`, or the agent is not registered (`agent_not_registered`)", body = ErrorEnvelope),
        (status = 503, description = "The project failed to open", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
pub async fn stop(
    _socket: SocketOnly,
    State(state): State<AppState>,
    peer: Option<Extension<SocketPeer>>,
    ApiJson(request): ApiJson<StopHook>,
) -> Result<Json<StopUnread>, ApiError> {
    let agent = AgentName::parse(&request.agent).map_err(FoldError::from)?;
    let handle = projects::open_for_dir(&state, Path::new(&request.cwd)).await?;
    peers::require_peer_agent(&state.projects, pid(peer), &handle.slug, &agent).await?;
    let carried = handle
        .messages(&state.registry)
        .carry_for_stop(&agent)
        .await?;
    Ok(Json(StopUnread {
        unread: carried.unread,
        reason: carried.text,
        messages: carried.messages.iter().map(ToString::to_string).collect(),
        named: carried.named.iter().map(ToString::to_string).collect(),
    }))
}

/// The Claude Code stop hook of an agent after it gave its reason to the session: the messages the reason carried count as delivered, as an inbox read marks them, and the messages the answer named are not named by a later stop again. Socket only. A process under a worker names only that worker's own agent.
#[utoipa::path(
    post,
    path = "/api/v1/hooks/stop/delivered",
    operation_id = "hook_stop_delivered",
    request_body = StopDelivered,
    responses(
        (status = 200, description = "How many rows were marked delivered", body = StopMarked),
        (status = 400, description = "The body, the agent name or a message id is not valid", body = ErrorEnvelope),
        (status = 403, description = "`worker_peer_refused`: a process under a worker, or under a check that fold runs, names an agent it may not act as", body = ErrorEnvelope),
        (status = 404, description = "Not on the socket, or no registered project holds `cwd`", body = ErrorEnvelope),
        (status = 503, description = "The project failed to open", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
pub async fn stop_delivered(
    _socket: SocketOnly,
    State(state): State<AppState>,
    peer: Option<Extension<SocketPeer>>,
    ApiJson(request): ApiJson<StopDelivered>,
) -> Result<Json<StopMarked>, ApiError> {
    let agent = AgentName::parse(&request.agent).map_err(FoldError::from)?;
    let ids = |list: &[String]| {
        list.iter()
            .map(|id| id.parse::<MessageId>().map_err(FoldError::from))
            .collect::<Result<Vec<_>, _>>()
    };
    let messages = ids(&request.messages)?;
    let named = ids(&request.named)?;
    let handle = projects::open_for_dir(&state, Path::new(&request.cwd)).await?;
    peers::require_peer_agent(&state.projects, pid(peer), &handle.slug, &agent).await?;
    let delivered = handle
        .messages(&state.registry)
        .mark_carried(&agent, &messages, &named)
        .await?;
    Ok(Json(StopMarked { delivered }))
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct EditHook {
    /// The session's canonical working directory.
    pub cwd: String,
    /// `FOLD_AGENT` of the session.
    pub agent: String,
    /// The review checkout directory that holds the file to edit, relative to the project root, such as `.fold/ws/review-p-3`.
    pub workspace: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct EditDecision {
    /// The agent may edit files in the directory.
    pub allowed: bool,
    /// Why the edit is refused and what to do instead; `null` when it is allowed.
    #[schema(required = true)]
    pub reason: Option<String>,
}

/// The Claude Code edit guard of an agent, for a file in a review checkout: an agent edits only in an active review checkout of one proposal that its own worker owns, while its agent holds the proposal's review claim. Socket only. A process under a worker names only that worker's own agent.
#[utoipa::path(
    post,
    path = "/api/v1/hooks/edit",
    operation_id = "hook_edit",
    request_body = EditHook,
    responses(
        (status = 200, description = "Whether the agent may edit files in the directory", body = EditDecision),
        (status = 400, description = "The body or the agent name is not valid", body = ErrorEnvelope),
        (status = 403, description = "`worker_peer_refused`: a process under a worker, or under a check that fold runs, names an agent it may not act as", body = ErrorEnvelope),
        (status = 404, description = "Not on the socket, or no registered project holds `cwd`", body = ErrorEnvelope),
        (status = 503, description = "The project failed to open", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
pub async fn edit(
    _socket: SocketOnly,
    State(state): State<AppState>,
    peer: Option<Extension<SocketPeer>>,
    ApiJson(request): ApiJson<EditHook>,
) -> Result<Json<EditDecision>, ApiError> {
    let agent = AgentName::parse(&request.agent).map_err(FoldError::from)?;
    let handle = projects::open_for_dir(&state, Path::new(&request.cwd)).await?;
    peers::require_peer_agent(&state.projects, pid(peer), &handle.slug, &agent).await?;
    let refusal = handle
        .reviews(&state.registry)
        .checkout_edit_refusal(&agent, &request.workspace)
        .await?;
    Ok(Json(EditDecision {
        allowed: refusal.is_none(),
        reason: refusal,
    }))
}

fn pid(peer: Option<Extension<SocketPeer>>) -> Option<u32> {
    peer.and_then(|Extension(peer)| peer.pid)
}
