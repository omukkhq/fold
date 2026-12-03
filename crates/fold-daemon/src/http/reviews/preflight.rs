use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use serde::Serialize;
use utoipa::ToSchema;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;

use super::super::Project;
use super::super::actor::Human;
use super::super::error::{ApiError, ErrorEnvelope};
use super::service;
use crate::daemon::AppState;

pub fn routes() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(run_setup_preflight_again))
        .routes(routes!(override_setup_preflight))
}

/// The revision of main whose setup preflight an answer is about.
#[derive(Debug, Serialize, ToSchema)]
pub struct SetupPreflightAnswer {
    #[schema(example = "r12")]
    pub revision: String,
}

/// A named human runs the `[setup]` of main's `fold-checks.toml` again in fold's check directory, in the background, whatever result is stored, such as after fixing a `.env` file or a service the setup needs. `setup.preflight_finished` reports its end; a pass ends the `setup_preflight_failed` item of Needs you and lets task workers start.
#[utoipa::path(
    post,
    path = "/api/v1/projects/{slug}/setup-preflight/runs",
    operation_id = "run_setup_preflight_again",
    params(("slug" = String, Path, description = "The project slug")),
    responses(
        (status = 202, description = "The preflight runs on the checks file of this revision of main", body = SetupPreflightAnswer),
        (status = 400, description = "`invalid_request` with reason `no_setup`: main's fold-checks.toml has no valid `[setup]`", body = ErrorEnvelope),
        (status = 401, description = "`human_name_required`", body = ErrorEnvelope),
        (status = 403, description = "`human_required`", body = ErrorEnvelope),
        (status = 404, description = "`project_not_found`", body = ErrorEnvelope),
        (status = 409, description = "`setup_preflight_running`: a preflight runs now", body = ErrorEnvelope),
        (status = 503, description = "`project_unavailable`", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
pub async fn run_setup_preflight_again(
    State(state): State<AppState>,
    human: Human,
    project: Project,
) -> Result<(StatusCode, Json<SetupPreflightAnswer>), ApiError> {
    let revision = service(&state, &project)
        .run_setup_preflight_again(&human.actor())
        .await?;
    Ok((
        StatusCode::ACCEPTED,
        Json(SetupPreflightAnswer {
            revision: revision.to_string(),
        }),
    ))
}

/// A named human lets task workers start although the newest setup preflight of main failed, such as when the setup needs something the agents do not. The `setup_preflight_failed` item of Needs you ends with `setup.preflight_overridden`; the next change of main's `fold-checks.toml` runs the preflight again.
#[utoipa::path(
    post,
    path = "/api/v1/projects/{slug}/setup-preflight/override",
    operation_id = "override_setup_preflight",
    params(("slug" = String, Path, description = "The project slug")),
    responses(
        (status = 200, description = "Task workers start again; the revision is the one whose failed preflight the human let pass", body = SetupPreflightAnswer),
        (status = 400, description = "`invalid_request` with reason `no_failed_preflight`: the newest preflight did not fail, or a human already let starts continue", body = ErrorEnvelope),
        (status = 401, description = "`human_name_required`", body = ErrorEnvelope),
        (status = 403, description = "`human_required`", body = ErrorEnvelope),
        (status = 404, description = "`project_not_found`", body = ErrorEnvelope),
        (status = 503, description = "`project_unavailable`", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
pub async fn override_setup_preflight(
    State(state): State<AppState>,
    human: Human,
    project: Project,
) -> Result<Json<SetupPreflightAnswer>, ApiError> {
    let revision = service(&state, &project)
        .override_setup_preflight(&human.actor())
        .await?;
    Ok(Json(SetupPreflightAnswer {
        revision: revision.to_string(),
    }))
}
