//! The media endpoint: a worker downloads an image of the turn it runs.

use std::sync::Arc;

use axum::Json;
use axum::Router;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use meepo_core::DomainError;
use meepo_protocol::dispatch::MediaParams;
use meepo_protocol::limits::WORKER_MEDIA_PATH;
use meepo_server_domain::{MediaRequest, hash_token};

use crate::error::ApiError;
use crate::state::AppState;

pub fn routes(state: Arc<AppState>) -> Router {
    Router::new()
        .route(WORKER_MEDIA_PATH, post(download))
        .with_state(state)
}

async fn download(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(params): Json<MediaParams>,
) -> Result<Response, ApiError> {
    let token = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .ok_or_else(|| DomainError::Unauthorized("missing worker token".to_owned()))?;
    let media = state
        .media
        .fetch(MediaRequest {
            token_hash: &hash_token(token),
            worker_id: &params.worker_id,
            run_id: &params.run_id,
            dispatch_epoch: params.dispatch_epoch,
            image: &params.image,
        })
        .await?;
    let mime = HeaderValue::from_str(&media.mime_type)
        .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream"));
    Ok((StatusCode::OK, [(header::CONTENT_TYPE, mime)], media.bytes).into_response())
}
