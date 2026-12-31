//! Run handles remain private to the server. Only the opaque dispatch binding crosses the wire.
use async_trait::async_trait;
use meepo_core::{Clock, DomainError, Run, new_id};
use meepo_extensions::{Config, Export};
use meepo_protocol::tool::{
    ExtensionBinding, ServerToolSpec, ToolAvailability, ToolCallParams, ToolEffect,
};
use meepo_server_domain::extensions::{
    BindingInput, ExtensionHost, ExtensionOption, ExtensionStore, ExtensionView, Reservation,
};
use serde_json::Value;
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::{Mutex, RwLock};
use tokio_util::sync::CancellationToken;

struct Bound {
    run: (String, u32),
    space: String,
    export: Export,
    key: Option<String>,
    cancel: CancellationToken,
    calls: Mutex<HashMap<String, Arc<Mutex<()>>>>,
}
#[derive(Default)]
struct Catalog {
    tools: Vec<Export>,
    degraded: bool,
    revision: String,
}
pub struct Host {
    path: Option<PathBuf>,
    catalog: RwLock<Catalog>,
    runs: RwLock<HashMap<String, Arc<Bound>>>,
    store: Arc<dyn ExtensionStore>,
    clock: Arc<dyn Clock>,
}
fn allowed(e: &Export, space: &str) -> bool {
    !e.revoke.is_cancelled() && e.spaces.iter().any(|s| s == space)
}
impl Host {
    pub async fn new(
        path: Option<PathBuf>,
        store: Arc<dyn ExtensionStore>,
        clock: Arc<dyn Clock>,
    ) -> Result<Arc<Self>, crate::StartError> {
        let host = Arc::new(Self {
            path,
            store,
            clock,
            catalog: RwLock::default(),
            runs: RwLock::default(),
        });
        host.reload().await?;
        host.store
            .recover_calls()
            .await
            .map_err(|_| crate::StartError::Config("extension recovery failed"))?;
        Ok(host)
    }
    async fn reload(&self) -> Result<(), crate::StartError> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        let text = tokio::fs::read_to_string(path).await?;
        let revision = meepo_extensions::digest(text.as_bytes());
        if self.catalog.read().await.revision == revision {
            return Ok(());
        }
        let config = Config::parse(&text)?;
        // Commit permission reductions before connecting any replacement services.
        {
            let mut catalog = self.catalog.write().await;
            let revoked = |e: &Export, space: &str| {
                let id = &e.installation;
                let Some((spaces, exports, tickets, aliases)) = (match e.source {
                    "mcp" => config
                        .mcp
                        .get(id)
                        .map(|c| (&c.spaces, &c.exports, c.allow_tickets, &c.aliases)),
                    _ => config
                        .plugins
                        .get(id)
                        .map(|c| (&c.spaces, &c.exports, c.allow_tickets, &c.aliases)),
                }) else {
                    return true;
                };
                !spaces.iter().any(|s| s == space)
                    || !exports.contains(&e.original)
                    || (e.tickets && !tickets)
                    || aliases.get(&e.original).is_some_and(|n| n != &e.spec.name)
            };
            for e in &mut catalog.tools {
                e.spaces = e
                    .spaces
                    .iter()
                    .filter(|s| !revoked(e, s))
                    .cloned()
                    .collect();
                if e.spaces.is_empty() {
                    e.revoke.cancel()
                }
            }
            for b in self.runs.read().await.values() {
                if revoked(&b.export, &b.space) {
                    b.cancel.cancel()
                }
            }
        }
        let base = path
            .parent()
            .ok_or(crate::StartError::Config("invalid extensions path"))?;
        let tools = config.load(base, true).await?;
        *self.catalog.write().await = Catalog {
            tools,
            revision,
            degraded: false,
        };
        Ok(())
    }
    pub async fn watch(self: Arc<Self>, stop: CancellationToken) {
        loop {
            tokio::select! {
                () = stop.cancelled() => return,
                () = tokio::time::sleep(Duration::from_secs(2)) => {}
            }
            let mut handles = self.runs.write().await;
            if !handles.is_empty()
                && let Ok(live) = self.store.active_runs().await
            {
                handles.retain(|_, b| {
                    if live.contains(&b.run) {
                        true
                    } else {
                        b.cancel.cancel();
                        false
                    }
                });
            }
            drop(handles);
            if self.reload().await.is_err() {
                let mut state = self.catalog.write().await;
                if !state.degraded {
                    tracing::warn!("extension configuration rejected");
                }
                state.degraded = true;
                state.revision.clear();
            }
        }
    }
}
#[async_trait]
impl ExtensionHost for Host {
    async fn view(&self, space: &str) -> Result<ExtensionView, DomainError> {
        let bindings = self
            .store
            .selections(space, false)
            .await?
            .into_iter()
            .map(|s| s.view)
            .collect();
        let catalog = self.catalog.read().await;
        let options = catalog
            .tools
            .iter()
            .filter(|e| allowed(e, space))
            .map(|e| ExtensionOption {
                alias: e.spec.name.clone(),
                installation_id: e.installation.clone(),
                export_name: e.original.clone(),
                source: e.source.into(),
                version: e.version.clone(),
                allow_tickets: e.tickets,
                accepts_key: e.accepts_key,
            })
            .collect();
        Ok(ExtensionView {
            degraded: catalog.degraded,
            bindings,
            options,
        })
    }
    async fn update(
        &self,
        space: &str,
        user: &str,
        input: BindingInput,
    ) -> Result<(), DomainError> {
        let catalog = self.catalog.write().await;
        let alias = input.alias.clone();
        let revoke =
            input.installation_id.is_none() || input.credential.is_some() || input.clear_credential;
        if let (Some(id), Some(name)) = (&input.installation_id, &input.export_name) {
            let e = catalog
                .tools
                .iter()
                .find(|e| {
                    allowed(e, space)
                        && e.installation == *id
                        && e.original == *name
                        && e.spec.name == alias
                })
                .ok_or_else(|| {
                    DomainError::Validation("installation unavailable for this space".into())
                })?;
            if input.credential.as_ref().is_some_and(|v| {
                !e.accepts_key
                    || input.clear_credential
                    || v.trim().is_empty()
                    || v.len() > 4096
                    || v.contains(['\r', '\n'])
            }) {
                return Err(DomainError::Validation("invalid credential".into()));
            }
        } else if input.installation_id.is_some()
            || input.export_name.is_some()
            || input.credential.is_some()
            || input.revision == 0
        {
            return Err(DomainError::Validation("invalid selection".into()));
        }
        self.store
            .select(space, user, input, self.clock.now_ms())
            .await?;
        if revoke {
            for b in self.runs.read().await.values() {
                if b.space == space && b.export.spec.name == alias {
                    b.cancel.cancel()
                }
            }
        }
        Ok(())
    }
    async fn dispatch(&self, run: &Run) -> Result<Vec<ServerToolSpec>, DomainError> {
        let catalog = self.catalog.read().await;
        let mut specs = vec![];
        if catalog.tools.is_empty() {
            return Ok(specs);
        }
        for selection in self.store.selections(&run.space_id, true).await? {
            let v = selection.view;
            let Some(e) = catalog.tools.iter().find(|e| {
                allowed(e, &run.space_id)
                    && v.alias == e.spec.name
                    && Some(&e.installation) == v.installation_id.as_ref()
                    && Some(&e.original) == v.export_name.as_ref()
                    && (e.tickets || run.ticket_id.is_none())
            }) else {
                continue;
            };
            let id = new_id("binding");
            let binding = ExtensionBinding {
                id: id.clone(),
                source: e.source.into(),
                installation_id: e.installation.clone(),
                export_name: e.original.clone(),
                generation: e.version.clone(),
                contract_digest: e.digest.clone(),
                deferred: e.deferred,
            };
            specs.push(ServerToolSpec {
                name: e.spec.name.clone(),
                description: e.spec.description.clone(),
                parameters: e.spec.parameters.clone(),
                binding: Some(binding),
                upload: false,
                effect: ToolEffect::External,
                availability: if e.tickets {
                    ToolAvailability::SessionAndTicket
                } else {
                    ToolAvailability::SessionOnly
                },
            });
            self.runs.write().await.insert(
                id,
                Arc::new(Bound {
                    space: run.space_id.clone(),
                    run: (run.id.clone(), run.dispatch_epoch),
                    export: e.clone(),
                    key: selection.key,
                    cancel: CancellationToken::new(),
                    calls: Mutex::default(),
                }),
            );
        }
        Ok(specs)
    }
    async fn invoke(&self, worker: &str, p: &ToolCallParams) -> Result<Value, DomainError> {
        let binding = self
            .runs
            .read()
            .await
            .get(p.binding_id.as_deref().unwrap_or_default())
            .filter(|b| {
                b.run.0 == p.run_id
                    && b.run.1 == p.dispatch_epoch
                    && b.export.spec.name == p.name
                    && !b.cancel.is_cancelled()
            })
            .cloned()
            .ok_or_else(|| DomainError::Fenced("binding unavailable".into()))?;
        if p.idempotency_key.is_empty() || p.idempotency_key.len() > 256 {
            return Err(DomainError::Validation("invalid call id".into()));
        }
        let lock = binding
            .calls
            .lock()
            .await
            .entry(p.idempotency_key.clone())
            .or_default()
            .clone();
        let _guard = lock.lock().await;
        match self.store.reserve(worker, p, self.clock.now_ms()).await? {
            Reservation::Completed(result) => result,
            Reservation::New => {
                let start = Instant::now();
                let mut queued_ms = -1;
                let outcome = binding
                    .export
                    .invoke_measured(
                        &p.idempotency_key,
                        p.args.clone(),
                        binding.key.clone(),
                        binding.cancel.child_token(),
                        &mut queued_ms,
                    )
                    .await;
                let elapsed = start.elapsed().as_millis() as i64;
                self.store
                    .finish_call(
                        p,
                        &outcome,
                        elapsed,
                        if queued_ms < 0 { elapsed } else { queued_ms },
                    )
                    .await?;
                outcome.map_err(|code| DomainError::Validation(code.into()))
            }
        }
    }
}
