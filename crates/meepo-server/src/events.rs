//! Deployment-owned event adapters. Only the ingress export processes remote input.
//! Transitions run in named database routines so a retry never invokes a guest twice.
use crate::StartError;
use async_trait::async_trait;
use meepo_core::{Clock, DomainError, Run, new_id};
use meepo_extensions::{Config, Export, Plugin};
use meepo_protocol::tool::{
    ExtensionBinding, ServerToolSpec, ToolAvailability, ToolCallParams, ToolEffect,
};
use meepo_server_domain::{events::*, extensions::ExtensionStore};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::Path,
    sync::Arc,
    time::Duration,
};
use tokio::sync::RwLock;
use tokio_util::sync::CancellationToken;
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    sources: BTreeMap<String, Definition>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Definition {
    space: String,
    namespace: String,
    token_env: String,
    component: Plugin,
    tools: BTreeMap<String, Audience>,
    #[serde(default)]
    config: Value,
}
struct Installed {
    source: Source,
    token: String,
    config: Value,
    ingress: Export,
    tools: Vec<(Export, Audience)>,
}
struct Handle {
    run: String,
    epoch: u32,
    tool: Export,
    grant: Grant,
}
pub struct Host {
    installed: BTreeMap<String, Installed>,
    store: Arc<dyn EventStore>,
    clock: Arc<dyn Clock>,
    runs: RwLock<HashMap<String, Arc<Handle>>>,
}
fn invalid() -> StartError {
    StartError::Config("invalid event installation or unprovisioned event schema")
}
impl Host {
    pub async fn load(
        path: &Path,
        store: Arc<dyn EventStore>,
        clock: Arc<dyn Clock>,
    ) -> std::result::Result<Arc<Self>, StartError> {
        let manifest: Manifest = toml::from_str(
            &tokio::fs::read_to_string(path)
                .await
                .map_err(|_| invalid())?,
        )
        .map_err(|_| invalid())?;
        let mut installed = BTreeMap::new();
        let mut names = HashSet::new();
        for (id, mut d) in manifest.sources {
            let token = std::env::var(&d.token_env).map_err(|_| invalid())?;
            if token.trim().len() < 24
                || d.component.sha256.is_none()
                || d.component.allow_tickets
                || !d.component.http.is_empty()
            {
                return Err(invalid());
            }
            if d.tools.contains_key("ingest") {
                return Err(invalid());
            }
            for name in d.tools.keys() {
                d.component
                    .aliases
                    .entry(name.clone())
                    .or_insert_with(|| name.clone());
            }
            d.component.spaces = vec![d.space.clone()];
            d.component.exports = d
                .tools
                .keys()
                .cloned()
                .chain(["ingest".to_string()])
                .collect();
            let config = Config {
                plugins: BTreeMap::from([(id.clone(), d.component)]),
                ..Default::default()
            };
            let mut exports = config
                .load(path.parent().ok_or_else(invalid)?, true)
                .await?;
            let ingress = exports.remove(
                exports
                    .iter()
                    .position(|e| e.original == "ingest")
                    .ok_or_else(invalid)?,
            );
            let mut tools = vec![];
            for e in exports {
                if !names.insert((d.space.clone(), e.spec.name.clone())) {
                    return Err(invalid());
                }
                let policy = *d.tools.get(&e.original).ok_or_else(invalid)?;
                tools.push((e, policy));
            }
            let source = Source {
                id: id.clone(),
                space: d.space,
                namespace: d.namespace,
            };
            store.install(source.clone()).await.map_err(|_| invalid())?;
            // Configure the routine before the HTTP listener can admit a delivery.
            store
                .apply(Operation {
                    source: source.clone(),
                    input: d.config.clone(),
                    now: clock.now_ms(),
                    request: Request::Tick,
                })
                .await
                .map_err(|_| invalid())?;
            installed.insert(
                id,
                Installed {
                    source,
                    token,
                    config: d.config,
                    ingress,
                    tools,
                },
            );
        }
        Ok(Arc::new(Self {
            installed,
            store,
            clock,
            runs: RwLock::default(),
        }))
    }
    pub async fn watch(self: Arc<Self>, active: Arc<dyn ExtensionStore>, stop: CancellationToken) {
        loop {
            tokio::select! {()=stop.cancelled()=>return,()=tokio::time::sleep(Duration::from_secs(5))=>{}}
            for src in self.installed.values() {
                if self
                    .store
                    .apply(Operation {
                        source: src.source.clone(),
                        input: src.config.clone(),
                        now: self.clock.now_ms(),
                        request: Request::Tick,
                    })
                    .await
                    .is_err()
                {
                    tracing::warn!(source=%src.source.id,"Event maintenance failed");
                }
            }
            let mut handles = self.runs.write().await;
            if !handles.is_empty()
                && let Ok(live) = active.active_runs().await
            {
                handles.retain(|_, h| live.contains(&(h.run.clone(), h.epoch)));
            }
        }
    }
}
#[async_trait]
impl Events for Host {
    async fn ingress(
        &self,
        id: &str,
        path: &str,
        token: &str,
        key: Option<String>,
        body: Value,
    ) -> Result<()> {
        let deny = || DomainError::Unauthorized("Invalid source".into());
        let src = self
            .installed
            .get(id)
            .filter(|s| s.token == token)
            .ok_or_else(deny)?;
        if path.len() > 128 || key.as_ref().is_some_and(|k| k.len() > 256) {
            return Err(DomainError::Validation("Invalid event envelope".into()));
        }
        let input = src
            .ingress
            .ingest(json!({"path":path,"body":body,"key":key}))
            .await
            .map_err(|_| DomainError::Validation("Rejected event".into()))?;
        self.store
            .apply(Operation {
                source: src.source.clone(),
                input,
                now: self.clock.now_ms(),
                request: Request::Ingress { path: path.into() },
            })
            .await?;
        Ok(())
    }
    async fn sources(
        &self,
        space: &str,
        update: Option<(String, EventUpdate)>,
    ) -> Result<Vec<EventSource>> {
        if let Some((_, u)) = &update
            && !self
                .installed
                .get(&u.id)
                .is_some_and(|i| i.source.space == space)
        {
            return Err(DomainError::NotFound("event source".into()));
        }
        let mut items = self.store.sources(space, update).await?;
        items.retain(|s| self.installed.contains_key(&s.id));
        Ok(items)
    }
    async fn dispatch(&self, run: &Run) -> Result<Vec<ServerToolSpec>> {
        let mut out = vec![];
        if run.session_id.is_none() {
            return Ok(out);
        }
        for src in self
            .installed
            .values()
            .filter(|s| s.source.space == run.space_id)
        {
            let Some(grant) = self.store.grant(src.source.clone(), run).await? else {
                continue;
            };
            for (e, policy) in &src.tools {
                if !grant.permits(*policy) {
                    continue;
                }
                let id = new_id("event");
                out.push(ServerToolSpec {
                    name: e.spec.name.clone(),
                    description: e.spec.description.clone(),
                    parameters: e.spec.parameters.clone(),
                    effect: ToolEffect::External,
                    availability: ToolAvailability::SessionOnly,
                    upload: false,
                    binding: Some(ExtensionBinding {
                        id: id.clone(),
                        source: "plugin".into(),
                        installation_id: e.installation.clone(),
                        export_name: e.original.clone(),
                        generation: e.version.clone(),
                        contract_digest: e.digest.clone(),
                        deferred: grant.route.is_none() || e.deferred,
                    }),
                });
                self.runs.write().await.insert(
                    id,
                    Arc::new(Handle {
                        run: run.id.clone(),
                        epoch: run.dispatch_epoch,
                        tool: e.clone(),
                        grant: grant.clone(),
                    }),
                );
            }
        }
        Ok(out)
    }
    async fn invoke(&self, worker: &str, p: &ToolCallParams) -> Result<Value> {
        let h = self
            .runs
            .read()
            .await
            .get(p.binding_id.as_deref().unwrap_or_default())
            .filter(|h| {
                h.run == p.run_id && h.epoch == p.dispatch_epoch && h.tool.spec.name == p.name
            })
            .cloned()
            .ok_or_else(|| DomainError::Fenced("Invalid event tool".into()))?;
        if p.idempotency_key.is_empty() || p.idempotency_key.len() > 256 {
            return Err(DomainError::Validation("Invalid call id".into()));
        }
        let input = h
            .tool
            .invoke(
                &p.idempotency_key,
                p.args.clone(),
                None,
                CancellationToken::new(),
            )
            .await
            .map_err(|_| DomainError::Validation("Invalid tool input".into()))?;
        self.store
            .apply(Operation {
                source: h.grant.source.clone(),
                input,
                now: self.clock.now_ms(),
                request: Request::Tool {
                    worker: worker.into(),
                    grant: h.grant.clone(),
                    export: h.tool.original.clone(),
                    params: Box::new(p.clone()),
                },
            })
            .await
    }
}
