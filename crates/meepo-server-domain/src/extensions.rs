//! Space-scoped selection of deployment-owned tools and durable invocation reservations.
use async_trait::async_trait;
use meepo_core::{DomainError, Run};
use meepo_protocol::tool::{ServerToolSpec, ToolCallParams};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
type Result<T> = std::result::Result<T, DomainError>;

#[derive(Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ExtensionView {
    pub degraded: bool,
    pub options: Vec<ExtensionOption>,
    pub bindings: Vec<BindingView>,
}
#[derive(Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ExtensionOption {
    pub alias: String,
    pub installation_id: String,
    pub export_name: String,
    pub source: String,
    pub version: String,
    pub allow_tickets: bool,
    pub accepts_key: bool,
}
#[derive(Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BindingView {
    pub alias: String,
    pub revision: u32,
    pub installation_id: Option<String>,
    pub export_name: Option<String>,
    pub has_key: bool,
    pub calls: u32,
    pub failures: u32,
    pub last_error: Option<String>,
    pub average_ms: u32,
    pub average_queue_ms: u32,
    pub truncated: u32,
}
#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BindingInput {
    pub alias: String,
    pub revision: u32,
    pub installation_id: Option<String>,
    pub export_name: Option<String>,
    pub credential: Option<String>,
    #[serde(default)]
    pub clear_credential: bool,
}
pub struct Selection {
    pub view: BindingView,
    pub key: Option<String>,
}
pub enum Reservation {
    New,
    Completed(Result<Value>),
}
#[async_trait]
pub trait ExtensionStore: Send + Sync {
    async fn recover_calls(&self) -> Result<()>;
    async fn selections(&self, space: &str, for_dispatch: bool) -> Result<Vec<Selection>>;
    async fn select(&self, space: &str, user: &str, input: BindingInput, now: i64) -> Result<()>;
    async fn reserve(&self, worker: &str, p: &ToolCallParams, now: i64) -> Result<Reservation>;
    async fn finish_call(
        &self,
        p: &ToolCallParams,
        outcome: &std::result::Result<Value, &'static str>,
        ms: i64,
        queued_ms: i64,
    ) -> Result<()>;
    async fn active_runs(&self) -> Result<Vec<(String, u32)>>;
}
#[async_trait]
pub trait ExtensionHost: Send + Sync {
    async fn view(&self, space: &str) -> Result<ExtensionView>;
    async fn update(&self, space: &str, user: &str, input: BindingInput) -> Result<()>;
    async fn dispatch(&self, run: &Run) -> Result<Vec<ServerToolSpec>>;
    async fn invoke(&self, worker: &str, p: &ToolCallParams) -> Result<Value>;
}
