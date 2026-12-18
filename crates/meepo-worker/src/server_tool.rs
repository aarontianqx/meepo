//! A server-hosted tool as the agent loop sees it: binary uploads travel over HTTP.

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
    pub media: Arc<crate::media::MediaClient>,
    pub task_dir: std::path::PathBuf,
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
            binding_id: self.declaration.binding.as_ref().map(|b| b.id.clone()),
            run_id: self.run_id.clone(),
            dispatch_epoch: self.epoch,
            name: self.declaration.name.clone(),
            args,
            // The model's call id is stable across retries, so the server returns the first
            // result instead of running a write twice.
            idempotency_key: call_id.to_owned(),
        };
        let invoke = async {
            if self.declaration.upload && params.args.get("filePath").is_some() {
                self.media.send(&params, &self.task_dir).await
            } else {
                self.link
                    .request_durable::<ToolCall>(&params)
                    .await
                    .map_err(|error| error.message)
            }
        };
        tokio::select! {
            () = cancel.cancelled() => ToolOutput { text: "aborted".to_owned(), is_error: true, ..ToolOutput::default() },
            reply = invoke => match reply {
                Ok(reply) => ToolOutput { text: reply.result.to_string(), ..ToolOutput::default() },
                Err(error) => ToolOutput { text: error, is_error: true, ..ToolOutput::default() },
            },
        }
    }
}
