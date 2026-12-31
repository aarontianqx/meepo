//! Server event sources use durable business keys independent of the session journal.
use async_trait::async_trait;
use meepo_core::{DomainError, Run};
use meepo_protocol::tool::{ServerToolSpec, ToolCallParams};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
pub type Result<T> = std::result::Result<T, DomainError>;

#[derive(Clone, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct EventSource {
    pub id: String,
    pub mode: String,
    pub audience: String,
    pub revision: i64,
    pub pending: i64,
    pub incomplete: i64,
    pub recent: Vec<DeliveryView>,
}
#[derive(Clone, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct DeliveryView {
    pub route: String,
    pub session_id: Option<String>,
    pub run_id: Option<String>,
    pub status: String,
    pub created_at: i64,
}
#[derive(Clone, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EventUpdate {
    pub id: String,
    pub mode: String,
    pub audience: String,
    pub revision: i64,
}
#[derive(Clone)]
pub struct Source {
    pub id: String,
    pub space: String,
    pub namespace: String,
}
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Audience {
    Assigned,
    Member,
    Reference,
}
#[derive(Clone)]
pub struct Grant {
    pub source: Source,
    pub revision: i64,
    pub audience: Audience,
    pub route: Option<String>,
}
#[derive(Clone)]
pub struct Operation {
    pub source: Source,
    pub input: Value,
    pub now: i64,
    pub request: Request,
}
#[derive(Clone)]
pub enum Request {
    Ingress {
        path: String,
    },
    Tick,
    Tool {
        worker: String,
        export: String,
        params: Box<ToolCallParams>,
        grant: Grant,
    },
}
#[async_trait]
pub trait EventStore: Send + Sync {
    async fn install(&self, source: Source) -> Result<()>;
    async fn sources(
        &self,
        space: &str,
        update: Option<(String, EventUpdate)>,
    ) -> Result<Vec<EventSource>>;
    async fn grant(&self, source: Source, run: &Run) -> Result<Option<Grant>>;
    async fn apply(&self, op: Operation) -> Result<Value>;
}
#[async_trait]
pub trait Events: Send + Sync {
    async fn ingress(
        &self,
        id: &str,
        path: &str,
        token: &str,
        key: Option<String>,
        body: Value,
    ) -> Result<()>;
    async fn sources(
        &self,
        space: &str,
        update: Option<(String, EventUpdate)>,
    ) -> Result<Vec<EventSource>>;
    async fn dispatch(&self, run: &Run) -> Result<Vec<ServerToolSpec>>;
    async fn invoke(&self, worker: &str, p: &ToolCallParams) -> Result<Value>;
}
impl Grant {
    pub fn permits(&self, required: Audience) -> bool {
        match self.audience {
            Audience::Assigned => true,
            Audience::Member => required != Audience::Assigned,
            Audience::Reference => required == Audience::Reference,
        }
    }
}
