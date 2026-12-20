use axum::extract::{FromRequestParts, OptionalFromRequestParts};
use axum::http::HeaderMap;
use axum::http::header::COOKIE;
use axum::http::request::Parts;
use fold_core::{Actor, FoldError, HumanName, codes, policy};

use super::Transport;
use super::auth::SessionHuman;
use super::error::ApiError;
use super::shared::SharedHuman;
use crate::daemon::AppState;
use crate::services::agents::peers;
use crate::services::projects::{self, sharing};
use crate::socket::SocketPeer;

/// The header every CLI command sends over the Unix socket.
pub const HUMAN_HEADER: &str = "x-fold-human";

/// The named human behind a request, registered in the host registry on first use. On a shared project's socket it is the human of the peer's uid that the socket's gate admitted, whatever `x-fold-human` says. Over the daemon's socket the name comes only from `x-fold-human`, never from a process under a worker that fold started or under a check command that fold runs, and never names a human that another account owns. On either socket, a process under a personal main session's Claude Code process names a human only for a read that takes an `Option<Human>`, never for a route that requires one. Over HTTP it comes only from the live session that `fold_session` names, on loopback too: an agent runs as the host's user and can reach a loopback port, so a name that a request states itself, in a header or a cookie, would let it act as any human.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Human(pub HumanName);

impl Human {
    pub fn actor(&self) -> Actor {
        Actor::human(self.0.clone())
    }
}

impl FromRequestParts<AppState> for Human {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, ApiError> {
        named(parts, state, true).await?.ok_or_else(|| {
            FoldError::new(
                codes::HUMAN_NAME_REQUIRED,
                "the request does not name a human",
            )
            .with_hint("set FOLD_HUMAN to your name, then run the command again")
            .into()
        })
    }
}

/// A read that shows more to a named human, such as what waits for them, and the same as before to a request that names none. A name that is malformed, or claimed from a worker's process tree, is still refused; a personal main session's process reads as the human it names.
impl OptionalFromRequestParts<AppState> for Human {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Option<Self>, ApiError> {
        named(parts, state, false).await
    }
}

/// `decides` is true for a route that requires a human.
async fn named(parts: &Parts, state: &AppState, decides: bool) -> Result<Option<Human>, ApiError> {
    let raw = match parts.extensions.get::<Transport>() {
        // The gate made or found this human from the peer's uid; the header plays no part. The gate refused a worker's process already, for reads too.
        Some(Transport::Shared) => {
            if decides {
                refuse_peer(parts, state, true).await?;
            }
            return Ok(parts
                .extensions
                .get::<SharedHuman>()
                .map(|SharedHuman(name)| Human(name.clone())));
        }
        Some(Transport::Socket) => {
            let Some(raw) = header_name(parts)? else {
                return Ok(None);
            };
            refuse_peer(parts, state, decides).await?;
            let name = HumanName::parse(&raw).map_err(FoldError::from)?;
            let name = sharing::owner_socket_human(
                &state.registry,
                state.clock.as_ref(),
                state.projects.sharing(),
                &name,
            )
            .await?;
            return Ok(Some(Human(name)));
        }
        None => parts
            .extensions
            .get::<SessionHuman>()
            .map(|SessionHuman(name)| name.to_string()),
    };
    let Some(raw) = raw else {
        return Ok(None);
    };
    let name = HumanName::parse(&raw).map_err(FoldError::from)?;
    projects::ensure_human(&state.registry, state.clock.as_ref(), &name).await?;
    Ok(Some(Human(name)))
}

/// A worker's Bash, a check command and the main agent's Bash run as the host's user and can set `FOLD_HUMAN`, so the kernel's peer pid decides instead. `decides` is true for a route that requires a human, which a personal main session's process is refused too.
pub(crate) async fn refuse_peer(
    parts: &Parts,
    state: &AppState,
    decides: bool,
) -> Result<(), ApiError> {
    let pid = parts
        .extensions
        .get::<SocketPeer>()
        .and_then(|peer| peer.pid);
    refuse_pid(state, pid, decides).await
}

/// [`refuse_peer`] for the kernel's peer pid `pid`.
pub(crate) async fn refuse_pid(
    state: &AppState,
    pid: Option<u32>,
    decides: bool,
) -> Result<(), ApiError> {
    let peer = peers::human_peer(&state.projects, &state.registry, pid).await?;
    let refused = policy::can_name_human(peer, decides).map_err(FoldError::from);
    if refused.is_err() {
        tracing::warn!(
            ?peer,
            pid,
            "refused x-fold-human from an agent's process tree"
        );
    }
    refused?;
    Ok(())
}

fn header_name(parts: &Parts) -> Result<Option<String>, ApiError> {
    let Some(value) = parts.headers.get(HUMAN_HEADER) else {
        return Ok(None);
    };
    let text = value
        .to_str()
        .map_err(|_| FoldError::from(fold_core::NameError::InvalidSegment))?;
    Ok((!text.is_empty()).then(|| text.to_owned()))
}

/// The first non-empty value of the cookie `name` among the `Cookie` headers. A header that is not visible ASCII is skipped like a missing one.
pub(crate) fn cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get_all(COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|header| header.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find(|(key, value)| *key == name && !value.is_empty())
        .map(|(_, value)| value.to_owned())
}
