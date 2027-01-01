//! Deployment-pinned authentication components are separate from model tools.
use async_trait::async_trait;
use meepo_core::{Clock, DomainError};
use meepo_server_domain::{Authenticator, Credentials, Identity};
use meepo_server_store::PgStore;
use sha2::{Digest, Sha256};
use std::sync::Arc;
use wasmtime::{
    Config, Engine, Store, StoreLimits, StoreLimitsBuilder,
    component::{Component, Linker},
};

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    issuer: String,
    header: String,
    component: std::path::PathBuf,
    sha256: String,
    settings: serde_json::Value,
}
pub struct Verifier {
    component: Component,
    config: Manifest,
    db: Arc<PgStore>,
    clock: Arc<dyn Clock>,
}
type Proof = (String, String, i64);

impl Verifier {
    pub async fn load(
        path: &std::path::Path,
        db: Arc<PgStore>,
        clock: Arc<dyn Clock>,
    ) -> anyhow::Result<Self> {
        let config: Manifest = toml::from_str(&tokio::fs::read_to_string(path).await?)?;
        reqwest::header::HeaderName::from_bytes(config.header.as_bytes())?;
        anyhow::ensure!(
            !config.issuer.trim().is_empty()
                && config.issuer.len() <= 192
                && config.settings.to_string().len() <= 65536
        );
        let bytes = tokio::fs::read(path.with_file_name(&config.component)).await?;
        anyhow::ensure!(
            bytes.len() <= 16 * 1024 * 1024
                && format!("{:x}", Sha256::digest(&bytes)) == config.sha256
        );
        let component = tokio::task::spawn_blocking(move || {
            Component::new(&Engine::new(Config::new().consume_fuel(true))?, bytes)
        })
        .await??;
        let this = Self {
            config,
            component,
            clock,
            db,
        };
        anyhow::ensure!(this.check(String::new()).await?.is_none());
        Ok(this)
    }
    async fn check(&self, token: String) -> anyhow::Result<Option<Proof>> {
        let engine = self.component.engine();
        let mut linker = Linker::<StoreLimits>::new(engine);
        linker.define_unknown_imports_as_traps(&self.component)?;
        let mut store = Store::new(
            engine,
            StoreLimitsBuilder::new()
                .memory_size(16 << 20)
                .instances(16)
                .memories(4)
                .tables(16)
                .build(),
        );
        store.limiter(|s| s);
        store.set_fuel(150_000_000)?;
        store.fuel_async_yield_interval(Some(100_000))?;
        let instance = linker
            .instantiate_async(&mut store, &self.component)
            .await?;
        let f = instance.get_typed_func::<(String, String, i64), (Option<Proof>,)>(
            &mut store,
            "authenticate-v1",
        )?;
        let (proof,) = f
            .call_async(
                &mut store,
                (
                    token,
                    self.config.settings.to_string(),
                    self.clock.now_ms() / 1000,
                ),
            )
            .await?;
        Ok(proof)
    }
}

fn denied() -> DomainError {
    DomainError::Unauthorized("trusted login required".into())
}

#[async_trait]
impl Authenticator for Verifier {
    fn proof_header(&self) -> Option<&str> {
        Some(&self.config.header)
    }
    async fn authenticate(&self, c: &Credentials) -> Result<Identity, DomainError> {
        let proof = c
            .proof
            .as_ref()
            .filter(|p| !p.is_empty() && p.len() <= 16384)
            .ok_or_else(denied)?;
        let (subject, name, expiry) = tokio::time::timeout(
            std::time::Duration::from_millis(750),
            self.check(proof.clone()),
        )
        .await
        .ok()
        .and_then(Result::ok)
        .flatten()
        .ok_or_else(denied)?;
        let expires = expiry
            .checked_mul(1000)
            .filter(|v| *v > self.clock.now_ms())
            .ok_or_else(denied)?;
        if subject.trim().is_empty()
            || subject.trim() != subject
            || subject.len() > 256
            || name.len() > 512
            || subject.chars().chain(name.chars()).any(char::is_control)
        {
            return Err(denied());
        }
        let alias = self
            .db
            .console_identity(&self.config.issuer, &subject)
            .await?;
        Ok(Identity {
            user_id: alias.principal,
            display_name: name,
            generation: Some(alias.generation),
            expires: Some(expires),
        })
    }
    async fn current(&self, who: &Identity) -> bool {
        who.expires.is_some_and(|e| e > self.clock.now_ms())
            && self
                .db
                .active_login(&who.user_id, who.generation.as_deref().unwrap_or_default())
                .await
                .unwrap_or(false)
    }
}
