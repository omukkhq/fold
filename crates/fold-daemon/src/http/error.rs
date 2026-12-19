use axum::Json;
use axum::extract::rejection::JsonRejection;
use axum::extract::{FromRequest, FromRequestParts, OptionalFromRequest, Query, Request};
use axum::http::StatusCode;
use axum::http::header::CONTENT_TYPE;
use axum::http::request::Parts;
use axum::response::{IntoResponse, Response};
use fold_core::{FoldError, codes};
use fold_store::StoreError;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};
use utoipa::ToSchema;

use crate::services::agents::AgentError;
use crate::services::error::from_store;
use crate::services::events::EventsError;
use crate::services::messages::MessageError;
use crate::services::projects::ProjectError;
use crate::services::reviews::ReviewError;
use crate::services::tasks::TaskError;
use crate::services::workspaces::WorkspaceError;

/// The one error body of every route.
#[derive(Debug, Serialize, ToSchema)]
pub struct ErrorEnvelope {
    pub error: ErrorBody,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ErrorBody {
    /// A stable code; branch on it, never on the message.
    pub code: String,
    pub message: String,
    /// The error's named fields. `hint`, when present, names the next step to take.
    #[schema(value_type = std::collections::BTreeMap<String, serde_json::Value>)]
    pub details: Map<String, Value>,
}

/// The status of each code that has one. Every other code is an internal failure: it answers 500 `internal_error` and the code goes to the log only.
fn status_of(code: &str) -> Option<StatusCode> {
    match code {
        codes::NOT_FOUND
        | codes::PROJECT_NOT_FOUND
        | codes::WEB_NOT_BUILT
        | codes::AGENT_NOT_FOUND
        | codes::REVISION_NOT_FOUND
        | codes::WORKSPACE_NOT_FOUND
        | codes::PATH_NOT_IN_COMPARISON
        | codes::TASK_NOT_FOUND
        | codes::LABEL_NOT_FOUND
        | codes::DEPENDENCY_NOT_FOUND
        | codes::CHECKLIST_ITEM_NOT_FOUND
        | codes::CLAIM_NOT_FOUND
        | codes::NOT_CLAIMED
        | codes::WORKER_NOT_FOUND
        | codes::PROPOSAL_NOT_FOUND
        | codes::MESSAGE_NOT_FOUND
        | codes::RECIPIENT_NOT_FOUND
        | codes::UNKNOWN_HUMAN
        | codes::AGENT_NOT_REGISTERED
        | codes::REQUEST_NOT_FOUND
        | codes::REVIEW_BATCH_NOT_FOUND
        | codes::PATH_NOT_TRACKED => Some(StatusCode::NOT_FOUND),
        codes::INVALID_REQUEST
        | codes::GOAL_EVIDENCE_INVALID
        | codes::FLOW_ORIGIN_INVALID
        | codes::INVALID_NAME
        | codes::INVALID_ID
        | codes::INVALID_PATH
        | codes::INVALID_STATE_REF
        | codes::INVALID_TASK_TITLE
        | codes::INVALID_LABEL_NAME
        | codes::INVALID_LABEL_COLOR
        | codes::INVALID_TASK_STATUS
        | codes::INVALID_CHECKLIST_NAME
        | codes::INVALID_STEP_TEXT
        | codes::INVALID_LAST_EVENT_ID
        | codes::INVALID_PUSH_TARGET
        | codes::INVALID_EVENT_FILTER
        | codes::INVALID_DRAFT
        | codes::INVALID_PERMISSION_RULE => Some(StatusCode::BAD_REQUEST),
        codes::HUMAN_NAME_REQUIRED
        | codes::AUTH_REQUIRED
        | codes::INVALID_TOKEN
        | codes::INVALID_SIGN_IN_LINK => Some(StatusCode::UNAUTHORIZED),
        codes::HUMAN_REQUIRED
        | codes::ACTOR_CANNOT_CLAIM
        | codes::HOST_NOT_ALLOWED
        | codes::AUTHOR_CANNOT_INTEGRATE
        | codes::REQUESTER_REQUIRED
        | codes::DRAFTER_REQUIRED
        | codes::ORCHESTRATOR_REQUIRED
        | codes::WORKER_PEER_REFUSED
        | codes::MAIN_SESSION_PEER_REFUSED
        | codes::CLIENT_HEADER_REQUIRED
        | codes::PROJECT_NOT_SHARED
        | codes::SHARED_COMMAND_REFUSED
        | codes::LINKED_HUMAN_REFUSED
        | codes::PROJECT_OWNED_BY_OTHER_USER => Some(StatusCode::FORBIDDEN),
        codes::PROJECT_UNAVAILABLE | codes::GIT_NOT_FOUND | codes::DAEMON_UNREACHABLE => {
            Some(StatusCode::SERVICE_UNAVAILABLE)
        }
        codes::GC_IN_PROGRESS
        | codes::INTEGRATION_RUNNING
        | codes::UNRECORDED_CHANGES
        | codes::REMOTE_NOT_SET
        | codes::REMOTE_AHEAD
        | codes::EXPORT_DIVERGED
        | codes::GIT_SYNC_MAP_INVALID
        | codes::INVALID_CONFIG
        | codes::TASK_CLOSED
        | codes::LABEL_EXISTS
        | codes::DEPENDENCY_EXISTS
        | codes::DEPENDENCY_CYCLE
        | codes::ALREADY_CLAIMED
        | codes::ALREADY_HOLDER
        | codes::CLAIM_NOT_STALE
        | codes::NOT_CLAIM_HOLDER
        | codes::WORKSPACE_NOT_ACTIVE
        | codes::HUMAN_REVIEW_ALREADY_SET
        | codes::STALE_VERSION
        | codes::GOAL_VERSION_STALE
        | codes::GOAL_REQUEST_CONFLICT
        | codes::GOAL_NOT_PENDING
        | codes::GOAL_NOT_APPROVED
        | codes::MILESTONE_BLOCKED
        | codes::PLAN_VERSION_STALE
        | codes::PLAN_REQUEST_CONFLICT
        | codes::PLAN_DECISION_CONFLICT
        | codes::PLAN_APPROVAL_REQUIRED
        | codes::GOAL_EVIDENCE_STALE
        | codes::GOAL_EVIDENCE_BLOCKED
        | codes::FLOW_ORIGIN_STALE
        | codes::FLOW_ORIGIN_CONFLICT
        | codes::MAIN_MESSAGE_CONFLICT
        | codes::MAIN_UNAVAILABLE
        | codes::DELEGATION_EXCEEDED
        | codes::DELEGATION_INACTIVE
        | codes::RETRY_LIMIT_REACHED
        | codes::AMENDMENT_TARGET_STARTED
        | codes::ADOPTION_CONFLICT
        | codes::GOAL_PAUSED
        | codes::GOAL_CANCELLED
        | codes::CHANGES_REQUESTED
        | codes::NOT_APPROVED
        | codes::HUMAN_APPROVAL_MISSING
        | codes::PREREQUISITES_NOT_DONE
        | codes::REQUEST_NOT_OPEN => Some(StatusCode::CONFLICT),
        codes::GIT_FAILED
        | codes::GIT_KEY_REFUSED
        | codes::GIT_HOST_KEY_UNKNOWN
        | codes::GIT_REPOSITORY_NOT_FOUND
        | codes::GIT_NETWORK_UNREACHABLE => Some(StatusCode::BAD_GATEWAY),
        codes::WORKSPACE_IO => Some(StatusCode::INTERNAL_SERVER_ERROR),
        codes::HEAD_MOVED => Some(StatusCode::CONFLICT),
        codes::INTEGRATION_FAILED => Some(StatusCode::SERVICE_UNAVAILABLE),
        codes::INTEGRATOR_REQUIRED | codes::AUTHOR_CANNOT_REVIEW => Some(StatusCode::FORBIDDEN),
        codes::PROPOSAL_EXISTS | codes::PROPOSAL_NOT_OPEN | codes::INTEGRATION_CONFLICTED => {
            Some(StatusCode::CONFLICT)
        }
        codes::INVALID_COMMENT_RANGE | codes::UNKNOWN_COMMENT_PATH | codes::EMPTY_REVIEW => {
            Some(StatusCode::UNPROCESSABLE_ENTITY)
        }
        codes::AREA_NOT_FOUND
        | codes::WORKER_PROCESS_NOT_FOUND
        | codes::PERMISSION_QUESTION_NOT_FOUND => Some(StatusCode::NOT_FOUND),
        codes::MAIN_AGENT_REQUIRED
        | codes::WORKER_START_DENIED
        | codes::WORKER_STOP_DENIED
        | codes::TASK_OUTSIDE_AREA
        | codes::MAIN_AREA => Some(StatusCode::FORBIDDEN),
        codes::AREA_EXISTS
        | codes::AREA_HAS_LEAD
        | codes::WORKER_LIMIT_REACHED
        | codes::WORKER_EXISTS
        | codes::PERMISSION_QUESTION_CLOSED => Some(StatusCode::CONFLICT),
        codes::INVALID_TASK_KIND
        | codes::INVALID_HOLD_REASON
        | codes::INVALID_INTENT
        | codes::TASK_REOPEN_REASON_MISSING
        | codes::TASK_REOPEN_DESCRIPTION_UNCHANGED
        | codes::TASK_REOPEN_DECISION_MISSING => Some(StatusCode::BAD_REQUEST),
        codes::TASK_KIND_DENIED
        | codes::TASK_CHECK_DENIED
        | codes::TASK_HOLD_DENIED
        | codes::CHECKLIST_DENIED => Some(StatusCode::FORBIDDEN),
        codes::CHECKLIST_AMBIGUOUS => Some(StatusCode::CONFLICT),
        codes::HUMAN_EDIT_DENIED => Some(StatusCode::FORBIDDEN),
        codes::WORKER_BUSY
        | codes::VERSION_UNCHANGED
        | codes::NOT_WORKSPACE_OWNER
        | codes::REVIEW_CLAIM_REQUIRED => Some(StatusCode::CONFLICT),
        codes::FILE_NOT_EDITABLE => Some(StatusCode::UNPROCESSABLE_ENTITY),
        codes::TASK_KIND_MISMATCH
        | codes::TASK_NOT_DONE
        | codes::TASK_NOT_FEATURE_PARENT
        | codes::FEATURE_CHILDREN_NOT_DONE
        | codes::TASK_ALREADY_REPORTED
        | codes::TASK_NOT_REPORTED
        | codes::AGENT_APPROVAL_REQUIRED
        | codes::PROJECT_PAUSED
        | codes::TASK_ON_HOLD
        | codes::TASK_NEEDS_HUMAN
        | codes::SETUP_PREFLIGHT_FAILED
        | codes::SETUP_PREFLIGHT_RUNNING
        | codes::SETUP_PREFLIGHT_PENDING => Some(StatusCode::CONFLICT),
        codes::CHECK_RUN_NOT_FOUND => Some(StatusCode::NOT_FOUND),
        codes::CHECK_RUN_ENDED => Some(StatusCode::CONFLICT),
        codes::CHECK_CANCEL_DENIED => Some(StatusCode::FORBIDDEN),
        codes::CHECKS_FILE_INVALID => Some(StatusCode::UNPROCESSABLE_ENTITY),
        codes::CHECKS_RUNNING
        | codes::CHECKS_REPEATED_FAILURE
        | codes::PROJECT_WORKERS_RUNNING
        | codes::UPDATE_CHECKS_RUNNING => Some(StatusCode::CONFLICT),
        codes::ASK_NOT_OPEN => Some(StatusCode::CONFLICT),
        codes::ASK_CLOSE_DENIED => Some(StatusCode::FORBIDDEN),
        codes::ASK_REOPEN_DENIED => Some(StatusCode::FORBIDDEN),
        codes::ASK_STILL_OPEN => Some(StatusCode::CONFLICT),
        codes::RECIPIENT_NOT_READER => Some(StatusCode::CONFLICT),
        codes::MAIN_SUPERVISED | codes::MAIN_INTERACTIVE | codes::MAIN_NOT_SUPERVISED => {
            Some(StatusCode::CONFLICT)
        }
        codes::NOTIFY_TARGET_NOT_FOUND | codes::NOTIFY_SEND_NOT_FOUND => {
            Some(StatusCode::NOT_FOUND)
        }
        codes::INVALID_NOTIFY_TARGET | codes::PLAINTEXT_NOTIFY_TARGET => {
            Some(StatusCode::BAD_REQUEST)
        }
        codes::NOTIFY_SEND_FAILED => Some(StatusCode::BAD_GATEWAY),
        codes::NOTIFY_TARGET_INACTIVE => Some(StatusCode::CONFLICT),
        codes::NOTIFY_SETTINGS_IO => Some(StatusCode::INTERNAL_SERVER_ERROR),
        codes::RECORD_NEEDS_CONFIRMATION => Some(StatusCode::CONFLICT),
        codes::AGENT_CHANGE_NOT_FOUND => Some(StatusCode::NOT_FOUND),
        codes::INVALID_ACCOUNT_NAME | codes::INVALID_ACCOUNT_TOKEN => Some(StatusCode::BAD_REQUEST),
        codes::ACCOUNT_NOT_FOUND => Some(StatusCode::NOT_FOUND),
        codes::ACCOUNT_IN_USE => Some(StatusCode::CONFLICT),
        codes::ACCOUNT_RUNTIME_MISMATCH
        | codes::OMP_MODEL_NOT_LISTED
        | codes::OMP_EFFORT_NOT_LISTED
        | codes::OMP_ROUTE_CHANGED => Some(StatusCode::CONFLICT),
        codes::EXPERIMENT_NOT_FOUND => Some(StatusCode::NOT_FOUND),
        codes::EXPERIMENT_RUNNING | codes::EXPERIMENT_DECIDED => Some(StatusCode::CONFLICT),
        codes::KNOWLEDGE_CLOSED | codes::KNOWLEDGE_OFF => Some(StatusCode::CONFLICT),
        codes::ACCOUNTS_IO => Some(StatusCode::INTERNAL_SERVER_ERROR),
        codes::ACCOUNT_EXISTS => Some(StatusCode::CONFLICT),
        codes::ACCOUNT_RESERVED | codes::PAID_CHECK_UNCONFIRMED => Some(StatusCode::BAD_REQUEST),
        codes::ACCOUNT_DISABLED
        | codes::ACCOUNT_DRAINING
        | codes::ACCOUNT_IDENTITY_CHANGED
        | codes::ACCOUNT_TOKEN_REJECTED => Some(StatusCode::CONFLICT),
        _ => None,
    }
}

#[derive(Debug)]
pub struct ApiError(pub FoldError);

impl From<FoldError> for ApiError {
    fn from(error: FoldError) -> Self {
        Self(error)
    }
}

impl From<StoreError> for ApiError {
    fn from(error: StoreError) -> Self {
        Self(from_store(error))
    }
}

/// Each service error maps to the `FoldError` the MCP tools answer with too.
macro_rules! service_errors {
    ($($error:ty),*) => {
        $(impl From<$error> for ApiError {
            fn from(error: $error) -> Self {
                Self(error.into())
            }
        })*
    };
}

service_errors!(
    AgentError,
    EventsError,
    MessageError,
    ProjectError,
    ReviewError,
    TaskError,
    WorkspaceError
);

/// A refusal of a fold-core parse, such as `TaskTitle::parse`, in the envelope.
pub fn fold<T, E: Into<FoldError>>(result: Result<T, E>) -> Result<T, ApiError> {
    result.map_err(|error| ApiError(error.into()))
}

impl ApiError {
    pub fn not_found() -> Self {
        Self(FoldError::new(codes::NOT_FOUND, "no such route"))
    }

    pub fn invalid_request(message: &str) -> Self {
        Self(FoldError::new(codes::INVALID_REQUEST, message))
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let error = self.0;
        let (status, body) = match status_of(error.code()) {
            Some(status) => {
                let mut details = error.details().cloned().unwrap_or_default();
                if let Some(hint) = error.hint() {
                    details.insert("hint".to_owned(), Value::from(hint));
                }
                (
                    status,
                    ErrorBody {
                        code: error.code().to_owned(),
                        message: error.message().to_owned(),
                        details,
                    },
                )
            }
            None => {
                tracing::error!(code = error.code(), "request failed");
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    ErrorBody {
                        code: codes::INTERNAL_ERROR.to_owned(),
                        message: "internal error".to_owned(),
                        details: Map::new(),
                    },
                )
            }
        };
        (status, Json(ErrorEnvelope { error: body })).into_response()
    }
}

/// `Json` with the rejection mapped to the envelope. The message never repeats the body.
pub struct ApiJson<T>(pub T);

impl<S, T> FromRequest<S> for ApiJson<T>
where
    S: Send + Sync,
    T: DeserializeOwned,
{
    type Rejection = ApiError;

    async fn from_request(request: Request, state: &S) -> Result<Self, ApiError> {
        match <Json<T> as FromRequest<S>>::from_request(request, state).await {
            Ok(Json(value)) => Ok(Self(value)),
            Err(JsonRejection::MissingJsonContentType(_)) => Err(ApiError::invalid_request(
                "the request body must be application/json",
            )),
            Err(_) => Err(ApiError::invalid_request(
                "the request body is not valid for this route",
            )),
        }
    }
}

/// A body that may be left out: a request without a `Content-Type` header has none, and one with the header must carry a valid body, as for [`ApiJson`].
impl<S, T> OptionalFromRequest<S> for ApiJson<T>
where
    S: Send + Sync,
    T: DeserializeOwned,
{
    type Rejection = ApiError;

    async fn from_request(request: Request, state: &S) -> Result<Option<Self>, ApiError> {
        if !request.headers().contains_key(CONTENT_TYPE) {
            return Ok(None);
        }
        <Self as FromRequest<S>>::from_request(request, state)
            .await
            .map(Some)
    }
}

/// `Query` with the rejection mapped to the envelope. The message never repeats the query string.
pub struct ApiQuery<T>(pub T);

impl<S, T> FromRequestParts<S> for ApiQuery<T>
where
    S: Send + Sync,
    T: DeserializeOwned,
{
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, ApiError> {
        Query::<T>::from_request_parts(parts, state)
            .await
            .map(|Query(value)| Self(value))
            .map_err(|_| ApiError::invalid_request("the query string is not valid for this route"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mapped_codes_keep_their_code_and_unmapped_codes_become_internal() {
        for (code, status) in [
            (codes::NOT_FOUND, StatusCode::NOT_FOUND),
            (codes::DELEGATION_EXCEEDED, StatusCode::CONFLICT),
            (codes::DELEGATION_INACTIVE, StatusCode::CONFLICT),
            (codes::RETRY_LIMIT_REACHED, StatusCode::CONFLICT),
            (codes::AMENDMENT_TARGET_STARTED, StatusCode::CONFLICT),
            (codes::ADOPTION_CONFLICT, StatusCode::CONFLICT),
            (codes::GOAL_PAUSED, StatusCode::CONFLICT),
            (codes::GOAL_CANCELLED, StatusCode::CONFLICT),
            (codes::CHECK_RUN_NOT_FOUND, StatusCode::NOT_FOUND),
            (codes::CHECK_RUN_ENDED, StatusCode::CONFLICT),
            (codes::CHECK_CANCEL_DENIED, StatusCode::FORBIDDEN),
            (codes::PROJECT_NOT_SHARED, StatusCode::FORBIDDEN),
            (codes::SHARED_COMMAND_REFUSED, StatusCode::FORBIDDEN),
            (codes::LINKED_HUMAN_REFUSED, StatusCode::FORBIDDEN),
            (codes::TASK_NOT_DONE, StatusCode::CONFLICT),
            (codes::TASK_NOT_FEATURE_PARENT, StatusCode::CONFLICT),
            (codes::FEATURE_CHILDREN_NOT_DONE, StatusCode::CONFLICT),
            (codes::PROJECT_OWNED_BY_OTHER_USER, StatusCode::FORBIDDEN),
            (codes::NOTIFY_TARGET_NOT_FOUND, StatusCode::NOT_FOUND),
            (codes::NOTIFY_SEND_NOT_FOUND, StatusCode::NOT_FOUND),
            (codes::INVALID_NOTIFY_TARGET, StatusCode::BAD_REQUEST),
            (codes::PLAINTEXT_NOTIFY_TARGET, StatusCode::BAD_REQUEST),
            (codes::NOTIFY_SEND_FAILED, StatusCode::BAD_GATEWAY),
            (codes::NOTIFY_TARGET_INACTIVE, StatusCode::CONFLICT),
            (codes::NOTIFY_SETTINGS_IO, StatusCode::INTERNAL_SERVER_ERROR),
            (codes::CHECKS_FILE_INVALID, StatusCode::UNPROCESSABLE_ENTITY),
            (codes::CHECKS_RUNNING, StatusCode::CONFLICT),
            (codes::CHECKS_REPEATED_FAILURE, StatusCode::CONFLICT),
            (codes::UPDATE_CHECKS_RUNNING, StatusCode::CONFLICT),
            (codes::INVALID_TASK_KIND, StatusCode::BAD_REQUEST),
            (codes::TASK_REOPEN_REASON_MISSING, StatusCode::BAD_REQUEST),
            (
                codes::TASK_REOPEN_DESCRIPTION_UNCHANGED,
                StatusCode::BAD_REQUEST,
            ),
            (codes::TASK_REOPEN_DECISION_MISSING, StatusCode::BAD_REQUEST),
            (codes::TASK_CHECK_DENIED, StatusCode::FORBIDDEN),
            (codes::TASK_KIND_DENIED, StatusCode::FORBIDDEN),
            (codes::TASK_KIND_MISMATCH, StatusCode::CONFLICT),
            (codes::TASK_NOT_REPORTED, StatusCode::CONFLICT),
            (codes::TASK_ALREADY_REPORTED, StatusCode::CONFLICT),
            (codes::PROJECT_NOT_FOUND, StatusCode::NOT_FOUND),
            (codes::WEB_NOT_BUILT, StatusCode::NOT_FOUND),
            (codes::INVALID_REQUEST, StatusCode::BAD_REQUEST),
            (codes::INVALID_PERMISSION_RULE, StatusCode::BAD_REQUEST),
            (codes::REVISION_NOT_FOUND, StatusCode::NOT_FOUND),
            (codes::WORKSPACE_NOT_FOUND, StatusCode::NOT_FOUND),
            (codes::PATH_NOT_IN_COMPARISON, StatusCode::NOT_FOUND),
            (codes::INVALID_ID, StatusCode::BAD_REQUEST),
            (codes::INVALID_PATH, StatusCode::BAD_REQUEST),
            (codes::INVALID_STATE_REF, StatusCode::BAD_REQUEST),
            (codes::PROJECT_UNAVAILABLE, StatusCode::SERVICE_UNAVAILABLE),
            (codes::GC_IN_PROGRESS, StatusCode::CONFLICT),
            (codes::INTEGRATION_RUNNING, StatusCode::CONFLICT),
            (codes::UNRECORDED_CHANGES, StatusCode::CONFLICT),
            (codes::WORKSPACE_NOT_ACTIVE, StatusCode::CONFLICT),
            (codes::WORKSPACE_IO, StatusCode::INTERNAL_SERVER_ERROR),
            (codes::AGENT_NOT_FOUND, StatusCode::NOT_FOUND),
            (codes::INVALID_NAME, StatusCode::BAD_REQUEST),
            (codes::HUMAN_NAME_REQUIRED, StatusCode::UNAUTHORIZED),
            (codes::AUTH_REQUIRED, StatusCode::UNAUTHORIZED),
            (codes::INVALID_TOKEN, StatusCode::UNAUTHORIZED),
            (codes::INVALID_SIGN_IN_LINK, StatusCode::UNAUTHORIZED),
            (codes::HOST_NOT_ALLOWED, StatusCode::FORBIDDEN),
            (codes::CLIENT_HEADER_REQUIRED, StatusCode::FORBIDDEN),
            (codes::WORKER_PEER_REFUSED, StatusCode::FORBIDDEN),
            (codes::MAIN_SESSION_PEER_REFUSED, StatusCode::FORBIDDEN),
            (codes::HUMAN_REQUIRED, StatusCode::FORBIDDEN),
            (codes::ACTOR_CANNOT_CLAIM, StatusCode::FORBIDDEN),
            (codes::GIT_NOT_FOUND, StatusCode::SERVICE_UNAVAILABLE),
            (codes::REMOTE_NOT_SET, StatusCode::CONFLICT),
            (codes::REMOTE_AHEAD, StatusCode::CONFLICT),
            (codes::EXPORT_DIVERGED, StatusCode::CONFLICT),
            (codes::GIT_SYNC_MAP_INVALID, StatusCode::CONFLICT),
            (codes::INVALID_CONFIG, StatusCode::CONFLICT),
            (codes::GIT_FAILED, StatusCode::BAD_GATEWAY),
            (codes::GIT_KEY_REFUSED, StatusCode::BAD_GATEWAY),
            (codes::GIT_HOST_KEY_UNKNOWN, StatusCode::BAD_GATEWAY),
            (codes::GIT_REPOSITORY_NOT_FOUND, StatusCode::BAD_GATEWAY),
            (codes::GIT_NETWORK_UNREACHABLE, StatusCode::BAD_GATEWAY),
            (codes::HEAD_MOVED, StatusCode::CONFLICT),
            (codes::INTEGRATION_FAILED, StatusCode::SERVICE_UNAVAILABLE),
            (codes::TASK_NOT_FOUND, StatusCode::NOT_FOUND),
            (codes::INVALID_ID, StatusCode::BAD_REQUEST),
            (codes::DEPENDENCY_CYCLE, StatusCode::CONFLICT),
            (codes::ALREADY_CLAIMED, StatusCode::CONFLICT),
            (codes::MESSAGE_NOT_FOUND, StatusCode::NOT_FOUND),
            (codes::RECIPIENT_NOT_FOUND, StatusCode::NOT_FOUND),
            (codes::RECIPIENT_NOT_READER, StatusCode::CONFLICT),
            (codes::PROPOSAL_NOT_FOUND, StatusCode::NOT_FOUND),
            (codes::UNKNOWN_HUMAN, StatusCode::NOT_FOUND),
            (codes::HUMAN_REVIEW_ALREADY_SET, StatusCode::CONFLICT),
            (codes::STALE_VERSION, StatusCode::CONFLICT),
            (codes::AUTHOR_CANNOT_INTEGRATE, StatusCode::FORBIDDEN),
            (codes::INTEGRATOR_REQUIRED, StatusCode::FORBIDDEN),
            (codes::AUTHOR_CANNOT_REVIEW, StatusCode::FORBIDDEN),
            (codes::PROPOSAL_EXISTS, StatusCode::CONFLICT),
            (codes::PROPOSAL_NOT_OPEN, StatusCode::CONFLICT),
            (codes::INTEGRATION_CONFLICTED, StatusCode::CONFLICT),
            (codes::CHANGES_REQUESTED, StatusCode::CONFLICT),
            (codes::NOT_APPROVED, StatusCode::CONFLICT),
            (codes::HUMAN_APPROVAL_MISSING, StatusCode::CONFLICT),
            (codes::PREREQUISITES_NOT_DONE, StatusCode::CONFLICT),
            (codes::AGENT_NOT_REGISTERED, StatusCode::NOT_FOUND),
            (codes::INVALID_PUSH_TARGET, StatusCode::BAD_REQUEST),
            (codes::DAEMON_UNREACHABLE, StatusCode::SERVICE_UNAVAILABLE),
            (
                codes::INVALID_COMMENT_RANGE,
                StatusCode::UNPROCESSABLE_ENTITY,
            ),
            (
                codes::UNKNOWN_COMMENT_PATH,
                StatusCode::UNPROCESSABLE_ENTITY,
            ),
            (codes::EMPTY_REVIEW, StatusCode::UNPROCESSABLE_ENTITY),
            (codes::REQUEST_NOT_FOUND, StatusCode::NOT_FOUND),
            (codes::REVIEW_BATCH_NOT_FOUND, StatusCode::NOT_FOUND),
            (codes::REQUEST_NOT_OPEN, StatusCode::CONFLICT),
            (codes::REQUESTER_REQUIRED, StatusCode::FORBIDDEN),
            (codes::DRAFTER_REQUIRED, StatusCode::FORBIDDEN),
            (codes::ORCHESTRATOR_REQUIRED, StatusCode::FORBIDDEN),
            (codes::INVALID_DRAFT, StatusCode::BAD_REQUEST),
            (codes::AREA_NOT_FOUND, StatusCode::NOT_FOUND),
            (codes::WORKER_PROCESS_NOT_FOUND, StatusCode::NOT_FOUND),
            (codes::MAIN_AGENT_REQUIRED, StatusCode::FORBIDDEN),
            (codes::WORKER_START_DENIED, StatusCode::FORBIDDEN),
            (codes::WORKER_STOP_DENIED, StatusCode::FORBIDDEN),
            (codes::TASK_OUTSIDE_AREA, StatusCode::FORBIDDEN),
            (codes::MAIN_AREA, StatusCode::FORBIDDEN),
            (codes::AREA_EXISTS, StatusCode::CONFLICT),
            (codes::AREA_HAS_LEAD, StatusCode::CONFLICT),
            (codes::WORKER_LIMIT_REACHED, StatusCode::CONFLICT),
            (codes::WORKER_EXISTS, StatusCode::CONFLICT),
            (codes::PERMISSION_QUESTION_NOT_FOUND, StatusCode::NOT_FOUND),
            (codes::PERMISSION_QUESTION_CLOSED, StatusCode::CONFLICT),
            (codes::AGENT_APPROVAL_REQUIRED, StatusCode::CONFLICT),
            (codes::PROJECT_PAUSED, StatusCode::CONFLICT),
            (codes::INVALID_HOLD_REASON, StatusCode::BAD_REQUEST),
            (codes::INVALID_INTENT, StatusCode::BAD_REQUEST),
            (codes::TASK_HOLD_DENIED, StatusCode::FORBIDDEN),
            (codes::CHECKLIST_DENIED, StatusCode::FORBIDDEN),
            (codes::CHECKLIST_AMBIGUOUS, StatusCode::CONFLICT),
            (codes::HUMAN_EDIT_DENIED, StatusCode::FORBIDDEN),
            (codes::WORKER_BUSY, StatusCode::CONFLICT),
            (codes::VERSION_UNCHANGED, StatusCode::CONFLICT),
            (codes::NOT_WORKSPACE_OWNER, StatusCode::CONFLICT),
            (codes::REVIEW_CLAIM_REQUIRED, StatusCode::CONFLICT),
            (codes::FILE_NOT_EDITABLE, StatusCode::UNPROCESSABLE_ENTITY),
            (codes::TASK_ON_HOLD, StatusCode::CONFLICT),
            (codes::SETUP_PREFLIGHT_FAILED, StatusCode::CONFLICT),
            (codes::SETUP_PREFLIGHT_RUNNING, StatusCode::CONFLICT),
            (codes::SETUP_PREFLIGHT_PENDING, StatusCode::CONFLICT),
            (codes::TASK_NEEDS_HUMAN, StatusCode::CONFLICT),
            (codes::MAIN_SUPERVISED, StatusCode::CONFLICT),
            (codes::MAIN_INTERACTIVE, StatusCode::CONFLICT),
            (codes::MAIN_NOT_SUPERVISED, StatusCode::CONFLICT),
        ] {
            assert_eq!(status_of(code), Some(status));
        }
        assert_eq!(status_of(codes::OBJECT_CORRUPT), None);
        assert_eq!(status_of(codes::INTERNAL_ERROR), None);
    }

    async fn body_of(error: FoldError) -> Value {
        let response = ApiError(error).into_response();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    #[tokio::test]
    async fn a_hint_travels_in_the_details_and_never_with_an_internal_error() {
        let body = body_of(
            FoldError::new(codes::PROJECT_NOT_FOUND, "absent")
                .with_hint("call init")
                .with_details([("project", serde_json::json!("web"))]),
        )
        .await;
        assert_eq!(
            body["error"]["details"],
            serde_json::json!({"project": "web", "hint": "call init"})
        );
        let body = body_of(FoldError::new(codes::NOT_FOUND, "absent")).await;
        assert_eq!(body["error"]["details"], serde_json::json!({}));
        let body = body_of(FoldError::new(codes::OBJECT_CORRUPT, "T-1").with_hint("wait")).await;
        assert_eq!(body["error"]["details"], serde_json::json!({}));
    }

    #[test]
    fn store_errors_keep_a_code_only_when_they_have_one() {
        let ApiError(error) = StoreError::SchemaTooNew { version: 9 }.into();
        assert_eq!(error.code(), codes::SCHEMA_TOO_NEW);
        let ApiError(error) = StoreError::Corrupt("events.seq").into();
        assert_eq!(error.code(), codes::INTERNAL_ERROR);
    }

    #[test]
    fn agent_errors_keep_their_code_and_a_bad_event_is_internal() {
        let ApiError(error) =
            AgentError::Fold(FoldError::new(codes::AGENT_NOT_FOUND, "absent")).into();
        assert_eq!(error.code(), codes::AGENT_NOT_FOUND);
        let ApiError(error) = AgentError::Store(StoreError::SchemaTooNew { version: 9 }).into();
        assert_eq!(error.code(), codes::SCHEMA_TOO_NEW);
        let ApiError(error) = AgentError::Event(fold_core::EventError::UnknownType).into();
        assert_eq!(error.code(), codes::INTERNAL_ERROR);
    }

    #[test]
    fn workspace_errors_keep_their_code() {
        let ApiError(error) = WorkspaceError::Store(StoreError::Corrupt("revisions.hash")).into();
        assert_eq!(error.code(), codes::INTERNAL_ERROR);
        let ApiError(error) =
            WorkspaceError::Fold(FoldError::new(codes::INVALID_PATH, "bad")).into();
        assert_eq!(error.code(), codes::INVALID_PATH);
        let ApiError(error) = WorkspaceError::Task(TaskError::Fold(FoldError::new(
            codes::ALREADY_CLAIMED,
            "T-1",
        )))
        .into();
        assert_eq!(error.code(), codes::ALREADY_CLAIMED);
        let ApiError(error) = WorkspaceError::Event(fold_core::EventError::UnknownType).into();
        assert_eq!(error.code(), codes::INTERNAL_ERROR);
    }

    #[test]
    fn review_errors_keep_their_code_and_a_bad_event_is_internal() {
        let ApiError(error) =
            ReviewError::Fold(FoldError::new(codes::HUMAN_REVIEW_ALREADY_SET, "set")).into();
        assert_eq!(error.code(), codes::HUMAN_REVIEW_ALREADY_SET);
        let ApiError(error) = ReviewError::Store(StoreError::Corrupt("tasks.number")).into();
        assert_eq!(error.code(), codes::INTERNAL_ERROR);
        let ApiError(error) =
            ReviewError::Task(TaskError::Fold(FoldError::new(codes::TASK_CLOSED, "done"))).into();
        assert_eq!(error.code(), codes::TASK_CLOSED);
        let ApiError(error) = ReviewError::Event(fold_core::EventError::UnknownType).into();
        assert_eq!(error.code(), codes::INTERNAL_ERROR);
    }

    #[test]
    fn task_errors_keep_their_code_and_a_bad_event_is_internal() {
        let ApiError(error) =
            TaskError::Fold(FoldError::new(codes::TASK_NOT_FOUND, "absent")).into();
        assert_eq!(error.code(), codes::TASK_NOT_FOUND);
        let ApiError(error) = TaskError::Store(StoreError::Corrupt("tasks.number")).into();
        assert_eq!(error.code(), codes::INTERNAL_ERROR);
        let ApiError(error) = TaskError::Event(fold_core::EventError::UnknownType).into();
        assert_eq!(error.code(), codes::INTERNAL_ERROR);
    }

    #[test]
    fn message_errors_keep_their_code_and_a_bad_event_is_internal() {
        let ApiError(error) =
            MessageError::Fold(FoldError::new(codes::MESSAGE_NOT_FOUND, "absent")).into();
        assert_eq!(error.code(), codes::MESSAGE_NOT_FOUND);
        let ApiError(error) = MessageError::Store(StoreError::Corrupt("messages.number")).into();
        assert_eq!(error.code(), codes::INTERNAL_ERROR);
        let ApiError(error) = MessageError::Event(fold_core::EventError::UnknownType).into();
        assert_eq!(error.code(), codes::INTERNAL_ERROR);
    }

    #[test]
    fn project_errors_keep_their_code() {
        let ApiError(error) = ProjectError::Store(StoreError::Corrupt("projects.slug")).into();
        assert_eq!(error.code(), codes::INTERNAL_ERROR);
        let ApiError(error) =
            ProjectError::Fold(FoldError::new(codes::PROJECT_NOT_FOUND, "absent")).into();
        assert_eq!(error.code(), codes::PROJECT_NOT_FOUND);
    }
}
