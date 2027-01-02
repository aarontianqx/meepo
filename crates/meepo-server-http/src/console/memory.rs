//! Space memory: `/api/memory`, scoped to a space through the `spaceId` query parameter.

use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::routing::get;
use axum::{Extension, Json, Router};
use meepo_core::{MemoryMetadata, MemorySearchHit};
use meepo_server_domain::{Identity, MemoryWindow, MemoryWriteInput, ReadWindow};
use serde::Deserialize;

use crate::error::{ApiError, Body};
use crate::state::AppState;

type Shared = State<Arc<AppState>>;

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/memory", get(list))
        .route("/api/memory/search", get(search))
        .route(
            "/api/memory/{*path}",
            get(read)
                .put(write)
                .delete(delete)
                .layer(axum::extract::DefaultBodyLimit::max(7 * 1024 * 1024)),
        )
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Params {
    space_id: String,
    prefix: Option<String>,
    limit: Option<u64>,
    offset: Option<u64>,
    #[serde(default)]
    cursor: u32,
    tail: Option<u64>,
    q: Option<String>,
    #[serde(rename = "expected_revision")]
    expected_revision: Option<u64>,
}

async fn list(
    State(state): Shared,
    Extension(who): Extension<Identity>,
    Query(p): Query<Params>,
) -> Result<Json<Vec<MemoryMetadata>>, ApiError> {
    let entries = state
        .console
        .memory_list(&who, &p.space_id, p.prefix.as_deref(), p.limit, p.cursor)
        .await?;
    Ok(Json(entries))
}

async fn search(
    State(state): Shared,
    Extension(who): Extension<Identity>,
    Query(p): Query<Params>,
) -> Result<Json<Vec<MemorySearchHit>>, ApiError> {
    let query = p.q.unwrap_or_default();
    let hits = state
        .console
        .memory_search(&who, &p.space_id, &query, p.prefix.as_deref(), p.limit)
        .await?;
    Ok(Json(hits))
}

async fn read(
    State(state): Shared,
    Extension(who): Extension<Identity>,
    Path(path): Path<String>,
    Query(p): Query<Params>,
) -> Result<Json<MemoryWindow>, ApiError> {
    let window = ReadWindow {
        offset: p.offset,
        limit: p.limit,
        tail: p.tail,
    };
    Ok(Json(
        state
            .console
            .memory_read(&who, &p.space_id, &path, window)
            .await?,
    ))
}

async fn write(
    State(state): Shared,
    Extension(who): Extension<Identity>,
    Path(path): Path<String>,
    Query(p): Query<Params>,
    Body(input): Body<MemoryWriteInput>,
) -> Result<Json<MemoryMetadata>, ApiError> {
    Ok(Json(
        state
            .console
            .memory_write(&who, &p.space_id, &path, input)
            .await?,
    ))
}

async fn delete(
    State(state): Shared,
    Extension(who): Extension<Identity>,
    Path(path): Path<String>,
    Query(p): Query<Params>,
) -> Result<Json<super::response::DeleteMemoryResponse>, ApiError> {
    let expected = p.expected_revision.ok_or_else(|| {
        meepo_core::DomainError::Validation("expected_revision is required".to_owned())
    })?;
    let revision = state
        .console
        .memory_delete(&who, &p.space_id, &path, expected)
        .await?;
    Ok(Json(super::response::DeleteMemoryResponse {
        deleted: true,
        revision,
    }))
}
