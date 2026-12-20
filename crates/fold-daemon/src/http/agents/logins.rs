use axum::Json;
use axum::extract::State;
use axum::http::request::Parts;
use fold_core::accounts::{AccountName, LoginState};
use fold_core::config::Runtime;
use fold_core::{FoldError, Timestamp, codes};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;

use super::super::actor::{Human, refuse_peer};
use super::super::error::{ApiError, ApiJson, ApiQuery, ErrorEnvelope, fold};
use super::super::{Project, SocketOnly};
use super::workers::WorkerRuntime;
use crate::daemon::AppState;
use crate::services::agents::accounts::lifecycle::{LoginKey, LoginStatus};
use crate::services::agents::accounts::omp::check_provider;

pub fn routes() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(login_use))
        .routes(routes!(apply_logins))
        .routes(routes!(verify_login))
}

/// Where a login stands for new work:
/// - `active`: fold uses it.
/// - `draining`: nothing new starts on it; an agent whose session already runs on it keeps it until its work ends.
/// - `disabled`: fold makes no call with it; its agents wait for a login without a process. Only an enable after a new check uses it again.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum LoginStateEntry {
    Active,
    Draining,
    Disabled,
}

impl From<LoginState> for LoginStateEntry {
    fn from(state: LoginState) -> Self {
        match state {
            LoginState::Active => Self::Active,
            LoginState::Draining => Self::Draining,
            LoginState::Disabled => Self::Disabled,
        }
    }
}

/// A login's state and whether fold verified the registration it holds now. A verification says the provider answered a check, not that the login has spending capacity.
#[derive(Debug, Serialize, ToSchema)]
pub struct LoginStatusEntry {
    pub state: LoginStateEntry,
    /// UTC milliseconds of the latest change of `state`; null for a login that was never drained or disabled.
    #[schema(value_type = Option<i64>, required = true)]
    pub state_since: Option<Timestamp>,
    /// UTC milliseconds of the check that verified the login as it is registered now; null while it is Not verified, as after a new token or a new sign-in.
    #[schema(value_type = Option<i64>, required = true)]
    pub verified_at: Option<Timestamp>,
}

impl From<LoginStatus> for LoginStatusEntry {
    fn from(status: LoginStatus) -> Self {
        Self {
            state: status.state.into(),
            state_since: status.state_at,
            verified_at: status.verified_at,
        }
    }
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct LoginQuery {
    /// The provider id as omp names it, such as `anthropic`.
    pub provider: String,
    /// The login's account name.
    pub account: String,
    /// The harness of the login: `claude` or `omp`.
    pub runtime: String,
}

fn login_key(provider: &str, account: &str, runtime: &str) -> Result<LoginKey, ApiError> {
    fold(check_provider(provider))?;
    let name = fold(AccountName::parse(account))?;
    let runtime = Runtime::parse(runtime)
        .ok_or_else(|| ApiError::invalid_request("runtime must be claude or omp"))?;
    Ok(LoginKey::new(runtime, provider, &name))
}

/// The agents of one open project that depend on a login, by name.
#[derive(Debug, Serialize, ToSchema)]
pub struct LoginUseEntry {
    #[schema(example = "demo")]
    pub project: String,
    /// Agents whose live process runs on the login.
    pub running: Vec<String>,
    /// Agents without a process whose turn waits for the login.
    pub waiting: Vec<String>,
    /// Queued worker starts that bind the login when they start, because the project selects it for their role's provider.
    pub starts: Vec<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct LoginUseList {
    /// One entry for each open project that depends on the login, in slug order; a project without such agents is left out.
    pub uses: Vec<LoginUseEntry>,
}

/// The agents of every open project that run on a host login, wait for it, or would bind it at their queued start, for `fld account inspect` and `fld account remove`. Over the daemon's socket only, and never for an agent's process tree: an agent has no account management.
#[utoipa::path(
    get,
    path = "/api/v1/accounts/use",
    operation_id = "login_use",
    params(LoginQuery),
    responses(
        (status = 200, description = "The agents that depend on the login", body = LoginUseList),
        (status = 400, description = "`invalid_request` or `invalid_account_name`", body = ErrorEnvelope),
        (status = 403, description = "`worker_peer_refused` or `main_session_peer_refused`", body = ErrorEnvelope),
        (status = 404, description = "Not on the socket", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
pub async fn login_use(
    _socket: SocketOnly,
    State(state): State<AppState>,
    parts: Parts,
    ApiQuery(query): ApiQuery<LoginQuery>,
) -> Result<Json<LoginUseList>, ApiError> {
    refuse_peer(&parts, &state, true).await?;
    let key = login_key(&query.provider, &query.account, &query.runtime)?;
    let mut handles = state.projects.handles();
    handles.sort_by(|a, b| a.slug.cmp(&b.slug));
    let mut uses = Vec::new();
    for handle in handles {
        let found = handle.agents().login_use(&handle.slug, &key).await?;
        if !found.is_empty() {
            uses.push(LoginUseEntry {
                project: found.project,
                running: found.running,
                waiting: found.waiting,
                starts: found.starts,
            });
        }
    }
    Ok(Json(LoginUseList { uses }))
}

/// What applying the host's login states changed in one open project.
#[derive(Debug, Serialize, ToSchema)]
pub struct LoginsAppliedEntry {
    pub project: String,
    /// Agents whose process fold ended because their login is disabled; each waits for a login without a process.
    pub parked: Vec<String>,
    /// Agents that waited for a login and run again on the login their project selects.
    pub resumed: Vec<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct LoginsAppliedList {
    /// The open projects where something changed, in slug order.
    pub projects: Vec<LoginsAppliedEntry>,
    /// The open projects that could not apply the states, in slug order; their agents keep what they had until a later apply or the daemon's next start.
    pub failed: Vec<String>,
}

/// Applies the host's login states to every open project at once, after `fld account drain`, `disable`, `enable` or a new sign-in changed them: each process on a disabled login ends and its agent waits for a login without a process, cancelling a turn in flight, and each agent that waited for a login that may be bound again runs again. Over the daemon's socket only, and never for an agent's process tree.
#[utoipa::path(
    post,
    path = "/api/v1/accounts/apply",
    operation_id = "apply_logins",
    responses(
        (status = 200, description = "What changed in each project", body = LoginsAppliedList),
        (status = 403, description = "`worker_peer_refused` or `main_session_peer_refused`", body = ErrorEnvelope),
        (status = 404, description = "Not on the socket", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
pub async fn apply_logins(
    _socket: SocketOnly,
    State(state): State<AppState>,
    parts: Parts,
) -> Result<Json<LoginsAppliedList>, ApiError> {
    refuse_peer(&parts, &state, true).await?;
    let mut handles = state.projects.handles();
    handles.sort_by(|a, b| a.slug.cmp(&b.slug));
    let mut projects = Vec::new();
    let mut failed = Vec::new();
    // One project that cannot apply the states must not keep the others on a disabled login.
    for handle in handles {
        match handle.agents().apply_logins().await {
            Ok(applied) => {
                if !applied.parked.is_empty() || !applied.resumed.is_empty() {
                    projects.push(LoginsAppliedEntry {
                        project: handle.slug.clone(),
                        parked: applied.parked.iter().map(ToString::to_string).collect(),
                        resumed: applied.resumed.iter().map(ToString::to_string).collect(),
                    });
                }
            }
            Err(error) => {
                tracing::warn!(project = %handle.slug, code = crate::services::agents::code_of(&error), "could not apply the host's login states");
                failed.push(handle.slug.clone());
            }
        }
    }
    Ok(Json(LoginsAppliedList { projects, failed }))
}

/// The login a person verifies.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct VerifyLoginBody {
    /// The provider id as omp names it.
    #[schema(example = "anthropic")]
    pub provider: String,
    /// A named login; `default` has no registration to verify.
    #[schema(example = "work-a")]
    pub account: String,
    pub runtime: WorkerRuntime,
    /// The person confirmed that the check of a Claude Code login runs one small paid model turn. An omp check sends no prompt and needs no confirmation.
    #[serde(default)]
    pub confirm_paid: bool,
}

/// The status of the login after the check.
#[derive(Debug, Serialize, ToSchema)]
pub struct VerifiedLoginEntry {
    pub status: LoginStatusEntry,
    /// Why the check could not tell, such as that Claude Code could not reach the model; null when it told. The login stays Not verified then.
    #[schema(required = true)]
    pub unchecked: Option<String>,
}

/// Checks a login that the project can select, now, and records it as verified when the check passed: for a Claude Code login one small paid model turn, which the person confirms; for an omp login omp's status and RPC credential, which sends no prompt. The answer comes after the check, which can take up to a minute.
#[utoipa::path(
    post,
    path = "/api/v1/projects/{slug}/account/verify",
    operation_id = "verify_login",
    params(("slug" = String, Path, description = "The project slug")),
    request_body = VerifyLoginBody,
    responses(
        (status = 200, description = "The login's status after the check", body = VerifiedLoginEntry),
        (status = 400, description = "`invalid_request`, `invalid_account_name`, `account_reserved` or `paid_check_unconfirmed`", body = ErrorEnvelope),
        (status = 401, description = "`human_name_required`", body = ErrorEnvelope),
        (status = 403, description = "`human_required`", body = ErrorEnvelope),
        (status = 404, description = "`project_not_found` or `account_not_found`", body = ErrorEnvelope),
        (status = 409, description = "`account_token_rejected` when the provider refused the login, `account_disabled` when the host disabled it, or `account_runtime_mismatch`", body = ErrorEnvelope),
        (status = 503, description = "`project_unavailable`", body = ErrorEnvelope),
        (status = 500, description = "`accounts_io` or internal error", body = ErrorEnvelope),
    )
)]
pub async fn verify_login(
    human: Human,
    project: Project,
    ApiJson(body): ApiJson<VerifyLoginBody>,
) -> Result<Json<VerifiedLoginEntry>, ApiError> {
    fold(check_provider(&body.provider))?;
    let name = fold(AccountName::parse(&body.account))?;
    if name.is_default() {
        return Err(FoldError::new(
            codes::ACCOUNT_RESERVED,
            "default is each harness's own login, which fold has no registration of",
        )
        .with_hint("verify a named login")
        .into());
    }
    let verified = project
        .0
        .agents()
        .verify_login(
            &human.actor(),
            body.runtime.into(),
            &body.provider,
            &name,
            body.confirm_paid,
        )
        .await?;
    Ok(Json(VerifiedLoginEntry {
        status: verified.status.into(),
        unchecked: verified.unchecked,
    }))
}
