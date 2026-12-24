//! Scripted model, test tools and message builders shared by the agent tests.
#![allow(dead_code)] // each test file uses a different subset
#![allow(clippy::unwrap_used, clippy::expect_used)] // test support, not a #[test] item

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use meepo_agent::{
    AgentSettings, Message, ModelClient, ModelEvent, ModelRequest, Opaque, Part, Stop, Tool,
    ToolImage, ToolOutput, ToolSpec, Usage,
};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

/// A model that replays scripted responses and records every request it receives.
pub struct Scripted {
    script: Mutex<Vec<Vec<(u64, ModelEvent)>>>,
    pub seen: Mutex<Vec<Vec<Message>>>,
    /// Every request in full, for tests that look at the system prompt, tools or options.
    pub requests: Mutex<Vec<ModelRequest>>,
}

impl Scripted {
    /// One entry per request: the events to send, each after its delay in milliseconds.
    pub fn new(script: Vec<Vec<(u64, ModelEvent)>>) -> Arc<Scripted> {
        Arc::new(Scripted {
            script: Mutex::new(script),
            seen: Mutex::new(vec![]),
            requests: Mutex::new(vec![]),
        })
    }
}

impl ModelClient for Scripted {
    fn stream(&self, request: ModelRequest) -> mpsc::Receiver<ModelEvent> {
        self.seen.lock().unwrap().push(request.messages.clone());
        self.requests.lock().unwrap().push(request);
        let events = {
            let mut script = self.script.lock().unwrap();
            if script.is_empty() {
                vec![]
            } else {
                script.remove(0)
            }
        };
        let (tx, rx) = mpsc::channel(16);
        tokio::spawn(async move {
            for (delay, event) in events {
                tokio::time::sleep(Duration::from_millis(delay)).await;
                if tx.send(event).await.is_err() {
                    return; // receiver dropped: the request was cancelled
                }
            }
        });
        rx
    }
}

struct Echo;

#[async_trait]
impl Tool for Echo {
    fn spec(&self) -> ToolSpec {
        spec("echo")
    }

    async fn call(&self, _call_id: &str, args: Value, _cancel: CancellationToken) -> ToolOutput {
        ToolOutput {
            public_bytes: None,
            text: format!("echo:{}", args["v"]),
            is_error: false,
            images: vec![],
        }
    }
}

/// A tool whose result carries a picture.
struct Camera;

#[async_trait]
impl Tool for Camera {
    fn spec(&self) -> ToolSpec {
        spec("camera")
    }

    async fn call(&self, _call_id: &str, _args: Value, _cancel: CancellationToken) -> ToolOutput {
        ToolOutput {
            text: "took a picture".to_owned(),
            images: vec![ToolImage {
                mime: "image/jpeg".to_owned(),
                data: "QUJD".to_owned(),
            }],
            ..ToolOutput::default()
        }
    }
}

struct Sleep {
    cancelled: Arc<Mutex<u32>>,
}

#[async_trait]
impl Tool for Sleep {
    fn spec(&self) -> ToolSpec {
        spec("sleep")
    }

    async fn call(&self, _call_id: &str, args: Value, cancel: CancellationToken) -> ToolOutput {
        let ms = args["ms"].as_u64().unwrap_or(10_000);
        tokio::select! {
            () = tokio::time::sleep(Duration::from_millis(ms)) => {
                ToolOutput { text: format!("slept {ms}"), ..ToolOutput::default() }
            }
            () = cancel.cancelled() => {
                *self.cancelled.lock().unwrap() += 1;
                ToolOutput { text: "aborted".to_owned(), is_error: true, ..ToolOutput::default() }
            }
        }
    }
}

fn spec(name: &str) -> ToolSpec {
    ToolSpec {
        name: name.to_owned(),
        description: format!("the {name} tool"),
        parameters: json!({"type": "object"}),
    }
}

pub fn settings() -> AgentSettings {
    AgentSettings {
        system: "You are a test agent.".to_owned(),
        effort: None,
        max_output: 4096,
    }
}

/// `echo` and `sleep`; `cancelled` counts how often `sleep` observed cancellation.
pub fn tools(cancelled: Arc<Mutex<u32>>) -> HashMap<String, Arc<dyn Tool>> {
    let mut tools: HashMap<String, Arc<dyn Tool>> = HashMap::new();
    tools.insert("echo".to_owned(), Arc::new(Echo));
    tools.insert("sleep".to_owned(), Arc::new(Sleep { cancelled }));
    tools.insert("camera".to_owned(), Arc::new(Camera));
    tools
}

pub fn reasoning() -> Part {
    Part::Reasoning {
        text: Some("think".to_owned()),
        opaque: Some(Opaque {
            provider: "anthropic".to_owned(),
            kind: "signature".to_owned(),
            data: json!("sig-abc=="),
        }),
    }
}

pub fn assistant(parts: Vec<Part>) -> ModelEvent {
    ModelEvent::Done {
        message: Message::Assistant {
            parts,
            origin: "anthropic".to_owned(),
        },
        usage: Usage {
            input: 10,
            output: 5,
            ..Usage::default()
        },
        stop: Stop::End,
    }
}

pub fn text(text: &str) -> Part {
    Part::Text {
        text: text.to_owned(),
    }
}

pub fn call(id: &str, name: &str, args: Value) -> Part {
    Part::ToolCall {
        id: id.to_owned(),
        name: name.to_owned(),
        args,
        opaque: None,
    }
}

pub fn no_cancellations() -> Arc<Mutex<u32>> {
    Arc::new(Mutex::new(0))
}

/// Number of lines in a journal file.
pub fn journal_lines(path: &std::path::Path) -> usize {
    std::fs::read_to_string(path).unwrap().lines().count()
}
