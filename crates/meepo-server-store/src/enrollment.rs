//! Enrollment tokens and the worker directory.

use crate::db::{Connection, OptionalExtension, Row, params};
use async_trait::async_trait;
use meepo_core::{DomainError, EnrollmentRecord, WorkerNode, WorkerStatus, new_id};
use meepo_server_domain::{EnrollmentStore, IssueEnrollment};

use crate::error::StoreError;
use crate::rows::load_space;
use crate::store::PgStore;

const ENROLLMENT_COLUMNS: &str =
    "id, issued_by_user_id, label, worker_id, expires_at, revoked_at, created_at, last_used_at";

async fn load_enrollment(conn: &Connection, id: &str) -> Result<EnrollmentRecord, StoreError> {
    let mut record = conn
        .one(
            &format!("SELECT {ENROLLMENT_COLUMNS} FROM enrollments WHERE id = $1"),
            params![id],
            enrollment_from_row,
        )
        .await
        .optional()?
        .ok_or_else(|| DomainError::NotFound(format!("enrollment {id}")))?;
    record.space_ids = enrollment_spaces(conn, id).await?;
    Ok(record)
}

fn enrollment_from_row(row: &Row) -> crate::db::Result<EnrollmentRecord> {
    Ok(EnrollmentRecord {
        id: row.get(0)?,
        space_ids: Vec::new(),
        issued_by_user_id: row.get(1)?,
        label: row.get(2)?,
        worker_id: row.get(3)?,
        expires_at: row.get(4)?,
        revoked_at: row.get(5)?,
        created_at: row.get(6)?,
        last_used_at: row.get(7)?,
    })
}

/// The spaces an enrollment covers, in the order they were added.
async fn enrollment_spaces(conn: &Connection, id: &str) -> Result<Vec<String>, StoreError> {
    let statement = conn.statement(
        "SELECT space_id FROM enrollment_spaces WHERE enrollment_id = $1 ORDER BY ordinal",
    );
    let rows = statement.map(params![id], |row| row.get(0)).await?;
    Ok(rows.collect::<crate::db::Result<Vec<_>>>()?)
}

pub(crate) async fn is_manager(
    conn: &Connection,
    space_id: &str,
    user_id: &str,
) -> Result<bool, StoreError> {
    Ok(conn
        .one(
            "SELECT 1 FROM space_members WHERE space_id = $1 AND user_id = $2 AND role IN ('owner','operator')",
            params![space_id, user_id],
            |_| Ok(()),
        )
        .await
        .optional()?
        .is_some())
}

async fn is_owner(conn: &Connection, space_id: &str, user_id: &str) -> Result<bool, StoreError> {
    Ok(conn
        .one(
            "SELECT 1 FROM space_members WHERE space_id = $1 AND user_id = $2 AND role='owner'",
            params![space_id, user_id],
            |_| Ok(()),
        )
        .await
        .optional()?
        .is_some())
}

async fn load_records(
    conn: &Connection,
    sql: &str,
    arg: &str,
) -> Result<Vec<EnrollmentRecord>, StoreError> {
    let statement = conn.statement(sql);
    let mut records = statement
        .map(params![arg], enrollment_from_row)
        .await?
        .collect::<crate::db::Result<Vec<_>>>()?;
    for record in &mut records {
        record.space_ids = enrollment_spaces(conn, &record.id).await?;
    }
    Ok(records)
}

#[async_trait]
impl EnrollmentStore for PgStore {
    async fn issue_enrollment(
        &self,
        input: IssueEnrollment,
        token_hash: &str,
        now: i64,
    ) -> Result<EnrollmentRecord, DomainError> {
        if input.space_ids.is_empty() {
            return Err(DomainError::Validation(
                "an enrollment needs a space".to_owned(),
            ));
        }
        if input.expires_at.is_some_and(|at| at <= now) {
            return Err(DomainError::Validation(
                "expiresAt must be in the future".to_owned(),
            ));
        }
        let token_hash = token_hash.to_owned();
        self.write(move |tx| {
            Box::pin(async move {
                for space_id in &input.space_ids {
                    load_space(tx, space_id).await?;
                    if !is_owner(tx, space_id, &input.issued_by).await? {
                        return Err(DomainError::Unauthorized(format!(
                            "ownership required for space {space_id}"
                        ))
                        .into());
                    }
                }
                let id = new_id("enr");
                tx.execute(
                    "INSERT INTO enrollments (id, token_hash, issued_by_user_id, label, expires_at,
                 created_at) VALUES ($1, $2, $3, $4, $5, $6)",
                    params![
                        id,
                        token_hash,
                        input.issued_by,
                        input.label,
                        input.expires_at,
                        now
                    ],
                )
                .await?;
                for space_id in &input.space_ids {
                    tx.execute(
                        "INSERT INTO enrollment_spaces (enrollment_id, space_id)
                     VALUES ($1, $2) ON CONFLICT DO NOTHING",
                        params![id, space_id],
                    )
                    .await?;
                }
                load_enrollment(tx, &id).await
            })
        })
        .await
    }

    async fn list_enrollments(&self, space_id: &str) -> Result<Vec<EnrollmentRecord>, DomainError> {
        let space_id = space_id.to_owned();
        self.read(move |conn| {
            Box::pin(async move {
                load_space(conn, &space_id).await?;
                load_records(
                    conn,
                    &format!(
                        "SELECT {ENROLLMENT_COLUMNS} FROM enrollments WHERE id IN \
                     (SELECT enrollment_id FROM enrollment_spaces WHERE space_id = $1) \
                     ORDER BY created_at, id"
                    ),
                    &space_id,
                )
                .await
            })
        })
        .await
    }

    async fn list_enrollments_issued_by(
        &self,
        user_id: &str,
    ) -> Result<Vec<EnrollmentRecord>, DomainError> {
        let user_id = user_id.to_owned();
        self.read(move |conn| Box::pin(async move {
            // Only tokens whose every space the issuer still belongs to: a token reaching a space
            // they left is not theirs to see.
            load_records(
                conn,
                &format!(
                    "SELECT {ENROLLMENT_COLUMNS} FROM enrollments e WHERE issued_by_user_id = $1 \
                     AND NOT EXISTS (SELECT 1 FROM enrollment_spaces s WHERE s.enrollment_id = e.id \
                       AND s.space_id NOT IN (SELECT space_id FROM space_members WHERE user_id = $1 AND role='owner')) \
                     ORDER BY created_at, id"
                ),
                &user_id,
            ).await
        }))
        .await
    }

    async fn add_enrollment_space(
        &self,
        enrollment_id: &str,
        space_id: &str,
        user_id: &str,
        now: i64,
    ) -> Result<EnrollmentRecord, DomainError> {
        let (enrollment_id, space_id, user_id) = (
            enrollment_id.to_owned(),
            space_id.to_owned(),
            user_id.to_owned(),
        );
        self.write(move |tx| {
            Box::pin(async move {
                let record = load_enrollment(tx, &enrollment_id).await?;
                if record.issued_by_user_id != user_id {
                    return Err(DomainError::Unauthorized("not the issuer".to_owned()).into());
                }
                if record.revoked_at.is_some() || record.expires_at.is_some_and(|at| at <= now) {
                    return Err(DomainError::Validation(
                        "the enrollment is no longer live".to_owned(),
                    )
                    .into());
                }
                load_space(tx, &space_id).await?;
                if !is_owner(tx, &space_id, &user_id).await? {
                    return Err(DomainError::Unauthorized(format!(
                        "ownership required for space {space_id}"
                    ))
                    .into());
                }
                if record.space_ids.contains(&space_id) {
                    return Ok(record);
                }
                tx.execute(
                    "INSERT INTO enrollment_spaces (enrollment_id, space_id) VALUES ($1, $2)",
                    params![enrollment_id, space_id],
                )
                .await?;
                // A worker already enrolled becomes the new space's worker unless it has one.
                if let Some(worker_id) = &record.worker_id {
                    tx.execute(
                        "UPDATE spaces SET bound_worker_id = $2, updated_at = $3 \
                     WHERE id = $1 AND bound_worker_id IS NULL",
                        params![space_id, worker_id, now],
                    )
                    .await?;
                }
                load_enrollment(tx, &enrollment_id).await
            })
        })
        .await
    }

    async fn revoke_enrollment(
        &self,
        enrollment_id: &str,
        user_id: &str,
        now: i64,
    ) -> Result<meepo_server_domain::Fallout, DomainError> {
        let (enrollment_id, user_id) = (enrollment_id.to_owned(), user_id.to_owned());
        self.write(move |tx| {
            Box::pin(async move {
                let record = load_enrollment(tx, &enrollment_id).await?;
                let mut belongs = false;
                for space_id in &record.space_ids {
                    belongs |= is_owner(tx, space_id, &user_id).await?;
                }
                if !belongs {
                    return Err(DomainError::Unauthorized(
                        "ownership required for a covered space".to_owned(),
                    )
                    .into());
                }
                tx.execute(
                    "UPDATE enrollments SET revoked_at = COALESCE(revoked_at, $2) WHERE id = $1",
                    params![enrollment_id, now],
                )
                .await?;
                let mut fallout = meepo_server_domain::Fallout::default();
                if let Some(id) = record.worker_id {
                    for run in crate::worker::held_runs(tx, &id).await? {
                        if run.status == meepo_core::RunStatus::Running {
                            crate::tickets::fail_held_run(
                                tx,
                                &run,
                                "lease_lost",
                                "enrollment revoked",
                                now,
                            )
                            .await?;
                        } else {
                            crate::worker::release_unstarted(tx, &run, now).await?;
                        }
                        fallout.interrupted.push(meepo_server_domain::Interrupted {
                            run_id: run.id,
                            worker_id: id.clone(),
                        });
                    }
                }
                Ok(fallout)
            })
        })
        .await
    }

    async fn maintain_worker(
        &self,
        id: &str,
        viewer: meepo_server_domain::WorkerViewer,
        change: meepo_server_domain::MaintenanceChange,
        now: i64,
    ) -> Result<meepo_server_domain::Fallout, DomainError> {
        let id = id.to_owned();
        self.write(move |tx| {
            Box::pin(async move { crate::maintenance::apply(tx, &id, &viewer, change, now).await })
        })
        .await
    }

    async fn list_workers(
        &self,
        space_id: Option<&str>,
        now: i64,
        offline_after_ms: i64,
        viewer: meepo_server_domain::WorkerViewer,
    ) -> Result<Vec<WorkerNode>, DomainError> {
        let space_id = space_id.map(str::to_owned);
        self.read(move |conn| Box::pin(async move {
            let statement = conn.statement(
                "SELECT id, hostname, tags, max_slots, active_slots, last_seen_at, version,cleanup_warnings,extension_failures \
                 FROM workers ORDER BY hostname, id",
            );
            let rows = statement
                .map(&[], |row| node_from_row(row, now, offline_after_ms)).await?
                .collect::<crate::db::Result<Vec<_>>>()?;
            let mut nodes = Vec::new();
            for mut node in rows {
                if !crate::maintenance::project(conn, &mut node, &viewer, now).await? {
                    continue;
                }
                if space_id.as_ref().is_none_or(|s| node.space_ids.contains(s)) {
                    nodes.push(node);
                }
            }
            Ok(nodes)
        }))
        .await
    }

    async fn get_worker(
        &self,
        worker_id: &str,
        now: i64,
        offline_after_ms: i64,
        viewer: meepo_server_domain::WorkerViewer,
    ) -> Result<WorkerNode, DomainError> {
        let worker_id = worker_id.to_owned();
        self.read(move |conn| Box::pin(async move {
            let mut node = conn
                .one(
                    "SELECT id, hostname, tags, max_slots, active_slots, last_seen_at, version,cleanup_warnings,extension_failures \
                     FROM workers WHERE id = $1",
                    params![&worker_id],
                    |row| node_from_row(row, now, offline_after_ms),
                ).await
                .optional()?
                .ok_or_else(|| DomainError::NotFound(format!("worker {worker_id}")))?;
            if !crate::maintenance::project(conn, &mut node, &viewer, now).await? {
                return Err(DomainError::Unauthorized("worker outside your spaces".into()).into());
            }
            Ok(node)
        }))
        .await
    }
}

fn node_from_row(row: &Row, now: i64, offline_after_ms: i64) -> crate::db::Result<WorkerNode> {
    let tags: String = row.get(2)?;
    let (max_slots, active_slots): (u32, u32) = (row.get(3)?, row.get(4)?);
    let last_seen: i64 = row.get(5)?;
    let status = if now - last_seen > offline_after_ms {
        WorkerStatus::Offline
    } else if active_slots >= max_slots {
        WorkerStatus::Busy
    } else {
        WorkerStatus::Online
    };
    Ok(WorkerNode {
        id: row.get(0)?,
        space_ids: Vec::new(),
        hostname: row.get(1)?,
        tags: serde_json::from_str(&tags).unwrap_or_default(),
        max_slots,
        active_slots,
        status,
        last_heartbeat_at: last_seen,
        version: row.get(6)?,
        server_version: meepo_protocol::limits::BUILD_ID.into(),
        maintenance: Default::default(),
        cleanup_warnings: row.get(7)?,
        extension_failures: serde_json::from_str(&row.get::<_, String>(8)?).unwrap_or_default(),
    })
}

/// The spaces a worker's live enrollment covers.
pub(crate) async fn worker_spaces(
    conn: &Connection,
    worker_id: &str,
    now: i64,
) -> Result<Vec<String>, StoreError> {
    let statement = conn.statement(
        "SELECT s.space_id FROM enrollments e JOIN enrollment_spaces s ON s.enrollment_id = e.id \
         WHERE e.worker_id = $1 AND e.revoked_at IS NULL AND (e.expires_at IS NULL OR e.expires_at > $2) \
         ORDER BY s.ordinal",
    );
    let rows = statement
        .map(params![worker_id, now], |row| row.get(0))
        .await?;
    Ok(rows.collect::<crate::db::Result<Vec<_>>>()?)
}
