//! The genai-backed model client and its stream driver.

use futures::StreamExt;
use genai::adapter::AdapterKind;
use genai::chat::{ChatOptions, ChatStreamEvent, ReasoningEffort};
use genai::resolver::{AuthData, Endpoint as GenaiEndpoint, ServiceTargetResolver};
use genai::{Client, ModelIden, ServiceTarget};
use meepo_agent::{Effort, ModelClient, ModelError, ModelEvent, ModelRequest};
use tokio::sync::mpsc;

use crate::errors::classify;
use crate::from_genai::completed;
use crate::to_genai::chat_request;

/// The wire protocol family of an endpoint.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Protocol {
    /// OpenAI Chat Completions, and the many services that copy it.
    Openai,
    /// OpenAI Responses.
    OpenaiResp,
    Anthropic,
    Gemini,
}

impl Protocol {
    /// The name recorded as a message's origin and on its opaque blocks.
    pub fn name(self) -> &'static str {
        match self {
            Protocol::Openai => "openai",
            Protocol::OpenaiResp => "openai_resp",
            Protocol::Anthropic => "anthropic",
            Protocol::Gemini => "gemini",
        }
    }

    fn adapter(self) -> AdapterKind {
        match self {
            Protocol::Openai => AdapterKind::OpenAI,
            Protocol::OpenaiResp => AdapterKind::OpenAIResp,
            Protocol::Anthropic => AdapterKind::Anthropic,
            Protocol::Gemini => AdapterKind::Gemini,
        }
    }
}

/// Where and how to reach one model.
#[derive(Clone)]
pub struct Endpoint {
    pub protocol: Protocol,
    pub base_url: String,
    pub api_key: String,
    pub model: String,
}

/// A model reached over HTTPS with server-sent events.
pub struct GenaiClient {
    client: Client,
    protocol: Protocol,
    model: String,
}

impl GenaiClient {
    /// Builds a client for `endpoint`; no request is made yet.
    pub fn new(endpoint: &Endpoint) -> Result<GenaiClient, String> {
        let adapter = endpoint.protocol.adapter();
        // genai appends paths to the base URL, so it must end with a slash.
        let base_url = if endpoint.base_url.ends_with('/') {
            endpoint.base_url.clone()
        } else {
            format!("{}/", endpoint.base_url)
        };
        let api_key = endpoint.api_key.clone();
        let resolver = ServiceTargetResolver::from_resolver_fn(
            move |target: ServiceTarget| -> Result<ServiceTarget, genai::resolver::Error> {
                Ok(ServiceTarget {
                    endpoint: GenaiEndpoint::from_owned(base_url.clone()),
                    auth: AuthData::from_single(api_key.clone()),
                    model: ModelIden::new(adapter, target.model.model_name),
                })
            },
        );
        // Only transport is shared. A resolver captures credentials for this dispatch.
        static HTTP: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
        let transport = match HTTP.get() {
            Some(http) => http.clone(),
            None => {
                let http = genai::WebConfig::default()
                    .apply_to_builder(reqwest::Client::builder())
                    .build()
                    .map_err(|e| format!("cannot build model transport: {e}"))?;
                HTTP.get_or_init(|| http).clone()
            }
        };
        let client = Client::builder()
            .with_reqwest(transport)
            .with_service_target_resolver(resolver)
            .build()
            .map_err(|error| format!("cannot build the model client: {error}"))?;
        Ok(GenaiClient {
            client,
            protocol: endpoint.protocol,
            model: endpoint.model.clone(),
        })
    }
}

impl ModelClient for GenaiClient {
    fn identity(&self) -> String {
        format!("{}:{}", self.protocol.name(), self.model)
    }

    fn stream(&self, request: ModelRequest) -> mpsc::Receiver<ModelEvent> {
        let (tx, rx) = mpsc::channel(32);
        let (client, protocol, model) = (self.client.clone(), self.protocol, self.model.clone());
        tokio::spawn(async move {
            drive(&client, protocol, &model, request, &tx).await;
        });
        rx
    }
}

/// Forwards one response to `tx`, ending with exactly one `Done` or `Failed`. Returns early,
/// dropping the upstream stream and with it the HTTP request, when the receiver is dropped.
async fn drive(
    client: &Client,
    protocol: Protocol,
    model: &str,
    request: ModelRequest,
    tx: &mpsc::Sender<ModelEvent>,
) {
    let options = chat_options(&request);
    let chat_request = chat_request(protocol, request);
    let started = tokio::select! {
        () = tx.closed() => return,
        started = client.exec_chat_stream(model, chat_request, Some(&options)) => started,
    };
    let mut stream = match started {
        Ok(response) => response.stream,
        Err(error) => {
            let _ = tx.send(ModelEvent::Failed(classify(&error))).await;
            return;
        }
    };
    loop {
        let next = tokio::select! {
            () = tx.closed() => return,
            next = stream.next() => next,
        };
        let event = match next {
            Some(Ok(ChatStreamEvent::Chunk(chunk))) => ModelEvent::TextDelta(chunk.content),
            Some(Ok(ChatStreamEvent::ReasoningChunk(chunk))) => {
                ModelEvent::ReasoningDelta(chunk.content)
            }
            // Calls are assembled by genai and read once, from the final event.
            Some(Ok(ChatStreamEvent::ToolCallChunk(_))) => ModelEvent::Progress,
            Some(Ok(
                ChatStreamEvent::Start
                | ChatStreamEvent::ThoughtSignatureChunk(_)
                | ChatStreamEvent::Heartbeat,
            )) => continue,
            Some(Ok(ChatStreamEvent::End(end))) => completed(protocol, end),
            Some(Err(error)) => ModelEvent::Failed(classify(&error)),
            // A provider that drops the connection mid-answer ends the stream without an error
            // and without an `End`; taking that for a finished answer would keep half of it.
            None => ModelEvent::Failed(ModelError::Truncated),
        };
        let last = matches!(event, ModelEvent::Done { .. } | ModelEvent::Failed(_));
        if tx.send(event).await.is_err() || last {
            return;
        }
    }
}

fn chat_options(request: &ModelRequest) -> ChatOptions {
    let mut options = ChatOptions::default()
        .with_capture_usage(true)
        .with_capture_content(true)
        .with_capture_tool_calls(true)
        .with_capture_reasoning_content(true);
    if let Some(max_output) = request.max_output {
        options = options.with_max_tokens(max_output);
    }
    if let Some(effort) = request.effort {
        options = options.with_reasoning_effort(match effort {
            Effort::Low => ReasoningEffort::Low,
            Effort::High => ReasoningEffort::High,
            Effort::Max => ReasoningEffort::Max,
        });
    }
    options
}
