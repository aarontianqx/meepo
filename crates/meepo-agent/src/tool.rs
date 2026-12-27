//! The contract between the loop and a tool.

use async_trait::async_trait;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use crate::model::ToolSpec;

/// What a tool hands back to the model.
#[derive(Default)]
pub struct ToolOutput {
    /// Byte boundary before local-only material in text.
    pub public_bytes: Option<usize>,
    pub text: String,
    pub is_error: bool,
    /// Pictures the model should see with the result. Providers take images only in user
    /// messages, so the loop delivers them in one that follows the step's results.
    pub images: Vec<ToolImage>,
}

/// An encoded image a tool produced.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolImage {
    pub mime: String,
    /// Base64 of the encoded bytes.
    pub data: String,
}

/// A tool the model can call; `call_id` is the model's id for this call, stable across retries.
/// It must stop promptly when `cancel` fires; the loop waits for it.
#[async_trait]
pub trait Tool: Send + Sync {
    /// A successful call ends this turn. Such tools must be invoked alone.
    fn terminal(&self) -> bool {
        false
    }

    /// Keys which must not also appear in another call of the same parallel batch.
    fn exclusive(&self, _args: &Value) -> Vec<String> {
        vec![]
    }

    /// What the model is told about this tool.
    fn spec(&self) -> ToolSpec;

    async fn call(&self, call_id: &str, args: Value, cancel: CancellationToken) -> ToolOutput;
}
