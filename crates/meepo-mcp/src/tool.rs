//! One MCP tool as the agent loop sees it.

use std::sync::Arc;

use async_trait::async_trait;
use meepo_agent::{Tool, ToolOutput, ToolSpec};
use rmcp::model::{CallToolRequestParams, CallToolResult, MetaObject, RequestMetaObject};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::generation::{Connections, Remote};

/// A tool of an MCP server. Holding it keeps the connections of its generation open.
pub(crate) struct McpTool {
    remote: Remote,
    idempotency_key: Option<String>,
    _connections: Arc<Connections>,
}

impl McpTool {
    pub(crate) fn new(
        remote: Remote,
        idempotency_key: Option<String>,
        connections: Arc<Connections>,
    ) -> McpTool {
        McpTool {
            remote,
            idempotency_key,
            _connections: connections,
        }
    }

    fn request(&self, args: Value) -> Result<CallToolRequestParams, String> {
        let mut params = CallToolRequestParams::new(self.remote.remote_name.clone());
        match args {
            Value::Object(arguments) => params = params.with_arguments(arguments),
            Value::Null => {}
            _ => return Err("the arguments must be a JSON object".to_owned()),
        }
        if let Some(key) = &self.idempotency_key {
            let mut meta = MetaObject::new();
            meta.0.insert("meepoIdempotencyKey".to_owned(), json!(key));
            params.meta = Some(RequestMetaObject(meta));
        }
        Ok(params)
    }
}

#[async_trait]
impl Tool for McpTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: self.remote.local_name.clone(),
            description: self.remote.description.clone(),
            parameters: self.remote.schema.clone(),
        }
    }

    async fn call(&self, _call_id: &str, args: Value, cancel: CancellationToken) -> ToolOutput {
        let params = match self.request(args) {
            Ok(params) => params,
            Err(message) => return failure(message),
        };
        let limit = self.remote.call_timeout;
        tokio::select! {
            () = cancel.cancelled() => failure("aborted".to_owned()),
            outcome = tokio::time::timeout(limit, self.remote.peer.call_tool(params)) => match outcome {
                Err(_) => failure(format!("the MCP server did not answer within {} s", limit.as_secs())),
                Ok(Err(error)) => failure(error.to_string()),
                Ok(Ok(result)) => output(&result),
            },
        }
    }
}

/// What the model reads of a result: the content blocks as JSON, or the structured content when
/// there are none.
fn output(result: &CallToolResult) -> ToolOutput {
    let value = if !result.content.is_empty() {
        serde_json::to_string(&result.content)
    } else if let Some(structured) = &result.structured_content {
        serde_json::to_string(structured)
    } else {
        serde_json::to_string(result)
    };
    ToolOutput {
        text: value.unwrap_or_default(),
        is_error: result.is_error == Some(true),
        ..ToolOutput::default()
    }
}

fn failure(text: String) -> ToolOutput {
    ToolOutput {
        text,
        is_error: true,
        ..ToolOutput::default()
    }
}
