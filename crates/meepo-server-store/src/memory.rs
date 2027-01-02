//! Space memory with revisioned tombstones and literal field search.

use crate::db::{Connection, OptionalExtension, Row, params};
use async_trait::async_trait;
use meepo_core::{DomainError, MemoryEntry, MemoryMetadata, Refusal};
use meepo_server_domain::{MemoryQuery, MemoryStore, MemoryWrite};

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
        cursor: u32,
    ) -> Result<Vec<MemoryMetadata>, DomainError> {
        let (space_id, prefix) = (space_id.to_owned(), prefix.to_owned());
        self.read(move |conn| {
            Box::pin(async move {
                let statement = conn.statement(
                    "SELECT path,description,keywords,'' AS content,revision,pinned,updated_at,updated_by FROM memory_entries \
                 WHERE space_id = $1 AND deleted = FALSE AND starts_with(path,$2) \
                 ORDER BY pinned DESC, path LIMIT $3 OFFSET $4"
                );
                let rows = statement.map(params![space_id, prefix, limit,cursor], raw).await?;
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
        mut query: MemoryQuery,
        prefix: &str,
    ) -> Result<Vec<meepo_core::MemorySearchHit>, DomainError> {
        let (space_id, prefix) = (space_id.to_owned(), prefix.to_owned());
        self.read(move |conn| {
            Box::pin(async move {
                let words = query.candidates();
                let sql = format!(
                    "SELECT {COLUMNS} FROM memory_entries
                    WHERE space_id=$1 AND NOT deleted AND starts_with(path,$2)"
                );
                let mut rank = |row: &Row| {
                    query.consider(entry(raw(row)?)?);
                    Ok(())
                };
                if words.iter().any(|w| w.chars().nth(1).is_none()) {
                    conn.statement(&sql)
                        .visit(params![space_id, prefix], &mut rank)
                        .await?;
                } else {
                    // One index condition even for long queries. Every possible hit
                    // contains at least one leading pair. Verify original fields in Rust.
                    let filter = if words.len() == 1 {
                        "@> search_pairs(($3::text[])[1])"
                    } else {
                        "&& ARRAY(SELECT left(lower(term),2) FROM unnest($3::text[]) term)"
                    };
                    let stmt = conn.statement(&format!(
                        "{sql} AND memory_terms(path, description, keywords, content) {filter}"
                    ));
                    stmt.visit(params![space_id, prefix, words], &mut rank)
                        .await?;
                }
                Ok(query.finish())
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
        let limit = self.memory_limit;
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
            if let Some(limit)=limit.filter(|_|active.is_none()) {
                let count: i64 = tx.one(
                    "SELECT COUNT(*) FROM memory_entries WHERE space_id = $1 AND deleted = FALSE",
                    params![&space_id],
                    |row| row.get(0),
                ).await?;
                if count >= i64::from(limit) {
                    return Err(DomainError::Refused {
                        kind: Refusal::Validation,
                        code: "too_many_entries",
                        message: format!("the space has reached its limit of {limit} memory entries"),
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

pub(crate) async fn hydrate(
    store: &PgStore,
    space: String,
    refs: &mut [meepo_protocol::prompt::MemoryReference],
) {
    use meepo_protocol::prompt::MemoryValue;
    use meepo_server_domain::REFERENCE_BYTES;
    let paths = refs.iter().map(|r| r.path.clone()).collect::<Vec<_>>();
    let found = store
        .read(move |db| {
            Box::pin(async move {
                let mut found = std::collections::HashMap::new();
                let stmt = db.statement(
                    "SELECT path, revision, CASE WHEN octet_length(content)<=$3 THEN content END
                 FROM memory_entries WHERE space_id=$1 AND path=ANY($2) AND NOT deleted",
                );
                for row in stmt
                    .rows(params![space, paths, REFERENCE_BYTES as i64])
                    .await?
                {
                    found.insert(
                        row.get::<_, String>(0)?,
                        (uint(row.get(1)?), row.get::<_, Option<String>>(2)?),
                    );
                }
                Ok(found)
            })
        })
        .await;
    let Ok(mut found) = found else {
        return;
    };
    let mut budget = [REFERENCE_BYTES; 2];
    for r in refs {
        if r.value == MemoryValue::Omitted {
            continue;
        }
        let left = &mut budget[usize::from(r.task)];
        r.value = match found.remove(&r.path) {
            None => MemoryValue::Missing,
            Some((revision, Some(content))) if content.len() <= *left => {
                *left -= content.len();
                MemoryValue::Ready { revision, content }
            }
            Some((revision, _)) => MemoryValue::TooLarge { revision },
        };
    }
}
