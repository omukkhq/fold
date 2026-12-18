use axum::Json;
use axum::extract::{MatchedPath, RawPathParams, Request, State};
use axum::http::Method;
use axum::http::request::Parts;
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use fold_core::policy::{self, SocketCommand};
use fold_core::{FoldError, HumanName, codes};
use serde::Serialize;
use utoipa::ToSchema;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;

use super::actor::{HUMAN_HEADER, refuse_worker_pid};
use super::error::{ApiError, ErrorEnvelope};
use super::{Project, SocketOnly};
use crate::daemon::AppState;
use crate::services::projects::{self, sharing};
use crate::shared_socket::SharedSocketState;
use crate::socket::{PeerUid, SocketPeer};

/// The slug of the project whose shared socket carries a request; the socket's router adds it to every request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharedProject(pub String);

/// The human that [`gate`] admitted on a shared socket, from the peer's uid; the `Human` extractor takes it from here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharedHuman(pub HumanName);

pub fn routes() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(show_shared_project))
        .routes(routes!(show_shared_socket))
}

/// The project a shared socket serves.
#[derive(Debug, Serialize, ToSchema)]
pub struct SharedProjectView {
    pub slug: String,
    pub name: String,
    /// The account name of the user whose daemon serves the project; null when the account database has no entry for that uid.
    pub owner: Option<String>,
    /// The human this request acts as: the account name of the connecting user.
    pub human: String,
}

/// Names the project of the shared socket that carries the request, so a client in a shared project folder needs no registry of its own. Only on a shared project socket.
#[utoipa::path(
    get,
    path = "/api/v1/shared-project",
    operation_id = "show_shared_project",
    responses(
        (status = 200, description = "The project this socket serves", body = SharedProjectView),
        (status = 403, description = "`project_not_shared`: the project is not shared with this account; `worker_peer_refused`: the request comes from the process tree of a worker that fold started or of a check command that fold runs", body = ErrorEnvelope),
        (status = 404, description = "Not on a shared project socket", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
pub async fn show_shared_project(
    State(state): State<AppState>,
    parts: Parts,
) -> Result<Json<SharedProjectView>, ApiError> {
    let (Some(SharedProject(slug)), Some(SharedHuman(human))) = (
        parts.extensions.get::<SharedProject>(),
        parts.extensions.get::<SharedHuman>(),
    ) else {
        return Err(ApiError::not_found());
    };
    let handle = projects::handle(&state, slug).await?;
    let sharing = state.projects.sharing().clone();
    let owner = crate::support::blocking(move || Ok(sharing.owner_account())).await?;
    Ok(Json(SharedProjectView {
        slug: handle.slug.clone(),
        name: handle.name.clone(),
        owner,
        human: human.to_string(),
    }))
}

/// What became of the project's shared socket when the project opened, so `fld status` and `fld doctor` can tell why a project has none. Socket only.
#[utoipa::path(
    get,
    path = "/api/v1/projects/{slug}/shared-socket",
    operation_id = "show_shared_socket",
    params(("slug" = String, Path, description = "The project slug")),
    responses(
        (status = 200, description = "The state of the project's shared socket", body = SharedSocketState),
        (status = 404, description = "`project_not_found`, or not on the socket", body = ErrorEnvelope),
        (status = 503, description = "The project failed to open", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
pub async fn show_shared_socket(
    _socket: SocketOnly,
    Project(handle): Project,
) -> Json<SharedSocketState> {
    Json(handle.shared_socket.state())
}

/// The route layer of a shared socket's router. It admits a request only for the human of the peer's uid, as [`sharing::shared_peer_human`] decides, never from a process of a worker or a check, and only for a command that [`policy::can_run_shared_command`] allows; every other request is refused with the code of the refusal.
pub async fn gate(State(state): State<AppState>, request: Request, next: Next) -> Response {
    let (mut parts, body) = request.into_parts();
    match admit(&state, &mut parts).await {
        Ok(human) => {
            parts.extensions.insert(SharedHuman(human));
            next.run(Request::from_parts(parts, body)).await
        }
        Err(error) => error.into_response(),
    }
}

async fn admit(state: &AppState, parts: &mut Parts) -> Result<HumanName, ApiError> {
    let Some(SharedProject(own)) = parts.extensions.get::<SharedProject>().cloned() else {
        return Err(refused().into());
    };
    let pid = parts
        .extensions
        .get::<SocketPeer>()
        .and_then(|peer| peer.pid);
    refuse_worker_pid(state, pid).await?;
    let uid = parts
        .extensions
        .get::<PeerUid>()
        .and_then(|PeerUid(uid)| *uid);
    let handle = projects::handle(state, &own).await?;
    let human = sharing::shared_peer_human(
        &state.registry,
        state.clock.as_ref(),
        state.projects.sharing(),
        handle.paths.root(),
        uid,
    )
    .await?;
    let route = parts
        .extensions
        .get::<MatchedPath>()
        .map(|matched| matched.as_str().to_owned());
    let params = <RawPathParams as axum::extract::FromRequestParts<AppState>>::from_request_parts(
        parts, state,
    )
    .await
    .ok();
    let slug = params.as_ref().and_then(|params| {
        params
            .iter()
            .find_map(|(name, value)| (name == "slug").then(|| value.to_owned()))
    });
    let named = parts
        .headers
        .get(HUMAN_HEADER)
        .map(|value| String::from_utf8_lossy(value.as_bytes()).into_owned())
        .filter(|name| !name.is_empty());
    let command = classify(
        &parts.method,
        route.as_deref().unwrap_or_default(),
        slug.as_deref(),
        &own,
        named,
    );
    policy::can_run_shared_command(&human, &command).map_err(FoldError::from)?;
    Ok(human)
}

/// The answer to a request no route of a shared socket matches.
pub async fn unmatched() -> ApiError {
    refused().into()
}

fn refused() -> FoldError {
    FoldError::new(
        codes::SHARED_COMMAND_REFUSED,
        "a human on a shared project socket cannot run this command",
    )
    .with_hint("ask the owner of the project to run it on the host")
}

/// The command of a request on the shared socket of the project `own`, from its method, its route template and its `{slug}`. A route of another project is [`SocketCommand::OtherProject`], and a route this table does not list is [`SocketCommand::Unknown`], which the policy refuses. `named` is the human header, which names the human a sign-in link is for and is never the caller's identity.
pub fn classify(
    method: &Method,
    route: &str,
    slug: Option<&str>,
    own: &str,
    named: Option<String>,
) -> SocketCommand {
    if slug.is_some_and(|slug| slug != own) {
        return SocketCommand::OtherProject;
    }
    let project_route = route.strip_prefix("/api/v1/projects/{slug}");
    match (method.as_str(), project_route) {
        ("GET", Some("/folder" | "/agents")) => SocketCommand::Status,
        ("GET", Some("/revisions" | "/revisions/{r}" | "/revisions/{r}/tree")) => {
            SocketCommand::Log
        }
        ("GET", Some("/check-runs/{id}" | "/checks/flaky")) => SocketCommand::Checks,
        ("GET", Some("/cost" | "/cost/tasks/{id}" | "/goals/{goal}/cost")) => SocketCommand::Cost,
        ("GET", Some("/workers")) => SocketCommand::Transcript,
        ("GET", Some("/git")) => SocketCommand::GitStatus,
        ("POST", Some("/record")) => SocketCommand::Record,
        ("GET" | "POST" | "DELETE", Some("/stash")) | ("DELETE", Some("/stash/{entry}")) => {
            SocketCommand::Stash
        }
        ("POST", Some("/unstash")) => SocketCommand::Unstash,
        ("POST", Some("/folder/reset")) => SocketCommand::Reset,
        ("POST", Some("/folder/restore")) => SocketCommand::Restore,
        ("POST", Some("/share" | "/shared/dismiss")) | ("GET", Some("/shared")) => {
            SocketCommand::Share
        }
        ("POST", Some("/unshare")) => SocketCommand::Unshare,
        ("POST", Some("/untrack")) => SocketCommand::Untrack,
        ("GET", None) if route == "/api/v1/shared-project" => SocketCommand::Status,
        ("POST", None) if route == "/api/v1/sign-in-links" => {
            SocketCommand::WebSignIn { for_name: named }
        }
        _ => SocketCommand::Unknown,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every route a shared socket admits, as method and template; every other route of the OpenAPI document must classify as refused.
    const ALLOWED: &[(&str, &str)] = &[
        ("GET", "/api/v1/shared-project"),
        ("GET", "/api/v1/projects/{slug}/folder"),
        ("GET", "/api/v1/projects/{slug}/agents"),
        ("GET", "/api/v1/projects/{slug}/revisions"),
        ("GET", "/api/v1/projects/{slug}/revisions/{r}"),
        ("GET", "/api/v1/projects/{slug}/revisions/{r}/tree"),
        ("GET", "/api/v1/projects/{slug}/check-runs/{id}"),
        ("GET", "/api/v1/projects/{slug}/checks/flaky"),
        ("GET", "/api/v1/projects/{slug}/cost"),
        ("GET", "/api/v1/projects/{slug}/cost/tasks/{id}"),
        ("GET", "/api/v1/projects/{slug}/goals/{goal}/cost"),
        ("GET", "/api/v1/projects/{slug}/workers"),
        ("GET", "/api/v1/projects/{slug}/git"),
        ("POST", "/api/v1/projects/{slug}/record"),
        ("GET", "/api/v1/projects/{slug}/stash"),
        ("POST", "/api/v1/projects/{slug}/stash"),
        ("DELETE", "/api/v1/projects/{slug}/stash"),
        ("DELETE", "/api/v1/projects/{slug}/stash/{entry}"),
        ("POST", "/api/v1/projects/{slug}/unstash"),
        ("POST", "/api/v1/projects/{slug}/folder/reset"),
        ("POST", "/api/v1/projects/{slug}/folder/restore"),
        ("POST", "/api/v1/projects/{slug}/share"),
        ("POST", "/api/v1/projects/{slug}/shared/dismiss"),
        ("GET", "/api/v1/projects/{slug}/shared"),
        ("POST", "/api/v1/projects/{slug}/unshare"),
        ("POST", "/api/v1/projects/{slug}/untrack"),
        ("POST", "/api/v1/sign-in-links"),
    ];

    fn every_route() -> Vec<(Method, String)> {
        let doc = super::super::openapi();
        let mut routes = Vec::new();
        for (path, item) in &doc.paths.paths {
            for (method, operation) in [
                (Method::GET, &item.get),
                (Method::POST, &item.post),
                (Method::PUT, &item.put),
                (Method::PATCH, &item.patch),
                (Method::DELETE, &item.delete),
            ] {
                if operation.is_some() {
                    routes.push((method, path.clone()));
                }
            }
        }
        routes
    }

    #[test]
    fn only_the_listed_routes_of_the_own_project_are_admitted() {
        let ana = HumanName::parse("ana").unwrap();
        let routes = every_route();
        for (method, route) in &routes {
            let slug = route.contains("{slug}").then_some("app");
            let command = classify(method, route, slug, "app", None);
            let listed = ALLOWED.contains(&(method.as_str(), route.as_str()));
            assert_eq!(
                policy::can_run_shared_command(&ana, &command).is_ok(),
                listed,
                "{method} {route}"
            );
        }
        for (method, route) in ALLOWED {
            assert!(
                routes
                    .iter()
                    .any(|(m, r)| m.as_str() == *method && r == route),
                "{method} {route} is a route of the API"
            );
        }
    }

    #[test]
    fn a_route_of_another_project_is_refused() {
        let command = classify(
            &Method::GET,
            "/api/v1/projects/{slug}/folder",
            Some("other"),
            "app",
            None,
        );
        assert_eq!(command, SocketCommand::OtherProject);
    }

    #[test]
    fn the_tree_of_a_revision_is_read_only_and_only_of_the_own_project() {
        let ana = HumanName::parse("ana").unwrap();
        let route = "/api/v1/projects/{slug}/revisions/{r}/tree";
        for method in [
            Method::HEAD,
            Method::POST,
            Method::PUT,
            Method::PATCH,
            Method::DELETE,
            Method::OPTIONS,
        ] {
            let command = classify(&method, route, Some("app"), "app", None);
            assert!(
                policy::can_run_shared_command(&ana, &command).is_err(),
                "{method} {route}"
            );
        }
        assert_eq!(
            classify(&Method::GET, route, Some("other"), "app", None),
            SocketCommand::OtherProject
        );
    }

    #[test]
    fn the_revision_paths_and_the_waiting_changes_are_refused() {
        let ana = HumanName::parse("ana").unwrap();
        for route in [
            "/api/v1/projects/{slug}/revisions/{r}/paths",
            "/api/v1/projects/{slug}/waiting-changes",
        ] {
            let command = classify(&Method::GET, route, Some("app"), "app", None);
            assert!(
                policy::can_run_shared_command(&ana, &command).is_err(),
                "{route}"
            );
        }
    }

    #[test]
    fn the_human_header_names_only_the_human_of_a_sign_in_link() {
        assert_eq!(
            classify(
                &Method::POST,
                "/api/v1/sign-in-links",
                None,
                "app",
                Some("bo".to_owned())
            ),
            SocketCommand::WebSignIn {
                for_name: Some("bo".to_owned())
            }
        );
        assert_eq!(
            classify(&Method::GET, "", None, "app", None),
            SocketCommand::Unknown
        );
    }
}
