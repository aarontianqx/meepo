//! A stdio MCP server for the end-to-end tests: a few tools whose answers reveal what the
//! worker's MCP host did (the environment it passed, the idempotency key it attached).

use std::future::Future;
use std::sync::Arc;

use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, ListToolsResult,
    PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool,
};
use rmcp::service::{RequestContext, RoleServer};
use rmcp::transport::stdio;
use rmcp::{ErrorData, ServerHandler, ServiceExt};
use serde_json::json;

struct Fixture;

const TOOLS: [(&str, &str); 4] = [
    ("echo", "Returns the `text` argument."),
    ("env", "Reports two environment variables of this process."),
    ("key", "Returns the idempotency key of the call."),
    ("slow", "Never returns before it is cancelled."),
];

impl ServerHandler for Fixture {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
    }

    fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> impl Future<Output = Result<ListToolsResult, ErrorData>> + Send + '_ {
        let schema = Arc::new(
            json!({"type": "object", "properties": {"text": {"type": "string"}}})
                .as_object()
                .cloned()
                .unwrap_or_default(),
        );
        let tools = TOOLS
            .iter()
            .map(|(name, about)| Tool::new(*name, *about, schema.clone()))
            .collect();
        std::future::ready(Ok(ListToolsResult::with_all_items(tools)))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let said = match request.name.as_ref() {
            "echo" => request
                .arguments
                .and_then(|arguments| arguments.get("text")?.as_str().map(str::to_owned))
                .unwrap_or_default(),
            "env" => format!(
                "secret={} flag={}",
                std::env::var("MEEPO_TEST_SECRET").map_or("absent", |_| "present"),
                std::env::var("FIXTURE_FLAG").unwrap_or_default(),
            ),
            "key" => context
                .meta
                .0
                .0
                .get("meepoIdempotencyKey")
                .and_then(|key| key.as_str())
                .unwrap_or("none")
                .to_owned(),
            _ => {
                context.ct.cancelled().await;
                "cancelled".to_owned()
            }
        };
        Ok(CallToolResult::success(vec![ContentBlock::text(said)]).into())
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    Fixture.serve(stdio()).await?.waiting().await?;
    Ok(())
}
