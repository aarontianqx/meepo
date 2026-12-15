//! Space memory in SQLite: entries with tombstones, and trigram search.

use async_trait::async_trait;
use meepo_core::{DomainError, MemoryEntry, MemoryMetadata, Refusal};
use meepo_server_domain::{MEMORY_MAX_ENTRIES, MemoryStore, MemoryWrite};
use rusqlite::{Connection, OptionalExtension, Row, params, params_from_iter};

use crate::error::StoreError;
use crate::rows::{int, uint};
use crate::store::SqliteStore;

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

fn raw(row: &Row) -> rusqlite::Result<Row_> {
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

/// Escapes `%`, `_` and the escape character for `LIKE ... ESCAPE '\'`.
fn like(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        if matches!(c, '\\' | '%' | '_') {
            out.push('\\');
        }
        out.push(c);
    }
    out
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
impl MemoryStore for SqliteStore {
    async fn list_memory(
        &self,
        space_id: &str,
        prefix: &str,
        limit: u32,
    ) -> Result<Vec<MemoryMetadata>, DomainError> {
        let (space_id, prefix) = (space_id.to_owned(), format!("{}%", like(prefix)));
        self.read(move |conn| {
            let mut statement = conn.prepare(&format!(
                "SELECT {COLUMNS} FROM memory_entries \
                 WHERE space_id = ?1 AND deleted = 0 AND path LIKE ?2 ESCAPE '\\' \
                 ORDER BY pinned DESC, path LIMIT ?3"
            ))?;
            let rows = statement.query_map(params![space_id, prefix, limit], raw)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(entry(row?)?.meta);
            }
            Ok(out)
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
            let row = conn
                .query_row(
                    &format!(
                        "SELECT {COLUMNS} FROM memory_entries \
                         WHERE space_id = ?1 AND path = ?2 AND deleted = 0"
                    ),
                    params![space_id, path],
                    raw,
                )
                .optional()?;
            row.map(entry).transpose()
        })
        .await
    }

    async fn find_memory(
        &self,
        space_id: &str,
        query: &str,
        prefix: &str,
    ) -> Result<Vec<MemoryEntry>, DomainError> {
        let (space_id, query, prefix) = (space_id.to_owned(), query.to_owned(), like(prefix));
        self.read(move |conn| {
            // The trigram index needs three characters; shorter queries scan with LIKE.
            let (filter, mut binds) = if query.chars().count() >= 3 {
                (
                    "rowid IN (SELECT rowid FROM memory_fts WHERE memory_fts MATCH ?3)",
                    vec![format!("\"{}\"", query.replace('"', "\"\""))],
                )
            } else {
                let term = format!("%{}%", like(&query));
                (
                    "(path LIKE ?3 ESCAPE '\\' OR description LIKE ?3 ESCAPE '\\' \
                     OR keywords LIKE ?3 ESCAPE '\\' OR content LIKE ?3 ESCAPE '\\')",
                    vec![term],
                )
            };
            binds.insert(0, format!("{prefix}%"));
            binds.insert(0, space_id);
            let mut statement = conn.prepare(&format!(
                "SELECT {COLUMNS} FROM memory_entries \
                 WHERE space_id = ?1 AND deleted = 0 AND path LIKE ?2 ESCAPE '\\' AND {filter}"
            ))?;
            let rows = statement.query_map(params_from_iter(binds), raw)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(entry(row?)?);
            }
            Ok(out)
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
        self.write(move |tx| {
            let current = existing(tx, &space_id, &write.path)?;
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
                let count: i64 = tx.query_row(
                    "SELECT COUNT(*) FROM memory_entries WHERE space_id = ?1 AND deleted = 0",
                    [&space_id],
                    |row| row.get(0),
                )?;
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
                "INSERT INTO memory_entries \
                 (space_id, path, description, keywords, content, revision, pinned, updated_at, updated_by, deleted) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 0) \
                 ON CONFLICT (space_id, path) DO UPDATE SET description = excluded.description, \
                 keywords = excluded.keywords, content = excluded.content, \
                 revision = excluded.revision, pinned = excluded.pinned, \
                 updated_at = excluded.updated_at, updated_by = excluded.updated_by, deleted = 0",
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
            )?;
            Ok(MemoryMetadata {
                path: write.path,
                description: write.description,
                keywords,
                revision,
                pinned,
                updated_at: now,
                updated_by: write.actor,
            })
        })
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
            let row = existing(tx, &space_id, &path)?
                .filter(|row| !row.deleted)
                .ok_or_else(|| DomainError::NotFound("memory entry".to_owned()))?;
            if row.revision != expected_revision {
                return Err(conflict(row.revision));
            }
            tx.execute(
                "UPDATE memory_entries SET deleted = 1, revision = revision + 1, content = '' \
                 WHERE space_id = ?1 AND path = ?2",
                params![space_id, path],
            )?;
            Ok(row.revision + 1)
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

fn existing(conn: &Connection, space_id: &str, path: &str) -> Result<Option<Stored>, StoreError> {
    Ok(conn
        .query_row(
            "SELECT revision, deleted, keywords, pinned FROM memory_entries \
             WHERE space_id = ?1 AND path = ?2",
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
        .optional()?)
}
