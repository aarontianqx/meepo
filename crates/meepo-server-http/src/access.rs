//! Personal sessions are separate from console credentials. No identity is read from JSON.
use crate::{console::credentials_of, error::ApiError, state::AppState};
use axum::{
    Extension, Json, Router,
    extract::{FromRequest, Path, Request, State},
    http::HeaderMap,
    middleware::{self, Next},
    response::Response,
    routing::{get, post},
};
use meepo_server_domain::{Identity, access::*};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;
type Shared = State<Arc<AppState>>;
type Reply = std::result::Result<Json<Value>, ApiError>;
fn bearer(h: &HeaderMap) -> Result<String> {
    credentials_of(h).bearer.ok_or_else(denied)
}

// Generic JSON errors can quote rejected input. Never reflect any part of
// a credential-bearing request in the response.
struct Body<T>(T);
impl<S: Send + Sync, T: serde::de::DeserializeOwned> FromRequest<S> for Body<T> {
    type Rejection = ApiError;
    async fn from_request(req: Request, state: &S) -> std::result::Result<Self, Self::Rejection> {
        let Json(body) = Json::<T>::from_request(req, state)
            .await
            .map_err(|_| ApiError(invalid()))?;
        Ok(Self(body))
    }
}

async fn private_response(request: Request, next: Next) -> std::result::Result<Response, ApiError> {
    if request.uri().query().is_some() {
        return Err(ApiError(invalid()));
    }
    let mut response = next.run(request).await;
    response.headers_mut().insert(
        axum::http::header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-store"),
    );
    Ok(response)
}

pub fn public(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/personal-api/start", post(start))
        .route("/personal-api/poll", post(poll))
        .route("/personal-api/end", post(end))
        .route("/personal-api/accounts", get(mine).post(update))
        .route("/personal-api/oauth", post(complete))
        .layer(axum::extract::DefaultBodyLimit::max(16384))
        .layer(middleware::from_fn(private_response))
        .with_state(state)
}
pub fn admin() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/spaces/{id}/identity", get(dashboard).post(configure))
        .layer(axum::extract::DefaultBodyLimit::max(16384))
        .layer(middleware::from_fn(private_response))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Link {
    link: String,
}
async fn start(State(s): Shared, Body(b): Body<Link>) -> Reply {
    let (id, code, proof) = s.access.challenge(&b.link).await?;
    Ok(Json(json!({"id":id,"code":code,"proof":proof})))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Proof {
    id: String,
    proof: String,
}
async fn poll(State(s): Shared, Body(b): Body<Proof>) -> Reply {
    Ok(Json(
        json!({"session":s.access.poll(&b.id,&b.proof).await?}),
    ))
}
async fn end(State(s): Shared, h: HeaderMap) -> Reply {
    s.access.logout(&bearer(&h)?).await;
    Ok(Json(json!({})))
}
async fn mine(State(s): Shared, h: HeaderMap) -> std::result::Result<Json<Dashboard>, ApiError> {
    let actor = s.access.user(&bearer(&h)?).await?;
    Ok(Json(s.access.dashboard(actor).await?))
}
async fn update(State(s): Shared, h: HeaderMap, Body(c): Body<Change>) -> Reply {
    let key = bearer(&h)?;
    let actor = s.access.user(&key).await?;
    let url = s.access.change(actor, c, &key).await?;
    Ok(Json(json!({"url":url})))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Callback {
    code: String,
    state: String,
}
async fn complete(State(s): Shared, h: HeaderMap, Body(b): Body<Callback>) -> Reply {
    let key = bearer(&h)?;
    let actor = s.access.user(&key).await?;
    s.access.complete(actor, &key, &b.state, &b.code).await?;
    Ok(Json(json!({})))
}
async fn dashboard(
    State(s): Shared,
    Extension(who): Extension<Identity>,
    Path(id): Path<String>,
) -> std::result::Result<Json<Dashboard>, ApiError> {
    s.console.require_manager(&id, &who).await?;
    Ok(Json(s.access.dashboard(Actor::manager(id)).await?))
}
async fn configure(
    State(s): Shared,
    Extension(who): Extension<Identity>,
    Path(id): Path<String>,
    Body(c): Body<Change>,
) -> Reply {
    s.console.require_manager(&id, &who).await?;
    if matches!(c, Change::OAuth { .. } | Change::Cancel) {
        return Err(ApiError(denied()));
    }
    s.access.change(Actor::manager(id), c, "").await?;
    Ok(Json(json!({})))
}
