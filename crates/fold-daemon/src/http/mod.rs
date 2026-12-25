pub mod actor;
pub mod agents;
pub mod assets;
pub mod auth;
pub mod candidates;
mod compress;
pub mod diff;
pub mod error;
pub mod events;
mod goal_controls;
pub mod goals;
pub mod hooks;
pub mod host;
pub mod messages;
pub mod openapi;
pub mod projects;
pub mod reviews;
pub mod shared;
pub mod tasks;
pub mod workspaces;

use axum::extract::{FromRequestParts, MatchedPath, RawPathParams, Request, State};
use axum::http::request::Parts;
use axum::middleware::Next;
use axum::response::Response;
use axum::{Extension, Router, middleware};
use tower_http::trace::{DefaultOnResponse, TraceLayer};
use tracing::Level;
use utoipa_axum::router::OpenApiRouter;

use crate::daemon::AppState;
use crate::projects::ProjectHandle;
use error::ApiError;
use std::sync::Arc;
use std::time::Duration;

/// A request that takes this long or longer is logged as slow.
const SLOW_REQUEST: Duration = Duration::from_millis(500);

/// The routes whose time is that of somebody else, so it says nothing about the daemon: the event stream, the wait for a session's hand-off note, the check of a login at its provider, a test notice to its receiver and the Git commands that talk to a remote.
const WAITING_ROUTES: [&str; 7] = [
    "/api/v1/projects/{slug}/events",
    "/api/v1/hooks/main-handoff-request",
    "/api/v1/projects/{slug}/account/verify",
    "/api/v1/projects/{slug}/notify/targets/{id}/test",
    "/api/v1/projects/{slug}/remotes/check",
    "/api/v1/projects/{slug}/push",
    "/api/v1/projects/{slug}/pull",
];

/// How a request reached the daemon. The socket listener adds `Socket` to every request it serves and a shared project's socket adds `Shared`; the HTTP listener adds nothing, so a route that needs [`SocketOnly`] does not exist on the network.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transport {
    Socket,
    /// A shared project's socket, whose peers are the other users of the project folder's group; [`shared::gate`] admits each request.
    Shared,
}

/// Every `/api` route that [`auth::require_session`] guards.
fn guarded_routes() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .merge(agents::routes())
        .merge(auth::sign_in_routes())
        .merge(candidates::routes())
        .merge(diff::routes())
        .merge(events::routes())
        .merge(goal_controls::routes())
        .merge(goals::routes())
        .merge(hooks::routes())
        .merge(messages::routes())
        .merge(projects::routes())
        .merge(reviews::routes())
        .merge(shared::routes())
        .merge(workspaces::routes())
        .merge(tasks::routes())
}

/// Every `/api` route with its declaration, so a route and its schema cannot drift apart.
pub fn api_router() -> OpenApiRouter<AppState> {
    OpenApiRouter::with_openapi(openapi::base())
        .merge(guarded_routes())
        .merge(auth::routes())
}

/// The OpenAPI document. It needs no state, socket or project.
pub fn openapi() -> utoipa::openapi::OpenApi {
    let mut doc = api_router().split_for_parts().1;
    openapi::declare_layer_errors(&mut doc, &guarded_routes().split_for_parts().1);
    doc
}

/// The router the TCP listener serves. The session check is a route layer of the guarded routes only, so the session routes and the web files of the fallback load without a cookie. The host check is a route layer of every `/api` route and runs before it.
pub fn router(state: AppState) -> Router {
    let (guarded, _) = guarded_routes().split_for_parts();
    let (session, _) = auth::routes().split_for_parts();
    guarded
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            auth::require_session,
        ))
        .merge(session)
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            host::require_listen_host,
        ))
        .route_layer(middleware::from_fn(compress::json))
        .fallback(assets::serve)
        .method_not_allowed_fallback(unmatched)
        .layer(middleware::from_fn_with_state(state.clone(), log_slow))
        .layer(
            TraceLayer::new_for_http()
                .make_span_with(|request: &Request| {
                    // The route template and never the URI, which can carry a query string.
                    let route = request.extensions().get::<MatchedPath>().map_or_else(
                        || assets::path_class(request.uri().path()),
                        MatchedPath::as_str,
                    );
                    // At the level of the slow request line, so a filter that keeps the line keeps the span that names its request.
                    tracing::warn_span!(
                        "request",
                        method = %request.method(),
                        route,
                        slug = tracing::field::Empty
                    )
                })
                .on_request(())
                .on_response(DefaultOnResponse::new().level(Level::INFO)),
        )
        .with_state(state)
}

/// The router the Unix socket serves: the same routes, marked as arriving over the socket.
pub fn socket_router(state: AppState) -> Router {
    router(state).layer(Extension(Transport::Socket))
}

/// The router of a shared project's socket: the guarded routes behind [`shared::gate`], which admits only the human of the peer's uid and only the commands the sharing policy allows for the project `slug`. Every other path, and every method a route does not have, is refused with `shared_command_refused`. Neither the session layer nor the host layer is on it: the gate decides every request.
pub fn shared_router(state: AppState, slug: &str) -> Router {
    let (guarded, _) = guarded_routes().split_for_parts();
    guarded
        .route_layer(middleware::from_fn_with_state(state.clone(), shared::gate))
        .fallback(shared::unmatched)
        .method_not_allowed_fallback(shared::unmatched)
        .layer(Extension(shared::SharedProject(slug.to_owned())))
        .layer(Extension(Transport::Shared))
        .with_state(state)
}

/// Logs a request that took [`SLOW_REQUEST`] or longer until its answer was ready. The request span around it adds the method, the route template and the slug.
async fn log_slow(State(state): State<AppState>, request: Request, next: Next) -> Response {
    let waits = request
        .extensions()
        .get::<MatchedPath>()
        .is_some_and(|route| WAITING_ROUTES.contains(&route.as_str()));
    let started = state.clock.now();
    let response = next.run(request).await;
    let elapsed = state
        .clock
        .now()
        .duration_since(started)
        .unwrap_or_default();
    if !waits && elapsed >= SLOW_REQUEST {
        tracing::warn!(
            status = response.status().as_u16(),
            duration_ms = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX),
            "slow request"
        );
    }
    response
}

async fn unmatched() -> ApiError {
    ApiError::not_found()
}

/// Succeeds only for a request that came over the daemon's Unix socket, whose peers are the host's user, or over a shared project's socket, whose gate admitted it. Anything else gets `not_found`.
#[derive(Debug, Clone, Copy)]
pub struct SocketOnly;

impl<S: Send + Sync> FromRequestParts<S> for SocketOnly {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, ApiError> {
        match parts.extensions.get::<Transport>() {
            Some(Transport::Socket | Transport::Shared) => Ok(Self),
            None => Err(ApiError::not_found()),
        }
    }
}

/// Resolves `{slug}` of a `/api/v1/projects/{slug}` route to its open handle through [`crate::services::projects::handle`], so no request reaches a project whose `.fold/` is gone.
#[derive(Debug, Clone)]
pub struct Project(pub Arc<ProjectHandle>);

impl FromRequestParts<AppState> for Project {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, ApiError> {
        let params = RawPathParams::from_request_parts(parts, state)
            .await
            .map_err(|_| ApiError::not_found())?;
        let slug = params
            .iter()
            .find_map(|(name, value)| (name == "slug").then_some(value))
            .ok_or_else(ApiError::not_found)?;
        let handle = crate::services::projects::handle(state, slug).await?;
        // The request span names the project, so a slow statement or a slow pool acquire that sqlx logs inside it carries the slug. Only a slug of an open project reaches it.
        tracing::Span::current().record("slug", handle.slug.as_str());
        Ok(Self(handle))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_waiting_route_is_a_route_of_the_api() {
        let doc = openapi();
        for route in WAITING_ROUTES {
            assert!(doc.paths.paths.contains_key(route), "{route}");
        }
    }
}
