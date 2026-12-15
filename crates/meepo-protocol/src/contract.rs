//! The generated contract: JSON Schemas of every wire type plus the constants the console
//! imports at runtime.

use schemars::generate::SchemaSettings;
use serde_json::{Value, json};

use crate::delta::RunDelta;
use crate::dispatch::{DispatchResult, MediaParams, RunDispatchParams};
use crate::error::ErrorData;
use crate::events::{AppendParams, AppendResult, CanonicalEvent};
use crate::handshake::{
    HeartbeatParams, HelloParams, HelloResult, ReadyResult, ReconcileParams, ReconcileResult,
};
use crate::jsonrpc::RpcError;
use crate::limits::{MIN_CONTEXT_WINDOW, TOOL_PAYLOAD_BYTES};
use crate::notice::{RunAbortParams, RunSteerParams, SessionCloseParams};
use crate::prompt::{PrepareParams, PrepareResult, PromptSnapshot, RecordParams};
use crate::reasoning::{REASONING_EFFORTS, ReasoningEffort};
use crate::snapshot::{
    Compaction, CompactionParams, SnapshotEntry, SnapshotParams, SnapshotResult,
};
use crate::tool::{ToolCallParams, ToolCallResult};

/// Builds `{ definitions: { Name: JSON Schema }, constants: { NAME: value } }` for the TypeScript
/// generator. Definitions are sorted so the generated files diff cleanly.
pub fn contract() -> Value {
    let mut generator = SchemaSettings::draft2020_12().into_generator();
    macro_rules! register {
        ($($ty:ty),* $(,)?) => { $( generator.subschema_for::<$ty>(); )* };
    }
    register!(
        ReasoningEffort,
        RpcError,
        ErrorData,
        HelloParams,
        HelloResult,
        ReconcileParams,
        ReconcileResult,
        ReadyResult,
        HeartbeatParams,
        CanonicalEvent,
        AppendParams,
        AppendResult,
        RunDelta,
        RunDispatchParams,
        DispatchResult,
        MediaParams,
        ToolCallParams,
        ToolCallResult,
        PrepareParams,
        PrepareResult,
        PromptSnapshot,
        RecordParams,
        SnapshotParams,
        SnapshotEntry,
        SnapshotResult,
        Compaction,
        CompactionParams,
        RunAbortParams,
        RunSteerParams,
        SessionCloseParams,
    );
    json!({
        "definitions": generator.take_definitions(true),
        "constants": {
            "REASONING_EFFORTS": REASONING_EFFORTS,
            "MIN_CONTEXT_WINDOW": MIN_CONTEXT_WINDOW,
            "TOOL_PAYLOAD_BYTES": TOOL_PAYLOAD_BYTES,
        },
    })
}
