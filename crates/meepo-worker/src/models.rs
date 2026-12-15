//! How a dispatch's model configuration becomes a model client.

use std::sync::Arc;

use meepo_agent::{Message, ModelClient, ModelEvent, ModelRequest, Part, Stop, Usage};
use meepo_model_genai::{Endpoint, GenaiClient, Protocol};
use meepo_protocol::dispatch::{ModelConfig, ModelKind};
use tokio::sync::mpsc;

/// Builds model clients from the configuration the server injects per dispatch.
pub trait ModelProvider: Send + Sync {
    /// A client for `config`, or the reason this worker cannot serve it.
    fn client(&self, config: &ModelConfig) -> Result<Arc<dyn ModelClient>, String>;
}

/// Reaches the dispatched model over its own protocol; the endpoint and key come with the
/// dispatch and are never kept.
pub struct ProviderModels;

impl ModelProvider for ProviderModels {
    fn client(&self, config: &ModelConfig) -> Result<Arc<dyn ModelClient>, String> {
        let protocol = match config.kind {
            ModelKind::Openai => Protocol::Openai,
            ModelKind::OpenaiResp => Protocol::OpenaiResp,
            ModelKind::Anthropic => Protocol::Anthropic,
            ModelKind::Gemini => Protocol::Gemini,
        };
        let client = GenaiClient::new(&Endpoint {
            protocol,
            base_url: config.base_url.clone(),
            api_key: config.api_key.clone(),
            model: config.model.clone(),
        })?;
        Ok(Arc::new(client))
    }
}

/// Answers every request by repeating the last user message. It keeps the worker useful before
/// real providers exist and gives deployments a model-free smoke test.
pub struct EchoModels;

impl ModelProvider for EchoModels {
    fn client(&self, _config: &ModelConfig) -> Result<Arc<dyn ModelClient>, String> {
        Ok(Arc::new(EchoModel))
    }
}

struct EchoModel;

impl ModelClient for EchoModel {
    fn stream(&self, request: ModelRequest) -> mpsc::Receiver<ModelEvent> {
        let last = request
            .messages
            .iter()
            .rev()
            .find_map(|message| match message {
                Message::User { parts } => parts.iter().find_map(|part| match part {
                    Part::Text { text } => Some(text.clone()),
                    _ => None,
                }),
                _ => None,
            });
        let text = format!("echo: {}", last.unwrap_or_default());
        let (tx, rx) = mpsc::channel(2);
        tokio::spawn(async move {
            let message = Message::Assistant {
                parts: vec![Part::Text { text }],
                origin: "echo".to_owned(),
            };
            let _ = tx
                .send(ModelEvent::Done {
                    message,
                    usage: Usage::default(),
                    stop: Stop::End,
                })
                .await;
        });
        rx
    }
}
