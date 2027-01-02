//! The worker channel's operations, independent of the socket they arrive on.

use std::sync::Arc;

use meepo_core::{Clock, DomainError};
use meepo_protocol::dispatch::{RejectReason, RunDispatchParams};
use meepo_protocol::events::{AppendParams, AppendResult};
use meepo_protocol::handshake::{
    ConnectionLimits, HeartbeatParams, HelloParams, HelloResult, ReconcileParams, ReconcileResult,
};
use meepo_protocol::limits::{
    BUILD_ID, EVENTS_BATCH_BYTES, EVENTS_BATCH_MAX, FRAME_BYTES, LEASE_HEARTBEATS,
    MAX_UNACKED_BYTES, MAX_UNACKED_EVENTS, SNAPSHOT_PAGE_DEFAULT, SNAPSHOT_PAGE_MAX, SUMMARY_BYTES,
};
use meepo_protocol::prompt::{PrepareParams, PrepareResult};
use meepo_protocol::snapshot::{
    Compaction, CompactionParams, SnapshotEntry, SnapshotParams, SnapshotResult,
};
use meepo_protocol::tool::{ToolAvailability, ToolCallParams, ToolCallResult, ToolEffect};

use crate::dispatch::build_dispatch;
use crate::ports::{
    ExpiredRun, FrozenIdentity, NewCompaction, PromptOrigin, WorkerInfo, WorkerStore,
};
use crate::prompt::{Window, render_base};
use crate::server_tools::ServerTools;

/// The payload bytes after which a snapshot page ends, so it fits one frame with room to spare.
const SNAPSHOT_PAGE_BYTES: usize = 512 * 1024;

/// Everything a worker may ask of the server, once its connection is authenticated.
pub struct WorkerApi {
    store: Arc<dyn WorkerStore>,
    clock: Arc<dyn Clock>,
    pub events: Option<Arc<dyn crate::events::Events>>,
    pub extensions: Option<Arc<dyn crate::extensions::ExtensionHost>>,
    tools: ServerTools,
    heartbeat_sec: u32,
}

impl WorkerApi {
    pub fn new(
        store: Arc<dyn WorkerStore>,
        clock: Arc<dyn Clock>,
        tools: ServerTools,
        heartbeat_sec: u32,
    ) -> WorkerApi {
        WorkerApi {
            extensions: None,
            events: None,
            store,
            clock,
            tools,
            heartbeat_sec,
        }
    }

    fn lease_ms(&self) -> i64 {
        i64::from(self.heartbeat_sec) * i64::from(LEASE_HEARTBEATS) * 1000
    }

    /// Checks the build and authenticates the worker's token.
    pub async fn hello(
        &self,
        token_hash: &str,
        params: HelloParams,
    ) -> Result<HelloResult, DomainError> {
        if params.version.is_empty()
            || params.version.len() > 96
            || !params
                .version
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b".-_+".contains(&b))
        {
            return Err(DomainError::Validation("invalid worker build".into()));
        }
        let info = WorkerInfo {
            worker_id: params.worker_id,
            hostname: params.hostname,
            os: format!("{:?}", params.os).to_lowercase(),
            arch: params.arch,
            tags: params.tags,
            max_slots: params.capacity.max_slots,
            version: params.version,
        };
        let grant = self
            .store
            .authenticate_worker(token_hash, &info, self.clock.now_ms())
            .await?;
        if info.version != BUILD_ID {
            return Err(DomainError::Validation(format!(
                "server build {BUILD_ID} differs from worker {}, deploy matching builds",
                info.version
            )));
        }
        Ok(HelloResult {
            version: BUILD_ID.into(),
            space_ids: grant.space_ids,
            heartbeat_sec: self.heartbeat_sec,
            limits: ConnectionLimits {
                frame_bytes: FRAME_BYTES as u32,
                events_batch_max: EVENTS_BATCH_MAX as u32,
                events_batch_bytes: EVENTS_BATCH_BYTES as u32,
                max_unacked_events: MAX_UNACKED_EVENTS as u32,
                max_unacked_bytes: MAX_UNACKED_BYTES as u32,
            },
        })
    }

    /// Whether the connection's token is still valid; checked before every request.
    pub async fn token_is_valid(
        &self,
        token_hash: &str,
        worker_id: &str,
    ) -> Result<bool, DomainError> {
        self.store
            .token_is_valid(token_hash, worker_id, self.clock.now_ms())
            .await
    }

    pub async fn sync_processes(
        &self,
        worker: &str,
        report: meepo_protocol::process::Report,
    ) -> Result<meepo_protocol::process::Verdict, DomainError> {
        if report.processes.len() > 768
            || report.notify.len() > 768
            || report.processes.iter().any(|p| {
                p.description.chars().count() > 120
                    || p.status.live() != p.ended_at.is_none()
                    || p.description.chars().any(char::is_control)
                    || !p.process_id.starts_with("proc_")
                    || p.process_id.len() > 64
                    || !p
                        .process_id
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
            })
        {
            return Err(DomainError::Validation("Invalid process snapshot".into()));
        }
        self.store
            .sync_processes(worker, report, self.clock.now_ms())
            .await
    }

    pub async fn reconcile(
        &self,
        worker_id: &str,
        params: ReconcileParams,
    ) -> Result<ReconcileResult, DomainError> {
        let outcome = self
            .store
            .reconcile(
                worker_id,
                &params.active,
                &params.recently_finished,
                &params.local_sessions,
                self.clock.now_ms(),
            )
            .await?;
        Ok(ReconcileResult {
            leases_ms: outcome.leases_ms,
            retired_sessions: outcome.retired_sessions,
            remaining_ms: outcome.remaining_ms,
            valid: outcome.valid,
            invalid: outcome.invalid,
            acked_through: outcome.acked_through,
        })
    }

    pub async fn heartbeat(
        &self,
        worker_id: &str,
        params: HeartbeatParams,
    ) -> Result<std::collections::BTreeMap<String, u64>, DomainError> {
        // This health summary is shared with space managers. Neither machine-local
        // installation names nor arbitrary diagnostic text belong in that view.
        let failures = params
            .extension_failures
            .into_values()
            .take(128)
            .enumerate()
            .map(|(i, reason)| {
                let public = match reason.as_str() {
                    "component discovery failed"
                    | "MCP discovery failed"
                    | "invalid installation policy or missing credential"
                    | "invalid or duplicate export" => reason,
                    _ => "extension unavailable".to_owned(),
                };
                (format!("Extension {}", i + 1), public)
            })
            .collect();
        self.store
            .heartbeat(
                worker_id,
                params.active_slots,
                crate::WorkerHealth {
                    active_processes: params.active_processes,
                    cleanup_warnings: params.cleanup_warnings,
                    failures,
                },
                &params.active_run_ids,
                self.lease_ms(),
                self.clock.now_ms(),
            )
            .await
    }

    pub async fn append(
        &self,
        worker_id: &str,
        params: AppendParams,
    ) -> Result<AppendResult, DomainError> {
        self.store
            .append_events(
                worker_id,
                &params.run_id,
                params.dispatch_epoch,
                params.events,
                self.clock.now_ms(),
            )
            .await
    }

    /// Runs a server-hosted tool for a run that holds a live lease. Write tools are idempotent
    /// per `(run, idempotencyKey)`: a retry gets the first result back.
    pub async fn tool_call(
        &self,
        worker_id: &str,
        params: ToolCallParams,
    ) -> Result<ToolCallResult, DomainError> {
        self.execute_tool(worker_id, params, None).await
    }

    pub async fn history_target(
        &self,
        worker: &str,
        params: meepo_protocol::tool::HistoryResolveParams,
    ) -> Result<Option<meepo_protocol::tool::HistoryTarget>, DomainError> {
        self.store
            .history_target(worker, params, self.clock.now_ms())
            .await
    }

    /// Binary im_send uses the same run gate and write receipts as socket tool calls.
    pub async fn send_attachment(
        &self,
        params: meepo_protocol::dispatch::UploadParams,
        bytes: Vec<u8>,
    ) -> Result<ToolCallResult, DomainError> {
        let upload = crate::Upload {
            kind: params.kind,
            file_name: params.file_name,
            bytes,
        };
        self.execute_tool(
            &params.worker_id,
            ToolCallParams {
                binding_id: None,
                run_id: params.run_id,
                dispatch_epoch: params.dispatch_epoch,
                name: "im_send".into(),
                idempotency_key: params.idempotency_key,
                args: serde_json::Value::Null,
            },
            Some((params.target_chat_id, upload)),
        )
        .await
    }

    async fn execute_tool(
        &self,
        worker_id: &str,
        params: ToolCallParams,
        upload: Option<(Option<String>, crate::Upload)>,
    ) -> Result<ToolCallResult, DomainError> {
        if params
            .binding_id
            .as_deref()
            .is_some_and(|b| b.starts_with("event_"))
        {
            let host = self
                .events
                .as_ref()
                .ok_or_else(|| DomainError::Fenced("Events unavailable".into()))?;
            return Ok(ToolCallResult {
                result: host.invoke(worker_id, &params).await?,
            });
        }
        if params.binding_id.is_some() {
            let host = self
                .extensions
                .as_ref()
                .ok_or_else(|| DomainError::Validation("extensions unavailable".into()))?;
            return Ok(ToolCallResult {
                result: host.invoke(worker_id, &params).await?,
            });
        }
        if params.name == meepo_protocol::tool::REQUESTER
            || meepo_protocol::tool::RETRIEVAL.contains(&params.name.as_str())
        {
            return Ok(ToolCallResult {
                result: self
                    .store
                    .session_lookup(worker_id, params, self.clock.clone())
                    .await?,
            });
        }
        let tool = self
            .tools
            .get(&params.name)
            .ok_or_else(|| DomainError::NotFound(format!("tool {}", params.name)))?;
        self.store
            .run_gate(
                worker_id,
                &params.run_id,
                params.dispatch_epoch,
                self.clock.now_ms(),
            )
            .await?;
        let spec = tool.spec();
        let is_write = spec.effect == ToolEffect::Write;
        if is_write
            && let Some(first) = self
                .store
                .tool_receipt(&params.run_id, &params.idempotency_key)
                .await?
        {
            return Ok(ToolCallResult { result: first });
        }
        let mut context = self.store.run_context(&params.run_id).await?;
        context.call_key = params.idempotency_key.clone();
        if context.ticket_id.is_some() && spec.availability != ToolAvailability::SessionAndTicket {
            return Err(DomainError::Validation(format!(
                "the tool {} is not available to tickets",
                params.name
            )));
        }
        let result = match upload {
            Some((target, upload)) => {
                tool.send_upload(&context, target.as_deref(), upload)
                    .await?
            }
            None => tool.call(&context, params.args).await?,
        };
        let result = if is_write {
            self.store
                .save_tool_receipt(&params.run_id, &params.idempotency_key, &result)
                .await?
        } else {
            result
        };
        Ok(ToolCallResult { result })
    }

    /// The server's half of the run's system prompt. A session's identity is rendered by its
    /// first prompt and returned verbatim afterwards, whatever the space says by then.
    pub async fn prepare_prompt(
        &self,
        worker_id: &str,
        params: PrepareParams,
    ) -> Result<PrepareResult, DomainError> {
        self.store
            .run_gate(
                worker_id,
                &params.run_id,
                params.dispatch_epoch,
                self.clock.now_ms(),
            )
            .await?;
        let source = self.store.prompt_source(&params.run_id).await?;
        let (base, timezone) = match source.origin {
            PromptOrigin::Session {
                identity: Some(frozen),
                ..
            } => (frozen.base, frozen.timezone),
            PromptOrigin::Session {
                created_at,
                identity: None,
            } => {
                let timezone = source.space.timezone.clone();
                let base = render_base(
                    &source.space,
                    &timezone,
                    Window::Session {
                        created_ms: created_at,
                    },
                );
                let frozen = self
                    .store
                    .freeze_identity(&params.run_id, FrozenIdentity { base, timezone })
                    .await?;
                (frozen.base, frozen.timezone)
            }
            // Every attempt renders afresh: there is no conversation to keep consistent.
            PromptOrigin::Ticket => {
                let timezone = source.space.timezone.clone();
                let base = render_base(&source.space, &timezone, Window::Ticket);
                (base, timezone)
            }
        };
        Ok(PrepareResult {
            memories: source.memories,
            links: source.links,
            window: source.window,
            conditional: source.conditional,
            base,
            timezone,
            skill: source.skill,
            global: source.global_instructions,
            instructions: source.space.instructions,
        })
    }

    /// One page of the run's session transcript before the run's own input, for a worker that
    /// has to rebuild the model's context.
    pub async fn session_snapshot(
        &self,
        worker_id: &str,
        params: SnapshotParams,
    ) -> Result<SnapshotResult, DomainError> {
        self.store
            .run_gate(
                worker_id,
                &params.run_id,
                params.dispatch_epoch,
                self.clock.now_ms(),
            )
            .await?;
        let limit = params
            .limit
            .unwrap_or(SNAPSHOT_PAGE_DEFAULT)
            .clamp(1, SNAPSHOT_PAGE_MAX);
        // One more than asked tells whether another page follows.
        let page = self
            .store
            .session_snapshot(&params.run_id, params.after_seq, limit + 1)
            .await?;
        let mut events = page.events;
        let mut has_more = events.len() > limit as usize;
        events.truncate(limit as usize);
        // A page must fit a frame: cut it at the byte budget, always keeping its first entry.
        let mut bytes = 0;
        if let Some(fit) = events.iter().position(|event| {
            bytes += event.payload.to_string().len();
            bytes > SNAPSHOT_PAGE_BYTES
        }) {
            events.truncate(fit.max(1));
            has_more = true;
        }
        Ok(SnapshotResult {
            entries: events
                .into_iter()
                .map(|event| SnapshotEntry {
                    seq: event.seq,
                    kind: event.kind,
                    payload: event.payload,
                    timestamp: event.timestamp,
                    run_id: event.run_id,
                })
                .collect(),
            has_more,
            compaction: page.summary.map(|kept| Compaction {
                covers_through_seq: kept.covers_through_seq,
                summary: kept.summary,
            }),
        })
    }

    /// Keeps a summary of the transcript prefix a worker made while rebuilding its context.
    pub async fn record_compaction(
        &self,
        worker_id: &str,
        params: CompactionParams,
    ) -> Result<(), DomainError> {
        let now = self.clock.now_ms();
        self.store
            .run_gate(worker_id, &params.run_id, params.dispatch_epoch, now)
            .await?;
        if params.summary.trim().is_empty() || params.summary.len() > SUMMARY_BYTES {
            return Err(DomainError::Validation(
                "a summary is between 1 byte and 32 KiB".to_owned(),
            ));
        }
        let compaction = NewCompaction {
            covers_through_seq: params.covers_through_seq,
            summary: params.summary,
            degraded: params.degraded,
        };
        self.store
            .save_compaction(&params.run_id, compaction, now)
            .await
    }

    pub async fn input_pending(
        &self,
        worker: &str,
        request: meepo_protocol::notice::InputPendingParams,
    ) -> Result<bool, DomainError> {
        self.store
            .input_pending(worker, request, self.clock.now_ms())
            .await
    }
    pub async fn take_input(
        &self,
        worker: &str,
        request: meepo_protocol::notice::TakeInputParams,
    ) -> Result<Vec<String>, DomainError> {
        self.store
            .take_input(worker, request, self.clock.now_ms())
            .await
    }

    /// Claims the runs `worker_id` can take now and builds their dispatch requests.
    pub async fn claim(&self, worker_id: &str) -> Result<Vec<RunDispatchParams>, DomainError> {
        let now = self.clock.now_ms();
        let claimed = self
            .store
            .claim_runs(worker_id, self.lease_ms(), now)
            .await?;
        let mut dispatches = Vec::new();
        for c in claimed {
            let mut tools = if c.private_share.is_none() {
                self.tools.specs_for(c.ticket.is_some())
            } else {
                vec![]
            };
            if !c.retrieval.is_empty() {
                tools.extend(crate::server_tools::retrieval_specs(&c.retrieval));
            }
            if c.private_share.is_none()
                && let Some(host) = &self.extensions
            {
                tools.extend(host.dispatch(&c.run).await?);
            }
            if c.private_share.is_none()
                && let Some(host) = &self.events
            {
                let extra = host.dispatch(&c.run).await?;
                for spec in extra {
                    if !tools.iter().any(|t| t.name == spec.name) {
                        tools.push(spec)
                    }
                }
            }
            if let Some(dispatch) = self
                .store
                .finalize_dispatch(build_dispatch(c, tools, now)?, self.clock.now_ms())
                .await?
            {
                dispatches.push(dispatch);
            }
        }
        Ok(dispatches)
    }

    /// The worker answered a dispatch with `rejected`.
    pub async fn dispatch_rejected(
        &self,
        worker_id: &str,
        run_id: &str,
        epoch: u32,
        reason: RejectReason,
    ) -> Result<(), DomainError> {
        self.store
            .release_rejected(worker_id, run_id, epoch, reason, self.clock.now_ms())
            .await
    }

    /// Ends the leases that ran out; the caller tells the affected workers to abort.
    pub async fn sweep_leases(&self) -> Result<Vec<ExpiredRun>, DomainError> {
        self.store.expire_leases(self.clock.now_ms()).await
    }
}
