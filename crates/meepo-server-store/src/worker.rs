//! The worker-facing port: authentication, reconcile, heartbeat, events, tools and dispatch.

use std::collections::{BTreeMap, HashSet};

use crate::db::{Connection, OptionalExtension, params};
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
use serde_json::Value;

use crate::error::StoreError;
use crate::registry::space_model;
use crate::rows::{
    RUN_COLUMNS, append_session_event, fail_run, int, load_run, load_session, load_space,
    project_event, run_from_row, session_event_from_row, set_status, uint,
};
use crate::secret::SecretKey;
use crate::store::PgStore;
use crate::tickets::{
    attempt_completed, attempt_errored, attempt_started, fail_held_run, load_ticket,
};

mod processes;
const HELD: &str = "('dispatched','running')";

/// What the dispatch of a session's run carries: the session's kind, the message that caused the
/// run and its attachments.
async fn turn_brief(
    conn: &Connection,
    run_id: &str,
    session_id: &Option<String>,
) -> Result<TurnBrief, StoreError> {
    let Some(session_id) = session_id else {
        return Ok(TurnBrief {
            session_kind: SessionKind::Main,
            source: DispatchSource::System,
            attachments: vec![],
            merged_source_ids: vec![],
            workspace_epoch: 0,
        });
    };
    let session = load_session(conn, session_id).await?;
    let payload = turn_input(conn, session_id, run_id).await?;
    let source = match message_id_of(&payload) {
        Some(message_id) => DispatchSource::UserMessage {
            message_id: message_id.to_owned(),
        },
        None if conn
            .one(
                "SELECT manual_compact FROM runs WHERE id=$1",
                params![run_id],
                |row| row.get::<_, bool>(0),
            )
            .await? =>
        {
            DispatchSource::Compact
        }
        None => DispatchSource::System,
    };
    let mut attachments: Vec<Attachment> = attachments_of(&payload);
    let mut merged_source_ids = vec![message_id_of(&payload).unwrap_or(run_id).to_owned()];
    // On redispatch the earlier merges still belong to the survivor.
    let merged = conn.statement(
        "SELECT id FROM runs WHERE session_id=$1 AND merged_into_run_id=$2 ORDER BY ordinal",
    );
    for id in merged
        .map(params![session_id, run_id], |row| row.get::<_, String>(0))
        .await?
    {
        let id = &id?;
        let payload = turn_input(conn, session_id, id).await?;
        attachments.extend(attachments_of(&payload));
        merged_source_ids.push(message_id_of(&payload).unwrap_or(id).to_owned());
    }
    let epoch = conn
        .one(
            "SELECT workspace_epoch FROM sessions WHERE id=$1",
            params![session_id],
            |r| r.get::<_, i64>(0).map(|v| v as u64),
        )
        .await?;
    Ok(TurnBrief {
        session_kind: session.kind,
        source,
        attachments,
        merged_source_ids,
        workspace_epoch: epoch,
    })
}

/// The session behind a turn and the sequence number of the turn's own input, or one past
/// everything for a turn that recorded none.
async fn transcript_of(conn: &Connection, run_id: &str) -> Result<(String, u64), StoreError> {
    let run = load_run(conn, run_id).await?;
    let Some(session_id) = run.session_id else {
        return Err(DomainError::Validation(
            "a ticket attempt has no session transcript".to_owned(),
        )
        .into());
    };
    let input: Option<i64> = conn
        .one(
            "SELECT MIN(seq) FROM session_events WHERE session_id = $1 AND run_id = $2",
            params![session_id, run_id],
            |row| row.get(0),
        )
        .await?;
    Ok((session_id, input.map_or(i64::MAX as u64, uint)))
}

/// The newest summary that ends below `input_seq` and is not an excerpt.
async fn latest_compaction(
    conn: &Connection,
    session_id: &str,
    input_seq: u64,
) -> Result<Option<StoredCompaction>, StoreError> {
    Ok(conn
        .one(
            "SELECT covers_through_seq, summary FROM session_compactions \
             WHERE session_id = $1 AND degraded = FALSE AND covers_through_seq < $2 \
             ORDER BY covers_through_seq DESC LIMIT 1",
            params![session_id, int(input_seq)],
            |row| {
                Ok(StoredCompaction {
                    covers_through_seq: uint(row.get(0)?),
                    summary: row.get(1)?,
                })
            },
        )
        .await
        .optional()?)
}

// Only the admitted input can authorize activation. The composed prompt also
// contains imported history and is deliberately never parsed as a command.
async fn skill_command(conn: &Connection, run: &Run) -> Result<Option<String>, StoreError> {
    let Some(sid) = &run.session_id else {
        return Ok(None);
    };
    let payload = turn_input(conn, sid, &run.id).await?;
    Ok(payload
        .get("content")
        .and_then(Value::as_str)
        .and_then(parse_skill))
}
fn parse_skill(text: &str) -> Option<String> {
    let rest = text.trim_start().strip_prefix("/skill")?;
    (rest.is_empty() || rest.starts_with(char::is_whitespace)).then(|| rest.trim().to_owned())
}

/// The recorded input of a turn: its `user_message` payload, or null for a machine turn.
async fn turn_input(
    conn: &Connection,
    session_id: &str,
    run_id: &str,
) -> Result<Value, StoreError> {
    let payload: Option<String> = conn
        .one(
            "SELECT payload FROM session_events WHERE session_id = $1 AND run_id = $2 \
             AND type = 'user_message' ORDER BY seq LIMIT 1",
            params![session_id, run_id],
            |row| row.get(0),
        )
        .await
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

mod inputs;

#[async_trait]
impl WorkerStore for PgStore {
    async fn finalize_dispatch(
        &self,
        dispatch: meepo_protocol::dispatch::RunDispatchParams,
        now: i64,
    ) -> Result<Option<meepo_protocol::dispatch::RunDispatchParams>, DomainError> {
        self.write(move |tx| Box::pin(async move { inputs::finish(tx, dispatch, now).await }))
            .await
    }
    async fn input_pending(
        &self,
        worker: &str,
        request: meepo_protocol::notice::InputPendingParams,
        now: i64,
    ) -> Result<bool, DomainError> {
        let worker = worker.to_owned();
        self.read(move |db| {
            Box::pin(async move { inputs::input_pending(db, &worker, request, now).await })
        })
        .await
    }
    async fn take_input(
        &self,
        worker: &str,
        request: meepo_protocol::notice::TakeInputParams,
        now: i64,
    ) -> Result<Vec<String>, DomainError> {
        let worker = worker.to_owned();
        self.write(move |tx| Box::pin(async move { inputs::take(tx, &worker, request, now).await }))
            .await
    }

    async fn authenticate_worker(
        &self,
        token_hash: &str,
        info: &WorkerInfo,
        now: i64,
    ) -> Result<WorkerGrant, DomainError> {
        let (token_hash, info) = (token_hash.to_owned(), info.clone());
        self.write(move |tx| Box::pin(async move {
            let unauthorized = |why: &str| StoreError::Domain(DomainError::Unauthorized(why.to_owned()));
            let enrollment = tx
                .one(
                    "SELECT id, worker_id, revoked_at, expires_at FROM enrollments WHERE token_hash = $1",
                    params![&token_hash],
                    |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, Option<String>>(1)?,
                            row.get::<_, Option<i64>>(2)?,
                            row.get::<_, Option<i64>>(3)?,
                        ))
                    },
                ).await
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
                        .one(
                            "SELECT 1 FROM enrollments WHERE worker_id = $1",
                            params![&info.worker_id],
                            |_| Ok(()),
                        ).await
                        .optional()?;
                    if taken.is_some() {
                        return Err(unauthorized("worker is bound to another token"));
                    }
                    tx.execute(
                        "UPDATE enrollments SET worker_id = $2 WHERE id = $1",
                        params![id, info.worker_id],
                    ).await?;
                }
            }
            tx.execute("UPDATE enrollments SET last_used_at = $2 WHERE id = $1", params![id, now]).await?;
            tx.execute(
                "INSERT INTO workers (id, hostname, os, arch, tags, max_slots, version, last_seen_at)
                 VALUES ($1, $2, $3, $4, $5::jsonb, $6, $7, $8)
                 ON CONFLICT(id) DO UPDATE SET hostname = $2, os = $3, arch = $4, tags = $5::jsonb,
                 max_slots = $6, version = $7, last_seen_at = $8,idle_confirmed = FALSE,processes='[]'",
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
            ).await?;
            let space_ids = enrollment_space_ids(tx, &id).await?;
            if info.version != meepo_protocol::limits::BUILD_ID {
                return Ok(WorkerGrant { space_ids });
            }
            // The first worker to register for a space becomes its worker.
            for space_id in &space_ids {
                tx.execute(
                    "UPDATE spaces SET bound_worker_id = $2, updated_at = $3 \
                     WHERE id = $1 AND bound_worker_id IS NULL",
                    params![space_id, info.worker_id, now],
                ).await?;
            }
            Ok(WorkerGrant { space_ids })
        }))
        .await
    }

    async fn token_is_valid(
        &self,
        token_hash: &str,
        worker_id: &str,
        now: i64,
    ) -> Result<bool, DomainError> {
        let (token_hash, worker_id) = (token_hash.to_owned(), worker_id.to_owned());
        self.read(move |conn| Box::pin(async move {
            let found = conn
                .one(
                    "SELECT 1 FROM enrollments WHERE token_hash = $1 AND worker_id = $2 AND revoked_at IS NULL AND
            (expires_at IS NULL OR expires_at>$3)",
                    params![token_hash, worker_id,now],
                    |_| Ok(()),
                ).await
                .optional()?;
            Ok(found.is_some())
        }))
        .await
    }

    async fn sync_processes(
        &self,
        worker: &str,
        report: meepo_protocol::process::Report,
        now: i64,
    ) -> Result<meepo_protocol::process::Verdict, DomainError> {
        let worker = worker.to_owned();
        self.write(move |tx| {
            Box::pin(async move { processes::sync(tx, &worker, report, now).await })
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
            Box::pin(async move {
                let mut outcome = Reconciled {
                    leases_ms: BTreeMap::new(),
                    retired_sessions: Vec::new(),
                    remaining_ms: BTreeMap::new(),
                    valid: vec![],
                    invalid: vec![],
                    acked_through: BTreeMap::new(),
                };
                // Retire in-memory pins only for confirmed closes or transfers.
                // A missing row or a never-started dispatch proves no ownership.
                let retired = tx.statement(
                    "SELECT EXISTS(SELECT 1 FROM sessions s WHERE s.id=$1
                   AND (s.closed_at IS NOT NULL OR s.bound_worker_id<>$2)
                   AND EXISTS (SELECT 1 FROM runs WHERE session_id=s.id
                               AND worker_id=$2 AND started_at IS NOT NULL))",
                );
                for id in local_sessions {
                    if retired
                        .one(params![id, worker_id], |r| r.get::<_, bool>(0))
                        .await?
                    {
                        outcome.retired_sessions.push(id);
                    }
                }
                let mut reported = HashSet::new();
                for report in &active {
                    reported.insert(report.run_id.clone());
                    match load_run(tx, &report.run_id).await {
                        Ok(run)
                            if owns(&run, &worker_id, report.dispatch_epoch)
                                && renew_on_reconcile(tx, &run, now).await? =>
                        {
                            if let Some(ms) = remaining(tx, &run.id, now).await? {
                                outcome.remaining_ms.insert(run.id.clone(), ms);
                            }
                            outcome.acked_through.insert(run.id.clone(), run.acked_seq);
                            let expiry = load_run(tx, &run.id).await?.lease_expires_at;
                            outcome.leases_ms.insert(run.id.clone(), uint(expiry - now));
                            outcome.valid.push(run.id);
                        }
                        Ok(_) | Err(StoreError::Domain(DomainError::NotFound(_))) => {
                            outcome.invalid.push(report.run_id.clone());
                        }
                        Err(other) => return Err(other),
                    }
                }
                for run in held_runs(tx, &worker_id).await? {
                    if reported.contains(&run.id) {
                        continue;
                    }
                    // Unreported: a started run is lost; a dispatch the worker never saw is requeued.
                    match run.status {
                        RunStatus::Running => {
                            fail_held_run(tx, &run, "worker_lost", "the worker lost the run", now)
                                .await?
                        }
                        _ => {
                            release_unstarted(tx, &run, now).await?;
                        }
                    }
                }
                for run_id in finished {
                    if let Ok(run) = load_run(tx, &run_id).await
                        && run.worker_id.as_deref() == Some(&worker_id)
                    {
                        outcome.acked_through.insert(run.id, run.acked_seq);
                    }
                }
                Ok(outcome)
            })
        })
        .await
    }

    async fn heartbeat(
        &self,
        worker_id: &str,
        active_slots: u32,
        health: meepo_server_domain::WorkerHealth,
        run_ids: &[String],
        lease_ms: i64,
        now: i64,
    ) -> Result<BTreeMap<String, u64>, DomainError> {
        let recovery = self.recovery_ms;
        let worker_id = worker_id.to_owned();
        let run_ids = run_ids.to_vec();
        self.write(move |tx| Box::pin(async move {
            tx.execute(
                "UPDATE workers SET active_slots = $2, last_seen_at = $3, cleanup_warnings=$4, extension_failures=$5::jsonb,
                    idle_confirmed=($6 AND NOT EXISTS (SELECT 1 FROM runs WHERE worker_id=$1 AND status IN ('dispatched','running'))) WHERE id = $1",
                params![
                    worker_id, active_slots, now, health.cleanup_warnings, serde_json::to_string(&health.failures)?,
                    run_ids.is_empty() && active_slots == 0 && health.active_processes==0,
                ],
            ).await?;
            let mut renewed = BTreeMap::new();
            for run_id in run_ids {
                let expiry = tx.one(
                    &format!(
                        "UPDATE runs SET lease_expires_at = least($3,coalesce(deadline_at,$3)), recover_until=$5, lease_span_ms=$6 WHERE id = $1 AND worker_id = $2 AND lease_expires_at > $4 \
                         AND status IN {HELD} RETURNING lease_expires_at"
                    ),
                    params![run_id, worker_id, now + lease_ms, now, now + lease_ms + recovery, lease_ms],
                    |row| row.get::<_,i64>(0)
                ).await.optional()?;
                if let Some(end) = expiry {
                    renewed.insert(run_id, uint(end - now));
                }
            }
            Ok(renewed)
        }))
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
        self.write(move |tx| Box::pin(async move {
            let run = load_run(tx, &run_id).await?;
            let plan = plan_append(&run, &worker_id, epoch, &events, now)?;
            for sequenced in &events[plan.fresh_from..] {
                let json = serde_json::to_string(&sequenced.event)?;
                tx.execute(
                    "INSERT INTO run_events (run_id, seq, event, created_at) VALUES ($1, $2, $3::json, $4)",
                    params![run_id, int(sequenced.seq), json, now],
                ).await?;
                project_event(tx, &run, &sequenced.event, now).await?;
                match &sequenced.event {
                    CanonicalEvent::RunStarted { .. } => {
                        tx.execute(
                            "UPDATE runs SET deadline_at = $2 + 1000 * timeout_seconds,
                                    lease_expires_at = least(lease_expires_at, $2 + 1000 * timeout_seconds)
                              WHERE id=$1 AND timeout_seconds IS NOT NULL AND deadline_at IS NULL",
                            params![run_id, now],
                        ).await?;
                        if let Some(session_id) = &run.session_id {
                            tx.execute(
                                "UPDATE sessions SET bound_worker_id = COALESCE(bound_worker_id, $2) WHERE id = $1",
                                params![session_id, worker_id],
                            ).await?;
                        }
                        if let Some(ticket_id) = &run.ticket_id {
                            attempt_started(tx, ticket_id, now).await?;
                        }
                    }
                    CanonicalEvent::RunMetric { measurement: m, .. }
                    | CanonicalEvent::Subagent {
                        progress: ChildActivity { measurement: Some(m), .. },
                    } if m.input > 0 || m.output > 0 || m.cache_read > 0 || m.cache_write > 0 => {
                        let input = m.input.saturating_add(m.cache_read).saturating_add(m.cache_write);
                        tx.execute(
                            "UPDATE runs SET input_tokens = COALESCE(input_tokens,0) + $2,
                                    output_tokens = COALESCE(output_tokens,0) + $3 WHERE id=$1",
                            params![run_id, int(input), int(m.output)],
                        ).await?;
                    }
                    CanonicalEvent::RunCompleted { usage, result_summary, silent } => {
                        if *silent {
                            if !crate::schedules::conditional(tx, &run).await? {
                                return Err(DomainError::Validation("Run does not allow silent completion".into()).into())
                            }
                            tx.execute(
                                "UPDATE runs SET silent = TRUE,
                                 delivery=CASE WHEN delivery IS NOT NULL THEN 'silent' END WHERE id=$1",
                                params![&run_id],
                            ).await?;
                        }
                        if let Some(usage) = usage {
                            tx.execute(
                                "UPDATE runs SET input_tokens = $2, output_tokens = $3 WHERE id = $1",
                                params![run_id, int(usage.input_tokens), int(usage.output_tokens)],
                            ).await?;
                        }
                        attempt_completed(tx, &run, result_summary.as_deref(), now).await?;
                    }
                    CanonicalEvent::RunFailed { code: Some(code), .. } if code == "timeout" => {
                        crate::tickets::attempt_timeout(tx, &run, now).await?;
                    }
                    CanonicalEvent::RunFailed { error, .. } => {
                        attempt_errored(tx, &run, error, now).await?;
                    }
                    _ => {}
                }
            }
            if plan.fresh_from < events.len() {
                tx.execute(
                    "UPDATE runs SET status = $2, acked_seq = $3, error_code = $4, updated_at = $5, \
                     started_at = CASE WHEN $6 AND started_at IS NULL THEN $5 ELSE started_at END, \
                     completed_at = CASE WHEN $2 IN ('completed', 'failed', 'merged', 'dropped') \
                                         THEN $5 ELSE completed_at END \
                     WHERE id = $1",
                    params![run_id, plan.status.as_str(), int(plan.acked_through), plan.error_code, now,events[plan.fresh_from..].iter().any(|e|matches!(e.event,CanonicalEvent::RunStarted{..}))],
                ).await?;
            }
            // A replayed start must also return the remaining time without
            // moving the original deadline.
            let started = events.iter().any(|e| matches!(e.event, CanonicalEvent::RunStarted { .. }));
            Ok(meepo_protocol::events::AppendResult {
                lease_ms: if started {
                    let end = load_run(tx, &run_id).await?.lease_expires_at;
                    Some(uint(end.saturating_sub(now).max(0)))
                } else {
                    None
                },
                acked_through: plan.acked_through,
                remaining_ms: if started { remaining(tx, &run_id, now).await? } else { None },
            })
        }))
        .await
    }

    async fn history_target(
        &self,
        worker: &str,
        params: meepo_protocol::tool::HistoryResolveParams,
        now: i64,
    ) -> Result<Option<meepo_protocol::tool::HistoryTarget>, DomainError> {
        let Some(reference) = params.session_ref else {
            self.run_gate(worker, &params.run_id, params.dispatch_epoch, now)
                .await?;
            return Ok(None);
        };
        let worker = worker.to_owned();
        self.read(move |db| {
            Box::pin(async move {
                let tx = db;
                // Project one visible row using exactly the same authority and source
                // checks as session_read. No message text crosses this RPC.
                let request = meepo_protocol::tool::ToolCallParams {
                    binding_id: None,
                    run_id: params.run_id,
                    dispatch_epoch: params.dispatch_epoch,
                    name: "session_read".into(),
                    args: serde_json::json!({"sessionRef": reference, "limit": 1}),
                    idempotency_key: String::new(),
                };
                crate::retrieval::target(tx, &worker, &request, now).await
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
        if params.name == meepo_protocol::tool::REQUESTER {
            return self
                .read(move |db| {
                    Box::pin(async move {
                        let run = load_run(db, &params.run_id).await?;
                        check_owner(&run, &worker, params.dispatch_epoch, clock.now_ms())?;
                        if run.status != RunStatus::Running
                            || crate::retrieval::isolated(db, &run.id).await?
                        {
                            return Err(
                                DomainError::Unauthorized("Requester unavailable".into()).into()
                            );
                        }
                        inputs::requester(db, &run).await?.ok_or_else(|| {
                            DomainError::Unauthorized("Identity changed".into()).into()
                        })
                    })
                })
                .await;
        }
        let (who, call, timer) = (worker.clone(), params.clone(), clock.clone());
        let page = self
            .read(move |db| {
                Box::pin(async move {
                    let tx = db;
                    let page = crate::retrieval::select(tx, &who, &call, timer.now_ms()).await?;

                    Ok(page)
                })
            })
            .await?;
        self.write(move |db| {
            Box::pin(async move {
                crate::retrieval::release(db, &worker, &params, clock.as_ref(), page).await
            })
        })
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
            Box::pin(async move {
                let run = load_run(conn, &run_id).await?;
                check_owner(&run, &worker_id, epoch, now)?;
                if crate::retrieval::isolated(conn, &run_id).await? {
                    return Err(DomainError::Unauthorized("Isolated publication".into()).into());
                }
                if run.status != RunStatus::Running {
                    return Err(DomainError::Fenced(format!("run {run_id} has not started")).into());
                }
                Ok(())
            })
        })
        .await
    }

    async fn list_attachments(
        &self,
        run_id: &str,
        message_id: Option<String>,
        offset: u32,
    ) -> Result<meepo_protocol::dispatch::AttachmentPage, DomainError> {
        use meepo_protocol::dispatch::{AttachmentEntry, AttachmentPage};
        let run_id = run_id.to_owned();
        self.read(move |conn| Box::pin(async move {
            let q = conn.statement(
                "SELECT attachment FROM readable_attachments
              WHERE run_id=$1 AND ($2 IS NULL OR (attachment #>> '{messageId}')=$2)
              GROUP BY reference, attachment ORDER BY max(turn) DESC, min(position) LIMIT 21 OFFSET $3",
            );
            let mut items = Vec::new();
            for row in q.map(params![run_id, message_id, offset], |r| {
                r.get::<_, String>(0)
            }).await? {
                let a: Attachment = serde_json::from_str(&row?)?;
                items.push(AttachmentEntry {
                    id: a.reference(),
                    message_id: a.message_id,
                    kind: a.kind,
                    file_name: a.file_name,
                });
            }
            let next_offset = if items.len() > 20 {
                items.pop();
                offset.checked_add(20)
            } else {
                None
            };
            Ok(AttachmentPage { items, next_offset })
        }))
        .await
    }

    async fn run_attachment(
        &self,
        run_id: &str,
        reference: &str,
    ) -> Result<Option<(String, Attachment)>, DomainError> {
        let (run_id, reference) = (run_id.to_owned(), reference.to_owned());
        self.read(move |conn| Box::pin(async move {
            let row = conn.one(
                "SELECT channel_id,attachment FROM readable_attachments WHERE run_id=$1 AND reference=$2 LIMIT 1",
                params![run_id,reference],|r| Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?))).await.optional()?;
            Ok(row.and_then(|(id,json)|serde_json::from_str(&json).ok().map(|a|(id,a))))
        })).await
    }

    async fn run_context(&self, run_id: &str) -> Result<RunContext, DomainError> {
        let run_id = run_id.to_owned();
        self.read(move |conn| {
            Box::pin(async move {
                let run = load_run(conn, &run_id).await?;
                let author_id = conn
                    .one(
                        "SELECT (event_fields(payload) #>> '{authorOpenId}') FROM session_events \
                     WHERE run_id = $1 AND type = 'user_message' ORDER BY seq LIMIT 1",
                        params![&run_id],
                        |row| row.get::<_, Option<String>>(0),
                    )
                    .await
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
        })
        .await
    }

    async fn prompt_source(&self, run_id: &str) -> Result<PromptSource, DomainError> {
        let run_id = run_id.to_owned();
        let mut source=self.read(move |conn| Box::pin(async move {
            let run = load_run(conn, &run_id).await?;
            let mut space = load_space(conn, &run.space_id).await?;
            let mut window = None;
            let origin = match &run.session_id {
                Some(session_id) => {
                    let session = load_session(conn, session_id).await?;
                    if session.channel_id.is_some() && !session.chat_id.is_empty() {
                        let chat_label = conn.one(
                            "SELECT (event_fields(payload) #>> '{chatLabel}') FROM session_events
                             WHERE session_id=$1 AND type='user_message' AND length((event_fields(payload) #>> '{chatLabel}'))>0
                             ORDER BY seq DESC LIMIT 1",
                            params![session_id], |r| r.get(0),
                        ).await.optional()?;
                        window = Some(meepo_protocol::prompt::ChatWindow {
                            chat_id: session.chat_id,
                            thread_id: (session.kind == meepo_core::SessionKind::Thread)
                                .then_some(session.thread_id),
                            anchor_message_id: session.anchor_message_id.filter(|id| meepo_core::platform_message_id(id)),
                            chat_label,
                        });
                    }
                    let identity = stored_identity(conn, session_id).await?;
                    if let Some(i) = &identity {
                        space.timezone.clone_from(&i.timezone);
                    }
                    PromptOrigin::Session {
                        created_at: session.created_at,
                        identity: identity.filter(|i| !i.base.is_empty()),
                    }
                }
                None => PromptOrigin::Ticket,
            };
            let global_instructions = conn
                .one(
                    "SELECT value FROM settings WHERE key = 'global_instructions'",
                    &[],
                    |row| row.get::<_, String>(0),
                ).await
                .optional()?
                .filter(|text| !text.is_empty());
            // Coalesced event deliveries always share one dependency list.
            let paths = conn.one(
                "SELECT memory_paths FROM schedule_fires WHERE work_id=$1
                 UNION ALL SELECT memory_paths FROM event_deliveries WHERE run_id=$1 LIMIT 1",
                params![run.ticket_id.as_ref().unwrap_or(&run.id)],
                |r| r.get::<_, Vec<String>>(0),
            ).await.optional()?.unwrap_or_default();
            Ok(PromptSource {
                memories: meepo_server_domain::resolve_memories(
                    space.instructions.as_deref().unwrap_or_default(), paths,
                ),
                window,
                conditional: crate::schedules::conditional(conn, &run).await?,
                skill: skill_command(conn, &run).await?,
                space,
                links:crate::windows::links(conn,&run).await?,
                global_instructions,
                origin,
            })
        }))
        .await?;
        // A failed optional resource read must not poison the instruction transaction.
        if !source.memories.is_empty() {
            crate::memory::hydrate(self, source.space.id.clone(), &mut source.memories).await;
        }
        Ok(source)
    }

    async fn freeze_identity(
        &self,
        run_id: &str,
        identity: FrozenIdentity,
    ) -> Result<FrozenIdentity, DomainError> {
        let run_id = run_id.to_owned();
        self.write(move |tx| Box::pin(async move {
            let run = load_run(tx, &run_id).await?;
            let Some(session_id) = run.session_id else {
                return Err(DomainError::Validation(
                    "a ticket attempt has no session identity".to_owned(),
                )
                .into());
            };
            let json = serde_json::json!({"base": identity.base, "timezone": identity.timezone});
            tx.execute(
                "UPDATE sessions SET identity = $2::jsonb WHERE id = $1 AND (identity #>> '{base}') IS NULL",
                params![session_id, json.to_string()],
            ).await?;
            stored_identity(tx, &session_id).await?
                .ok_or_else(|| DomainError::Internal("identity was not stored".to_owned()).into())
        }))
        .await
    }

    async fn session_snapshot(
        &self,
        run_id: &str,
        after_seq: u64,
        limit: u32,
    ) -> Result<TranscriptPage, DomainError> {
        let run_id = run_id.to_owned();
        self.read(move |conn| Box::pin(async move {
            let (session_id, input_seq) = transcript_of(conn, &run_id).await?;
            let summary = if after_seq == 0 {
                latest_compaction(conn, &session_id, input_seq).await?
            } else {
                None
            };
            let after = summary
                .as_ref()
                .map_or(after_seq, |kept| kept.covers_through_seq.max(after_seq));
            // A maintenance Run can overtake input. Rebuilding its journal must
            // not import pending history or prompts still waiting for dispatch.
            let statement = conn.statement(
                "SELECT seq, type, payload, created_at, run_id FROM session_events \
                 WHERE session_id = $1 AND seq > $2 AND seq < $3 \
                   AND (delivered_run_id IS NULL OR delivered_run_id <> $4) \
                   AND (NOT (SELECT manual_compact FROM runs WHERE id=$4) OR ( \
                       (history_only = FALSE OR delivered_run_id IS NOT NULL) AND NOT EXISTS( \
                           SELECT 1 FROM runs r WHERE r.id=coalesce(session_events.run_id,delivered_run_id) AND r.status='queued' \
                       ))) \
                 ORDER BY seq LIMIT $5",
            );
            let rows = statement.map(
                params![
                    session_id,
                    int(after),
                    int(input_seq),
                    run_id,
                    i64::from(limit)
                ],
                session_event_from_row,
            ).await?;
            Ok(TranscriptPage {
                summary,
                events: rows.collect::<crate::db::Result<Vec<_>>>()?,
            })
        }))
        .await
    }

    async fn save_compaction(
        &self,
        run_id: &str,
        compaction: NewCompaction,
        now: i64,
    ) -> Result<(), DomainError> {
        let run_id = run_id.to_owned();
        self.write(move |tx| Box::pin(async move {
            let (session_id, input_seq) = transcript_of(tx, &run_id).await?;
            let latest: Option<i64> = tx.one(
                "SELECT MAX(seq) FROM session_events WHERE session_id = $1",
                params![session_id],
                |row| row.get(0),
            ).await?;
            let carried_from: Option<i64> = tx.one(
                "SELECT MIN(seq) FROM session_events WHERE session_id = $1 AND delivered_run_id = $2",
                params![session_id, run_id],
                |row| row.get(0),
            ).await?;
            let covers = compaction.covers_through_seq;
            let bound = carried_from.map_or(input_seq, |seq| input_seq.min(uint(seq)));
            if covers == 0 || covers >= bound || int(covers) > latest.unwrap_or(0) {
                return Err(DomainError::Validation(
                    "a summary must end inside the history that precedes this turn".to_owned(),
                )
                .into());
            }
            let changed = tx.execute(
                "INSERT INTO session_compactions (session_id,covers_through_seq,summary,degraded,created_at)
                VALUES ($1,$2,$3,$4,$5) ON CONFLICT(session_id,covers_through_seq) DO UPDATE
                SET summary=excluded.summary,degraded=false,created_at=excluded.created_at WHERE NOT excluded.degraded",
                params![
                    session_id,
                    int(covers),
                    compaction.summary,
                    compaction.degraded,
                    now,
                ],
            ).await?;
            if compaction.degraded && changed > 0 {
                let note = serde_json::json!({
                    "content": "历史摘要生成失败，部分早期上下文已截断。原始事件仍可在 Console 查询。",
                    "coversThroughSeq": covers,
                });
                append_session_event(tx, &session_id, "system_note", &note, None, now).await?;
            }
            Ok(())
        }))
        .await
    }

    async fn tool_receipt(&self, run_id: &str, key: &str) -> Result<Option<Value>, DomainError> {
        let (run_id, key) = (run_id.to_owned(), key.to_owned());
        self.read(move |conn| {
            Box::pin(async move {
                let stored: Option<String> = conn
                .one(
                    "SELECT result FROM tool_receipts WHERE run_id = $1 AND idempotency_key = $2",
                    params![run_id, key],
                    |row| row.get(0),
                ).await
                .optional()?;
                Ok(stored.map(|json| serde_json::from_str(&json)).transpose()?)
            })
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
        self.write(move |tx| Box::pin(async move {
            tx.execute(
                "INSERT INTO tool_receipts (run_id, idempotency_key, result) VALUES ($1, $2, $3) ON CONFLICT DO
            NOTHING",
                params![run_id, key, json],
            ).await?;
            let first: String = tx.one(
                "SELECT result FROM tool_receipts WHERE run_id = $1 AND idempotency_key = $2",
                params![run_id, key],
                |row| row.get(0),
            ).await?;
            Ok(serde_json::from_str(&first)?)
        }))
        .await
    }

    async fn claim_runs(
        &self,
        worker_id: &str,
        lease_ms: i64,
        now: i64,
    ) -> Result<Vec<ClaimedRun>, DomainError> {
        let (turn_timeout, ticket_timeout) = self.timeouts;
        let recovery = self.recovery_ms;
        let worker_id = worker_id.to_owned();
        let secrets = self.secrets.clone();
        // A removed installation leaves durable work behind for a future reinstall.
        let installed = serde_json::to_string(&*self.installed_sources.read().await)
            .map_err(|_| DomainError::Internal("Invalid source catalog".into()))?;
        self.write(move |tx| Box::pin(async move {
            let slots: Option<u32> = tx
                .one("SELECT max_slots FROM workers WHERE id = $1 FOR UPDATE", params![&worker_id], |row| row.get(0)).await
                .optional()?;
            let Some(max_slots) = slots else { return Ok(vec![]) };
            let held = held_runs(tx, &worker_id).await?.len() as u32;
            let free = max_slots.saturating_sub(held);
            if free == 0 {
                return Ok(vec![]);
            }
            let worker_tags: Vec<String> = tx.one(
                "SELECT tags FROM workers WHERE id = $1",
                params![&worker_id],
                |row| Ok(serde_json::from_str(&row.get::<_, String>(0)?).unwrap_or_default()),
            ).await?;
            // The oldest queued run of each idle session this worker may take. Main sessions
            // follow the space's worker; thread sessions are pinned to the worker that started
            // them and, until then, go to any worker carrying the space's required tags.
            let statement = tx.statement(
                "SELECT r.id, sp.required_tags, s.kind, \
                        CASE s.kind WHEN 'main' THEN sp.bound_worker_id ELSE s.bound_worker_id END \
                 FROM runs r JOIN sessions s ON s.id = r.session_id JOIN spaces sp ON sp.id = r.space_id \
                 WHERE r.status = 'queued' AND s.closed_at IS NULL AND NOT EXISTS (SELECT FROM event_deliveries ed JOIN event_sources es ON es.id=ed.source_id WHERE ed.run_id=r.id AND (es.mode<>'active' OR NOT ($3::jsonb ? es.id))) \
                   AND r.space_id IN (SELECT e.space_id FROM dispatch_spaces e WHERE e.worker_id = $1 \
                         AND (e.expires_at IS NULL OR e.expires_at > $2)) \
                   AND NOT EXISTS (SELECT 1 FROM runs h WHERE h.session_id = r.session_id AND h.status IN ('dispatched','running')) \
                   AND r.ordinal = (SELECT q.ordinal FROM runs q WHERE q.session_id = r.session_id AND q.status = 'queued' ORDER BY q.manual_compact DESC,q.ordinal LIMIT 1) \
                 ORDER BY r.ordinal FOR UPDATE OF r SKIP LOCKED",
            );
            let candidates = statement
                .map(params![worker_id, now,installed], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, Option<String>>(3)?,
                    ))
                }).await?
                .collect::<crate::db::Result<Vec<_>>>()?;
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
                let run = load_run(tx, &run_id).await?;
                let model = match space_model(tx, &secrets, &run.space_id).await {
                    Ok(Some(model)) => model,
                    Ok(None) => {
                        fail_run(tx, &run, "no_model_configured", "the space has no model", now).await?;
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
                        ).await?;
                        continue;
                    }
                    Err(error) => return Err(error),
                };

                tx.execute(
                    "UPDATE runs SET status = 'dispatched', worker_id = $2, dispatch_epoch = dispatch_epoch + 1, \
                     lease_expires_at = $3, updated_at = $4, card_model=$5 WHERE id = $1",
                    params![run.id, worker_id, now + lease_ms, now,model.model],
                ).await?;
                let (retrieval, private_share) = crate::retrieval::access(tx, &run.id).await?;
                claimed.push(ClaimedRun {
                    retrieval,
                    private_share,
                    timeout_seconds: None,
                    run: load_run(tx, &run.id).await?,
                    model,
                    ticket: None,
                    turn: Some(turn_brief(tx, &run.id, &run.session_id).await?),
                });
            }
            let free = free.saturating_sub(u32::try_from(claimed.len()).unwrap_or(u32::MAX));
            if free > 0 {
                claim_tickets(tx, &secrets, &worker_id, &worker_tags, free, lease_ms, now, &mut claimed).await?;
            }
            for claim in &mut claimed {
                claim.timeout_seconds = if claim.ticket.is_some() {
                    Some(ticket_timeout)
                } else {
                    turn_timeout
                };
                tx.execute(
                    "UPDATE runs SET timeout_seconds=$2, lease_span_ms=$3, recover_until=lease_expires_at+$4 WHERE id=$1",
                    params![claim.run.id, claim.timeout_seconds, lease_ms, recovery],
                ).await?;
            }
            Ok(claimed)
        }))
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
            Box::pin(async move {
                let run = load_run(tx, &run_id).await?;
                let current = run.worker_id.as_deref() == Some(&worker_id)
                    && run.dispatch_epoch == epoch
                    && run.status == RunStatus::Dispatched;
                if !current {
                    return Ok(()); // a stale answer to an older dispatch
                }
                match reason {
                    RejectReason::Draining => {
                        release_unstarted(tx, &run, now).await?;
                    }
                    RejectReason::Unsupported | RejectReason::Invalid => {
                        fail_held_run(
                            tx,
                            &run,
                            "dispatch_rejected",
                            "the worker rejected the dispatch",
                            now,
                        )
                        .await?;
                    }
                }
                Ok(())
            })
        })
        .await
    }

    async fn expire_leases(&self, now: i64) -> Result<Vec<ExpiredRun>, DomainError> {
        self.write(move |tx| Box::pin(async move {
            let sql = format!(
                "SELECT {RUN_COLUMNS} FROM runs WHERE status IN {HELD}
                   AND ((status='dispatched' AND lease_expires_at<=$1) OR coalesce(recover_until,lease_expires_at)<=$1 OR deadline_at<=$1
                       OR NOT EXISTS (SELECT 1 FROM enrollments e WHERE e.worker_id=runs.worker_id
                           AND e.revoked_at IS NULL AND (e.expires_at IS NULL OR e.expires_at>$1)))"
            );
            let statement = tx.statement(&sql);
            let expired = statement
                .map(params![now], run_from_row).await?
                .collect::<crate::db::Result<Vec<_>>>()?;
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
                    ).await?;
                    ExpiredOutcome::Failed
                } else {
                    release_unstarted(tx, &run, now).await?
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
        }))
        .await
    }
}

/// Takes back a dispatch the worker never started. A turn goes back to the queue; a ticket
/// attempt is consumed, so the ticket's own policy decides whether it is tried again.
pub(crate) async fn release_unstarted(
    tx: &Connection,
    run: &Run,
    now: i64,
) -> Result<ExpiredOutcome, StoreError> {
    if run.ticket_id.is_some() {
        fail_held_run(
            tx,
            run,
            "worker_lost",
            "the dispatch never reached a running worker",
            now,
        )
        .await?;
        return Ok(ExpiredOutcome::Failed);
    }
    // A newer request may have arrived while the lost dispatch was in flight.
    let superseded: bool = tx.one(
        "SELECT manual_compact AND EXISTS(
            SELECT 1 FROM runs q WHERE q.session_id=r.session_id AND q.manual_compact AND q.status='queued'
         ) FROM runs r WHERE id=$1",
        params![&run.id],
        |row|row.get(0),
    ).await?;
    if superseded {
        fail_held_run(
            tx,
            run,
            "cancelled",
            "Superseded by a newer compaction request",
            now,
        )
        .await?;
        return Ok(ExpiredOutcome::Failed);
    }
    set_status(tx, &run.id, RunStatus::Queued, None, now).await?;
    Ok(ExpiredOutcome::Requeued)
}

/// Hands pending tickets the worker may take to it as dispatched attempts. A ticket whose space
/// has no usable model stays pending: the problem is the space's, and the ticket keeps its
/// 24 hour window.
#[allow(clippy::too_many_arguments)]
async fn claim_tickets(
    tx: &Connection,
    secrets: &SecretKey,
    worker_id: &str,
    worker_tags: &[String],
    free: u32,
    lease_ms: i64,
    now: i64,
    claimed: &mut Vec<ClaimedRun>,
) -> Result<(), StoreError> {
    let statement = tx.statement(
        "SELECT t.id, t.required_tags, sp.required_tags \
         FROM tickets t JOIN spaces sp ON sp.id = t.space_id \
         WHERE t.status = 'pending' \
           AND t.space_id IN (SELECT e.space_id FROM dispatch_spaces e WHERE e.worker_id = $1 \
                 AND (e.expires_at IS NULL OR e.expires_at > $2)) \
         ORDER BY t.pending_since, t.ordinal FOR UPDATE OF t SKIP LOCKED",
    );
    let candidates = statement
        .map(params![worker_id, now], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })
        .await?
        .collect::<crate::db::Result<Vec<_>>>()?;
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
        // Independent rules can overlap. Serialize successive attempts of one periodic job.
        if tx
            .one(
                "SELECT EXISTS(SELECT 1 FROM schedule_fires mine JOIN schedule_fires other
            ON mine.schedule_id=other.schedule_id JOIN tickets t ON t.id=other.work_id
            WHERE mine.work_id=$1 AND t.status IN ('claimed','running'))",
                params![&ticket_id],
                |r| r.get::<_, bool>(0),
            )
            .await?
        {
            continue;
        }
        let ticket = load_ticket(tx, &ticket_id).await?;
        let model = match space_model(tx, secrets, &ticket.space_id).await {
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
            "UPDATE tickets SET status = $2, attempt = $3, assigned_worker_id = $4, updated_at = $5 \
             WHERE id = $1",
            params![ticket_id, TicketStatus::Claimed.as_str(), attempt, worker_id, now],
        ).await?;
        let run_id = new_id("run");
        tx.execute(
            "INSERT INTO runs (id, space_id, ticket_id, attempt, prompt, status, worker_id,
             dispatch_epoch, lease_expires_at, created_at, updated_at)
             VALUES ($1, $2, $3, $4, $5, 'dispatched', $6, 1, $7, $8, $8)",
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
        )
        .await?;
        crate::retrieval::inherit(tx, &ticket.space_id, &ticket_id, &run_id).await?;
        let (retrieval, private_share) = crate::retrieval::access(tx, &run_id).await?;
        claimed.push(ClaimedRun {
            retrieval,
            private_share,
            timeout_seconds: None,
            run: load_run(tx, &run_id).await?,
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

// Only reconciliation may reclaim an expired lease. Until the next successful
// heartbeat, repeated handshakes cannot push out the original recovery cutoff.
async fn renew_on_reconcile(tx: &Connection, run: &Run, now: i64) -> Result<bool, StoreError> {
    Ok(tx.execute(
        "UPDATE runs SET lease_expires_at=least($2+lease_span_ms,coalesce(deadline_at,$2+lease_span_ms),
             coalesce(recover_until,lease_expires_at))
         WHERE id=$1 AND (deadline_at IS NULL OR deadline_at>$2)
           AND (lease_expires_at>$2 OR (status='running' AND recover_until>$2))
           AND EXISTS (SELECT 1 FROM enrollments e JOIN enrollment_spaces es ON es.enrollment_id=e.id
              WHERE e.worker_id=runs.worker_id AND es.space_id=runs.space_id
                AND e.revoked_at IS NULL AND (e.expires_at IS NULL OR e.expires_at>$2))",
        params![run.id, now],
    ).await? == 1)
}

fn owns(run: &Run, worker_id: &str, epoch: u32) -> bool {
    run.worker_id.as_deref() == Some(worker_id)
        && run.dispatch_epoch == epoch
        && run.status.is_held()
}

pub(crate) async fn held_runs(conn: &Connection, worker_id: &str) -> Result<Vec<Run>, StoreError> {
    let sql = format!("SELECT {RUN_COLUMNS} FROM runs WHERE worker_id = $1 AND status IN {HELD}");
    let statement = conn.statement(&sql);
    let rows = statement.map(params![worker_id], run_from_row).await?;
    Ok(rows.collect::<crate::db::Result<Vec<_>>>()?)
}

/// The identity a session froze, if any.
pub(crate) async fn stored_identity(
    conn: &Connection,
    session_id: &str,
) -> Result<Option<FrozenIdentity>, StoreError> {
    let json: Option<String> = conn
        .one(
            "SELECT identity FROM sessions WHERE id = $1",
            params![session_id],
            |row| row.get(0),
        )
        .await?;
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
async fn enrollment_space_ids(
    conn: &Connection,
    enrollment_id: &str,
) -> Result<Vec<String>, StoreError> {
    let statement = conn.statement(
        "SELECT space_id FROM enrollment_spaces WHERE enrollment_id = $1 ORDER BY ordinal",
    );
    let rows = statement
        .map(params![enrollment_id], |row| row.get(0))
        .await?;
    Ok(rows.collect::<crate::db::Result<Vec<_>>>()?)
}

async fn remaining(
    conn: &crate::db::Connection,
    id: &str,
    now: i64,
) -> Result<Option<u64>, StoreError> {
    Ok(conn
        .one(
            "SELECT CASE WHEN deadline_at IS NOT NULL THEN greatest(0,deadline_at-$2) END FROM runs WHERE id=$1",
            params![id, now],
            |r| r.get::<_, Option<i64>>(0),
        ).await?
        .map(i64::unsigned_abs))
}

#[cfg(test)]
mod commands {
    use super::parse_skill;
    #[test]
    fn only_a_leading_standalone_command_requests_a_skill() {
        assert_eq!(
            parse_skill("  /skill deploy a b ").as_deref(),
            Some("deploy a b")
        );
        assert_eq!(parse_skill("/skill").as_deref(), Some(""));
        for text in [
            "/skills deploy",
            "example\n/skill deploy",
            "> /skill deploy",
            "<quoted_message>\n/skill deploy\n</quoted_message>",
            "/skill-name",
        ] {
            assert_eq!(parse_skill(text), None);
        }
    }
}
