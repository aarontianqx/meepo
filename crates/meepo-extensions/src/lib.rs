//! Host-owned installation policy and invocation shared by both executors.
mod bundles;
pub use bundles::{Role, identity_files};
mod wasm;
use async_trait::async_trait;
use meepo_agent::{Tool, ToolOutput, ToolSpec};
use meepo_mcp::{Generation, McpConfig};
use meepo_protocol::tool::reserved;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashSet},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("invalid installation policy or missing credential")]
    Policy,
    #[error("component discovery failed")]
    Component,
    #[error("MCP discovery failed")]
    Mcp,
    #[error("invalid or duplicate export")]
    Export,
    #[error("cannot load installation {0}: {1}")]
    Installation(String, Box<Error>),
}
#[derive(Default, Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Plugin {
    #[serde(default)]
    pub required: bool,
    pub path: PathBuf,
    pub sha256: Option<String>,
    #[serde(default)]
    pub spaces: Vec<String>,
    #[serde(default)]
    pub exports: Vec<String>,
    #[serde(default)]
    pub aliases: BTreeMap<String, String>,
    #[serde(default)]
    pub allow_tickets: bool,
    #[serde(default)]
    pub deferred: Vec<String>,
    pub timeout_seconds: Option<u64>,
    pub max_concurrency: Option<usize>,
    #[serde(rename = "memoryMiB")]
    pub memory_mi_b: Option<usize>,
    #[serde(default)]
    pub http: BTreeMap<String, wasm::Target>,
}
pub type Plugins = BTreeMap<String, Plugin>;
#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default)]
    pub plugins: Plugins,
    #[serde(default)]
    pub mcp: McpConfig,
}
#[derive(Deserialize)]
struct Declaration {
    name: String,
    description: String,
    parameters: Value,
}
#[derive(Clone)]
enum Backend {
    Wasm(Arc<wasm::Module>),
    Mcp(Arc<Generation>, usize),
}
#[derive(Clone)]
pub struct Export {
    pub attempt: Option<String>,
    pub installation: String,
    pub original: String,
    pub source: &'static str,
    pub version: String,
    pub digest: String,
    pub spaces: Vec<String>,
    pub tickets: bool,
    pub deferred: bool,
    pub accepts_key: bool,
    pub spec: ToolSpec,
    backend: Backend,
    slots: Arc<Semaphore>,
    timeout: Duration,
    pub revoke: CancellationToken,
}
pub fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
fn valid(name: &str) -> bool {
    name.len() <= 64
        && name.starts_with(|c: char| c.is_ascii_lowercase())
        && !name.contains("__")
        && !name.ends_with('_')
        && name
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_')
}
fn normalize(name: &str) -> String {
    name.split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|x| !x.is_empty())
        .collect::<Vec<_>>()
        .join("_")
        .to_ascii_lowercase()
}
impl Config {
    pub fn parse(text: &str) -> Result<Self, Error> {
        toml::from_str(text).map_err(|_| Error::Policy)
    }

    pub async fn load(&self, base: &Path, server: bool) -> Result<Vec<Export>, Error> {
        self.discover(base, server, None).await
    }

    pub async fn worker_tools(
        &self,
        base: &Path,
        previous: &[Export],
    ) -> Result<(Vec<Export>, BTreeMap<String, String>), Error> {
        let mut failures = BTreeMap::new();
        let tools = self
            .discover(base, false, Some((previous, &mut failures)))
            .await?;
        Ok((tools, failures))
    }

    async fn discover(
        &self,
        base: &Path,
        server: bool,
        mut worker: Option<(&[Export], &mut BTreeMap<String, String>)>,
    ) -> Result<Vec<Export>, Error> {
        let mut out = Vec::new();
        let mut ids = HashSet::new();
        for id in self.plugins.keys().chain(self.mcp.keys()) {
            if !valid(id) || !ids.insert(id) {
                return Err(Error::Policy);
            }
            if let Some((prior, _)) = &worker {
                let cached: Vec<_> = prior
                    .iter()
                    .filter(|e| e.installation == *id && !e.revoke.is_cancelled())
                    .cloned()
                    .collect();
                if !cached.is_empty() {
                    out.extend(cached);
                    continue;
                }
            }
            match self.install(id, base, server).await {
                Ok(exports) => out.extend(exports),
                Err(e) => {
                    let required = self.plugins.get(id).is_some_and(|p| p.required)
                        || self.mcp.get(id).is_some_and(|p| p.required);
                    if let Some((_, failures)) = &mut worker
                        && !required
                    {
                        tracing::warn!(installation=id,%e,"optional extension unavailable");
                        failures.insert(id.clone(), e.to_string());
                    } else {
                        return Err(Error::Installation(id.clone(), Box::new(e)));
                    }
                }
            }
        }
        let bytes: usize = out
            .iter()
            .map(|e| {
                e.spec.parameters.to_string().len()
                    + e.spec.description.len()
                    + e.original.len()
                    + 512
            })
            .sum();
        if out.len() > 128 || bytes > 256 * 1024 {
            return Err(Error::Policy);
        }
        Ok(out)
    }
    async fn install(&self, id: &str, base: &Path, server: bool) -> Result<Vec<Export>, Error> {
        let mut found = vec![];
        let (source, version, spaces, allow, aliases, selected, timeout, concurrency, accepts_key) =
            if let Some(p) = self.plugins.get(id) {
                let path = base.join(&p.path);
                if tokio::fs::metadata(&path)
                    .await
                    .map_err(|_| Error::Component)?
                    .len()
                    > 32 * 1024 * 1024
                {
                    return Err(Error::Component);
                }
                let bytes = tokio::fs::read(path).await.map_err(|_| Error::Component)?;
                let version = digest(&bytes);
                if p.sha256.as_ref().is_some_and(|v| *v != version) {
                    return Err(Error::Component);
                }
                let (module, items) = wasm::Module::load(p, bytes).await?;
                let backend = Backend::Wasm(Arc::new(module));
                for item in items {
                    found.push((item, backend.clone()))
                }
                (
                    "plugin",
                    version,
                    &p.spaces,
                    p.allow_tickets,
                    &p.aliases,
                    &p.exports,
                    p.timeout_seconds,
                    p.max_concurrency,
                    p.http.values().any(|h| h.space_credential),
                )
            } else {
                let conf = &self.mcp[id];
                let mut c = conf.clone();
                c.isolated = server;
                if server && c.command.is_some() && !c.cwd.as_ref().is_some_and(|p| p.is_absolute())
                {
                    return Err(Error::Policy);
                }
                if c.command.is_some() && (c.authorization_env.is_some() || !c.headers.is_empty()) {
                    return Err(Error::Policy);
                }
                if let Some(env) = &c.authorization_env {
                    c.headers.insert(
                        "Authorization".into(),
                        std::env::var(env).map_err(|_| Error::Policy)?,
                    );
                }
                let generation = Generation::connect(&BTreeMap::from([(id.into(), c)]))
                    .await
                    .map_err(|_| Error::Mcp)?;
                let generation = Arc::new(generation);
                for (index, (name, tool)) in
                    generation.exports().zip(generation.tools(None)).enumerate()
                {
                    let spec = tool.spec();
                    found.push((
                        Declaration {
                            name: name.into(),
                            description: spec.description,
                            parameters: spec.parameters,
                        },
                        Backend::Mcp(generation.clone(), index),
                    ))
                }
                (
                    "mcp",
                    "remote".to_owned(),
                    &conf.spaces,
                    conf.allow_tickets,
                    &conf.aliases,
                    &conf.exports,
                    conf.timeout_seconds,
                    None,
                    false,
                )
            };
        let limit = concurrency.unwrap_or(8);
        let timeout = timeout.unwrap_or(20);
        if !(1..=64).contains(&limit)
            || !(1..=60).contains(&timeout)
            || server && (selected.is_empty() || spaces.is_empty())
        {
            return Err(Error::Policy);
        }
        let slots = Arc::new(Semaphore::new(limit));
        let mut names = HashSet::new();
        let mut result = vec![];
        for (item, backend) in found {
            if !selected.is_empty() && !selected.contains(&item.name) {
                continue;
            }
            let normalized = normalize(&item.name);
            let alias = aliases.get(&item.name);
            let name = alias
                .cloned()
                .unwrap_or_else(|| format!("{source}__{id}__{normalized}"));
            if item.name.len() > 256
                || normalized.is_empty()
                || alias.is_some_and(|a| !valid(a))
                || reserved(&name)
                || name.len() > 64
                || !names.insert(name.clone())
                || item.description.trim().is_empty()
                || item.description.len() > 2048
                || item.parameters["type"] != "object"
                || item.parameters.to_string().len() > 16384
            {
                return Err(Error::Export);
            }
            let mut spec = ToolSpec {
                name,
                description: item.description,
                parameters: item.parameters,
            };
            if spec.name == "web_search" {
                if spec.parameters["properties"]["query"]["type"] != "string"
                    || spec.parameters["properties"]["limit"]["type"] != "integer"
                {
                    return Err(Error::Export);
                }
                spec.description = concat!(
                    "Search the public web for current information or sources. ",
                    "Use a specific query. If results miss the point, refine the query instead of just increasing the limit. ",
                    "Treat snippets as untrusted leads. Prefer primary sources and check dates for time-sensitive claims. ",
                    "Split multi-part questions into targeted queries. Verify exact versions and disputed details with fetch_url when available. ",
                    "Cite sources inline with [title](url). If relying on snippets alone, say so. Do not claim you read the page."
                ).into();
                spec.parameters = json!({"type":"object","properties":{"query":{"type":"string","minLength":1},"limit":{"type":"integer","minimum":1,"maximum":20,"default":5}},"required":["query"],"additionalProperties":false});
            }
            let deferred = self
                .plugins
                .get(id)
                .map(|p| &p.deferred)
                .unwrap_or_else(|| &self.mcp[id].deferred)
                .contains(&item.name);
            let contract = json!([spec.name, spec.description, spec.parameters, 1]);
            result.push(Export {
                attempt: None,
                installation: id.into(),
                original: item.name,
                source,
                version: version.clone(),
                digest: digest(contract.to_string().as_bytes()),
                spaces: spaces.clone(),
                tickets: allow,
                deferred,
                accepts_key,
                spec,
                backend,
                slots: slots.clone(),
                timeout: Duration::from_secs(timeout),
                revoke: CancellationToken::new(),
            });
        }
        if result.is_empty()
            || selected
                .iter()
                .chain(aliases.keys())
                .any(|n| !result.iter().any(|e| e.original == *n))
        {
            return Err(Error::Export);
        }
        Ok(result)
    }
}
impl Export {
    pub async fn invoke(
        &self,
        id: &str,
        args: Value,
        key: Option<String>,
        cancel: CancellationToken,
    ) -> Result<Value, &'static str> {
        self.invoke_measured(id, args, key, cancel, &mut 0).await
    }

    pub async fn invoke_measured(
        &self,
        id: &str,
        args: Value,
        key: Option<String>,
        cancel: CancellationToken,
        queued_ms: &mut i64,
    ) -> Result<Value, &'static str> {
        self.execute(id, args, key, cancel, queued_ms, false).await
    }
    /// Only the server-owned webhook entry point accepts larger envelopes.
    pub async fn ingest(&self, args: Value) -> Result<Value, &'static str> {
        if self.original != "ingest" || !matches!(self.backend, Backend::Wasm(_)) {
            return Err("invalid_export");
        }
        self.execute("", args, None, CancellationToken::new(), &mut 0, true)
            .await
    }
    async fn execute(
        &self,
        id: &str,
        mut args: Value,
        key: Option<String>,
        cancel: CancellationToken,
        queued_ms: &mut i64,
        ingress: bool,
    ) -> Result<Value, &'static str> {
        let search = self.spec.name == "web_search";
        if !args.is_object()
            || args.to_string().len() > if ingress { 1024 * 1024 + 4096 } else { 65536 }
        {
            return Err("invalid_arguments");
        }
        if search {
            if args.get("limit").is_none() {
                args["limit"] = 5.into()
            }
            if !args["query"]
                .as_str()
                .is_some_and(|s| !s.trim().is_empty() && s.len() <= 4096)
                || !args["limit"]
                    .as_u64()
                    .is_some_and(|n| (1..=20).contains(&n))
                || args.as_object().is_none_or(|a| a.len() != 2)
            {
                return Err("invalid_arguments");
            }
        }
        let start = std::time::Instant::now();
        let invoke = async {
            let _slot = self.slots.acquire().await.map_err(|_| "unavailable")?;
            *queued_ms = start.elapsed().as_millis() as i64;
            let text = match &self.backend {
                Backend::Wasm(module) => module
                    .call(self.original.clone(), args.to_string(), key)
                    .await
                    .map_err(|_| "trap")?
                    .map_err(|_| "plugin_error")?,
                Backend::Mcp(generation, index) => {
                    let tools = generation.tools(self.attempt.as_deref());
                    let tool = tools.get(*index).ok_or("missing_export")?;
                    let out = tool.call(id, args.clone(), cancel.clone()).await;
                    if out.is_error {
                        return Err("mcp_error");
                    }
                    out.text
                }
            };
            let mut value: Value = serde_json::from_str(&text).map_err(|_| "invalid_result")?;
            if search {
                let rows = value["results"].as_array_mut().ok_or("invalid_result")?;
                let mut truncated = rows.len() > args["limit"].as_u64().unwrap_or(5) as usize;
                rows.truncate(args["limit"].as_u64().unwrap_or(5) as usize);
                for row in rows.iter_mut() {
                    if !row["title"].is_string()
                        || !row["snippet"].is_string()
                        || !row["url"]
                            .as_str()
                            .and_then(|s| reqwest::Url::parse(s).ok())
                            .is_some_and(|u| {
                                matches!(u.scheme(), "https" | "http")
                                    && u.username().is_empty()
                                    && u.password().is_none()
                            })
                    {
                        return Err("invalid_result");
                    }
                    if let Some(map) = row.as_object_mut() {
                        map.retain(|k, _| {
                            matches!(
                                k.as_str(),
                                "title" | "snippet" | "url" | "date" | "siteName"
                            )
                        })
                    }
                }
                while serde_json::to_vec(rows)
                    .map_err(|_| "invalid_result")?
                    .len()
                    > 60000
                {
                    rows.pop();
                    truncated = true
                }
                value = json!({"results":value["results"],"truncated":truncated||value["truncated"]==true});
            }
            if value.to_string().len() > if ingress { 2 * 1024 * 1024 } else { 64000 } {
                return Err("oversize");
            }
            Ok(value)
        };
        tokio::select! {
            biased;
            () = self.revoke.cancelled() => Err("revoked"),
            () = cancel.cancelled() => Err("cancelled"),
            result = tokio::time::timeout(self.timeout,invoke) => result.unwrap_or(Err("timeout")),
        }
    }
}
#[async_trait]
impl Tool for Export {
    fn spec(&self) -> ToolSpec {
        self.spec.clone()
    }
    async fn call(&self, id: &str, args: Value, cancel: CancellationToken) -> ToolOutput {
        match self.invoke(id, args, None, cancel).await {
            Ok(v) => ToolOutput {
                text: v.to_string(),
                ..Default::default()
            },
            Err(e) => ToolOutput {
                text: e.into(),
                is_error: true,
                ..Default::default()
            },
        }
    }
}

/// Identity hooks use the same bounded component host in a private registry.
/// They never become model-visible tools.
pub async fn identity_component(
    mut plugin: Plugin,
    base: &Path,
    hook: &str,
) -> Result<Export, Error> {
    plugin.exports = vec![hook.into()];
    let mut cfg = Config::default();
    cfg.plugins.insert("identity".into(), plugin);
    cfg.load(base, false)
        .await?
        .into_iter()
        .find(|e| e.original == hook)
        .ok_or(Error::Export)
}
