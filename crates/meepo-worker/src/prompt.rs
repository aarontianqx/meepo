//! Worker-local instructions and skills share the lifetime of the journal prefix.
use crate::link::Link;
use meepo_protocol::method::PromptPrepare;
use meepo_protocol::prompt::{PrepareParams, PrepareResult};
use std::path::PathBuf;

#[derive(Default, Clone, Debug)]
pub struct Sources {
    pub skill_dirs: Vec<PathBuf>,
    pub trusted_project_roots: Vec<PathBuf>,
    pub instructions_file: Option<PathBuf>,
}
mod runtime;
pub use runtime::{Instructions, Runtime};
/// The server's half of the prompt for the run; fails with the server's own message.
pub async fn prepare(link: &Link, run_id: &str, epoch: u32) -> Result<PrepareResult, String> {
    let params = PrepareParams {
        run_id: run_id.to_owned(),
        dispatch_epoch: epoch,
    };
    link.request_durable::<PromptPrepare>(&params)
        .await
        .map_err(|error| error.message)
}

/// Where the agent's final message goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delivery {
    /// A session: the reply appears in the chat window by itself.
    Chat,
    /// A ticket: the reply is recorded as the ticket's result.
    TicketResult,
}

impl Delivery {
    pub fn rule(self) -> &'static str {
        match self {
            Delivery::Chat => include_str!("../prompts/chat.md").trim(),
            Delivery::TicketResult => include_str!("../prompts/ticket.md").trim(),
        }
    }
}

pub fn context(prepared: &PrepareResult, text: &str) -> String {
    let mut parts = Vec::new();
    if let Some(window) = &prepared.window {
        let kind = if window.thread_id.is_some() {
            "thread"
        } else {
            "main"
        };
        let anchor = serde_json::json!({
            "platform": "feishu", "kind": kind,
            "chat_id": window.chat_id, "thread_id": window.thread_id,
            "reply_message_id": window.reply_message_id,
        });
        parts.push(format!("<current-window>{anchor}</current-window>"));
        parts.push(include_str!("../prompts/feishu.md").trim().to_owned());
    }
    if prepared.conditional {
        parts.push(include_str!("../prompts/conditional.md").trim().to_owned());
    }
    parts.push(text.into());
    parts.join("\n")
}

pub struct FinishSilently;
#[async_trait::async_trait]
impl meepo_agent::Tool for FinishSilently {
    fn terminal(&self) -> bool {
        true
    }
    fn spec(&self) -> meepo_agent::ToolSpec {
        meepo_agent::ToolSpec {
            name: "finish_silently".into(),
            description: "End this scheduled check without notifying the chat. \
                Use alone only when no update is needed. Report problems normally."
                .into(),
            parameters: serde_json::json!({
                "type":"object",
                "properties":{"summary":{"type":"string","minLength":1,"maxLength":500}},
                "required":["summary"],"additionalProperties":false
            }),
        }
    }
    async fn call(
        &self,
        _: &str,
        args: serde_json::Value,
        _: tokio_util::sync::CancellationToken,
    ) -> meepo_agent::ToolOutput {
        match args["summary"]
            .as_str()
            .filter(|s| !s.trim().is_empty() && s.chars().count() <= 500)
        {
            Some(s) => meepo_agent::ToolOutput {
                text: s.to_owned(),
                ..Default::default()
            },
            None => meepo_agent::ToolOutput {
                text: "Supply a nonempty summary up to 500 characters.".into(),
                is_error: true,
                ..Default::default()
            },
        }
    }
}
