//! Typed method definitions: the name, params and result of every request and notification.

use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::delta::RunDelta;
use crate::dispatch::{DispatchResult, RunDispatchParams};
use crate::events::{AppendParams, AppendResult};
use crate::handshake::{
    HeartbeatParams, HelloParams, HelloResult, ReadyResult, ReconcileParams, ReconcileResult,
};
use crate::notice::{RunAbortParams, SessionCloseParams, TakeInputParams};
use crate::prompt::{PrepareParams, PrepareResult, RecordParams};
use crate::snapshot::{SnapshotParams, SnapshotResult};
use crate::tool::{ToolCallParams, ToolCallResult};

/// A request with a response.
pub trait Request {
    const METHOD: &'static str;
    type Params: Serialize + DeserializeOwned;
    type Result: Serialize + DeserializeOwned;
}

/// A fire-and-forget message.
pub trait Notification {
    const METHOD: &'static str;
    type Params: Serialize + DeserializeOwned;
}

macro_rules! request {
    ($name:ident, $method:literal, $params:ty, $result:ty) => {
        #[doc = concat!("The `", $method, "` request.")]
        pub struct $name;

        impl Request for $name {
            const METHOD: &'static str = $method;
            type Params = $params;
            type Result = $result;
        }
    };
}

macro_rules! notification {
    ($name:ident, $method:literal, $params:ty) => {
        #[doc = concat!("The `", $method, "` notification.")]
        pub struct $name;

        impl Notification for $name {
            const METHOD: &'static str = $method;
            type Params = $params;
        }
    };
}

// Worker to server.
request!(TakeInput, "run.takeInput", TakeInputParams, Vec<String>);
request!(Hello, "worker.hello", HelloParams, HelloResult);
request!(Reconcile, "run.reconcile", ReconcileParams, ReconcileResult);
request!(Ready, "worker.ready", crate::handshake::Empty, ReadyResult);
request!(
    Heartbeat,
    "worker.heartbeat",
    HeartbeatParams,
    std::collections::BTreeMap<String,u64>
);
request!(EventsAppend, "events.append", AppendParams, AppendResult);
request!(ToolCall, "tool.call", ToolCallParams, ToolCallResult);
request!(
    PromptPrepare,
    "prompt.prepare",
    PrepareParams,
    PrepareResult
);
request!(
    PromptRecord,
    "prompt.record",
    RecordParams,
    crate::handshake::Empty
);
request!(
    SessionCompaction,
    "session.compaction",
    crate::snapshot::CompactionParams,
    crate::handshake::Empty
);
request!(
    SessionSnapshot,
    "session.snapshot",
    SnapshotParams,
    SnapshotResult
);
notification!(Delta, "run.delta", RunDelta);

// Server to worker.
request!(
    RunDispatch,
    "run.dispatch",
    RunDispatchParams,
    DispatchResult
);
notification!(RunAbort, "run.abort", RunAbortParams);

notification!(SessionClose, "session.close", SessionCloseParams);
