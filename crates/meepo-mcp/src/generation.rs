//! One generation of MCP connections: connected all-or-nothing, shared by reference.

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use std::time::Duration;

use meepo_agent::Tool;
use rmcp::service::{Peer, RoleClient, RunningService};
use rmcp::transport::{
    StreamableHttpClientTransport, TokioChildProcess,
    streamable_http_client::StreamableHttpClientTransportConfig,
};
use rmcp::{ServiceError, ServiceExt};
use serde_json::Value;

use crate::config::{ConfigError, McpConfig, ServerConfig, Transport, validate};
use crate::tool::McpTool;

type Service = RunningService<RoleClient, ()>;

/// Why a generation could not be built.
#[derive(Debug, thiserror::Error)]
pub enum McpError {
    #[error(transparent)]
    Config(#[from] ConfigError),
    #[error("MCP server `{server}` failed: {reason}")]
    Server { server: String, reason: String },
    #[error("MCP server `{server}` did not answer within {seconds} s")]
    Timeout { server: String, seconds: u64 },
    #[error("MCP tools collide after name normalization: {0}")]
    Collision(String),
}

/// The connections of a generation. They close when the last owner lets go: the generation
/// itself or any tool taken from it.
pub(crate) struct Connections {
    _services: Vec<Service>,
}

/// A tool of a connected server, as discovered.
#[derive(Clone)]
pub(crate) struct Remote {
    /// The name the model sees: `mcp__<server>__<tool>` with unusual characters replaced.
    pub local_name: String,
    /// The name the server knows the tool by.
    pub remote_name: String,
    pub description: String,
    pub schema: Value,
    pub peer: Peer<RoleClient>,
    pub call_timeout: Duration,
}

/// A set of connected servers and their tools. Cloning shares the connections.
#[derive(Clone)]
pub struct Generation {
    connections: Arc<Connections>,
    tools: Vec<Remote>,
}

impl Generation {
    /// A generation without servers.
    pub fn empty() -> Generation {
        Generation {
            connections: Arc::new(Connections {
                _services: Vec::new(),
            }),
            tools: Vec::new(),
        }
    }

    /// Connects every server of `config` and discovers its tools. Either all of them work or
    /// nothing is kept: a failure closes what was opened.
    pub async fn connect(config: &McpConfig) -> Result<Generation, McpError> {
        validate(config)?;
        let mut services = Vec::new();
        let mut tools = Vec::new();
        for (name, server) in config {
            let (service, found) = connect_one(name, server).await?;
            services.push(service);
            tools.extend(found);
        }
        Generation::assemble(services, tools)
    }

    pub fn exports(&self) -> impl Iterator<Item = &str> {
        self.tools.iter().map(|t| t.remote_name.as_str())
    }

    fn assemble(services: Vec<Service>, tools: Vec<Remote>) -> Result<Generation, McpError> {
        let mut seen = BTreeSet::new();
        for tool in &tools {
            if !seen.insert(tool.local_name.as_str()) {
                return Err(McpError::Collision(tool.local_name.clone()));
            }
        }
        Ok(Generation {
            connections: Arc::new(Connections {
                _services: services,
            }),
            tools,
        })
    }

    /// The names of the tools, sorted.
    pub fn tool_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self.tools.iter().map(|t| t.local_name.clone()).collect();
        names.sort();
        names
    }

    /// The tools as agent tools. `idempotency_key`, set on ticket attempts, travels with every
    /// call so a server can tell a repeated attempt from a new effect. Each tool keeps the
    /// connections of this generation open for as long as it lives.
    pub fn tools(&self, idempotency_key: Option<&str>) -> Vec<Arc<dyn Tool>> {
        self.tools
            .iter()
            .map(|remote| {
                Arc::new(McpTool::new(
                    remote.clone(),
                    idempotency_key.map(str::to_owned),
                    self.connections.clone(),
                )) as Arc<dyn Tool>
            })
            .collect()
    }
}

/// Connects one server and lists its tools, all within the connection timeout.
async fn connect_one(
    name: &str,
    server: &ServerConfig,
) -> Result<(Service, Vec<Remote>), McpError> {
    let fail = |reason: String| McpError::Server {
        server: name.to_owned(),
        reason,
    };
    let limit = server.connect_timeout();
    let attempt = async {
        let service = match server.transport(name)? {
            Transport::Stdio { command, args, env } => {
                let mut process = tokio::process::Command::new(command);
                if let Some(dir) = &server.cwd {
                    process.current_dir(dir);
                }
                process
                    .args(args)
                    .env_clear()
                    .envs(
                        std::env::vars()
                            .filter(|(key, _)| !server.isolated && !key.starts_with("MEEPO_")),
                    )
                    .envs(env);
                let (transport, _) = TokioChildProcess::builder(process)
                    .max_line_length(1024 * 1024)
                    .stderr(std::process::Stdio::null())
                    .spawn()
                    .map_err(|error| fail(format!("cannot start `{command}`: {error}")))?;
                ().serve(transport).await.map_err(|e| fail(e.to_string()))?
            }
            Transport::Http { url, headers } => {
                let mut custom = HashMap::new();
                for (key, value) in headers {
                    let key = http::HeaderName::from_bytes(key.as_bytes())
                        .map_err(|e| fail(format!("header name `{key}`: {e}")))?;
                    let value = http::HeaderValue::from_str(value)
                        .map_err(|e| fail(format!("header value of `{key}`: {e}")))?;
                    custom.insert(key, value);
                }
                let config = StreamableHttpClientTransportConfig::with_uri(url)
                    .custom_headers(custom)
                    .max_sse_event_size(1024 * 1024)
                    .max_json_response_size(1024 * 1024)
                    .max_error_response_size(4096);
                let client = reqwest::Client::builder()
                    .redirect(reqwest::redirect::Policy::none())
                    .build()
                    .map_err(|_| fail("HTTP client unavailable".into()))?;
                let transport = StreamableHttpClientTransport::with_client(client, config);
                ().serve(transport).await.map_err(|e| fail(e.to_string()))?
            }
        };
        let found = list_tools(name, &service, server.call_timeout())
            .await
            .map_err(|e| fail(e.to_string()))?;
        Ok::<_, McpError>((service, found))
    };
    tokio::time::timeout(limit, attempt)
        .await
        .map_err(|_| McpError::Timeout {
            server: name.to_owned(),
            seconds: limit.as_secs(),
        })?
}

/// The tools a connected server offers.
async fn list_tools(
    server: &str,
    service: &Service,
    call_timeout: Duration,
) -> Result<Vec<Remote>, ServiceError> {
    let peer = service.peer().clone();
    Ok(peer
        .list_all_tools()
        .await?
        .into_iter()
        .map(|tool| Remote {
            local_name: format!("mcp__{server}__{}", normalized(&tool.name)),
            description: tool
                .description
                .as_deref()
                .map_or_else(|| tool.name.to_string(), str::to_owned),
            schema: Value::Object((*tool.input_schema).clone()),
            remote_name: tool.name.into_owned(),
            peer: peer.clone(),
            call_timeout,
        })
        .collect())
}

/// Tool names reach providers that accept only letters, digits, `_` and `-`.
fn normalized(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::future::Future;
    use std::sync::Arc;
    use std::time::Duration;

    use rmcp::ServerHandler;
    use rmcp::model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, ListToolsResult,
        PaginatedRequestParams, ServerCapabilities, ServerConfig as ServerInfo,
        Tool as McpToolInfo,
    };
    use rmcp::service::{RequestContext, RoleServer};
    use serde_json::json;
    use tokio_util::sync::CancellationToken;

    use super::*;

    /// A server with a few tools of different behavior, spoken to over an in-memory pipe.
    struct Fixture {
        names: Vec<&'static str>,
    }

    impl ServerHandler for Fixture {
        fn get_info(&self) -> ServerInfo {
            ServerInfo::new(ServerCapabilities::builder().enable_tools().build())
        }

        fn list_tools(
            &self,
            _request: Option<PaginatedRequestParams>,
            _context: RequestContext<RoleServer>,
        ) -> impl Future<Output = Result<ListToolsResult, rmcp::ErrorData>> + Send + '_ {
            let schema = Arc::new(
                json!({"type": "object"})
                    .as_object()
                    .cloned()
                    .unwrap_or_default(),
            );
            let tools = self
                .names
                .iter()
                .map(|name| McpToolInfo::new(*name, format!("the {name} tool"), schema.clone()))
                .collect();
            std::future::ready(Ok(ListToolsResult::with_all_items(tools)))
        }

        async fn call_tool(
            &self,
            request: CallToolRequestParams,
            context: RequestContext<RoleServer>,
        ) -> Result<CallToolResponse, rmcp::ErrorData> {
            let result = match request.name.as_ref() {
                "slow" => {
                    context.ct.cancelled().await;
                    CallToolResult::error(vec![ContentBlock::text("cancelled")])
                }
                "broken" => CallToolResult::error(vec![ContentBlock::text("it broke")]),
                "key" => {
                    let key = context
                        .meta
                        .0
                        .0
                        .get("meepoIdempotencyKey")
                        .and_then(|key| key.as_str())
                        .unwrap_or("none")
                        .to_owned();
                    CallToolResult::success(vec![ContentBlock::text(key)])
                }
                _ => {
                    let said = request
                        .arguments
                        .and_then(|a| a.get("text").and_then(|t| t.as_str().map(str::to_owned)))
                        .unwrap_or_default();
                    CallToolResult::success(vec![ContentBlock::text(said)])
                }
            };
            Ok(result.into())
        }
    }

    /// A generation of one fixture server named `name`, plus the server task that ends when its
    /// connection closes.
    async fn generation(
        name: &str,
        tools: Vec<&'static str>,
    ) -> (Result<Generation, McpError>, tokio::task::JoinHandle<()>) {
        let (server_io, client_io) = tokio::io::duplex(8192);
        let server = tokio::spawn(async move {
            if let Ok(running) = (Fixture { names: tools }).serve(server_io).await {
                let _ = running.waiting().await;
            }
        });
        let service = ().serve(client_io).await.unwrap();
        let found = list_tools(name, &service, Duration::from_secs(5))
            .await
            .unwrap();
        (Generation::assemble(vec![service], found), server)
    }

    async fn call(tool: &Arc<dyn Tool>, args: Value) -> meepo_agent::ToolOutput {
        tool.call("c1", args, CancellationToken::new()).await
    }

    fn by_name(tools: &[Arc<dyn Tool>], name: &str) -> Arc<dyn Tool> {
        tools
            .iter()
            .find(|tool| tool.spec().name == name)
            .unwrap()
            .clone()
    }

    #[test]
    fn unusual_characters_in_a_tool_name_become_underscores() {
        assert_eq!(normalized("read file.v2"), "read_file_v2");
        assert_eq!(normalized("ok-name_1"), "ok-name_1");
    }

    #[tokio::test]
    async fn tools_are_named_after_their_server_and_call_through() {
        let (generation, _server) = generation("docs", vec!["echo", "read file"]).await;
        let generation = generation.unwrap();
        assert_eq!(
            generation.tool_names(),
            ["mcp__docs__echo", "mcp__docs__read_file"]
        );
        let tools = generation.tools(None);
        let echo = by_name(&tools, "mcp__docs__echo");
        assert_eq!(echo.spec().description, "the echo tool");
        let output = call(&echo, json!({"text": "hi"})).await;
        assert!(!output.is_error);
        assert!(output.text.contains("hi"), "{}", output.text);
    }

    #[tokio::test]
    async fn a_failing_tool_is_an_error_result_not_a_lost_call() {
        let (generation, _server) = generation("s", vec!["broken"]).await;
        let tools = generation.unwrap().tools(None);
        let output = call(&tools[0], json!({})).await;
        assert!(output.is_error);
        assert!(output.text.contains("it broke"));
    }

    #[tokio::test]
    async fn the_idempotency_key_of_a_ticket_attempt_reaches_the_server() {
        let (generation, _server) = generation("s", vec!["key"]).await;
        let generation = generation.unwrap();
        let with = generation.tools(Some("t1-2"));
        assert!(call(&with[0], json!({})).await.text.contains("t1-2"));
        let without = generation.tools(None);
        assert!(call(&without[0], json!({})).await.text.contains("none"));
    }

    #[tokio::test]
    async fn arguments_that_are_not_an_object_are_refused_before_the_server_sees_them() {
        let (generation, _server) = generation("s", vec!["echo"]).await;
        let tools = generation.unwrap().tools(None);
        let output = call(&tools[0], json!([1, 2])).await;
        assert!(output.is_error);
        assert!(output.text.contains("JSON object"));
    }

    #[tokio::test]
    async fn cancelling_stops_a_call_that_would_not_return() {
        let (generation, _server) = generation("s", vec!["slow"]).await;
        let tools = generation.unwrap().tools(None);
        let cancel = CancellationToken::new();
        let tool = tools[0].clone();
        let token = cancel.clone();
        let call = tokio::spawn(async move { tool.call("c", json!({}), token).await });
        tokio::time::sleep(Duration::from_millis(100)).await;
        cancel.cancel();
        let output = tokio::time::timeout(Duration::from_secs(2), call)
            .await
            .unwrap()
            .unwrap();
        assert!(output.is_error);
        assert_eq!(output.text, "aborted");
    }

    #[tokio::test]
    async fn names_that_collide_after_normalization_fail_the_generation() {
        let (generation, _server) = generation("s", vec!["a b", "a.b"]).await;
        assert!(matches!(generation, Err(McpError::Collision(name)) if name == "mcp__s__a_b"));
    }

    #[tokio::test]
    async fn connections_close_when_the_last_holder_lets_go() {
        let (generation, server) = generation("s", vec!["echo"]).await;
        let generation = generation.unwrap();
        let tools = generation.tools(None);
        drop(generation);
        // A tool taken earlier still works: it keeps the connections open.
        assert!(!call(&tools[0], json!({"text": "x"})).await.is_error);
        assert!(!server.is_finished());
        drop(tools);
        tokio::time::timeout(Duration::from_secs(2), server)
            .await
            .unwrap()
            .unwrap();
    }
}
