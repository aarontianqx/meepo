//! The server's transport: the worker WebSocket channel, the console REST API and the loops that
//! dispatch queued runs and end expired leases.

mod access;
mod auth;
mod background;
mod console;
mod error;
mod fallout;
mod hub;
mod media;
mod spa;
mod state;
mod worker_ws;

pub use auth::{ADMIN_USER, HeaderAuthenticator};
pub use axum::Router;
pub use background::spawn_background;
pub use console::console_contract;
pub use state::{AppState, Services};

use std::sync::Arc;

/// All routes of the server.
pub fn router(state: Arc<AppState>) -> Router {
    let app = Router::new()
        .merge(access::public(state.clone()))
        .merge(console::routes(state.clone()))
        .merge(worker_ws::routes(state.clone()))
        .merge(media::routes(state.clone()));
    match &state.console_dist {
        Some(dist) => spa::serve_from(app, dist),
        None => app,
    }
}

/// Serves `app` on `listener` until `shutdown` is cancelled.
pub async fn serve(
    listener: tokio::net::TcpListener,
    app: Router,
    shutdown: tokio_util::sync::CancellationToken,
) -> std::io::Result<()> {
    axum::serve(listener, app)
        .with_graceful_shutdown(async move { shutdown.cancelled().await })
        .await
}
