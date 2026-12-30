//! The turn loop: model request, tool execution, journal.

mod compaction;
mod request;
use crate::journal::Reported;
use request::request_model;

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
pub use compaction::{SummaryError, conversation_text, summarize_chunk};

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
    Compacted {
        note: Message,
        kept: usize,
        window: u64,
        before: u64,
        after: u64,
        degraded: bool,
    },
    ContextMeasured {
        before: u64,
        after: u64,
        window: u64,
    },
    SummaryRequest {
        usage: Usage,
        degraded: bool,
    },
    Measured {
        estimated: u64,
        window: u64,
        usage: Usage,
    },
    Repeating,
    /// A truncated stream is being requested again.
    Retried,
}

/// Where the loop announces events. `emit` may take as long as it needs: the loop does not start
/// the next step until it returns, which is how a caller makes events durable before work goes on.
#[async_trait]
pub trait EventSink: Send {
    async fn take_input(&mut self) -> Vec<String> {
        vec![]
    }
    fn steer_recorded(&mut self) {}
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
    plan: crate::plan::Progress,
    context: Option<Arc<dyn crate::ContextProvider>>,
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
    effective_window: u64,
    steer: mpsc::UnboundedReceiver<String>,
    final_answer: Option<String>,
    terminal_tool: bool,
    /// Indices of the current goal and steering, distinct from tool pictures.
    pinned: Vec<usize>,
    stagnant: u8,
    last_step: Option<(String, u8)>,
    reported: Option<Reported>,
}

impl Agent {
    pub fn set_context(&mut self, context: Arc<dyn crate::ContextProvider>) {
        self.context = Some(context);
        self.restore_context();
    }
    fn restore_context(&self) {
        if let Some(context) = &self.context
            && let Some(state) = self.messages.iter().rev().find_map(Message::state)
        {
            context.restore(state);
        }
    }

    async fn refresh(&self, at: crate::Boundary, message: &mut Message) -> Option<String> {
        let provider = self.context.as_ref()?;
        let previous = self.messages.iter().rev().find_map(Message::state);
        let update = provider.refresh(previous, at).await;
        message.local(update.activation, None);
        if at == crate::Boundary::Compact
            || previous != Some(&update.state)
            || !update.reminder.is_empty()
        {
            message.local(update.reminder, Some(update.state));
        }
        Some(update.system)
    }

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
        Self::start(
            model,
            tools,
            context_window_tokens,
            settings,
            journal,
            messages,
        )
    }

    /// A single isolated task whose inputs and intermediate steps never reach disk.
    pub fn transient(
        model: Arc<dyn ModelClient>,
        tools: HashMap<String, Arc<dyn Tool>>,
        window: u64,
        settings: AgentSettings,
    ) -> Result<Self, JournalError> {
        Self::start(model, tools, window, settings, Journal::transient(), vec![])
            .map(|(agent, _)| agent)
    }
    fn start(
        model: Arc<dyn ModelClient>,
        tools: HashMap<String, Arc<dyn Tool>>,
        context_window_tokens: u64,
        settings: AgentSettings,
        mut journal: Journal,
        messages: Vec<Message>,
    ) -> Result<(Agent, mpsc::UnboundedSender<String>), JournalError> {
        let (steer_tx, steer) = mpsc::unbounded_channel();
        let mut tool_specs: Vec<ToolSpec> = tools.values().map(|tool| tool.spec()).collect();
        tool_specs.sort_by(|a, b| a.name.cmp(&b.name));
        let mut agent = Agent {
            plan: Default::default(),
            context: None,
            model,
            tools,
            tool_specs,
            discovery: None,
            settings,
            usage: Usage::default(),
            reported: journal.reported.take(),
            journal,
            messages,
            context_window_tokens,
            effective_window: context_window_tokens,
            steer,
            final_answer: None,
            terminal_tool: false,
            pinned: Vec::new(),
            stagnant: 0,
            last_step: None,
        };
        agent.answer_unresolved_tool_calls()?;
        Ok((agent, steer_tx))
    }

    pub fn set_discovery(&mut self, discovery: Option<Arc<crate::Discovery>>) {
        self.discovery = discovery;
    }

    /// Tokens spent by the turns this value has run.
    pub fn usage(&self) -> Usage {
        self.usage
    }

    pub fn ended_by_tool(&self) -> bool {
        self.terminal_tool
    }
    pub fn final_answer(&self) -> Option<&str> {
        self.final_answer.as_deref()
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
        self.plan = Default::default();
        self.pinned.clear();
        self.stagnant = 0;
        self.last_step = None;
        self.final_answer = None;
        self.terminal_tool = false;
        let mut message = message;
        if let Some(system) = self.refresh(crate::Boundary::Turn, &mut message).await {
            self.settings.system = system;
        }
        if cancel.is_cancelled() {
            return Outcome::Cancelled;
        }
        if let Err(error) = self.pin(message) {
            return journal_failure(error);
        }
        let mut replan = false;
        let mut pending = Vec::new();
        loop {
            if pending.is_empty() {
                pending = sink.take_input().await;
            }
            for text in pending.drain(..) {
                if let Err(error) = self.pin(Message::user_text(&text)) {
                    return journal_failure(error);
                }
                sink.steer_recorded();
            }
            while let Ok(steering) = self.steer.try_recv() {
                if let Err(error) = self.pin(Message::user_text(&steering)) {
                    return journal_failure(error);
                }
                sink.steer_recorded();
            }
            if cancel.is_cancelled() {
                return Outcome::Cancelled;
            }
            let (estimated, cap) = match self.budget(&cancel, &mut sink, replan).await {
                Ok(plan) => plan,
                Err(outcome) => return outcome,
            };
            if !self.steer.is_empty() {
                continue;
            }
            let mut request = self.request_of(self.messages.clone());
            request.max_output = Some(cap);
            let (assistant, usage, stop) =
                match request_model(self.model.as_ref(), &request, &cancel, &mut sink).await {
                    Ok(response) => response,
                    Err(Outcome::Failed(reason)) if reason == "context_overflow" && !replan => {
                        replan = true;
                        continue;
                    }
                    Err(outcome) => return outcome,
                };
            replan = false;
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
            let input = usage.input + usage.cache_read + usage.cache_write;
            tracing::debug!(
                estimated,
                input,
                error = input as i64 - estimated as i64,
                effective_window = self.effective_window,
                "model input budget"
            );
            if input > 0 && input <= estimated {
                self.effective_window = (self.effective_window + self.context_window_tokens / 20)
                    .min(self.context_window_tokens);
            }
            self.reported = (stop == Stop::End && input > 0).then(|| Reported {
                tokens: input + usage.output,
                messages: self.messages.len() + 1,
                identity: self.identity(),
            });
            if let Err(error) = self
                .journal
                .append_response(&assistant, self.reported.clone())
            {
                return journal_failure(error);
            }
            if calls.is_empty() && stop == Stop::End {
                let text = assistant.assistant_text();
                self.final_answer = (!text.trim().is_empty()).then_some(text);
            }
            self.messages.push(assistant.clone());
            sink.emit(AgentEvent::Measured {
                estimated,
                window: self.context_window_tokens,
                usage,
            })
            .await;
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
                pending = sink.take_input().await;
                if cancel.is_cancelled() {
                    return Outcome::Cancelled;
                }
                if self.steer.is_empty() && pending.is_empty() {
                    return Outcome::Completed;
                }
                continue;
            }
            if cancel.is_cancelled() {
                return Outcome::Cancelled;
            }
            if let Err(error) = self.run_tools(calls, &cancel, &mut sink).await {
                return journal_failure(error);
            }
            if cancel.is_cancelled() {
                return Outcome::Cancelled;
            }
            if self.terminal_tool {
                return Outcome::Completed;
            }
        }
    }

    fn request_of(&self, messages: Vec<Message>) -> ModelRequest {
        ModelRequest {
            system: self.settings.system.clone(),
            messages: messages.into_iter().map(Message::for_model).collect(),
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
    ) -> Result<(), JournalError> {
        let tool_cancel = cancel.child_token();
        let keys: Vec<_> = calls
            .iter()
            .map(|(_, name, args)| {
                self.tools
                    .get(name)
                    .map(|t| t.exclusive(args))
                    .unwrap_or_default()
            })
            .collect();
        let mut counts = std::collections::HashMap::new();
        for key in keys.iter().flatten() {
            *counts.entry(key).or_insert(0usize) += 1;
        }
        let terminal = calls
            .iter()
            .any(|(_, name, _)| self.tools.get(name).is_some_and(|t| t.terminal()));
        let mixed = terminal && calls.len() != 1;
        let running = calls.iter().zip(&keys).map(|((id, name, args), keys)| {
            let conflict = keys
                .iter()
                .any(|k| counts.get(k).is_some_and(|count| *count > 1));
            let gate = self.model.gate();
            let tool = self.tools.get(name).cloned();
            let (id, args, cancel) = (id.clone(), args.clone(), tool_cancel.clone());
            async move {
                if !crate::model::admitted(gate, &cancel).await {
                    return ToolOutput {
                        is_error: true,
                        text: "cancelled".into(),
                        ..Default::default()
                    };
                }
                match tool {
                    Some(_) if mixed => ToolOutput {
                        text: "A terminal tool must be called alone. No calls ran.".into(),
                        is_error: true,
                        ..Default::default()
                    },
                    Some(_) if conflict => ToolOutput {
                        text: "Conflicting operations on one agent. Issue them in separate steps."
                            .into(),
                        is_error: true,
                        ..Default::default()
                    },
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
        self.terminal_tool = terminal && !mixed && outputs.iter().all(|o| !o.is_error);
        if self.terminal_tool {
            self.final_answer = outputs.first().map(|output| output.text.clone());
        }
        if let Some(search) = &self.discovery {
            search.expand(&mut self.tools, &mut self.tool_specs);
        }
        let mut pictures = Vec::new();
        let repeated = if calls.iter().any(|(_, name, _)| name == "wait_agent")
            || outputs.iter().any(|o| !o.images.is_empty())
        {
            self.last_step = None;
            false
        } else {
            use sha2::{Digest, Sha256};
            let mut digest = Sha256::new();
            for ((_, name, args), out) in calls.iter().zip(&outputs) {
                digest.update(format!("{name}:{args}:{}:{}", out.is_error, out.text));
            }
            let key = format!("{:x}", digest.finalize());
            let count = match self.last_step.take() {
                Some((prev, count)) if prev == key => count.saturating_add(1),
                _ => 1,
            };
            self.last_step = Some((key, count));
            count == 3
        };
        let count = calls.len();
        for (i, ((id, name, _), mut output)) in calls.into_iter().zip(outputs).enumerate() {
            if !output.images.is_empty() {
                pictures.push((id.clone(), output.images));
            }
            if name == "update_plan" && !output.is_error {
                self.plan.replace(&output.text, self.messages.len());
            }
            let local = output
                .public_bytes
                .map(|n| output.text.split_off(output.text.floor_char_boundary(n)));
            let mut message = Message::ToolResult {
                call: id,
                parts: vec![Part::Text { text: output.text }],
                is_error: output.is_error,
            };
            if let Some(local) = local {
                message.local(local, None);
            }
            if i + 1 == count {
                if self.plan.reminder() {
                    message.local(crate::plan::REMINDER.into(), None);
                }
                self.refresh(crate::Boundary::Step, &mut message).await;
            }
            self.record(message.clone())?;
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
            self.record(Message::User { parts })?;
        }
        if repeated {
            self.record(Message::user_text("<system_note>Repeated calls produced identical results. Change approach or report what is blocking progress.</system_note>"))?;
            sink.emit(AgentEvent::Repeating).await;
        }
        Ok(())
    }

    fn answer_unresolved_tool_calls(&mut self) -> Result<(), JournalError> {
        let mut answered = std::collections::HashSet::new();
        let mut unanswered = Vec::new();
        for message in self.messages.iter().rev() {
            match message {
                Message::ToolResult { call, .. } => {
                    answered.insert(call.as_str());
                }
                Message::Assistant { .. } => {
                    unanswered = message
                        .tool_calls()
                        .into_iter()
                        .filter(|(id, _, _)| !answered.contains(id))
                        .map(|(id, _, _)| id.to_owned())
                        .collect();
                    break;
                }
                _ => break,
            }
        }
        for id in unanswered {
            self.record(Message::ToolResult {
                call: id,
                parts: vec![Part::Text {
                    text: UNKNOWN_OUTCOME.into(),
                }],
                is_error: true,
            })?;
        }
        Ok(())
    }

    fn pin(&mut self, message: Message) -> Result<(), JournalError> {
        self.pinned.push(self.messages.len());
        self.record(message)
    }

    fn record(&mut self, message: Message) -> Result<(), JournalError> {
        self.journal.append_message(&message)?;
        self.messages.push(message);
        Ok(())
    }
}

fn journal_failure(error: JournalError) -> Outcome {
    tracing::warn!(%error,"journal write failed");
    Outcome::Failed("journal_write_failed".into())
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
