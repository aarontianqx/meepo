//! Space memory with revisioned tombstones and literal field search.

use crate::db::{Connection, OptionalExtension, Row, params};
use async_trait::async_trait;
use meepo_core::{DomainError, MemoryEntry, MemoryMetadata, Refusal};
use meepo_server_domain::{MEMORY_MAX_ENTRIES, MemoryStore, MemoryWrite};

use crate::error::StoreError;
use crate::rows::{int, uint};
use crate::store::PgStore;

const COLUMNS: &str =
    "path, description, keywords, content, revision, pinned, updated_at, updated_by";

/// Raw columns of an entry row, before the JSON columns are parsed.
struct Row_ {
    path: String,
    description: String,
    keywords: String,
    content: String,
    revision: i64,
    pinned: bool,
    updated_at: i64,
    updated_by: String,
}

fn raw(row: &Row) -> crate::db::Result<Row_> {
    Ok(Row_ {
        path: row.get(0)?,
        description: row.get(1)?,
        keywords: row.get(2)?,
        content: row.get(3)?,
        revision: row.get(4)?,
        pinned: row.get(5)?,
        updated_at: row.get(6)?,
        updated_by: row.get(7)?,
    })
}

fn entry(row: Row_) -> Result<MemoryEntry, StoreError> {
    Ok(MemoryEntry {
        meta: MemoryMetadata {
            path: row.path,
            description: row.description,
            keywords: serde_json::from_str(&row.keywords)?,
            revision: uint(row.revision),
            pinned: row.pinned,
            updated_at: row.updated_at,
            updated_by: serde_json::from_str(&row.updated_by)?,
        },
        content: row.content,
    })
}

fn conflict(current: u64) -> StoreError {
    DomainError::Refused {
        kind: Refusal::Conflict,
        code: "revision_conflict",
        message: "memory revision changed".to_owned(),
        current_revision: Some(current),
    }
    .into()
}

#[async_trait]
impl MemoryStore for PgStore {
    async fn list_memory(
        &self,
        space_id: &str,
        prefix: &str,
        limit: u32,
    ) -> Result<Vec<MemoryMetadata>, DomainError> {
        let (space_id, prefix) = (space_id.to_owned(), prefix.to_owned());
        self.read(move |conn| {
            Box::pin(async move {
                let statement = conn.statement(&format!(
                    "SELECT {COLUMNS} FROM memory_entries \
                 WHERE space_id = $1 AND deleted = FALSE AND starts_with(path,$2) \
                 ORDER BY pinned DESC, path LIMIT $3"
                ));
                let rows = statement.map(params![space_id, prefix, limit], raw).await?;
                let mut out = Vec::new();
                for row in rows {
                    out.push(entry(row?)?.meta);
                }
                Ok(out)
            })
        })
        .await
    }

    async fn get_memory(
        &self,
        space_id: &str,
        path: &str,
    ) -> Result<Option<MemoryEntry>, DomainError> {
        let (space_id, path) = (space_id.to_owned(), path.to_owned());
        self.read(move |conn| {
            Box::pin(async move {
                let row = conn
                    .one(
                        &format!(
                            "SELECT {COLUMNS} FROM memory_entries \
                         WHERE space_id = $1 AND path = $2 AND deleted = FALSE"
                        ),
                        params![space_id, path],
                        raw,
                    )
                    .await
                    .optional()?;
                row.map(entry).transpose()
            })
        })
        .await
    }

    async fn find_memory(
        &self,
        space_id: &str,
        query: &str,
        prefix: &str,
    ) -> Result<Vec<MemoryEntry>, DomainError> {
        let (space_id, query, prefix) = (space_id.to_owned(), query.to_owned(), prefix.to_owned());
        self.read(move |conn| {
            Box::pin(async move {
                let filter = if query.chars().nth(1).is_some() {
                    "AND memory_terms(path, description, keywords, content) @> search_pairs($3)"
                } else {
                    ""
                };
                let statement = conn.statement(&format!(
                    "SELECT {COLUMNS} FROM memory_entries
                     WHERE space_id=$1 AND NOT deleted AND starts_with(path,$2) {filter}
                       AND (strpos(lower(path),lower($3))>0 OR strpos(lower(description),lower($3))>0
                         OR EXISTS (SELECT FROM jsonb_array_elements_text(keywords) k WHERE strpos(lower(k),lower($3))>0)
                         OR strpos(lower(content),lower($3))>0)"
                ));
                let rows = statement.map(params![space_id, prefix, query], raw).await?;
                rows.map(|row| entry(row?)).collect()
            })
        })
        .await
    }

    async fn write_memory(
        &self,
        space_id: &str,
        write: MemoryWrite,
        expected_revision: u64,
        now: i64,
    ) -> Result<MemoryMetadata, DomainError> {
        let space_id = space_id.to_owned();
        self.write(move |tx| Box::pin(async move {
            let current = existing(tx, &space_id, &write.path).await?;
            let active = current.as_ref().filter(|row| !row.deleted);
            // A tombstone reads as revision 0 ("does not exist"), the value that recreates it.
            let current_revision = active.map_or(0, |row| row.revision);
            let matches = if expected_revision == 0 {
                active.is_none()
            } else {
                active.is_some() && current_revision == expected_revision
            };
            if !matches {
                return Err(conflict(current_revision));
            }
            if active.is_none() {
                let count: i64 = tx.one(
                    "SELECT COUNT(*) FROM memory_entries WHERE space_id = $1 AND deleted = FALSE",
                    params![&space_id],
                    |row| row.get(0),
                ).await?;
                if count >= MEMORY_MAX_ENTRIES as i64 {
                    return Err(DomainError::Refused {
                        kind: Refusal::Validation,
                        code: "too_many_entries",
                        message: format!("the space already has {MEMORY_MAX_ENTRIES} memory entries"),
                        current_revision: None,
                    }
                    .into());
                }
            }
            let revision = current.as_ref().map_or(1, |row| row.revision + 1);
            let keywords = match (&write.keywords, active) {
                (Some(keywords), _) => keywords.clone(),
                (None, Some(row)) => serde_json::from_str(&row.keywords)?,
                (None, None) => Vec::new(),
            };
            let pinned = write.pinned.unwrap_or_else(|| active.is_some_and(|row| row.pinned));
            tx.execute(
                "INSERT INTO memory_entries
                 (space_id, path, description, keywords, content, revision, pinned, updated_at, updated_by, deleted)
                 VALUES ($1, $2, $3, $4::jsonb, $5, $6, $7, $8, $9, false)
                 ON CONFLICT (space_id, path) DO UPDATE SET description = excluded.description,
                 keywords = excluded.keywords, content = excluded.content,
                 revision = excluded.revision, pinned = excluded.pinned,
                 updated_at = excluded.updated_at, updated_by = excluded.updated_by, deleted = FALSE",
                params![
                    space_id,
                    write.path,
                    write.description,
                    serde_json::to_string(&keywords)?,
                    write.content,
                    int(revision),
                    pinned,
                    now,
                    serde_json::to_string(&write.actor)?,
                ],
            ).await?;
            Ok(MemoryMetadata {
                path: write.path,
                description: write.description,
                keywords,
                revision,
                pinned,
                updated_at: now,
                updated_by: write.actor,
            })
        }))
        .await
    }

    async fn delete_memory(
        &self,
        space_id: &str,
        path: &str,
        expected_revision: u64,
    ) -> Result<u64, DomainError> {
        let (space_id, path) = (space_id.to_owned(), path.to_owned());
        self.write(move |tx| {
            Box::pin(async move {
                let row = existing(tx, &space_id, &path)
                    .await?
                    .filter(|row| !row.deleted)
                    .ok_or_else(|| DomainError::NotFound("memory entry".to_owned()))?;
                if row.revision != expected_revision {
                    return Err(conflict(row.revision));
                }
                tx.execute(
                "UPDATE memory_entries SET deleted = TRUE, revision = revision + 1, content = '' \
                 WHERE space_id = $1 AND path = $2",
                params![space_id, path],
            ).await?;
                Ok(row.revision + 1)
            })
        })
        .await
    }
}

/// The columns a write needs from the stored row, tombstones included.
struct Stored {
    revision: u64,
    deleted: bool,
    keywords: String,
    pinned: bool,
}

async fn existing(
    conn: &Connection,
    space_id: &str,
    path: &str,
) -> Result<Option<Stored>, StoreError> {
    Ok(conn
        .one(
            "SELECT revision, deleted, keywords, pinned FROM memory_entries \
             WHERE space_id = $1 AND path = $2",
            params![space_id, path],
            |row| {
                Ok(Stored {
                    revision: uint(row.get(0)?),
                    deleted: row.get(1)?,
                    keywords: row.get(2)?,
                    pinned: row.get(3)?,
                })
            },
        )
        .await
        .optional()?)
}
