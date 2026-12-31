//! JSON Schemas and limits of the worker channel.

use schemars::generate::SchemaSettings;
use serde_json::{Value, json};

use crate::delta::RunDelta;
use crate::dispatch::{DispatchResult, MediaParams, RunDispatchParams, UploadParams};
use crate::error::ErrorData;
use crate::events::{AppendParams, AppendResult, CanonicalEvent};
use crate::handshake::{
    HeartbeatParams, HelloParams, HelloResult, ReadyResult, ReconcileParams, ReconcileResult,
};
use crate::jsonrpc::RpcError;
use crate::limits::{MIN_CONTEXT_WINDOW, TOOL_PAYLOAD_BYTES};
use crate::notice::{InputPendingParams, RunAbortParams, SessionCloseParams, TakeInputParams};
use crate::prompt::{PrepareParams, PrepareResult};
use crate::reasoning::{REASONING_EFFORTS, ReasoningEffort};
use crate::snapshot::{
    Compaction, CompactionParams, SnapshotEntry, SnapshotParams, SnapshotResult,
};
use crate::tool::{ToolCallParams, ToolCallResult};

/// Exports a deterministic bundle for protocol consumers and validation.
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
        crate::process::Report,
        crate::process::Verdict,
        crate::process::Stop,
        CanonicalEvent,
        AppendParams,
        AppendResult,
        RunDelta,
        RunDispatchParams,
        DispatchResult,
        MediaParams,
        crate::dispatch::MediaListParams,
        crate::dispatch::AttachmentPage,
        UploadParams,
        ToolCallParams,
        crate::tool::HistoryResolveParams,
        crate::tool::AccessRequest,
        crate::tool::AccessReply,
        crate::tool::AccessCheck,
        crate::tool::HistoryTarget,
        ToolCallResult,
        PrepareParams,
        PrepareResult,
        SnapshotParams,
        SnapshotEntry,
        SnapshotResult,
        Compaction,
        CompactionParams,
        RunAbortParams,
        InputPendingParams,
        TakeInputParams,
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
