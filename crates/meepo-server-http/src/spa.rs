//! Serving the built console: static files, with `index.html` for client-side routes.

use std::path::Path;

use axum::Router;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use tower_http::services::{ServeDir, ServeFile};

/// Adds the console at `/`. Unknown `/ws/` paths answer 404 instead of the page; `/api/` ones
/// already do through the console router.
pub fn serve_from(app: Router, dist: &Path) -> Router {
    let files = ServeDir::new(dist).fallback(ServeFile::new(dist.join("index.html")));
    app.route("/ws/{*rest}", any(not_found))
        .fallback_service(files)
}

async fn not_found() -> Response {
    StatusCode::NOT_FOUND.into_response()
}
