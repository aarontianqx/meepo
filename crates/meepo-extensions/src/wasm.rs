//! Fresh component stores share compiled code but no guest memory or ambient WASI capabilities.
use crate::{Declaration, Error, Plugin};
use serde::Deserialize;
use std::{collections::BTreeMap, sync::Arc};
use wasmtime::{
    Config, Engine, Store, StoreLimits, StoreLimitsBuilder,
    component::{Component, Instance, Linker},
};
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Target {
    origin: String,
    path: String,
    method: String,
    authorization_env: Option<String>,
    #[serde(default)]
    pub space_credential: bool,
}
#[derive(Clone)]
struct Endpoint {
    url: reqwest::Url,
    auth: Option<String>,
    space: bool,
}
struct State {
    limits: StoreLimits,
    targets: Arc<BTreeMap<String, Endpoint>>,
    credential: Option<String>,
    remaining: u8,
}
pub struct Module {
    component: Component,
    targets: Arc<BTreeMap<String, Endpoint>>,
    memory: usize,
}

impl Endpoint {
    async fn post(&self, body: String, key: Option<&str>) -> Result<String, String> {
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|_| "client")?;
        let mut req = client
            .post(self.url.clone())
            .header("content-type", "application/json")
            .body(body);
        if let Some(value) = if self.space {
            key.or(self.auth.as_deref())
        } else {
            self.auth.as_deref()
        } {
            req = req.header("authorization", value);
        }
        let mut res = req.send().await.map_err(|_| "transport")?;
        if !res.status().is_success() {
            return Err("upstream".into());
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = res.chunk().await.map_err(|_| "transport")? {
            if bytes.len() + chunk.len() > 2 * 1024 * 1024 {
                return Err("oversize".into());
            }
            bytes.extend_from_slice(&chunk)
        }
        String::from_utf8(bytes).map_err(|_| "encoding".into())
    }
}
impl Module {
    pub async fn load(config: &Plugin, bytes: Vec<u8>) -> Result<(Self, Vec<Declaration>), Error> {
        let mut targets = BTreeMap::new();
        for (name, t) in &config.http {
            let mut url = reqwest::Url::parse(&t.origin).map_err(|_| Error::Policy)?;
            if !matches!(url.scheme(), "http" | "https")
                || url.path() != "/"
                || url.query().is_some()
                || url.fragment().is_some()
                || !url.username().is_empty()
                || url.password().is_some()
                || !t.path.starts_with('/')
                || t.method != "POST"
            {
                return Err(Error::Policy);
            }
            url.set_path(&t.path);
            if (t.space_credential || t.authorization_env.is_some()) && url.scheme() != "https" {
                return Err(Error::Policy);
            }
            let auth = t
                .authorization_env
                .as_ref()
                .map(std::env::var)
                .transpose()
                .map_err(|_| Error::Policy)?;
            targets.insert(
                name.clone(),
                Endpoint {
                    url,
                    auth,
                    space: t.space_credential,
                },
            );
        }
        let memory = config.memory_mi_b.unwrap_or(32);
        if !(1..=256).contains(&memory) {
            return Err(Error::Policy);
        }
        let component = tokio::task::spawn_blocking(move || {
            static ENGINE: std::sync::OnceLock<Engine> = std::sync::OnceLock::new();
            if ENGINE.get().is_none() {
                let _ = ENGINE.set(Engine::new(Config::new().consume_fuel(true))?);
            }
            Component::new(
                ENGINE.get().ok_or_else(|| wasmtime::Error::msg("engine"))?,
                bytes,
            )
        })
        .await
        .map_err(|_| Error::Component)?
        .map_err(|_| Error::Component)?;
        let module = Self {
            component,
            targets: Arc::new(targets),
            memory: memory * 1024 * 1024,
        };
        let (mut store, instance) = module
            .instance(None, false)
            .await
            .map_err(|_| Error::Component)?;
        let version = instance
            .get_typed_func::<(), (u32,)>(&mut store, "api-version")
            .map_err(|_| Error::Component)?;
        if version
            .call_async(&mut store, ())
            .await
            .map_err(|_| Error::Component)?
            .0
            != 1
        {
            return Err(Error::Component);
        }
        let describe = instance
            .get_typed_func::<(), (String,)>(&mut store, "describe")
            .map_err(|_| Error::Component)?;
        let (json,) = describe
            .call_async(&mut store, ())
            .await
            .map_err(|_| Error::Component)?;
        let _ = instance
            .get_typed_func::<(String, String), (Result<String, String>,)>(&mut store, "call")
            .map_err(|_| Error::Component)?;
        if json.len() > 128 * 1024 {
            return Err(Error::Policy);
        }
        Ok((
            module,
            serde_json::from_str(&json).map_err(|_| Error::Component)?,
        ))
    }
    async fn instance(
        &self,
        credential: Option<String>,
        network: bool,
    ) -> wasmtime::Result<(Store<State>, Instance)> {
        let engine = self.component.engine();
        let mut linker = Linker::<State>::new(engine);
        linker
            .root()
            .func_wrap_async("request", |mut ctx, (name, body): (String, String)| {
                Box::new(async move {
                    let state = ctx.data_mut();
                    let result = if state.remaining == 0 || body.len() > 65536 {
                        Err("denied".into())
                    } else if let Some(target) = state.targets.get(&name) {
                        state.remaining -= 1;
                        target.post(body, state.credential.as_deref()).await
                    } else {
                        Err("denied".into())
                    };
                    Ok((result,))
                })
            })?;
        linker.define_unknown_imports_as_traps(&self.component)?;
        let limits = StoreLimitsBuilder::new()
            .memory_size(self.memory)
            .instances(16)
            .memories(4)
            .tables(16)
            .build();
        let mut store = Store::new(
            engine,
            State {
                limits,
                targets: self.targets.clone(),
                credential,
                remaining: if network { 4 } else { 0 },
            },
        );
        store.limiter(|s| &mut s.limits);
        store.set_fuel(100_000_000)?;
        store.fuel_async_yield_interval(Some(100_000))?;
        let instance = linker
            .instantiate_async(&mut store, &self.component)
            .await?;
        Ok((store, instance))
    }
    pub async fn call(
        &self,
        name: String,
        args: String,
        credential: Option<String>,
    ) -> wasmtime::Result<Result<String, String>> {
        let (mut store, instance) = self.instance(credential, true).await?;
        let call = instance
            .get_typed_func::<(String, String), (Result<String, String>,)>(&mut store, "call")?;
        let (value,) = call.call_async(&mut store, (name, args)).await?;
        Ok(value)
    }
}
