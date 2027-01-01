//! The console REST API and its live stream. Each concern has its own file; this one assembles
//! the routes and resolves who is calling.

mod admin;
mod contract;
mod events;
mod memory;
mod people;
mod response;
mod sessions;
mod spaces;
pub(crate) mod stream;
mod tickets;

use std::sync::Arc;

use axum::extract::{Request, State};
use axum::http::{HeaderMap, header};
use axum::middleware::{self, Next};
use axum::response::Response;
use axum::routing::{any, get};
use axum::{Json, Router};
use meepo_core::DomainError;
use meepo_server_domain::Credentials;

pub use contract::console_contract;

use crate::error::ApiError;
use crate::state::AppState;

pub fn routes(state: Arc<AppState>) -> Router {
    let api = Router::new()
        .route("/api/me", get(me))
        .merge(spaces::routes())
        .merge(events::routes())
        .merge(people::routes())
        .merge(crate::access::admin())
        .merge(sessions::routes())
        .merge(memory::routes())
        .merge(admin::routes())
        .merge(tickets::routes())
        .route("/api/{*rest}", any(unknown_route))
        .layer(middleware::from_fn_with_state(state.clone(), identify));
    Router::new()
        .route("/healthz", get(healthz))
        .route("/readyz", get(readyz))
        .merge(tickets::ingress())
        .merge(events::ingress())
        .merge(api)
        .merge(stream::routes())
        .with_state(state)
}

/// Resolves the caller once; handlers read the identity from the request extensions.
async fn identify(
    State(state): State<Arc<AppState>>,
    mut request: Request,
    next: Next,
) -> Result<Response, ApiError> {
    let credentials = credentials_of(request.headers(), state.authenticator.proof_header());
    let identity = state.authenticator.authenticate(&credentials).await?;
    request.extensions_mut().insert(identity);
    Ok(next.run(request).await)
}

fn credentials_of(headers: &HeaderMap, proof: Option<&str>) -> Credentials {
    let text = |name: &str| {
        headers
            .get(name)
            .and_then(|value| value.to_str().ok())
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
    };
    Credentials {
        proof: proof
            .filter(|h| headers.get_all(*h).iter().count() == 1)
            .and_then(text),
        bearer: text(header::AUTHORIZATION.as_str())
            .and_then(|value| value.strip_prefix("Bearer ").map(|t| t.trim().to_owned())),
        user_id: text("x-meepo-user-id"),
        user_name: text("x-meepo-user-name"),
    }
}

#[derive(serde::Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
struct HealthStatus {
    status: &'static str,
    uptime_seconds: u64,
    timestamp: i64,
}

async fn readyz(State(state): State<Arc<AppState>>) -> axum::http::StatusCode {
    if tokio::time::timeout(std::time::Duration::from_secs(2), state.readiness.ready())
        .await
        .unwrap_or(false)
    {
        axum::http::StatusCode::OK
    } else {
        axum::http::StatusCode::SERVICE_UNAVAILABLE
    }
}

async fn healthz(State(state): State<Arc<AppState>>) -> Json<HealthStatus> {
    Json(HealthStatus {
        status: "ok",
        uptime_seconds: state.started.elapsed().as_secs(),
        timestamp: state.clock.now_ms(),
    })
}

async fn me(
    State(state): State<Arc<AppState>>,
    axum::Extension(who): axum::Extension<meepo_server_domain::Identity>,
) -> Json<meepo_server_domain::Me> {
    Json(state.console.me(&who))
}

async fn unknown_route() -> ApiError {
    ApiError(DomainError::NotFound("route".to_owned()))
}
