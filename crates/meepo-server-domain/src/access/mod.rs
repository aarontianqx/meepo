//! External accounts belong to principals. Chat admission never confers management rights.
mod login;
use async_trait::async_trait;
pub use login::{Access, Window};
use meepo_core::DomainError;
use meepo_protocol::tool::{AccessCheck, AccessRequest};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub type Result<T> = std::result::Result<T, DomainError>;
pub fn denied() -> DomainError {
    DomainError::Unauthorized("Identity unavailable or authorization expired".into())
}
/// A verified external identity. The generation fences outstanding browser and tool grants.
#[derive(Clone, PartialEq, Eq)]
pub struct VerifiedIdentity {
    pub principal: String,
    pub generation: String,
}

#[derive(Clone)]
pub struct Actor {
    pub space: String,
    pub owner: String,
    pub proof: AccountProof,
}

#[derive(Clone)]
pub enum AccountProof {
    SpaceOwner(String),
    ExternalGeneration(String),
}

impl Actor {
    pub fn manager(space: String, user: String) -> Self {
        Self {
            owner: format!("space:{space}"),
            space,
            proof: AccountProof::SpaceOwner(user),
        }
    }

    pub fn shared(&self) -> bool {
        matches!(self.proof, AccountProof::SpaceOwner(_))
    }
}
#[derive(Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Policy {
    pub enabled: bool,
    pub allow_shared: bool,
    pub automation_only: bool,
    pub allow_exec: bool,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(tag = "action", rename_all = "camelCase", deny_unknown_fields)]
pub enum Change {
    Configure {
        provider: String,
        policy: Policy,
    },
    Connect {
        provider: String,
        token: String,
        replace: Option<String>,
    },
    #[serde(rename = "oauth")]
    OAuth {
        provider: String,
        replace: Option<String>,
    },
    Grant {
        provider: String,
        connection: String,
        exec: bool,
    },
    Revoke {
        provider: String,
    },
    Delete {
        connection: String,
    },
    Cancel,
}
#[derive(Clone)]
pub enum Mutation {
    Configure(Policy),
    Save(Account, Option<String>),
    Grant(String, bool),
    Revoke,
    Delete(String),
    Cancel,
}
#[derive(Clone, Serialize, Deserialize)]
pub struct Account {
    pub id: String,
    pub label: String,
    pub fields: BTreeMap<String, String>,
    pub refresh: Option<String>,
    pub expires: Option<i64>,
}

#[derive(Clone, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Provider {
    pub channel: Option<crate::ChannelKind>,
    pub description: Option<String>,
    pub id: String,
    pub name: String,
    pub oauth: bool,
    pub allow_exec: bool,
}
#[derive(Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Connection {
    pub id: String,
    pub provider: String,
    pub label: String,
}
#[derive(Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Binding {
    pub provider: String,
    pub policy: Policy,
    pub connection: Option<String>,
    pub exec: bool,
}
#[derive(Serialize, schemars::JsonSchema)]
pub struct Entry {
    pub provider: String,
    pub command: String,
    pub operation: String,
    pub outcome: String,
    pub worker: String,
    pub at: i64,
}
#[derive(Serialize, schemars::JsonSchema)]
pub struct Machine {
    pub name: String,
    pub adapters: BTreeMap<String, Vec<String>>,
}
#[derive(Serialize, schemars::JsonSchema)]
pub struct Dashboard {
    pub space: String,
    pub providers: Vec<Provider>,
    pub connections: Vec<Connection>,
    pub bindings: Vec<Binding>,
    pub audit: Vec<Entry>,
    pub workers: Vec<Machine>,
    pub pending: Vec<String>,
}
#[derive(Clone, PartialEq, Eq)]
pub struct Application {
    pub channel: String,
    pub app: String,
    pub space: String,
}
impl Application {
    pub fn handle(&self, provider: &str, run: &str) -> String {
        let key = crate::hash_token(&format!("{}\0{}\0{}", self.space, self.channel, self.app));
        format!("app:{provider}:{key}/{run}")
    }
}
pub struct ClientCredentials {
    pub application: Application,
    pub secret: String,
}
pub struct Permit {
    pub space: String,
    pub grant: String,
    pub connection: String,
    pub revision: i64,
    pub account: Account,
}
pub enum Decision {
    Application(Application),
    Allow(Permit),
    Block(&'static str),
    Binding { shared: bool, exec: bool },
    Missing,
}
pub struct LiveGrant {
    pub handle: String,
    pub space: String,
    pub provider: String,
}
pub struct Pending {
    pub run: String,
    pub provider: String,
    pub window: Window,
}

#[async_trait]
pub trait Accounts: Send + Sync {
    async fn client(&self, space: String, kind: crate::ChannelKind) -> Result<ClientCredentials>;
    async fn dashboard(&self, who: Actor, now: i64) -> Result<Dashboard>;
    async fn change(&self, who: Actor, provider: String, change: Mutation, now: i64) -> Result<()>;
    async fn authorize(
        &self,
        worker: String,
        req: AccessRequest,
        spaces: Vec<String>,
        channel: Option<crate::ChannelKind>,
        now: i64,
    ) -> Result<Decision>;
    async fn refresh(&self, permit: Permit, now: i64) -> Result<()>;
    async fn check(&self, worker: String, report: AccessCheck) -> Result<Vec<LiveGrant>>;
    async fn advance(&self, now: i64) -> Result<Vec<Pending>>;
    async fn notified(&self, run: String) -> Result<bool>;
    async fn associate(&self, actor: Actor, login: VerifiedIdentity, unlink: bool) -> Result<()>;
    async fn verified_identity(&self, window: Window) -> Result<VerifiedIdentity>;
}

#[async_trait]
pub trait Providers: Send + Sync {
    fn base(&self) -> &str;
    fn list(&self, space: &str) -> Vec<Provider>;
    fn scopes(&self, id: &str) -> Result<Vec<String>>;
    fn exec(&self, id: &str) -> bool;
    fn channel(&self, id: &str) -> Option<crate::ChannelKind>;
    fn authorize_url(
        &self,
        id: &str,
        state: &str,
        verifier: &str,
        client: Option<&ClientCredentials>,
    ) -> Result<String>;
    async fn exchange(
        &self,
        id: &str,
        code: &str,
        verifier: &str,
        now: i64,
        client: Option<&ClientCredentials>,
    ) -> Result<Account>;
    async fn verify(&self, id: &str, token: &str) -> Result<Account>;
    async fn renew(
        &self,
        id: &str,
        account: &Account,
        now: i64,
        client: Option<&ClientCredentials>,
    ) -> Result<Account>;
}

pub fn invalid() -> DomainError {
    DomainError::Validation("Invalid or unavailable identity provider".into())
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoginOutcome {
    Opened,
    Approved,
    Rejected,
    Expired,
}
pub enum Notice {
    Invite {
        url: String,
        provider: Option<String>,
    },
    Confirm {
        association: Option<bool>,
        id: String,
        code: String,
    },
}
