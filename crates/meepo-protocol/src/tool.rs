//! Shared tool declarations, activity categories and `tool.call`.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Public purpose of a command or delegation. It conveys intent, never a result.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Activity {
    InspectChanges,
    CheckHistory,
    CheckCi,
    InspectDatabase,
    InspectConcurrency,
    InspectApi,
    InspectTests,
    RunTests,
    Reproduce,
    CheckDependencies,
    Lint,
    Build,
    ReadDocs,
    CheckConfig,
    SearchFiles,
    CheckEnvironment,
    PrepareWorkspace,
    Cleanup,
    Research,
    AnalyzeData,
    VerifyEvidence,
    EditFiles,
    PrepareReport,
    Plan,
    Other,
}

impl Activity {
    pub fn parameter() -> schemars::Schema {
        let mut schema = schemars::schema_for!(Self);
        schema.remove("$schema");
        schema.remove("title");
        schema.insert(
            "description".into(),
            Value::from(
                "Choose the closest public activity for chat progress. Use 'other' if none fits.",
            ),
        );
        schema
    }
}

pub const READ: &str = "read";
pub const FIND: &str = "find";
pub const LS: &str = "ls";
pub const GREP: &str = "grep";
pub const LOCAL_READ_ONLY: [&str; 6] = ["read_instructions", READ, GREP, FIND, LS, "load_skill"];
pub const LOCAL: [&str; 15] = [
    "update_plan",
    "read_instructions",
    "load_skill",
    "download_attachment",
    READ,
    GREP,
    FIND,
    LS,
    "write",
    "edit",
    "bash",
    "process_list",
    "process_output",
    "process_stop",
    "fetch_url",
];
pub const REQUESTER: &str = "meepo_requester";
pub const RETRIEVAL: [&str; 3] = ["session_list", "session_search", "session_read"];
pub const COOPERATION: [&str; 5] = [
    "spawn_agent",
    "send_message",
    "list_agents",
    "wait_agent",
    "close_agent",
];
pub fn reserved(name: &str) -> bool {
    name == REQUESTER
        || RETRIEVAL.contains(&name)
        || COOPERATION.contains(&name)
        || LOCAL.contains(&name)
        || matches!(
            name,
            "im_send"
                | "create_background_task"
                | "ask_user_question"
                | "schedule_followup"
                | "schedule_update"
                | "schedule_resume"
                | "schedule_pause"
                | "finish_silently"
                | "schedule_list"
                | "schedule_delete"
                | "memory_read"
                | "memory_list"
                | "memory_search"
                | "memory_write"
                | "memory_delete"
                | "tool_search"
                | "tool_call"
                | "memory_edit"
        )
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ExtensionBinding {
    pub id: String,
    pub source: String,
    pub installation_id: String,
    pub export_name: String,
    pub generation: String,
    pub contract_digest: String,
    pub deferred: bool,
}

/// Whether a tool changes state; writes are made idempotent by the server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ToolEffect {
    Read,
    Write,
    External,
}

/// Which runs may call a tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ToolAvailability {
    SessionOnly,
    SessionAndTicket,
}

/// A server-hosted tool offered to one run, declared in `run.dispatch`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ServerToolSpec {
    pub name: String,
    pub description: String,
    /// JSON Schema of the arguments.
    pub parameters: Value,
    pub effect: ToolEffect,
    pub availability: ToolAvailability,
    pub upload: bool,
    pub binding: Option<ExtensionBinding>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct ToolCallParams {
    pub run_id: String,
    pub dispatch_epoch: u32,
    pub name: String,
    pub args: Value,
    pub binding_id: Option<String>,
    /// The model's tool call id; a retry reuses it and gets the first result back.
    pub idempotency_key: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ToolCallResult {
    pub result: Value,
}

/// Resolve a live conversation reference for local execution-history reads.
/// Without a reference only the calling Run's lease is checked.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HistoryResolveParams {
    pub run_id: String,
    pub dispatch_epoch: u32,
    pub session_ref: Option<String>,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct HistoryTarget {
    pub session_id: String,
    pub workspace_epoch: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Operation {
    Application,
    ApplicationStatus,
    Managed,
    Status,
    Wait,
    Exec,
}

#[derive(Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AccessRequest {
    pub run_id: String,
    pub dispatch_epoch: u32,
    pub provider: String,
    pub command: String,
    pub operation: Operation,
}

#[derive(Clone, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum AccessReply {
    ApplicationAvailable,
    Granted {
        grant: String,
        fields: std::collections::BTreeMap<String, String>,
    },
    Required,
    Binding {
        shared: bool,
        exec: bool,
    },
    Forbidden {
        reason: String,
    },
}

#[derive(Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AccessCheck {
    pub grants: Vec<String>,
    pub adapters: std::collections::BTreeMap<String, Vec<String>>,
}
