//! Mapping domain errors onto the two transports' error shapes.

use axum::Json;
use axum::extract::rejection::JsonRejection;
use axum::extract::{FromRequest, Request};
use axum::http::header::RETRY_AFTER;
use axum::http::{HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use meepo_core::{DomainError, Refusal};
use meepo_protocol::error::ErrorReason;
use meepo_protocol::jsonrpc::RpcError;
use serde::de::DeserializeOwned;
use serde_json::json;

/// The JSON-RPC error for a domain error.
pub fn to_rpc(error: &DomainError) -> RpcError {
    let message = error.to_string();
    match error {
        DomainError::NotFound(_) => RpcError::new(ErrorReason::NotFound, message),
        DomainError::Validation(_) => RpcError::new(ErrorReason::Validation, message),
        DomainError::Conflict(_) => RpcError::new(ErrorReason::Conflict, message),
        DomainError::Refused {
            kind,
            code,
            current_revision,
            ..
        } => {
            let reason = match kind {
                Refusal::Validation => ErrorReason::Validation,
                Refusal::Conflict => ErrorReason::Conflict,
            };
            RpcError::new(reason, message)
                .with_detail(json!({ "code": code, "currentRevision": current_revision }))
        }
        DomainError::Unauthorized(_) => RpcError::new(ErrorReason::Unauthorized, message),
        DomainError::Fenced(_) => RpcError::new(ErrorReason::Fenced, message),
        DomainError::SequenceGap { acked_through } => {
            RpcError::new(ErrorReason::SequenceGap, message)
                .with_detail(json!({ "ackedThrough": acked_through }))
        }
        DomainError::PayloadTooLarge(_) => RpcError::new(ErrorReason::PayloadTooLarge, message),
        DomainError::RateLimited { retry_after_secs } => {
            RpcError::new(ErrorReason::RateLimited, message)
                .with_detail(json!({ "retryAfterSecs": retry_after_secs }))
        }
        DomainError::Unavailable(_) => RpcError::new(ErrorReason::Unavailable, message),
        DomainError::Internal(_) => RpcError::internal("internal error"),
    }
}

#[derive(serde::Serialize, schemars::JsonSchema)]
pub(crate) struct ErrorPayload {
    error: ErrorDetail,
}

#[derive(serde::Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
struct ErrorDetail {
    code: &'static str,
    message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    current_revision: Option<u64>,
}

/// A domain error as the console API's HTTP error: `{"error": {"code", "message"}}`.
pub struct ApiError(pub DomainError);

impl From<DomainError> for ApiError {
    fn from(error: DomainError) -> ApiError {
        ApiError(error)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, code) = match &self.0 {
            DomainError::NotFound(_) => (StatusCode::NOT_FOUND, "not_found"),
            DomainError::Validation(_) => (StatusCode::BAD_REQUEST, "validation"),
            DomainError::Conflict(_) | DomainError::Fenced(_) | DomainError::SequenceGap { .. } => {
                (StatusCode::CONFLICT, "conflict")
            }
            DomainError::Refused { kind, code, .. } => match kind {
                Refusal::Validation => (StatusCode::BAD_REQUEST, *code),
                Refusal::Conflict => (StatusCode::CONFLICT, *code),
            },
            DomainError::Unauthorized(_) => (StatusCode::UNAUTHORIZED, "unauthorized"),
            DomainError::PayloadTooLarge(_) => (StatusCode::PAYLOAD_TOO_LARGE, "payload_too_large"),
            DomainError::RateLimited { .. } => (StatusCode::TOO_MANY_REQUESTS, "rate_limited"),
            DomainError::Unavailable(_) => (StatusCode::SERVICE_UNAVAILABLE, "unavailable"),
            DomainError::Internal(_) => (StatusCode::INTERNAL_SERVER_ERROR, "internal"),
        };
        // Internal details stay in the logs, not in the response.
        let message = match &self.0 {
            DomainError::Internal(detail) => {
                tracing::error!(%detail, "internal error");
                "internal server error".to_owned()
            }
            DomainError::NotFound(what) => format!("not found: {what}"),
            DomainError::Validation(why)
            | DomainError::Conflict(why)
            | DomainError::Unauthorized(why)
            | DomainError::Fenced(why)
            | DomainError::PayloadTooLarge(why)
            | DomainError::Unavailable(why) => why.clone(),
            other => other.to_string(),
        };
        let current_revision = match &self.0 {
            DomainError::Refused {
                current_revision, ..
            } => *current_revision,
            _ => None,
        };
        let body = ErrorPayload {
            error: ErrorDetail {
                code,
                message,
                current_revision,
            },
        };
        let mut response = (status, Json(body)).into_response();
        if let DomainError::RateLimited { retry_after_secs } = &self.0 {
            response
                .headers_mut()
                .insert(RETRY_AFTER, HeaderValue::from(*retry_after_secs));
        }
        response
    }
}

/// A JSON request body whose rejection uses the console's error shape.
pub struct Body<T>(pub T);

impl<S, T> FromRequest<S> for Body<T>
where
    S: Send + Sync,
    T: DeserializeOwned,
{
    type Rejection = ApiError;

    async fn from_request(request: Request, state: &S) -> Result<Body<T>, ApiError> {
        match Json::<T>::from_request(request, state).await {
            Ok(Json(value)) => Ok(Body(value)),
            Err(rejection) => Err(ApiError(reject(&rejection))),
        }
    }
}

fn reject(rejection: &JsonRejection) -> DomainError {
    if rejection.status() == StatusCode::PAYLOAD_TOO_LARGE {
        DomainError::PayloadTooLarge("the request body exceeds the limit".to_owned())
    } else {
        DomainError::Validation(format!("invalid request body: {}", rejection.body_text()))
    }
}
