//! Only deployment configuration selects credential destinations. No endpoint
//! or secret reference is taken from an account owner or an agent request.
use async_trait::async_trait;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use meepo_extensions::{Export, Plugin};
use meepo_server_domain::access::*;
use reqwest::{Client, RequestBuilder, Url};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, path::PathBuf, time::Duration};

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct File {
    base_url: String,
    providers: BTreeMap<String, Installation>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Installation {
    name: String,
    #[serde(default)]
    spaces: Vec<String>,
    #[serde(default)]
    allow_exec: bool,
    verify_url: Option<String>,
    header: Option<String>,
    account: Option<String>,
    label: Option<String>,
    #[serde(default)]
    fields: BTreeMap<String, String>,
    oauth: Option<OAuth>,
    plugin: Option<Plugin>,
    #[serde(skip)]
    wasm: Option<Export>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct OAuth {
    client_id: String,
    secret_env: String,
    authorize_url: String,
    token_url: String,
    scope: String,
    #[serde(default)]
    json: bool,
}
pub struct Registry {
    file: File,
    http: Client,
}
fn endpoint(s: &str) -> Result<Url> {
    let u = Url::parse(s).map_err(|_| invalid())?;
    if !u.username().is_empty()
        || u.password().is_some()
        || u.fragment().is_some()
        || !(u.scheme() == "https"
            || u.scheme() == "http"
                && matches!(u.host_str(), Some("localhost" | "127.0.0.1" | "[::1]")))
    {
        return Err(invalid());
    }
    Ok(u)
}
impl Registry {
    pub async fn load() -> Result<Self> {
        let mut file = File::default();
        if let Some(path) = std::env::var_os("MEEPO_IDENTITY_CONFIG") {
            let path = PathBuf::from(path);
            file = toml::from_str(
                &tokio::fs::read_to_string(&path)
                    .await
                    .map_err(|_| invalid())?,
            )
            .map_err(|_| invalid())?;
            file.base_url = file.base_url.trim_end_matches('/').into();
            let base = endpoint(&file.base_url)?;
            if base.path() != "/" || base.query().is_some() {
                return Err(invalid());
            }
            for (id, p) in &mut file.providers {
                if id.is_empty()
                    || id.len() > 64
                    || !id
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
                {
                    return Err(invalid());
                }
                if let Some(o) = &p.oauth {
                    endpoint(&o.authorize_url)?;
                    endpoint(&o.token_url)?;
                    if o.client_id.trim().is_empty()
                        || std::env::var(&o.secret_env)
                            .ok()
                            .is_none_or(|v| v.is_empty())
                    {
                        return Err(invalid());
                    }
                }
                if let Some(plugin) = p.plugin.take() {
                    p.wasm = Some(
                        meepo_extensions::identity_component(
                            plugin,
                            path.parent().ok_or_else(invalid)?,
                            "verify",
                        )
                        .await
                        .map_err(|_| invalid())?,
                    );
                } else {
                    endpoint(p.verify_url.as_deref().ok_or_else(invalid)?)?;
                }
            }
        }
        Ok(Self {
            file,
            http: Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(Duration::from_secs(10))
                .build()
                .map_err(|_| invalid())?,
        })
    }
    fn redirect(&self) -> String {
        format!("{}/personal", self.base())
    }
    fn instance(&self, id: &str) -> Result<&Installation> {
        self.file.providers.get(id).ok_or_else(invalid)
    }
    async fn request(&self, req: RequestBuilder) -> Result<Value> {
        let mut r = req.send().await.map_err(|_| invalid())?;
        if !r.status().is_success() {
            return Err(denied());
        }
        let mut bytes = Vec::new();
        while let Some(b) = r.chunk().await.map_err(|_| invalid())? {
            if bytes.len() + b.len() > 65536 {
                return Err(invalid());
            }
            bytes.extend_from_slice(&b);
        }
        serde_json::from_slice(&bytes).map_err(|_| invalid())
    }
    async fn token(&self, id: &str, grant: Value, now: i64) -> Result<Account> {
        let o = self.instance(id)?.oauth.as_ref().ok_or_else(invalid)?;
        let mut args = grant;
        args["client_id"] = json!(o.client_id);
        args["client_secret"] = json!(std::env::var(&o.secret_env).map_err(|_| invalid())?);
        let req = self.http.post(&o.token_url);
        let body = self
            .request(if o.json {
                req.json(&args)
            } else {
                req.form(&args)
            })
            .await?;
        let token = body["access_token"].as_str().ok_or_else(denied)?;
        let mut a = self.verify(id, token).await?;
        a.expires = Some(
            now + body["expires_in"]
                .as_i64()
                .filter(|t| *t > 0 && *t <= 31536000)
                .ok_or_else(invalid)?
                * 1000,
        );
        a.refresh = body["refresh_token"].as_str().map(String::from);
        Ok(a)
    }
}
#[async_trait]
impl Providers for Registry {
    fn base(&self) -> &str {
        &self.file.base_url
    }
    fn list(&self, space: &str) -> Vec<Provider> {
        self.file
            .providers
            .iter()
            .filter(|(_, p)| p.spaces.is_empty() || p.spaces.iter().any(|s| s == space))
            .map(|(k, p)| Provider {
                id: k.clone(),
                name: p.name.clone(),
                oauth: p.oauth.is_some(),
                allow_exec: p.allow_exec,
            })
            .collect()
    }
    fn scopes(&self, id: &str) -> Result<Vec<String>> {
        Ok(self.instance(id)?.spaces.clone())
    }
    fn exec(&self, id: &str) -> bool {
        self.instance(id).is_ok_and(|p| p.allow_exec)
    }
    fn authorize_url(&self, id: &str, state: &str, verifier: &str) -> Result<String> {
        let o = self.instance(id)?.oauth.as_ref().ok_or_else(invalid)?;
        let mut u = endpoint(&o.authorize_url)?;
        u.query_pairs_mut()
            .append_pair("client_id", &o.client_id)
            .append_pair("response_type", "code")
            .append_pair("redirect_uri", &self.redirect())
            .append_pair("state", state)
            .append_pair("scope", &o.scope)
            .append_pair(
                "code_challenge",
                &URL_SAFE_NO_PAD.encode(Sha256::digest(verifier)),
            )
            .append_pair("code_challenge_method", "S256");
        Ok(u.into())
    }
    async fn exchange(&self, id: &str, code: &str, verifier: &str, now: i64) -> Result<Account> {
        let request = json!({
            "grant_type":"authorization_code","code":code,
            "code_verifier":verifier,"redirect_uri":self.redirect()
        });
        self.token(id, request, now).await
    }
    async fn verify(&self, id: &str, token: &str) -> Result<Account> {
        let p = self.instance(id)?;
        let v = if let Some(wasm) = &p.wasm {
            wasm.invoke("verify", json!({"token":token}), None, Default::default())
                .await
                .map_err(|_| denied())?
        } else {
            let req = self.http.get(p.verify_url.as_deref().ok_or_else(invalid)?);
            self.request(if let Some(h) = &p.header {
                req.header(h, token)
            } else {
                req.bearer_auth(token)
            })
            .await?
        };
        let get = |key: &str| -> Result<String> {
            match v.pointer(key) {
                Some(Value::String(s)) if !s.is_empty() && s.len() <= 512 && !s.contains(token) => {
                    Ok(s.clone())
                }
                Some(Value::Number(n)) => Ok(n.to_string()),
                _ => Err(denied()),
            }
        };
        let account = get(p.account.as_deref().unwrap_or("/id"))?;
        let label = get(p.label.as_deref().unwrap_or("/name"))?;
        let mut fields = BTreeMap::new();
        for (k, path) in &p.fields {
            fields.insert(k.clone(), get(path)?);
        }
        if let Some(o) = &p.oauth {
            fields.insert("client_id".into(), o.client_id.clone());
        }
        fields.insert("token".into(), token.into());
        Ok(Account {
            id: account,
            label,
            fields,
            expires: None,
            refresh: None,
        })
    }
    async fn renew(&self, id: &str, a: &Account, now: i64) -> Result<Account> {
        let old = a.refresh.as_deref().ok_or_else(denied)?;
        let mut next = self
            .token(
                id,
                json!({"grant_type":"refresh_token","refresh_token":old}),
                now,
            )
            .await?;
        if next.id != a.id {
            return Err(denied());
        }
        if next.refresh.is_none() {
            next.refresh = a.refresh.clone();
        }
        Ok(next)
    }
}
