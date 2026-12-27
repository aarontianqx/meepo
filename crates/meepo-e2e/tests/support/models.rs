//! A model whose responses and timing the test scripts.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use meepo_agent::{Message, ModelClient, ModelEvent, ModelRequest, Part, Stop, Usage};
use meepo_protocol::dispatch::ModelConfig;
use meepo_worker::ModelProvider;
use serde_json::Value;
use tokio::sync::{Notify, mpsc};

/// One scripted response, optionally held back until the test opens its gate.
pub struct Step {
    parts: Vec<Part>,
    gate: Option<Arc<Notify>>,
}

pub fn reply(parts: Vec<Part>) -> Step {
    Step { parts, gate: None }
}

/// A response that is sent only after `gate.notify_one()`.
pub fn gated(gate: &Arc<Notify>, parts: Vec<Part>) -> Step {
    Step {
        parts,
        gate: Some(gate.clone()),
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

/// Hands every run the same script; requests past its end get a plain "ok".
pub struct ScriptedModels {
    steps: Mutex<VecDeque<Step>>,
    pub seen: Mutex<Vec<Vec<Message>>>,
    /// The system prompt of each request, parallel to `seen`.
    pub systems: Mutex<Vec<String>>,
    pub declarations: Mutex<Vec<Vec<meepo_agent::ToolSpec>>>,
}

impl ScriptedModels {
    pub fn new(steps: Vec<Step>) -> Arc<ScriptedModels> {
        Arc::new(ScriptedModels {
            steps: Mutex::new(steps.into()),
            seen: Mutex::new(vec![]),
            systems: Mutex::new(vec![]),
            declarations: Mutex::new(vec![]),
        })
    }
}

impl ScriptedModels {
    /// Add responses that depend on identifiers returned by earlier calls.
    pub fn extend(&self, steps: Vec<Step>) {
        self.steps.lock().unwrap().extend(steps);
    }

    /// This script as a worker's model provider.
    pub fn provider(self: &Arc<Self>) -> Arc<dyn ModelProvider> {
        Arc::new(Provider(self.clone()))
    }
}

struct Provider(Arc<ScriptedModels>);

impl ModelProvider for Provider {
    fn client(&self, _config: &ModelConfig) -> Result<Arc<dyn ModelClient>, String> {
        Ok(Arc::new(Client(self.0.clone())))
    }
}

struct Client(Arc<ScriptedModels>);

impl ModelClient for Client {
    fn stream(&self, request: ModelRequest) -> mpsc::Receiver<ModelEvent> {
        self.0.systems.lock().unwrap().push(request.system);
        self.0.declarations.lock().unwrap().push(request.tools);
        self.0.seen.lock().unwrap().push(request.messages);
        let step = self
            .0
            .steps
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| reply(vec![text("ok")]));
        let (tx, rx) = mpsc::channel(2);
        tokio::spawn(async move {
            if let Some(gate) = step.gate {
                gate.notified().await;
            }
            let message = Message::Assistant {
                parts: step.parts,
                origin: "scripted".to_owned(),
            };
            let _ = tx
                .send(ModelEvent::Done {
                    message,
                    // Every request costs the same, so a test can count the requests of a run.
                    usage: Usage {
                        input: 10,
                        output: 1,
                        ..Usage::default()
                    },
                    stop: Stop::End,
                })
                .await;
        });
        rx
    }
}
