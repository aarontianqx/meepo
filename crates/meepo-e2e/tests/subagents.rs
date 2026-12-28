//! A single-slot worker must make progress while its parent waits for another model stream.
#![allow(clippy::unwrap_used, clippy::expect_used)]
mod support;
use meepo_agent::{Message, ModelClient, ModelEvent, ModelRequest, Part, Stop, Usage};
use meepo_protocol::dispatch::ModelConfig;
use meepo_worker::ModelProvider;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use support::{
    Stack, TestWorker,
    models::{call, text},
};
use tokio::sync::mpsc;

#[derive(Default)]
struct Script {
    step: usize,
    agent: Value,
    child: usize,
}
#[derive(Default, Clone)]
struct Provider(Arc<Mutex<Script>>);
impl ModelProvider for Provider {
    fn client(&self, _: &ModelConfig) -> Result<Arc<dyn ModelClient>, String> {
        Ok(Arc::new(self.clone()))
    }
}
fn last(req: &ModelRequest) -> Value {
    let Message::ToolResult {
        parts,
        is_error: false,
        ..
    } = req.messages.last().unwrap()
    else {
        panic!("expected successful tool result")
    };
    let Part::Text { text } = &parts[0] else {
        panic!()
    };
    serde_json::from_str(text).unwrap()
}
impl ModelClient for Provider {
    fn stream(&self, req: ModelRequest) -> mpsc::Receiver<ModelEvent> {
        let mut s = self.0.lock().unwrap();
        let has = |name: &str| req.tools.iter().any(|t| t.name == name);
        let answer = if !has("spawn_agent") {
            assert!(!has("im_send") && !has("memory_write") && !has("send_message"));
            assert!(!format!("{:?}", req.messages).contains("private-parent"));
            s.child += 1;
            match s.child {
                1 => call(
                    "create",
                    "write",
                    json!({"path":"note","content":"fixture"}),
                ),
                2 => text("ready"),
                3 => {
                    assert!(format!("{:?}", req.messages).contains("ready"));
                    text("verified")
                }
                _ => panic!(),
            }
        } else {
            s.step += 1;
            match s.step {
                1 => call(
                    "create-agent",
                    "spawn_agent",
                    json!({"task":"create the note"}),
                ),
                2 => {
                    s.agent = last(&req)["agentId"].clone();
                    call(
                        "wait",
                        "wait_agent",
                        json!({"targets":[{"agentId":s.agent,"targetSeq":1}]}),
                    )
                }
                3 => {
                    assert_eq!(last(&req)["items"][0]["result"]["summary"], "ready");
                    text("first reply")
                }
                4 => call("list", "list_agents", json!({})),
                5 => {
                    assert_eq!(last(&req)["items"][0]["agentId"], s.agent);
                    call(
                        "send",
                        "send_message",
                        json!({"agentId":s.agent,"message":"verify it"}),
                    )
                }
                6 => {
                    assert_eq!(last(&req)["targetSeq"], 2);
                    call(
                        "wait2",
                        "wait_agent",
                        json!({"targets":[{"agentId":s.agent,"targetSeq":2}],"mode":"any"}),
                    )
                }
                7 => {
                    assert_eq!(last(&req)["items"][0]["result"]["summary"], "verified");
                    call("close", "close_agent", json!({"agentId":s.agent}))
                }
                8 => {
                    assert_eq!(last(&req)["state"], "closed");
                    text("complete")
                }
                _ => panic!(),
            }
        };
        let (tx, rx) = mpsc::channel(1);
        tx.try_send(ModelEvent::Done {
            message: Message::Assistant {
                parts: vec![answer],
                origin: "test".into(),
            },
            usage: Usage {
                input: 10,
                output: 2,
                ..Default::default()
            },
            stop: Stop::End,
        })
        .unwrap();
        rx
    }
}

#[tokio::test]
async fn single_slot_collaboration_resumes_and_accounts_once() {
    let stack = Stack::start().await;
    let space = stack.space().await;
    let model = Provider::default();
    let worker = TestWorker::start_configured(
        format!("ws://{}", stack.addr()),
        &space.token,
        Arc::new(model.clone()),
        |c| {
            c.max_slots = 1;
            c.max_model_requests = Some(1);
        },
    );
    worker.connected().await;
    for (task, tokens) in [("private-parent", 50), ("follow up", 60)] {
        let run = stack.console.send(&space.session_id, task).await;
        stack.console.wait_for_status(&run, "completed").await;
        let events = stack.console.events(&run).await;
        assert_eq!(
            events.last().unwrap()["event"]["usage"]["inputTokens"],
            tokens
        );
        assert!(
            events
                .iter()
                .any(|e| e["event"]["progress"]["state"] == "completed")
        );
        assert_eq!(
            events
                .iter()
                .filter(|e| e["event"]["type"] == "assistant_text")
                .count(),
            1
        );
    }
    let transcript = stack.console.transcript(&space.session_id).await;
    assert!(!transcript.iter().any(|e| e["type"] == "subagent"));
    assert_eq!(model.0.lock().unwrap().child, 3);
    assert_eq!(
        std::fs::read_to_string(
            worker
                .data_dir()
                .join("sessions")
                .join(&space.session_id)
                .join("note")
        )
        .unwrap(),
        "fixture"
    );
    worker.stop().await;
}

/// Keep a real child command open while the parent polls and sends a follow-up.
#[derive(Clone, Default)]
struct Interactive(Arc<Mutex<Script>>);
impl ModelProvider for Interactive {
    fn client(&self, _: &ModelConfig) -> Result<Arc<dyn ModelClient>, String> {
        Ok(Arc::new(self.clone()))
    }
}
impl ModelClient for Interactive {
    fn stream(&self, req: ModelRequest) -> mpsc::Receiver<ModelEvent> {
        let mut s = self.0.lock().unwrap();
        let has = |name: &str| req.tools.iter().any(|t| t.name == name);
        let parts = if has("spawn_agent") {
            s.step += 1;
            match s.step {
                1 => vec![call("spawn", "spawn_agent", json!({"task":"start"}))],
                2 => {
                    s.agent = last(&req)["agentId"].clone();
                    vec![call(
                        "poll",
                        "wait_agent",
                        json!({"targets":[{"agentId":s.agent,"targetSeq":1}],"timeoutSeconds":0}),
                    )]
                }
                3 => {
                    assert_eq!(last(&req)["waitTimedOut"], true);
                    vec![
                        call(
                            "bad",
                            "send_message",
                            json!({"agentId":s.agent,"message":"must not arrive"}),
                        ),
                        call("bad-close", "close_agent", json!({"agentId":s.agent})),
                    ]
                }
                4 => {
                    for msg in req.messages.iter().rev().take(2) {
                        assert!(matches!(msg, Message::ToolResult { is_error: true, .. }))
                    }
                    vec![call(
                        "steer",
                        "send_message",
                        json!({"agentId":s.agent,"message":"confirm blue"}),
                    )]
                }
                5 => {
                    assert_eq!(last(&req)["targetSeq"], 2);
                    vec![call(
                        "barrier",
                        "wait_agent",
                        json!({"targets":[
                            {"agentId":s.agent,"targetSeq":1},
                            {"agentId":s.agent,"targetSeq":2}
                        ]}),
                    )]
                }
                6 => {
                    let v = last(&req);
                    assert_eq!(v["items"][0]["targetSeq"], 1);
                    assert_eq!(v["items"][1]["targetSeq"], 2);
                    assert_eq!(v["items"][1]["result"]["summary"], "blue");
                    vec![text("verified latest")]
                }
                _ => panic!(),
            }
        } else {
            s.child += 1;
            let history = format!("{:?}", req.messages);
            assert!(!history.contains("must not arrive"));
            match s.child {
                1 => vec![call("delay", "bash", json!({"command":"sleep 1"}))],
                2 => {
                    assert!(history.contains("confirm blue"));
                    vec![text("blue")]
                }
                _ => panic!(),
            }
        };
        let (tx, rx) = mpsc::channel(1);
        tx.try_send(ModelEvent::Done {
            message: Message::Assistant {
                parts,
                origin: "test".into(),
            },
            usage: Usage::default(),
            stop: Stop::End,
        })
        .unwrap();
        rx
    }
}
#[tokio::test]
async fn polling_and_conflicting_operations_do_not_cancel_or_deliver() {
    let stack = Stack::start().await;
    let space = stack.space().await;
    let model = Interactive::default();
    let worker = TestWorker::start(
        format!("ws://{}", stack.addr()),
        &space.token,
        Arc::new(model.clone()),
    );
    worker.connected().await;
    let run = stack.console.send(&space.session_id, "start").await;
    stack.console.wait_for_status(&run, "completed").await;
    assert_eq!(model.0.lock().unwrap().step, 6);
    let events = stack.console.events(&run).await;
    assert!(
        events
            .iter()
            .any(|e| e["event"]["progress"]["instructionSeq"] == 2
                && e["event"]["progress"]["state"] == "completed")
    );
    worker.stop().await;
}

#[derive(Clone, Default)]
struct Reports(Arc<Mutex<Script>>);
impl ModelProvider for Reports {
    fn client(&self, _: &ModelConfig) -> Result<Arc<dyn ModelClient>, String> {
        Ok(Arc::new(self.clone()))
    }
}
impl ModelClient for Reports {
    fn stream(&self, req: ModelRequest) -> mpsc::Receiver<ModelEvent> {
        let mut s = self.0.lock().unwrap();
        let has = |name: &str| req.tools.iter().any(|t| t.name == name);
        let answer = if !has("spawn_agent") {
            assert!(has("bash") && has("read") && !has("edit") && !has("write"));
            s.child += 1;
            if s.child == 1 {
                assert!(!has("fetch_url") && !has("web_search"));
                text(&format!(
                    "OUTCOME partial\n{}\n## private-index\nprivate-end",
                    "文".repeat(9000)
                ))
            } else {
                assert!(has("fetch_url"));
                text("OUTCOME blocked\nprivate-limitation")
            }
        } else {
            s.step += 1;
            match s.step {
                1 => call(
                    "explore",
                    "spawn_agent",
                    json!({"profile":"explore","task":"read changes"}),
                ),
                2 => {
                    let receipt = last(&req);
                    assert_eq!(receipt["web"], "off");
                    s.agent = receipt["agentId"].clone();
                    call(
                        "wait",
                        "wait_agent",
                        json!({"targets":[{"agentId":s.agent,"targetSeq":1}]}),
                    )
                }
                3 => {
                    let result = &last(&req)["items"][0]["result"];
                    assert_eq!(result["outcome"], "partial");
                    assert_eq!(result["nextOffset"], 4095);
                    assert_eq!(result["sections"][0]["title"], "private-index");
                    assert_eq!(result["sections"][0]["offset"], 27001);
                    assert_eq!(result["totalBytes"], 27029);
                    call("close", "close_agent", json!({"agentId":s.agent}))
                }
                4 => call(
                    "more",
                    "wait_agent",
                    json!({"targets":[{"agentId":s.agent,"targetSeq":1,"offset":27001}]}),
                ),
                5 => {
                    let item = &last(&req)["items"][0];
                    assert_eq!(item["state"], "closed");
                    assert_eq!(item["result"]["truncated"], false);
                    assert!(
                        item["result"]["summary"]
                            .as_str()
                            .unwrap()
                            .ends_with("private-end")
                    );
                    call(
                        "plan",
                        "spawn_agent",
                        json!({"profile":"plan","web":"inherit","task":"plan"}),
                    )
                }
                6 => call(
                    "wait2",
                    "wait_agent",
                    json!({"targets":[{"agentId":last(&req)["agentId"],"targetSeq":1}]}),
                ),
                7 => {
                    assert_eq!(last(&req)["items"][0]["result"]["outcome"], "blocked");
                    text("reports collected")
                }
                _ => panic!(),
            }
        };
        let (tx, rx) = mpsc::channel(1);
        tx.try_send(ModelEvent::Done {
            message: Message::Assistant {
                parts: vec![answer],
                origin: "test".into(),
            },
            usage: Usage::default(),
            stop: Stop::End,
        })
        .unwrap();
        rx
    }
}

#[tokio::test]
async fn restricted_roles_and_private_report_continuations_survive_close() {
    let stack = Stack::start().await;
    let space = stack.space().await;
    let worker = TestWorker::start(
        format!("ws://{}", stack.addr()),
        &space.token,
        Arc::new(Reports::default()),
    );
    worker.connected().await;
    let run = stack.console.send(&space.session_id, "get reports").await;
    stack.console.wait_for_status(&run, "completed").await;
    let events = stack.console.events(&run).await;
    assert!(
        events
            .iter()
            .any(|e| e["event"]["progress"]["outcome"] == "partial")
    );
    assert!(
        events
            .iter()
            .any(|e| e["event"]["progress"]["outcome"] == "blocked")
    );
    let durable = serde_json::to_string(&events).unwrap();
    for private in [
        "private-index",
        "private-end",
        "private-limitation",
        "文文文",
    ] {
        assert!(!durable.contains(private));
    }
    worker.stop().await;
}

/// Keep the child in its model stream until the parent sees the queued correction.
#[derive(Default, Clone)]
struct Steering {
    script: Arc<Mutex<Script>>,
    release: Arc<tokio::sync::Notify>,
}
impl ModelProvider for Steering {
    fn client(&self, _: &ModelConfig) -> Result<Arc<dyn ModelClient>, String> {
        Ok(Arc::new(self.clone()))
    }
}
impl ModelClient for Steering {
    fn stream(&self, req: ModelRequest) -> mpsc::Receiver<ModelEvent> {
        let (tx, rx) = mpsc::channel(1);
        let done = |part| ModelEvent::Done {
            message: Message::Assistant {
                parts: vec![part],
                origin: "test".into(),
            },
            usage: Usage::default(),
            stop: Stop::End,
        };
        if !req.tools.iter().any(|t| t.name == "spawn_agent") {
            let release = self.release.clone();
            tokio::spawn(async move {
                release.notified().await;
                let _ = tx.send(done(text("child intact"))).await;
            });
            return rx;
        }
        let mut s = self.script.lock().unwrap();
        s.step += 1;
        let wait = |id: &str, agent: &Value| {
            call(
                id,
                "wait_agent",
                json!({"targets":[{"agentId":agent,"targetSeq":1}]}),
            )
        };
        let part = match s.step {
            1 => call("spawn", "spawn_agent", json!({"task":"check"})),
            2 => {
                s.agent = last(&req)["agentId"].clone();
                wait("first", &s.agent)
            }
            3 => {
                assert!(matches!(req.messages.last(), Some(Message::User { .. })));
                assert!(
                    matches!(&req.messages[req.messages.len()-2],Message::ToolResult{call,parts,is_error:false}
                    if call=="first" && matches!(&parts[0],Part::Text{text} if text.contains("\"inputPending\":true") && text.contains("\"waitTimedOut\":false")))
                );
                self.release.notify_one();
                wait("second", &s.agent)
            }
            4 => {
                assert_eq!(
                    format!("{:?}", req.messages)
                        .matches("adjust-scope")
                        .count(),
                    1
                );
                assert_eq!(last(&req)["items"][0]["result"]["summary"], "child intact");
                text("done")
            }
            _ => panic!("unexpected parent request"),
        };
        tx.try_send(done(part)).unwrap();
        rx
    }
}

#[tokio::test]
async fn a_queued_correction_wakes_the_parent_without_cancelling_the_child() {
    let stack = Stack::start().await;
    let space = stack.space().await;
    let model = Steering::default();
    let worker = TestWorker::start(
        format!("ws://{}", stack.addr()),
        &space.token,
        Arc::new(model.clone()),
    );
    worker.connected().await;
    let run = stack.console.send(&space.session_id, "start").await;
    support::eventually("parent waiting", || async {
        stack
            .console
            .events(&run)
            .await
            .iter()
            .any(|e| e["event"]["toolName"] == "wait_agent")
    })
    .await;
    let correction = stack.console.send(&space.session_id, "adjust-scope").await;
    stack.console.wait_for_status(&correction, "merged").await;
    stack.console.wait_for_status(&run, "completed").await;
    assert_eq!(model.script.lock().unwrap().step, 4);
    worker.stop().await;
}
