use super::*;
use crate::error::Body;
use axum::{
    Extension,
    extract::{DefaultBodyLimit, Path},
    http::StatusCode,
    routing::post,
};
use meepo_server_domain::{
    Identity,
    events::{EventSource, EventUpdate},
};
type Shared = State<Arc<AppState>>;
pub fn routes() -> Router<Arc<AppState>> {
    Router::new().route("/api/spaces/{id}/event-sources", get(list).put(update))
}
pub fn ingress() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/hooks/{id}/{*path}", post(receive))
        .layer(DefaultBodyLimit::max(1024 * 1024))
}
async fn list(
    State(s): Shared,
    Extension(who): Extension<Identity>,
    Path(space): Path<String>,
) -> Result<Json<Vec<EventSource>>, ApiError> {
    s.console.require_manager(&space, &who).await?;
    match &s.worker_api.events {
        Some(host) => Ok(Json(host.sources(&space, None).await?)),
        None => Ok(Json(vec![])),
    }
}
async fn update(
    State(s): Shared,
    Extension(who): Extension<Identity>,
    Path(space): Path<String>,
    Body(input): Body<EventUpdate>,
) -> Result<Json<Vec<EventSource>>, ApiError> {
    s.console.require_manager(&space, &who).await?;
    let host = s
        .worker_api
        .events
        .as_ref()
        .ok_or_else(|| DomainError::NotFound("event sources".into()))?;
    Ok(Json(
        host.sources(&space, Some((who.user_id, input))).await?,
    ))
}
async fn receive(
    State(s): Shared,
    Path((id, path)): Path<(String, String)>,
    headers: HeaderMap,
    Json(body): Json<serde_json::Value>,
) -> Result<StatusCode, ApiError> {
    let host = s
        .worker_api
        .events
        .as_ref()
        .ok_or_else(|| DomainError::NotFound("event sources".into()))?;
    let header = |name: &str| headers.get(name).and_then(|v| v.to_str().ok());
    let token = header("x-meepo-token")
        .or_else(|| header("x-gitlab-token"))
        .or_else(|| header("authorization")?.strip_prefix("Bearer "))
        .unwrap_or_default();
    let key = header("idempotency-key")
        .or_else(|| header("x-gitlab-event-uuid"))
        .map(str::to_owned);
    host.ingress(&id, &path, token, key, body).await?;
    Ok(StatusCode::ACCEPTED)
}
