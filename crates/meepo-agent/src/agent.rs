//! The turn loop: model request, tool execution, journal.

mod compaction;

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use futures::future::join_all;
use serde_json::Value;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::journal::{Journal, JournalError};
use crate::message::{Image, Message, Part};
use crate::model::{
    Effort, ModelClient, ModelError, ModelEvent, ModelRequest, Stop, ToolSpec, Usage,
};
use crate::tool::{Tool, ToolOutput};
pub use compaction::{CarryOver, SummaryError, conversation_text, summarize_chunk};

/// Answer recorded for a tool call whose result was lost to a crash.
const UNKNOWN_OUTCOME: &str =
    "[tool outcome unknown: the worker stopped before a result was recorded]";

/// A failed model request is retried this many times before the turn fails.
const MAX_REQUEST_RETRIES: usize = 3;

/// Waits before the retries of a request the provider rejected as transient, unless the provider
/// names a delay itself.
const RETRY_BACKOFF: [Duration; MAX_REQUEST_RETRIES] = [
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(4),
];

/// A provider-requested delay longer than this fails the turn instead of holding the slot.
const MAX_RETRY_DELAY: Duration = Duration::from_secs(60);

/// What the loop announces. Every event except `TextDelta` is emitted only after the journal
/// holds what it announces.
#[derive(Debug, Clone, PartialEq)]
pub enum AgentEvent {
    /// A fragment of the response being streamed; lossy and never journaled.
    TextDelta(String),
    /// A fragment of the model's reasoning; lossy and never journaled.
    ReasoningDelta(String),
    /// The complete assistant message of one model response.
    Assistant {
        message: Message,
        usage: Usage,
        journal_entries: usize,
    },
    /// The result of one tool call (always a `Message::ToolResult`).
    ToolResult {
        message: Message,
        journal_entries: usize,
    },
    /// Older history was replaced by `note`; the last `kept` messages stay verbatim.
    Compacted { note: Message, kept: usize },
    /// A truncated stream is being requested again.
    Retried,
}

/// Where the loop announces events. `emit` may take as long as it needs: the loop does not start
/// the next step until it returns, which is how a caller makes events durable before work goes on.
#[async_trait]
pub trait EventSink: Send {
    async fn emit(&mut self, event: AgentEvent);
}

/// Any closure is a sink that never waits.
#[async_trait]
impl<F: FnMut(AgentEvent) + Send> EventSink for F {
    async fn emit(&mut self, event: AgentEvent) {
        self(event);
    }
}

/// How a turn ended.
#[derive(Debug, PartialEq)]
pub enum Outcome {
    Completed,
    Cancelled,
    Failed(String),
}

/// What stays the same across the turns of one agent.
#[derive(Clone, Debug)]
pub struct AgentSettings {
    pub system: String,
    pub effort: Option<Effort>,
    /// Upper bound on the tokens one model response may generate.
    pub max_output: u32,
}

/// One session's agent: its conversation, journal, tools and model.
pub struct Agent {
    model: Arc<dyn ModelClient>,
    tools: HashMap<String, Arc<dyn Tool>>,
    /// Sorted by name, so the request prefix is byte-stable and the provider cache stays warm.
    tool_specs: Vec<ToolSpec>,
    discovery: Option<Arc<crate::Discovery>>,
    settings: AgentSettings,
    usage: Usage,
    journal: Journal,
    messages: Vec<Message>,
    context_window_tokens: u64,
    steer: mpsc::UnboundedReceiver<String>,
    /// What the last complete response said the context held; none after a resume or compaction.
    reported: Option<Reported>,
    carry_over: Option<Arc<dyn CarryOver>>,
}

/// The context size a model response reported, and how many messages it covered.
struct Reported {
    tokens: u64,
    messages: usize,
}

impl Agent {
    /// Resumes the conversation recorded at `journal_path` (or starts an empty one) and returns a
    /// sender for steering messages. A tool call left without a result by a crash is answered
    /// with an explicit unknown-outcome result.
    pub fn resume(
        model: Arc<dyn ModelClient>,
        tools: HashMap<String, Arc<dyn Tool>>,
        journal_path: &Path,
        context_window_tokens: u64,
        settings: AgentSettings,
    ) -> Result<(Agent, mpsc::UnboundedSender<String>), JournalError> {
        let (journal, messages) = Journal::open(journal_path)?;
        let (steer_tx, steer) = mpsc::unbounded_channel();
        let mut tool_specs: Vec<ToolSpec> = tools.values().map(|tool| tool.spec()).collect();
        tool_specs.sort_by(|a, b| a.name.cmp(&b.name));
        let mut agent = Agent {
            model,
            tools,
            tool_specs,
            discovery: None,
            settings,
            usage: Usage::default(),
            journal,
            messages,
            context_window_tokens,
            steer,
            reported: None,
            carry_over: None,
        };
        agent.answer_unresolved_tool_calls();
        Ok((agent, steer_tx))
    }

    pub fn set_discovery(&mut self, discovery: Option<Arc<crate::Discovery>>) {
        self.discovery = discovery;
    }

    /// Lets `hook` add to the note that replaces compacted history.
    pub fn set_carry_over(&mut self, hook: Arc<dyn CarryOver>) {
        self.carry_over = Some(hook);
    }

    /// Tokens spent by the turns this value has run.
    pub fn usage(&self) -> Usage {
        self.usage
    }

    /// The conversation as the next model request will see it.
    pub fn messages(&self) -> &[Message] {
        &self.messages
    }

    /// Runs one turn for `input` until the model stops calling tools, the turn fails or `cancel`
    /// fires. `sink` sees each event after the journal holds what it announces.
    pub async fn run_turn(
        &mut self,
        input: &str,
        cancel: CancellationToken,
        sink: impl EventSink,
    ) -> Outcome {
        self.run_message(Message::user_text(input), cancel, sink)
            .await
    }

    /// Like [`Agent::run_turn`], with pictures after the text in the user message.
    pub async fn run_turn_with_images(
        &mut self,
        input: &str,
        images: Vec<Image>,
        cancel: CancellationToken,
        sink: impl EventSink,
    ) -> Outcome {
        self.run_message(Message::user_with_images(input, images), cancel, sink)
            .await
    }

    async fn run_message(
        &mut self,
        message: Message,
        cancel: CancellationToken,
        mut sink: impl EventSink,
    ) -> Outcome {
        self.compact_if_needed(&cancel, &mut sink).await;
        self.record(message);
        loop {
            // Safe point: steering becomes a user message before the next model request.
            while let Ok(steering) = self.steer.try_recv() {
                self.record(Message::user_text(&steering));
            }
            if cancel.is_cancelled() {
                return Outcome::Cancelled;
            }
            let request = self.request_of(self.messages.clone());
            let (assistant, usage, stop) =
                match request_model(self.model.as_ref(), &request, &cancel, &mut sink).await {
                    Ok(response) => response,
                    Err(outcome) => return outcome,
                };
            self.usage += usage;
            // A response cut at the limit may end inside a tool call; its calls are dropped so no
            // call stays unanswered, and the turn fails instead of acting on half a message.
            let assistant = match stop {
                Stop::End => assistant,
                Stop::MaxTokens => without_tool_calls(assistant),
            };
            let calls: Vec<(String, String, Value)> = assistant
                .tool_calls()
                .into_iter()
                .map(|(id, name, args)| (id.to_owned(), name.to_owned(), args.clone()))
                .collect();
            self.record(assistant.clone());
            if stop == Stop::End {
                self.reported = Some(Reported {
                    tokens: usage.input + usage.cache_read + usage.cache_write + usage.output,
                    messages: self.messages.len(),
                });
            }
            sink.emit(AgentEvent::Assistant {
                message: assistant,
                usage,
                journal_entries: self.journal.entries(),
            })
            .await;
            if stop == Stop::MaxTokens {
                return Outcome::Failed("output_limit".to_owned());
            }
            // Continuing depends only on the presence of tool calls, never on a stop reason.
            if calls.is_empty() {
                // A steer that arrived during the final response still belongs to this turn.
                if self.steer.is_empty() {
                    return Outcome::Completed;
                }
                continue;
            }
            self.run_tools(calls, &cancel, &mut sink).await;
            if cancel.is_cancelled() {
                return Outcome::Cancelled;
            }
        }
    }

    fn request_of(&self, messages: Vec<Message>) -> ModelRequest {
        ModelRequest {
            system: self.settings.system.clone(),
            messages,
            tools: self.tool_specs.clone(),
            effort: self.settings.effort,
            max_output: Some(self.settings.max_output),
        }
    }

    /// Runs the calls concurrently and records their results in call order.
    async fn run_tools(
        &mut self,
        calls: Vec<(String, String, Value)>,
        cancel: &CancellationToken,
        sink: &mut impl EventSink,
    ) {
        let tool_cancel = cancel.child_token();
        let running = calls.iter().map(|(id, name, args)| {
            let tool = self.tools.get(name).cloned();
            let (id, args, cancel) = (id.clone(), args.clone(), tool_cancel.clone());
            async move {
                match tool {
                    Some(tool) => tool.call(&id, args, cancel).await,
                    None => ToolOutput {
                        text: "unknown tool".to_owned(),
                        is_error: true,
                        ..ToolOutput::default()
                    },
                }
            }
        });
        let outputs = join_all(running).await;
        if let Some(search) = &self.discovery {
            search.expand(&mut self.tools, &mut self.tool_specs);
        }
        let mut pictures = Vec::new();
        for ((id, _, _), output) in calls.into_iter().zip(outputs) {
            if !output.images.is_empty() {
                pictures.push((id.clone(), output.images));
            }
            let message = Message::ToolResult {
                call: id,
                parts: vec![Part::Text { text: output.text }],
                is_error: output.is_error,
            };
            self.record(message.clone());
            sink.emit(AgentEvent::ToolResult {
                message,
                journal_entries: self.journal.entries(),
            })
            .await;
        }
        // After every result of the step, so the results stay one block the provider can pair
        // with the calls.
        for (call, images) in pictures {
            let mut parts = vec![Part::Text {
                text: format!("[Images returned by tool call {call}]"),
            }];
            parts.extend(images.into_iter().map(|image| Part::Image {
                mime: image.mime,
                data: image.data,
            }));
            self.record(Message::User { parts });
        }
    }

    fn answer_unresolved_tool_calls(&mut self) {
        let Some(last) = self.messages.last() else {
            return;
        };
        let unanswered: Vec<String> = last
            .tool_calls()
            .into_iter()
            .map(|(id, _, _)| id.to_owned())
            .collect();
        for id in unanswered {
            self.record(Message::ToolResult {
                call: id,
                parts: vec![Part::Text {
                    text: UNKNOWN_OUTCOME.to_owned(),
                }],
                is_error: true,
            });
        }
    }

    /// Journals then keeps the message. A failed journal write is logged and never stops a run.
    fn record(&mut self, message: Message) {
        if let Err(error) = self.journal.append_message(&message) {
            tracing::warn!(%error, "journal write failed");
        }
        self.messages.push(message);
    }
}

/// The same message without its tool calls.
fn without_tool_calls(message: Message) -> Message {
    match message {
        Message::Assistant { parts, origin } => Message::Assistant {
            parts: parts
                .into_iter()
                .filter(|part| !matches!(part, Part::ToolCall { .. }))
                .collect(),
            origin,
        },
        other => other,
    }
}

/// One model request, retried while the failure is transient; the response or the turn's
/// outcome.
async fn request_model(
    model: &dyn ModelClient,
    request: &ModelRequest,
    cancel: &CancellationToken,
    sink: &mut impl EventSink,
) -> Result<(Message, Usage, Stop), Outcome> {
    let mut retries = 0;
    let mut stream = model.stream(request.clone());
    loop {
        let failure = tokio::select! {
            () = cancel.cancelled() => return Err(Outcome::Cancelled), // dropping `stream` cancels
            event = stream.recv() => match event {
                Some(ModelEvent::TextDelta(text)) => {
                    sink.emit(AgentEvent::TextDelta(text)).await;
                    continue;
                }
                Some(ModelEvent::ReasoningDelta(text)) => {
                    sink.emit(AgentEvent::ReasoningDelta(text)).await;
                    continue;
                }
                Some(ModelEvent::Done { message, usage, stop }) => return Ok((message, usage, stop)),
                Some(ModelEvent::Failed(error)) => error,
                None => ModelError::Truncated,
            },
        };
        let delay = match failure {
            ModelError::Fatal(reason) => return Err(Outcome::Failed(reason)),
            ModelError::Truncated => Duration::ZERO,
            ModelError::Retryable { reason, after } => {
                let delay = after.unwrap_or(RETRY_BACKOFF[retries.min(MAX_REQUEST_RETRIES - 1)]);
                if delay > MAX_RETRY_DELAY {
                    return Err(Outcome::Failed(reason));
                }
                delay
            }
        };
        if retries == MAX_REQUEST_RETRIES {
            return Err(Outcome::Failed("model request kept failing".to_owned()));
        }
        retries += 1;
        sink.emit(AgentEvent::Retried).await;
        tokio::select! {
            () = cancel.cancelled() => return Err(Outcome::Cancelled),
            () = tokio::time::sleep(delay) => {}
        }
        stream = model.stream(request.clone());
    }
}
