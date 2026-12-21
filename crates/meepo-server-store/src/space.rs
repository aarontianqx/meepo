//! Spaces: creation, settings, rebinding, deletion and usage.

use async_trait::async_trait;
use meepo_core::{DomainError, RunStatus, Space, new_id};
use meepo_server_domain::{
    Fallout, Interrupted, NewSpace, SessionRef, SpaceStore, SpaceUpdate, SpaceUsage,
    normalize_new_space, normalize_space_update,
};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::json;

use crate::error::StoreError;
use crate::rows::{
    SPACE_COLUMNS, append_session_event, fail_run, load_run, load_space, space_from_row, uint,
};
use crate::store::SqliteStore;

const MIGRATION_NOTE: &str =
    "会话已随空间迁移到另一台 Worker：之前在原 Worker 本地目录里的文件不再可用，对话内容保持不变。";

#[async_trait]
impl SpaceStore for SqliteStore {
    async fn create_space(
        &self,
        owner: &str,
        input: NewSpace,
        now: i64,
    ) -> Result<Space, DomainError> {
        let input = normalize_new_space(input)?;
        let owner = owner.to_owned();
        self.write(move |tx| {
            let mut space = Space::new(new_id("sp"), input.name, now);
            // An empty text means "unset"; the columns hold NULL for that.
            space.description = input.description.filter(|v| !v.trim().is_empty());
            space.instructions = input
                .instructions
                .map(|v| v.trim().to_owned())
                .filter(|v| !v.is_empty());
            space.repo_url = input.repo_url.unwrap_or_default();
            if let Some(branch) = input.default_branch {
                space.default_branch = branch;
            }
            if let Some(timezone) = input.timezone {
                space.timezone = timezone;
            }
            if let Some(preset) = input.prompt_preset {
                space.prompt_preset = preset;
            }
            space.required_tags = input.required_tags.unwrap_or_default();
            tx.execute(
                "INSERT INTO spaces (id, name, description, instructions, timezone, prompt_preset, \
                 repo_url, default_branch, required_tags, created_at, updated_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?10)",
                params![
                    space.id,
                    space.name,
                    space.description,
                    space.instructions,
                    space.timezone,
                    space.prompt_preset.as_str(),
                    space.repo_url,
                    space.default_branch,
                    serde_json::to_string(&space.required_tags)?,
                    now
                ],
            )?;
            tx.execute(
                "INSERT INTO space_members (space_id, user_id, role, created_at) \
                 VALUES (?1, ?2, 'owner', ?3)",
                params![space.id, owner, now],
            )?;
            Ok(space)
        })
        .await
    }

    async fn list_spaces(&self, user_id: &str) -> Result<Vec<Space>, DomainError> {
        let user_id = user_id.to_owned();
        self.read(move |conn| {
            let mut statement = conn.prepare(&format!(
                "SELECT {SPACE_COLUMNS} FROM spaces WHERE id IN \
                 (SELECT space_id FROM space_members WHERE user_id = ?1 AND role IN ('owner','operator')) ORDER BY created_at, id"
            ))?;
            let rows = statement.query_map([user_id], space_from_row)?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })
        .await
    }

    async fn get_space(&self, space_id: &str) -> Result<Space, DomainError> {
        let space_id = space_id.to_owned();
        self.read(move |conn| load_space(conn, &space_id)).await
    }

    async fn update_space(
        &self,
        space_id: &str,
        update: SpaceUpdate,
        now: i64,
    ) -> Result<Space, DomainError> {
        let update = normalize_space_update(update)?;
        let space_id = space_id.to_owned();
        self.write(move |tx| {
            let mut space = load_space(tx, &space_id)?;
            // An empty text clears a setting; the columns hold NULL for "unset".
            let text = |value: String| Some(value).filter(|v| !v.is_empty());
            if let Some(name) = update.name {
                space.name = name;
            }
            if let Some(description) = update.description {
                space.description = text(description);
            }
            if let Some(instructions) = update.instructions {
                space.instructions = text(instructions);
            }
            if let Some(timezone) = update.timezone {
                space.timezone = timezone;
            }
            if let Some(preset) = update.prompt_preset {
                space.prompt_preset = preset;
            }
            if let Some(repo_url) = update.repo_url {
                space.repo_url = repo_url;
            }
            if let Some(branch) = update.default_branch {
                space.default_branch = branch;
            }
            if let Some(tags) = update.required_tags {
                space.required_tags = tags;
            }
            tx.execute(
                "UPDATE spaces SET name = ?2, description = ?3, instructions = ?4, timezone = ?5, \
                 prompt_preset = ?6, repo_url = ?7, default_branch = ?8, required_tags = ?9, \
                 updated_at = ?10 WHERE id = ?1",
                params![
                    space.id,
                    space.name,
                    space.description,
                    space.instructions,
                    space.timezone,
                    space.prompt_preset.as_str(),
                    space.repo_url,
                    space.default_branch,
                    serde_json::to_string(&space.required_tags)?,
                    now
                ],
            )?;
            space.updated_at = now;
            Ok(space)
        })
        .await
    }

    async fn delete_space(&self, space_id: &str) -> Result<Fallout, DomainError> {
        let space_id = space_id.to_owned();
        self.write(move |tx| {
            load_space(tx, &space_id)?;
            let fallout = Fallout {
                interrupted: held_runs_of_space(tx, &space_id)?,
                closed_sessions: open_sessions(tx, "space_id = ?1", &space_id)?,
            };
            for sql in [
                "DELETE FROM run_events WHERE run_id IN (SELECT id FROM runs WHERE space_id = ?1)",
                "DELETE FROM tool_receipts WHERE run_id IN (SELECT id FROM runs WHERE space_id = ?1)",
                "DELETE FROM runs WHERE space_id = ?1",
                "DELETE FROM ticket_receipts WHERE ticket_id IN \
                 (SELECT id FROM tickets WHERE space_id = ?1)",
                "DELETE FROM webhook_requests WHERE space_id = ?1",
                "DELETE FROM webhook_tokens WHERE space_id = ?1",
                "DELETE FROM tickets WHERE space_id = ?1",
                "DELETE FROM schedule_fires WHERE schedule_id IN \
                 (SELECT id FROM schedules WHERE space_id = ?1)",
                "DELETE FROM schedules WHERE space_id = ?1",
                "DELETE FROM session_compactions WHERE session_id IN \
                 (SELECT id FROM sessions WHERE space_id = ?1)",
                "DELETE FROM session_events WHERE session_id IN \
                 (SELECT id FROM sessions WHERE space_id = ?1)",
                "DELETE FROM sessions WHERE space_id = ?1",
                "DELETE FROM enrollment_spaces WHERE space_id = ?1",
                "DELETE FROM channels WHERE space_id = ?1",
                "DELETE FROM memory_entries WHERE space_id = ?1",
                "DELETE FROM space_members WHERE space_id = ?1",
                "DELETE FROM spaces WHERE id = ?1",
            ] {
                tx.execute(sql, [&space_id])?;
            }
            Ok(fallout)
        })
        .await
    }

    async fn switch_binding(
        &self,
        space_id: &str,
        worker_id: &str,
        now: i64,
    ) -> Result<(Space, Fallout), DomainError> {
        let (space_id, worker_id) = (space_id.to_owned(), worker_id.to_owned());
        self.write(move |tx| {
            let space = load_space(tx, &space_id)?;
            let enrolled = tx
                .query_row(
                    "SELECT 1 FROM enrollments e JOIN enrollment_spaces s ON s.enrollment_id = e.id \
                     WHERE e.worker_id = ?1 AND s.space_id = ?2 AND e.revoked_at IS NULL \
                     AND (e.expires_at IS NULL OR e.expires_at > ?3)",
                    params![worker_id, space_id, now],
                    |_| Ok(()),
                )
                .optional()?;
            if enrolled.is_none() {
                return Err(DomainError::Validation(format!(
                    "worker {worker_id} is not enrolled for space {space_id}"
                ))
                .into());
            }
            let mut fallout = Fallout::default();
            if space.bound_worker_id.as_deref() != Some(&worker_id) {
                tx.execute(
                    "UPDATE spaces SET bound_worker_id = ?2, updated_at = ?3 WHERE id = ?1",
                    params![space_id, worker_id, now],
                )?;
                // Main sessions move with the space; what the old worker was doing for them
                // cannot continue.
                for held in held_runs_of_space(tx, &space_id)? {
                    let run = load_run(tx, &held.run_id)?;
                    // Tickets belong to no session and move to no worker.
                    let Some(session_id) = &run.session_id else {
                        continue;
                    };
                    let main: bool = tx.query_row(
                        "SELECT kind = 'main' FROM sessions WHERE id = ?1",
                        [session_id],
                        |row| row.get(0),
                    )?;
                    if main && held.worker_id != worker_id {
                        fail_run(
                            tx,
                            &run,
                            "interrupted",
                            "the space moved to another worker",
                            now,
                        )?;
                        fallout.interrupted.push(held);
                    }
                }
                // Only the binding changes. The transcript stays here and
                // rebuilds the context on the new worker.
                for session in open_sessions(tx, "space_id = ?1 AND kind = 'main'", &space_id)? {
                    if session.worker_id.as_ref().is_some_and(|old| *old != worker_id) {
                        append_session_event(
                            tx,
                            &session.session_id,
                            "system_note",
                            &json!({ "content": MIGRATION_NOTE }),
                            None,
                            now,
                        )?;
                        fallout.closed_sessions.push(session);
                    }
                }
                tx.execute(
                    "UPDATE sessions SET workspace_epoch = workspace_epoch + 1, bound_worker_id = ?2 \
                     WHERE space_id = ?1 AND kind = 'main' AND closed_at IS NULL",
                    params![space_id, worker_id],
                )?;
            }
            Ok((load_space(tx, &space_id)?, fallout))
        })
        .await
    }

    async fn space_usage(&self, space_id: &str) -> Result<SpaceUsage, DomainError> {
        let space_id = space_id.to_owned();
        self.read(move |conn| {
            load_space(conn, &space_id)?;
            let (runs, reported, input, output): (i64, i64, i64, i64) = conn.query_row(
                "SELECT COUNT(*), COUNT(input_tokens), COALESCE(SUM(input_tokens), 0), \
                 COALESCE(SUM(output_tokens), 0) FROM runs WHERE space_id = ?1",
                [&space_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )?;
            Ok(SpaceUsage {
                run_count: uint(runs),
                reported_run_count: uint(reported),
                input_tokens: uint(input),
                output_tokens: uint(output),
                cost_usd: 0.0,
                cost_reported_run_count: 0,
            })
        })
        .await
    }
}

/// The runs of a space some worker currently holds.
pub(crate) fn held_runs_of_space(
    conn: &Connection,
    space_id: &str,
) -> Result<Vec<Interrupted>, StoreError> {
    let held = format!(
        "SELECT id, worker_id FROM runs WHERE space_id = ?1 AND worker_id IS NOT NULL \
         AND status IN ('{}', '{}')",
        RunStatus::Dispatched.as_str(),
        RunStatus::Running.as_str()
    );
    let mut statement = conn.prepare(&held)?;
    let rows = statement.query_map([space_id], |row| {
        Ok(Interrupted {
            run_id: row.get(0)?,
            worker_id: row.get(1)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

/// The sessions matching `condition` (bound to `?1`) that are not closed yet.
pub(crate) fn open_sessions(
    conn: &Connection,
    condition: &str,
    arg: &str,
) -> Result<Vec<SessionRef>, StoreError> {
    let sql =
        format!("SELECT id, bound_worker_id FROM sessions WHERE {condition} AND closed_at IS NULL");
    let mut statement = conn.prepare(&sql)?;
    let rows = statement.query_map([arg], |row| {
        Ok(SessionRef {
            session_id: row.get(0)?,
            worker_id: row.get(1)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}
