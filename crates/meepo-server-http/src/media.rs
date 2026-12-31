//! The media endpoint: a worker exchanges attachments under a live run lease.

use std::sync::Arc;

use axum::Json;
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::{Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use meepo_core::DomainError;
use meepo_protocol::dispatch::{MediaParams, UploadParams};
use meepo_protocol::limits::{MEDIA_MAX_BYTES, MEDIA_UPLOAD_PATH, WORKER_MEDIA_PATH};
use meepo_protocol::tool::ToolCallResult;
use meepo_server_domain::{MediaRequest, hash_token};

use crate::error::ApiError;
use crate::state::AppState;

pub fn routes(state: Arc<AppState>) -> Router {
    Router::new()
        .route(WORKER_MEDIA_PATH, post(download))
        .route(meepo_protocol::limits::MEDIA_LIST_PATH, post(list))
        .route(MEDIA_UPLOAD_PATH, post(upload))
        .with_state(state)
}

fn worker_token(headers: &HeaderMap) -> Result<&str, DomainError> {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .ok_or_else(|| DomainError::Unauthorized("missing worker token".to_owned()))
}

async fn upload(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(params): Query<UploadParams>,
    body: Body,
) -> Result<Json<ToolCallResult>, ApiError> {
    if !state
        .worker_api
        .token_is_valid(&hash_token(worker_token(&headers)?), &params.worker_id)
        .await?
    {
        return Err(DomainError::Unauthorized("invalid worker token".into()).into());
    }
    let bytes = to_bytes(body, MEDIA_MAX_BYTES).await.map_err(|_| {
        DomainError::PayloadTooLarge("Attachment exceeds 10 MiB or could not be read".into())
    })?;
    Ok(Json(
        state
            .worker_api
            .send_attachment(params, bytes.to_vec())
            .await?,
    ))
}

async fn list(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(params): Json<meepo_protocol::dispatch::MediaListParams>,
) -> Result<Json<meepo_protocol::dispatch::AttachmentPage>, ApiError> {
    Ok(Json(
        state
            .media
            .list(&hash_token(worker_token(&headers)?), params)
            .await?,
    ))
}

async fn download(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(params): Json<MediaParams>,
) -> Result<Response, ApiError> {
    let token = worker_token(&headers)?;
    let media = state
        .media
        .fetch(MediaRequest {
            token_hash: &hash_token(token),
            worker_id: &params.worker_id,
            run_id: &params.run_id,
            dispatch_epoch: params.dispatch_epoch,
            reference: &params.attachment_id,
        })
        .await?;
    let mime = HeaderValue::from_str(&media.mime_type)
        .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream"));
    use base64::{Engine, engine::general_purpose::STANDARD};
    let mut response = (
        StatusCode::OK,
        [(header::CONTENT_TYPE, mime)],
        Body::from_stream(media.bytes),
    )
        .into_response();
    if let Some(name) = media.file_name
        && let Ok(value) = HeaderValue::from_str(&STANDARD.encode(name))
    {
        response.headers_mut().insert("x-attachment-name", value);
    }
    Ok(response)
}
