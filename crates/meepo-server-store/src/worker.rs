//! The worker-facing port: authentication, reconcile, heartbeat, events, tools and dispatch.

use std::collections::{BTreeMap, HashSet};

use async_trait::async_trait;
use meepo_core::{DomainError, Run, RunStatus, SessionKind, TicketStatus, new_id};
use meepo_protocol::dispatch::{Attachment, DispatchSource, RejectReason};
use meepo_protocol::events::{CanonicalEvent, ChildActivity, SequencedEvent};
use meepo_protocol::handshake::ReconcileRun;
use meepo_server_domain::{
    ClaimedRun, ExpiredOutcome, ExpiredRun, FrozenIdentity, NewCompaction, PromptOrigin,
    PromptSource, Reconciled, RunContext, StoredCompaction, TicketBrief, TranscriptPage, TurnBrief,
    WorkerGrant, WorkerInfo, WorkerStore, check_owner, plan_append,
};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::Value;

use crate::error::StoreError;
use crate::registry::space_model;
use crate::rows::{
    RUN_COLUMNS, append_session_event, fail_run, int, load_run, load_session, load_space,
    project_event, run_from_row, session_event_from_row, set_status, uint,
};
use crate::secret::SecretKey;
use crate::store::SqliteStore;
use crate::tickets::{
    attempt_completed, attempt_errored, attempt_started, fail_held_run, load_ticket,
};

const HELD: &str = "('dispatched','running')";

/// What the dispatch of a session's run carries: the session's kind, the message that caused the
/// run and its attachments.
fn turn_brief(
    conn: &Connection,
    run_id: &str,
    session_id: &Option<String>,
    target_worker_id: &str,
) -> Result<TurnBrief, StoreError> {
    let Some(session_id) = session_id else {
        return Ok(TurnBrief {
            session_kind: SessionKind::Main,
            source: DispatchSource::System,
            attachments: vec![],
            merged_source_ids: vec![],
            reset_context: false,
        });
    };
    let session = load_session(conn, session_id)?;
    let payload = turn_input(conn, session_id, run_id)?;
    let source = match message_id_of(&payload) {
        Some(message_id) => DispatchSource::UserMessage {
            message_id: message_id.to_owned(),
        },
        None => DispatchSource::System,
    };
    let mut attachments: Vec<Attachment> = attachments_of(&payload);
    let mut merged_source_ids = vec![message_id_of(&payload).unwrap_or(run_id).to_owned()];
    // On redispatch the earlier merges still belong to the survivor.
    let mut merged = conn.prepare(
        "SELECT id FROM runs WHERE session_id=?1 AND merged_into_run_id=?2 ORDER BY rowid",
    )?;
    for id in merged.query_map(params![session_id, run_id], |row| row.get::<_, String>(0))? {
        let id = &id?;
        let payload = turn_input(conn, session_id, id)?;
        attachments.extend(attachments_of(&payload));
        merged_source_ids.push(message_id_of(&payload).unwrap_or(id).to_owned());
    }
    // Only regular turns that started can establish journal affinity. In
    // particular, a publication after a rebind never opened the journal.
    let last_worker: Option<String> = conn
        .query_row(
            "SELECT json_extract(payload, '$.workerId') FROM session_events \
             WHERE session_id = ?1 AND type = 'run_started'
               AND NOT EXISTS (SELECT 1 FROM search_authority a
                               WHERE a.subject=session_events.run_id AND a.mode IN ('share','offer'))
             ORDER BY seq DESC LIMIT 1",
            [session_id],
            |row| row.get(0),
        )
        .optional()?
        .flatten();
    Ok(TurnBrief {
        session_kind: session.kind,
        source,
        attachments,
        merged_source_ids,
        reset_context: last_worker.is_some_and(|last| last != target_worker_id),
    })
}

/// The session behind a turn and the sequence number of the turn's own input, or one past
/// everything for a turn that recorded none.
fn transcript_of(conn: &Connection, run_id: &str) -> Result<(String, u64), StoreError> {
    let run = load_run(conn, run_id)?;
    let Some(session_id) = run.session_id else {
        return Err(DomainError::Validation(
            "a ticket attempt has no session transcript".to_owned(),
        )
        .into());
    };
    let input: Option<i64> = conn.query_row(
        "SELECT MIN(seq) FROM session_events WHERE session_id = ?1 AND run_id = ?2",
        params![session_id, run_id],
        |row| row.get(0),
    )?;
    Ok((session_id, input.map_or(i64::MAX as u64, uint)))
}

/// The newest summary that ends below `input_seq` and is not an excerpt.
fn latest_compaction(
    conn: &Connection,
    session_id: &str,
    input_seq: u64,
) -> Result<Option<StoredCompaction>, StoreError> {
    Ok(conn
        .query_row(
            "SELECT covers_through_seq, summary, instruction_markers FROM session_compactions \
             WHERE session_id = ?1 AND degraded = 0 AND covers_through_seq < ?2 \
             ORDER BY covers_through_seq DESC LIMIT 1",
            params![session_id, int(input_seq)],
            |row| {
                Ok((
                    StoredCompaction {
                        covers_through_seq: uint(row.get(0)?),
                        summary: row.get(1)?,
                        instruction_markers: vec![],
                    },
                    row.get::<_, String>(2)?,
                ))
            },
        )
        .optional()?
        .map(|(mut kept, markers)| {
            // The column is written by this store only, as a JSON array of strings.
            kept.instruction_markers = serde_json::from_str(&markers).unwrap_or_default();
            kept
        }))
}

/// The recorded input of a turn: its `user_message` payload, or null for a machine turn.
fn turn_input(conn: &Connection, session_id: &str, run_id: &str) -> Result<Value, StoreError> {
    let payload: Option<String> = conn
        .query_row(
            "SELECT payload FROM session_events WHERE session_id = ?1 AND run_id = ?2 \
             AND type = 'user_message' ORDER BY seq LIMIT 1",
            params![session_id, run_id],
            |row| row.get(0),
        )
        .optional()?;
    Ok(payload
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or(Value::Null))
}

fn message_id_of(payload: &Value) -> Option<&str> {
    payload.get("externalMessageId").and_then(Value::as_str)
}

fn attachments_of(payload: &Value) -> Vec<Attachment> {
    payload
        .get("attachments")
        .and_then(|attachments| serde_json::from_value(attachments.clone()).ok())
        .unwrap_or_default()
}

/// Fold only the contiguous queue prefix with the survivor's authority.
/// Skipping a different sender would reorder inputs and running them together
/// would let one sender act with another sender's retrieval grant.
fn merge_queued(conn: &Connection, survivor: &Run, now: i64) -> Result<(), StoreError> {
    let Some(session_id) = &survivor.session_id else {
        return Ok(());
    };
    let mut statement = conn.prepare(
        "SELECT id FROM runs WHERE session_id = ?1 AND status = 'queued' AND id <> ?2 \
         ORDER BY rowid",
    )?;
    let ids = statement
        .query_map(params![session_id, survivor.id], |row| {
            row.get::<_, String>(0)
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    drop(statement);
    if ids.is_empty() {
        return Ok(());
    }
    let mut prompts = vec![survivor.prompt.clone()];
    for id in &ids {
        if !crate::retrieval::mergeable(conn, &survivor.id, id)? {
            break;
        }
        let run = load_run(conn, id)?;
        let seq = run.acked_seq + 1;
        let event = CanonicalEvent::RunMerged {
            merged_into_run_id: survivor.id.clone(),
        };
        conn.execute(
            "INSERT INTO run_events (run_id, seq, event, created_at) VALUES (?1, ?2, ?3, ?4)",
            params![run.id, int(seq), serde_json::to_string(&event)?, now],
        )?;
        conn.execute(
            "UPDATE runs SET status = 'merged', merged_into_run_id = ?2, acked_seq = ?3, \
             completed_at = ?4, updated_at = ?4 WHERE id = ?1",
            params![run.id, survivor.id, int(seq), now],
        )?;
        project_event(conn, &run, &event, now)?;
        prompts.push(run.prompt);
    }
    if prompts.len() == 1 {
        return Ok(());
    }
    let merged = prompts
        .iter()
        .enumerate()
        .map(|(index, prompt)| format!("[queued message {}]\n{prompt}", index + 1))
        .collect::<Vec<_>>()
        .join("\n\n");
    conn.execute(
        "UPDATE runs SET prompt = ?2 WHERE id = ?1",
        params![survivor.id, merged],
    )?;
    Ok(())
}

#[async_trait]
impl WorkerStore for SqliteStore {
    async fn authenticate_worker(
        &self,
        token_hash: &str,
        info: &WorkerInfo,
        now: i64,
    ) -> Result<WorkerGrant, DomainError> {
        let (token_hash, info) = (token_hash.to_owned(), info.clone());
        self.write(move |tx| {
            let unauthorized = |why: &str| StoreError::Domain(DomainError::Unauthorized(why.to_owned()));
            let enrollment = tx
                .query_row(
                    "SELECT id, worker_id, revoked_at, expires_at FROM enrollments WHERE token_hash = ?1",
                    [&token_hash],
                    |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, Option<String>>(1)?,
                            row.get::<_, Option<i64>>(2)?,
                            row.get::<_, Option<i64>>(3)?,
                        ))
                    },
                )
                .optional()?;
            let Some((id, bound, revoked_at, expires_at)) = enrollment else {
                return Err(unauthorized("unknown token"));
            };
            if revoked_at.is_some() {
                return Err(unauthorized("token revoked"));
            }
            if expires_at.is_some_and(|at| at <= now) {
                return Err(unauthorized("token expired"));
            }
            match bound {
                Some(bound) if bound != info.worker_id => {
                    return Err(unauthorized("token is bound to another worker"));
                }
                Some(_) => {}
                None => {
                    let taken = tx
                        .query_row(
                            "SELECT 1 FROM enrollments WHERE worker_id = ?1",
                            [&info.worker_id],
                            |_| Ok(()),
                        )
                        .optional()?;
                    if taken.is_some() {
                        return Err(unauthorized("worker is bound to another token"));
                    }
                    tx.execute(
                        "UPDATE enrollments SET worker_id = ?2 WHERE id = ?1",
                        params![id, info.worker_id],
                    )?;
                }
            }
            tx.execute("UPDATE enrollments SET last_used_at = ?2 WHERE id = ?1", params![id, now])?;
            tx.execute(
                "INSERT INTO workers (id, hostname, os, arch, tags, max_slots, version, last_seen_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8) \
                 ON CONFLICT(id) DO UPDATE SET hostname = ?2, os = ?3, arch = ?4, tags = ?5, \
                 max_slots = ?6, version = ?7, last_seen_at = ?8",
                params![
                    info.worker_id,
                    info.hostname,
                    info.os,
                    info.arch,
                    serde_json::to_string(&info.tags)?,
                    info.max_slots,
                    info.version,
                    now
                ],
            )?;
            let space_ids = enrollment_space_ids(tx, &id)?;
            // The first worker to register for a space becomes its worker.
            for space_id in &space_ids {
                tx.execute(
                    "UPDATE spaces SET bound_worker_id = ?2, updated_at = ?3 \
                     WHERE id = ?1 AND bound_worker_id IS NULL",
                    params![space_id, info.worker_id, now],
                )?;
            }
            Ok(WorkerGrant { space_ids })
        })
        .await
    }

    async fn token_is_valid(&self, token_hash: &str, worker_id: &str) -> Result<bool, DomainError> {
        let (token_hash, worker_id) = (token_hash.to_owned(), worker_id.to_owned());
        self.read(move |conn| {
            let found = conn
                .query_row(
                    "SELECT 1 FROM enrollments WHERE token_hash = ?1 AND worker_id = ?2 AND revoked_at IS NULL",
                    params![token_hash, worker_id],
                    |_| Ok(()),
                )
                .optional()?;
            Ok(found.is_some())
        })
        .await
    }

    async fn reconcile(
        &self,
        worker_id: &str,
        active: &[ReconcileRun],
        recently_finished: &[String],
        local_sessions: &[String],
        now: i64,
    ) -> Result<Reconciled, DomainError> {
        let worker_id = worker_id.to_owned();
        let local_sessions = local_sessions.to_vec();
        let (active, finished) = (active.to_vec(), recently_finished.to_vec());
        self.write(move |tx| {
            let mut outcome = Reconciled {
                retired_sessions: Vec::new(),
                remaining_ms: BTreeMap::new(),
                valid: vec![],
                invalid: vec![],
                acked_through: BTreeMap::new(),
            };
            // Only explicit closed/rebound sessions the worker actually ran can be reclaimed.
            // A missing row or a never-started dispatch proves no ownership.
            let mut retired = tx.prepare(
                "SELECT EXISTS(SELECT 1 FROM sessions s WHERE s.id=?1
                   AND (s.closed_at IS NOT NULL OR s.bound_worker_id<>?2)
                   AND EXISTS (SELECT 1 FROM runs WHERE session_id=s.id
                               AND worker_id=?2 AND started_at IS NOT NULL))",
            )?;
            for id in local_sessions {
                if retired.query_row(params![id, worker_id], |r| r.get::<_, bool>(0))? {
                    outcome.retired_sessions.push(id);
                }
            }
            let mut reported = HashSet::new();
            for report in &active {
                reported.insert(report.run_id.clone());
                match load_run(tx, &report.run_id) {
                    Ok(run)
                        if owns(&run, &worker_id, report.dispatch_epoch)
                            && run.lease_expires_at > now =>
                    {
                        if let Some(ms) = remaining(tx, &run.id, now)? {
                            outcome.remaining_ms.insert(run.id.clone(), ms);
                        }
                        outcome.acked_through.insert(run.id.clone(), run.acked_seq);
                        outcome.valid.push(run.id);
                    }
                    Ok(_) | Err(StoreError::Domain(DomainError::NotFound(_))) => {
                        outcome.invalid.push(report.run_id.clone());
                    }
                    Err(other) => return Err(other),
                }
            }
            for run in held_runs(tx, &worker_id)? {
                if reported.contains(&run.id) {
                    continue;
                }
                // Unreported: a started run is lost; a dispatch the worker never saw is requeued.
                match run.status {
                    RunStatus::Running => {
                        fail_held_run(tx, &run, "worker_lost", "the worker lost the run", now)?
                    }
                    _ => {
                        release_unstarted(tx, &run, now)?;
                    }
                }
            }
            for run_id in finished {
                if let Ok(run) = load_run(tx, &run_id)
                    && run.worker_id.as_deref() == Some(&worker_id)
                {
                    outcome.acked_through.insert(run.id, run.acked_seq);
                }
            }
            Ok(outcome)
        })
        .await
    }

    async fn heartbeat(
        &self,
        worker_id: &str,
        active_slots: u32,
        cleanup_warnings: u32,
        run_ids: &[String],
        lease_ms: i64,
        now: i64,
    ) -> Result<(), DomainError> {
        let worker_id = worker_id.to_owned();
        let run_ids = run_ids.to_vec();
        self.write(move |tx| {
            tx.execute(
                "UPDATE workers SET active_slots = ?2, last_seen_at = ?3, cleanup_warnings=?4 WHERE id = ?1",
                params![worker_id, active_slots, now,cleanup_warnings],
            )?;
            for run_id in run_ids {
                tx.execute(
                    &format!(
                        "UPDATE runs SET lease_expires_at = min(?3,coalesce(deadline_at,?3)) WHERE id = ?1 AND worker_id = ?2 AND lease_expires_at > ?4 \
                         AND status IN {HELD}"
                    ),
                    params![run_id, worker_id, now + lease_ms,now],
                )?;
            }
            Ok(())
        })
        .await
    }

    async fn append_events(
        &self,
        worker_id: &str,
        run_id: &str,
        epoch: u32,
        events: Vec<SequencedEvent>,
        now: i64,
    ) -> Result<meepo_protocol::events::AppendResult, DomainError> {
        let (worker_id, run_id) = (worker_id.to_owned(), run_id.to_owned());
        self.write(move |tx| {
            let run = load_run(tx, &run_id)?;
            let plan = plan_append(&run, &worker_id, epoch, &events, now)?;
            for sequenced in &events[plan.fresh_from..] {
                let json = serde_json::to_string(&sequenced.event)?;
                tx.execute(
                    "INSERT INTO run_events (run_id, seq, event, created_at) VALUES (?1, ?2, ?3, ?4)",
                    params![run_id, int(sequenced.seq), json, now],
                )?;
                project_event(tx, &run, &sequenced.event, now)?;
                match &sequenced.event {
                    CanonicalEvent::RunStarted { .. } => {
                        tx.execute(
                            "UPDATE runs SET deadline_at = ?2 + 1000 * timeout_seconds,
                                    lease_expires_at = min(lease_expires_at, ?2 + 1000 * timeout_seconds)
                              WHERE id=?1 AND timeout_seconds IS NOT NULL AND deadline_at IS NULL",
                            params![run_id, now],
                        )?;
                        if let Some(session_id) = &run.session_id {
                            tx.execute(
                                "UPDATE sessions SET bound_worker_id = COALESCE(bound_worker_id, ?2) WHERE id = ?1",
                                params![session_id, worker_id],
                            )?;
                        }
                        if let Some(ticket_id) = &run.ticket_id {
                            attempt_started(tx, ticket_id, now)?;
                        }
                    }
                    CanonicalEvent::RunMetric { measurement: m, .. }
                    | CanonicalEvent::Subagent {
                        progress: ChildActivity { measurement: Some(m), .. },
                    } if m.input > 0 || m.output > 0 || m.cache_read > 0 || m.cache_write > 0 => {
                        let input = m.input.saturating_add(m.cache_read).saturating_add(m.cache_write);
                        tx.execute(
                            "UPDATE runs SET input_tokens = COALESCE(input_tokens,0) + ?2,
                                    output_tokens = COALESCE(output_tokens,0) + ?3 WHERE id=?1",
                            params![run_id, int(input), int(m.output)],
                        )?;
                    }
                    CanonicalEvent::RunCompleted { usage, result_summary } => {
                        if let Some(usage) = usage {
                            tx.execute(
                                "UPDATE runs SET input_tokens = ?2, output_tokens = ?3 WHERE id = ?1",
                                params![run_id, int(usage.input_tokens), int(usage.output_tokens)],
                            )?;
                        }
                        attempt_completed(tx, &run, result_summary.as_deref(), now)?;
                    }
                    CanonicalEvent::RunFailed { code: Some(code), .. } if code == "timeout" => {
                        crate::tickets::attempt_timeout(tx, &run, now)?;
                    }
                    CanonicalEvent::RunFailed { error, .. } => {
                        attempt_errored(tx, &run, error, now)?;
                    }
                    _ => {}
                }
            }
            if plan.fresh_from < events.len() {
                tx.execute(
                    "UPDATE runs SET status = ?2, acked_seq = ?3, error_code = ?4, updated_at = ?5, \
                     started_at = CASE WHEN ?2 = 'running' AND started_at IS NULL THEN ?5 ELSE started_at END, \
                     completed_at = CASE WHEN ?2 IN ('completed', 'failed', 'merged', 'dropped') \
                                         THEN ?5 ELSE completed_at END \
                     WHERE id = ?1",
                    params![run_id, plan.status.as_str(), int(plan.acked_through), plan.error_code, now],
                )?;
            }
            // A replayed start must also return the remaining time without
            // moving the original deadline.
            let started = events.iter().any(|e| matches!(e.event, CanonicalEvent::RunStarted { .. }));
            Ok(meepo_protocol::events::AppendResult {
                acked_through: plan.acked_through,
                remaining_ms: if started { remaining(tx, &run_id, now)? } else { None },
            })
        })
        .await
    }

    async fn session_lookup(
        &self,
        worker: &str,
        params: meepo_protocol::tool::ToolCallParams,
        clock: std::sync::Arc<dyn meepo_core::Clock>,
    ) -> Result<Value, DomainError> {
        let worker = worker.to_owned();
        let (who, call, timer) = (worker.clone(), params.clone(), clock.clone());
        let page = self
            .read(move |db| {
                let tx = db.unchecked_transaction()?;
                let page = crate::retrieval::select(&tx, &who, &call, timer.now_ms())?;
                tx.commit()?;
                Ok(page)
            })
            .await?;
        self.write(move |db| crate::retrieval::release(db, &worker, &params, clock.as_ref(), page))
            .await
    }

    async fn run_gate(
        &self,
        worker_id: &str,
        run_id: &str,
        epoch: u32,
        now: i64,
    ) -> Result<(), DomainError> {
        let (worker_id, run_id) = (worker_id.to_owned(), run_id.to_owned());
        self.read(move |conn| {
            let run = load_run(conn, &run_id)?;
            check_owner(&run, &worker_id, epoch, now)?;
            if crate::retrieval::isolated(conn, &run_id)? {
                return Err(DomainError::Unauthorized("Isolated publication".into()).into());
            }
            if run.status != RunStatus::Running {
                return Err(DomainError::Fenced(format!("run {run_id} has not started")).into());
            }
            Ok(())
        })
        .await
    }

    async fn run_attachment_channel(
        &self,
        run_id: &str,
        message_id: &str,
        file_key: &str,
        kind: meepo_protocol::dispatch::MediaKind,
    ) -> Result<Option<String>, DomainError> {
        let (run_id, message_id, file_key) = (
            run_id.to_owned(),
            message_id.to_owned(),
            file_key.to_owned(),
        );
        self.read(move |conn| {
            Ok(conn
                .query_row(
                    "SELECT s.channel_id FROM runs r \
                     JOIN sessions s ON s.id = r.session_id \
                     JOIN session_events e ON e.session_id = s.id, json_each(e.payload, '$.attachments') i \
                     WHERE r.id = ?1 AND e.type = 'user_message' \
                       AND (e.run_id = ?1 OR e.run_id IN (SELECT id FROM runs \
                         WHERE session_id = (SELECT session_id FROM runs WHERE id = ?1) AND merged_into_run_id = ?1)) \
                       AND json_extract(i.value, '$.messageId') = ?2 \
                       AND json_extract(i.value, '$.fileKey') = ?3 \
                       AND json_extract(i.value, '$.kind') = ?4 LIMIT 1",
                    params![run_id, message_id, file_key, kind.as_str()],
                    |row| row.get::<_, Option<String>>(0),
                )
                .optional()?
                .flatten())
        })
        .await
    }

    async fn run_context(&self, run_id: &str) -> Result<RunContext, DomainError> {
        let run_id = run_id.to_owned();
        self.read(move |conn| {
            let run = load_run(conn, &run_id)?;
            let author_id = conn
                .query_row(
                    "SELECT json_extract(payload, '$.authorOpenId') FROM session_events \
                     WHERE run_id = ?1 AND type = 'user_message' ORDER BY seq LIMIT 1",
                    [&run_id],
                    |row| row.get::<_, Option<String>>(0),
                )
                .optional()?
                .flatten();
            Ok(RunContext {
                run_id,
                space_id: run.space_id,
                session_id: run.session_id,
                ticket_id: run.ticket_id,
                author_id,
                call_key: String::new(),
            })
        })
        .await
    }

    async fn prompt_source(&self, run_id: &str) -> Result<PromptSource, DomainError> {
        let run_id = run_id.to_owned();
        self.read(move |conn| {
            let run = load_run(conn, &run_id)?;
            let space = load_space(conn, &run.space_id)?;
            let origin = match &run.session_id {
                Some(session_id) => {
                    let session = load_session(conn, session_id)?;
                    PromptOrigin::Session {
                        created_at: session.created_at,
                        channel_id: session.channel_id,
                        kind: session.kind,
                        identity: stored_identity(conn, &session.id)?,
                    }
                }
                None => PromptOrigin::Ticket,
            };
            let global_instructions = conn
                .query_row(
                    "SELECT value FROM settings WHERE key = 'global_instructions'",
                    [],
                    |row| row.get::<_, String>(0),
                )
                .optional()?
                .filter(|text| !text.is_empty());
            Ok(PromptSource {
                space,
                global_instructions,
                origin,
            })
        })
        .await
    }

    async fn freeze_identity(
        &self,
        run_id: &str,
        identity: FrozenIdentity,
    ) -> Result<FrozenIdentity, DomainError> {
        let run_id = run_id.to_owned();
        self.write(move |tx| {
            let run = load_run(tx, &run_id)?;
            let Some(session_id) = run.session_id else {
                return Err(DomainError::Validation(
                    "a ticket attempt has no session identity".to_owned(),
                )
                .into());
            };
            let json = serde_json::json!({"base": identity.base, "timezone": identity.timezone});
            tx.execute(
                "UPDATE sessions SET identity = ?2 WHERE id = ?1 AND identity IS NULL",
                params![session_id, json.to_string()],
            )?;
            stored_identity(tx, &session_id)?
                .ok_or_else(|| DomainError::Internal("identity was not stored".to_owned()).into())
        })
        .await
    }

    async fn session_snapshot(
        &self,
        run_id: &str,
        after_seq: u64,
        limit: u32,
    ) -> Result<TranscriptPage, DomainError> {
        let run_id = run_id.to_owned();
        self.read(move |conn| {
            let (session_id, input_seq) = transcript_of(conn, &run_id)?;
            let summary = if after_seq == 0 {
                latest_compaction(conn, &session_id, input_seq)?
            } else {
                None
            };
            let after = summary
                .as_ref()
                .map_or(after_seq, |kept| kept.covers_through_seq.max(after_seq));
            // `delivered_run_id` marks the imported entries the dispatch already carried in the
            // prompt.
            let mut statement = conn.prepare(
                "SELECT seq, type, payload, created_at, run_id FROM session_events \
                 WHERE session_id = ?1 AND seq > ?2 AND seq < ?3 \
                   AND (delivered_run_id IS NULL OR delivered_run_id <> ?4) \
                 ORDER BY seq LIMIT ?5",
            )?;
            let rows = statement.query_map(
                params![
                    session_id,
                    int(after),
                    int(input_seq),
                    run_id,
                    i64::from(limit)
                ],
                session_event_from_row,
            )?;
            Ok(TranscriptPage {
                summary,
                events: rows.collect::<rusqlite::Result<Vec<_>>>()?,
            })
        })
        .await
    }

    async fn save_compaction(
        &self,
        run_id: &str,
        compaction: NewCompaction,
        now: i64,
    ) -> Result<(), DomainError> {
        let run_id = run_id.to_owned();
        self.write(move |tx| {
            let (session_id, input_seq) = transcript_of(tx, &run_id)?;
            let latest: Option<i64> = tx.query_row(
                "SELECT MAX(seq) FROM session_events WHERE session_id = ?1",
                params![session_id],
                |row| row.get(0),
            )?;
            let carried_from: Option<i64> = tx.query_row(
                "SELECT MIN(seq) FROM session_events WHERE session_id = ?1 AND delivered_run_id = ?2",
                params![session_id, run_id],
                |row| row.get(0),
            )?;
            let covers = compaction.covers_through_seq;
            let bound = carried_from.map_or(input_seq, |seq| input_seq.min(uint(seq)));
            if covers == 0 || covers >= bound || int(covers) > latest.unwrap_or(0) {
                return Err(DomainError::Validation(
                    "a summary must end inside the history that precedes this turn".to_owned(),
                )
                .into());
            }
            let (verb, kept) = if compaction.degraded {
                ("INSERT OR IGNORE", 1)
            } else {
                ("INSERT OR REPLACE", 0)
            };
            let changed = tx.execute(
                &format!(
                    "{verb} INTO session_compactions \
                     (session_id, covers_through_seq, summary, degraded, created_at, \
                      instruction_markers) VALUES (?1, ?2, ?3, ?4, ?5, ?6)"
                ),
                params![
                    session_id,
                    int(covers),
                    compaction.summary,
                    kept,
                    now,
                    serde_json::to_string(&compaction.instruction_markers)?
                ],
            )?;
            if compaction.degraded && changed > 0 {
                let note = serde_json::json!({
                    "content": "历史摘要生成失败，部分早期上下文已截断。原始事件仍可在 Console 查询。",
                    "coversThroughSeq": covers,
                });
                append_session_event(tx, &session_id, "system_note", &note, None, now)?;
            }
            Ok(())
        })
        .await
    }

    async fn save_prompt_snapshot(
        &self,
        run_id: &str,
        snapshot: &Value,
    ) -> Result<(), DomainError> {
        let (run_id, json) = (
            run_id.to_owned(),
            serde_json::to_string(snapshot).map_err(|e| DomainError::Internal(e.to_string()))?,
        );
        self.write(move |tx| {
            let run = load_run(tx, &run_id)?;
            match run.session_id {
                Some(session_id) => tx.execute(
                    "UPDATE sessions SET prompt_snapshot = ?2 WHERE id = ?1",
                    params![session_id, json],
                )?,
                None => tx.execute(
                    "UPDATE runs SET prompt_snapshot = ?2 WHERE id = ?1",
                    params![run_id, json],
                )?,
            };
            Ok(())
        })
        .await
    }

    async fn tool_receipt(&self, run_id: &str, key: &str) -> Result<Option<Value>, DomainError> {
        let (run_id, key) = (run_id.to_owned(), key.to_owned());
        self.read(move |conn| {
            let stored: Option<String> = conn
                .query_row(
                    "SELECT result FROM tool_receipts WHERE run_id = ?1 AND idempotency_key = ?2",
                    params![run_id, key],
                    |row| row.get(0),
                )
                .optional()?;
            Ok(stored.map(|json| serde_json::from_str(&json)).transpose()?)
        })
        .await
    }

    async fn save_tool_receipt(
        &self,
        run_id: &str,
        key: &str,
        result: &Value,
    ) -> Result<Value, DomainError> {
        let (run_id, key, json) = (
            run_id.to_owned(),
            key.to_owned(),
            serde_json::to_string(result).map_err(|e| DomainError::Internal(e.to_string()))?,
        );
        self.write(move |tx| {
            tx.execute(
                "INSERT OR IGNORE INTO tool_receipts (run_id, idempotency_key, result) VALUES (?1, ?2, ?3)",
                params![run_id, key, json],
            )?;
            let first: String = tx.query_row(
                "SELECT result FROM tool_receipts WHERE run_id = ?1 AND idempotency_key = ?2",
                params![run_id, key],
                |row| row.get(0),
            )?;
            Ok(serde_json::from_str(&first)?)
        })
        .await
    }

    async fn claim_runs(
        &self,
        worker_id: &str,
        lease_ms: i64,
        now: i64,
    ) -> Result<Vec<ClaimedRun>, DomainError> {
        let (turn_timeout, ticket_timeout) = self.timeouts;
        let worker_id = worker_id.to_owned();
        let secrets = self.secrets.clone();
        self.write(move |tx| {
            let slots: Option<u32> = tx
                .query_row("SELECT max_slots FROM workers WHERE id = ?1", [&worker_id], |row| row.get(0))
                .optional()?;
            let Some(max_slots) = slots else { return Ok(vec![]) };
            let held = held_runs(tx, &worker_id)?.len() as u32;
            let free = max_slots.saturating_sub(held);
            if free == 0 {
                return Ok(vec![]);
            }
            let worker_tags: Vec<String> = tx.query_row(
                "SELECT tags FROM workers WHERE id = ?1",
                [&worker_id],
                |row| Ok(serde_json::from_str(&row.get::<_, String>(0)?).unwrap_or_default()),
            )?;
            // The oldest queued run of each idle session this worker may take. Main sessions
            // follow the space's worker; thread sessions are pinned to the worker that started
            // them and, until then, go to any worker carrying the space's required tags.
            let mut statement = tx.prepare(
                "SELECT r.id, sp.required_tags, s.kind, \
                        CASE s.kind WHEN 'main' THEN sp.bound_worker_id ELSE s.bound_worker_id END \
                 FROM runs r JOIN sessions s ON s.id = r.session_id JOIN spaces sp ON sp.id = r.space_id \
                 WHERE r.status = 'queued' AND s.closed_at IS NULL \
                   AND r.space_id IN (SELECT es.space_id FROM enrollment_spaces es \
                       JOIN enrollments e ON e.id = es.enrollment_id \
                       WHERE e.worker_id = ?1 AND e.revoked_at IS NULL \
                         AND (e.expires_at IS NULL OR e.expires_at > ?2)) \
                   AND NOT EXISTS (SELECT 1 FROM runs h WHERE h.session_id = r.session_id AND h.status IN ('dispatched','running')) \
                   AND r.rowid = (SELECT MIN(q.rowid) FROM runs q WHERE q.session_id = r.session_id AND q.status = 'queued') \
                 ORDER BY r.rowid",
            )?;
            let candidates = statement
                .query_map(params![worker_id, now], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, Option<String>>(3)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            drop(statement);
            let ids: Vec<String> = candidates
                .into_iter()
                .filter(|(_, required, kind, bound)| match bound {
                    Some(bound) => *bound == worker_id,
                    None if kind == "main" => true,
                    None => {
                        let required: Vec<String> =
                            serde_json::from_str(required).unwrap_or_default();
                        required.iter().all(|tag| worker_tags.contains(tag))
                    }
                })
                .map(|(id, ..)| id)
                .take(free as usize)
                .collect();

            let mut claimed = Vec::new();
            for run_id in ids {
                let run = load_run(tx, &run_id)?;
                let model = match space_model(tx, &secrets, &run.space_id) {
                    Ok(Some(model)) => model,
                    Ok(None) => {
                        fail_run(tx, &run, "no_model_configured", "the space has no model", now)?;
                        continue;
                    }
                    // One unreadable key must not stall the runs of other spaces.
                    Err(StoreError::Secret(error)) => {
                        tracing::error!(space = %run.space_id, %error, "a provider key cannot be read");
                        fail_run(
                            tx,
                            &run,
                            "credentials_unreadable",
                            "the model credentials cannot be decrypted with the server key",
                            now,
                        )?;
                        continue;
                    }
                    Err(error) => return Err(error),
                };
                merge_queued(tx, &run, now)?;
                tx.execute(
                    "UPDATE runs SET status = 'dispatched', worker_id = ?2, dispatch_epoch = dispatch_epoch + 1, \
                     lease_expires_at = ?3, updated_at = ?4 WHERE id = ?1",
                    params![run.id, worker_id, now + lease_ms, now],
                )?;
                let (retrieval, private_share) = crate::retrieval::access(tx, &run.id)?;
                claimed.push(ClaimedRun {
                    retrieval,
                    private_share,
                    timeout_seconds: None,
                    run: load_run(tx, &run.id)?,
                    model,
                    ticket: None,
                    turn: Some(turn_brief(tx, &run.id, &run.session_id, &worker_id)?),
                });
            }
            let free = free.saturating_sub(u32::try_from(claimed.len()).unwrap_or(u32::MAX));
            if free > 0 {
                claim_tickets(tx, &secrets, &worker_id, &worker_tags, free, lease_ms, now, &mut claimed)?;
            }
            for claim in &mut claimed {
                claim.timeout_seconds = if claim.ticket.is_some() {
                    Some(ticket_timeout)
                } else {
                    turn_timeout
                };
                tx.execute(
                    "UPDATE runs SET timeout_seconds=?2 WHERE id=?1",
                    params![claim.run.id, claim.timeout_seconds],
                )?;
            }
            Ok(claimed)
        })
        .await
    }

    async fn release_rejected(
        &self,
        worker_id: &str,
        run_id: &str,
        epoch: u32,
        reason: RejectReason,
        now: i64,
    ) -> Result<(), DomainError> {
        let (worker_id, run_id) = (worker_id.to_owned(), run_id.to_owned());
        self.write(move |tx| {
            let run = load_run(tx, &run_id)?;
            let current = run.worker_id.as_deref() == Some(&worker_id)
                && run.dispatch_epoch == epoch
                && run.status == RunStatus::Dispatched;
            if !current {
                return Ok(()); // a stale answer to an older dispatch
            }
            match reason {
                RejectReason::Draining => {
                    release_unstarted(tx, &run, now)?;
                }
                RejectReason::Unsupported | RejectReason::Invalid => {
                    fail_held_run(
                        tx,
                        &run,
                        "dispatch_rejected",
                        "the worker rejected the dispatch",
                        now,
                    )?;
                }
            }
            Ok(())
        })
        .await
    }

    async fn expire_leases(&self, now: i64) -> Result<Vec<ExpiredRun>, DomainError> {
        self.write(move |tx| {
            let sql = format!(
                "SELECT {RUN_COLUMNS} FROM runs WHERE status IN {HELD} AND lease_expires_at <= ?1"
            );
            let mut statement = tx.prepare(&sql)?;
            let expired = statement
                .query_map([now], run_from_row)?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            drop(statement);
            let mut ended = Vec::new();
            for run in expired {
                let outcome = if run.status == RunStatus::Running {
                    fail_held_run(
                        tx,
                        &run,
                        "lease_lost",
                        "the worker stopped renewing the lease",
                        now,
                    )?;
                    ExpiredOutcome::Failed
                } else {
                    release_unstarted(tx, &run, now)?
                };
                if let Some(worker_id) = run.worker_id {
                    ended.push(ExpiredRun {
                        run_id: run.id,
                        worker_id,
                        outcome,
                    });
                }
            }
            Ok(ended)
        })
        .await
    }
}

/// Takes back a dispatch the worker never started. A turn goes back to the queue; a ticket
/// attempt is consumed, so the ticket's own policy decides whether it is tried again.
fn release_unstarted(tx: &Connection, run: &Run, now: i64) -> Result<ExpiredOutcome, StoreError> {
    if run.ticket_id.is_some() {
        fail_held_run(
            tx,
            run,
            "worker_lost",
            "the dispatch never reached a running worker",
            now,
        )?;
        return Ok(ExpiredOutcome::Failed);
    }
    set_status(tx, &run.id, RunStatus::Queued, None, now)?;
    Ok(ExpiredOutcome::Requeued)
}

/// Hands pending tickets the worker may take to it as dispatched attempts. A ticket whose space
/// has no usable model stays pending: the problem is the space's, and the ticket keeps its
/// 24 hour window.
#[allow(clippy::too_many_arguments)]
fn claim_tickets(
    tx: &Connection,
    secrets: &SecretKey,
    worker_id: &str,
    worker_tags: &[String],
    free: u32,
    lease_ms: i64,
    now: i64,
    claimed: &mut Vec<ClaimedRun>,
) -> Result<(), StoreError> {
    let mut statement = tx.prepare(
        "SELECT t.id, t.required_tags, sp.required_tags \
         FROM tickets t JOIN spaces sp ON sp.id = t.space_id \
         WHERE t.status = 'pending' \
           AND t.space_id IN (SELECT es.space_id FROM enrollment_spaces es \
               JOIN enrollments e ON e.id = es.enrollment_id \
               WHERE e.worker_id = ?1 AND e.revoked_at IS NULL \
                 AND (e.expires_at IS NULL OR e.expires_at > ?2)) \
         ORDER BY t.pending_since, t.rowid",
    )?;
    let candidates = statement
        .query_map(params![worker_id, now], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    drop(statement);
    let mut taken = 0;
    for (ticket_id, ticket_tags, space_tags) in candidates {
        if taken == free {
            break;
        }
        let required = [ticket_tags, space_tags]
            .iter()
            .flat_map(|json| serde_json::from_str::<Vec<String>>(json).unwrap_or_default())
            .collect::<Vec<_>>();
        if !required.iter().all(|tag| worker_tags.contains(tag)) {
            continue;
        }
        let ticket = load_ticket(tx, &ticket_id)?;
        let model = match space_model(tx, secrets, &ticket.space_id) {
            Ok(Some(model)) => model,
            Ok(None) => continue,
            Err(StoreError::Secret(error)) => {
                tracing::error!(space = %ticket.space_id, %error, "a provider key cannot be read");
                continue;
            }
            Err(error) => return Err(error),
        };
        let attempt = ticket.attempt + 1;
        tx.execute(
            "UPDATE tickets SET status = ?2, attempt = ?3, assigned_worker_id = ?4, updated_at = ?5 \
             WHERE id = ?1",
            params![ticket_id, TicketStatus::Claimed.as_str(), attempt, worker_id, now],
        )?;
        let run_id = new_id("run");
        tx.execute(
            "INSERT INTO runs (id, space_id, ticket_id, attempt, prompt, status, worker_id, \
             dispatch_epoch, lease_expires_at, created_at, updated_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, 'dispatched', ?6, 1, ?7, ?8, ?8)",
            params![
                run_id,
                ticket.space_id,
                ticket_id,
                attempt,
                ticket.objective,
                worker_id,
                now + lease_ms,
                now
            ],
        )?;
        crate::retrieval::inherit(tx, &ticket.space_id, &ticket_id, &run_id)?;
        let (retrieval, private_share) = crate::retrieval::access(tx, &run_id)?;
        claimed.push(ClaimedRun {
            retrieval,
            private_share,
            timeout_seconds: None,
            run: load_run(tx, &run_id)?,
            model,
            ticket: Some(TicketBrief {
                ticket_id,
                objective: ticket.objective,
                context_summary: ticket.context_summary,
            }),
            turn: None,
        });
        taken += 1;
    }
    Ok(())
}

fn owns(run: &Run, worker_id: &str, epoch: u32) -> bool {
    run.worker_id.as_deref() == Some(worker_id)
        && run.dispatch_epoch == epoch
        && run.status.is_held()
}

fn held_runs(conn: &Connection, worker_id: &str) -> Result<Vec<Run>, StoreError> {
    let sql = format!("SELECT {RUN_COLUMNS} FROM runs WHERE worker_id = ?1 AND status IN {HELD}");
    let mut statement = conn.prepare(&sql)?;
    let rows = statement.query_map([worker_id], run_from_row)?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

/// The identity a session froze, if any.
fn stored_identity(
    conn: &Connection,
    session_id: &str,
) -> Result<Option<FrozenIdentity>, StoreError> {
    let json: Option<String> = conn.query_row(
        "SELECT identity FROM sessions WHERE id = ?1",
        [session_id],
        |row| row.get(0),
    )?;
    let Some(json) = json else {
        return Ok(None);
    };
    let stored: Value = serde_json::from_str(&json)?;
    let field = |name: &str| stored[name].as_str().unwrap_or_default().to_owned();
    Ok(Some(FrozenIdentity {
        base: field("base"),
        timezone: field("timezone"),
    }))
}

/// The spaces an enrollment covers, in the order they were added.
fn enrollment_space_ids(conn: &Connection, enrollment_id: &str) -> Result<Vec<String>, StoreError> {
    let mut statement = conn.prepare(
        "SELECT space_id FROM enrollment_spaces WHERE enrollment_id = ?1 ORDER BY rowid",
    )?;
    let rows = statement.query_map([enrollment_id], |row| row.get(0))?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

fn remaining(conn: &rusqlite::Connection, id: &str, now: i64) -> Result<Option<u64>, StoreError> {
    Ok(conn
        .query_row(
            "SELECT max(0,deadline_at-?2) FROM runs WHERE id=?1",
            params![id, now],
            |r| r.get::<_, Option<i64>>(0),
        )?
        .map(i64::unsigned_abs))
}
