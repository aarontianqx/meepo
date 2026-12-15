//! A server-hosted tool as the agent loop sees it: every call goes through `tool.call`.

use std::sync::Arc;

use async_trait::async_trait;
use meepo_agent::{Tool, ToolOutput, ToolSpec};
use meepo_protocol::method::ToolCall;
use meepo_protocol::tool::{ServerToolSpec, ToolCallParams};
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use crate::link::Link;

/// Forwards calls of one server-hosted tool for one run.
pub struct ServerToolProxy {
    pub declaration: ServerToolSpec,
    pub run_id: String,
    pub epoch: u32,
    pub link: Arc<Link>,
}

#[async_trait]
impl Tool for ServerToolProxy {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: self.declaration.name.clone(),
            description: self.declaration.description.clone(),
            parameters: self.declaration.parameters.clone(),
        }
    }

    async fn call(&self, call_id: &str, args: Value, cancel: CancellationToken) -> ToolOutput {
        let params = ToolCallParams {
            run_id: self.run_id.clone(),
            dispatch_epoch: self.epoch,
            name: self.declaration.name.clone(),
            args,
            // The model's call id is stable across retries, so the server returns the first
            // result instead of running a write twice.
            idempotency_key: call_id.to_owned(),
        };
        tokio::select! {
            () = cancel.cancelled() => ToolOutput { text: "aborted".to_owned(), is_error: true, ..ToolOutput::default() },
            reply = self.link.request_durable::<ToolCall>(&params) => match reply {
                Ok(reply) => ToolOutput { text: reply.result.to_string(), ..ToolOutput::default() },
                Err(error) => ToolOutput { text: error.message, is_error: true, ..ToolOutput::default() },
            },
        }
    }
}
