//! A run through the real model client: the worker speaks OpenAI Chat Completions to a canned
//! provider, with the server-hosted tool declared in the dispatch.
#![allow(clippy::unwrap_used, clippy::expect_used)] // test helpers, not #[test] items

mod support;

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::HeaderMap;
use axum::http::header::{AUTHORIZATION, CONTENT_TYPE};
use axum::response::Response;
use meepo_worker::ProviderModels;
use serde_json::{Value, json};
use support::{Stack, TestWorker};
use tokio::net::TcpListener;

struct Provider {
    replies: Mutex<VecDeque<String>>,
    requests: Mutex<Vec<Value>>,
    /// The `authorization` header of each request.
    credentials: Mutex<Vec<String>>,
}

async fn answer(
    State(provider): State<Arc<Provider>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    provider.credentials.lock().unwrap().push(
        headers
            .get(AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_owned(),
    );
    provider
        .requests
        .lock()
        .unwrap()
        .push(serde_json::from_slice(&body).unwrap_or(Value::Null));
    let reply = provider
        .replies
        .lock()
        .unwrap()
        .pop_front()
        .unwrap_or_default();
    Response::builder()
        .header(CONTENT_TYPE, "text/event-stream")
        .body(reply.into())
        .unwrap()
}

fn chunk(delta: Value, finish: Value) -> String {
    let chunk = json!({"id": "c", "object": "chat.completion.chunk", "created": 1, "model": "m",
        "choices": [{"index": 0, "delta": delta, "finish_reason": finish}]});
    format!("data: {chunk}\n\n")
}

fn usage() -> String {
    let chunk = json!({"id": "c", "object": "chat.completion.chunk", "created": 1, "model": "m",
        "choices": [], "usage": {"prompt_tokens": 30, "completion_tokens": 7, "total_tokens": 37}});
    format!("data: {chunk}\n\ndata: [DONE]\n\n")
}

async fn serve(replies: Vec<String>) -> (String, Arc<Provider>) {
    let provider = Arc::new(Provider {
        replies: Mutex::new(replies.into()),
        requests: Mutex::new(vec![]),
        credentials: Mutex::new(vec![]),
    });
    let app = Router::new().fallback(answer).with_state(provider.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (url, provider)
}

#[tokio::test]
async fn a_turn_calls_a_server_tool_through_a_real_provider_protocol() {
    let tool_call = chunk(
        json!({"role": "assistant", "tool_calls": [{"index": 0, "id": "call_1", "type": "function",
            "function": {"name": "echo", "arguments": "{\"v\":1}"}}]}),
        Value::Null,
    ) + &chunk(json!({}), json!("tool_calls"))
        + &usage();
    let answer = chunk(
        json!({"role": "assistant", "content": "all done"}),
        Value::Null,
    ) + &chunk(json!({}), json!("stop"))
        + &usage();
    let (url, provider) = serve(vec![tool_call, answer]).await;

    let stack = Stack::start().await;
    let space = stack.space_at(&url).await;
    let worker = TestWorker::start(
        format!("ws://{}", stack.addr()),
        &space.token,
        Arc::new(ProviderModels),
    );
    worker.connected().await;

    let run_id = stack.console.send(&space.session_id, "use the tool").await;
    stack.console.wait_for_status(&run_id, "completed").await;

    assert_eq!(
        stack.console.event_types(&run_id).await,
        [
            "run_started",
            "run_metric",
            "tool_call",
            "tool_result",
            "run_metric",
            "assistant_text",
            "run_completed"
        ]
    );
    let events = stack.console.events(&run_id).await;
    let usage = &events.last().unwrap()["event"]["usage"];
    assert_eq!(usage["inputTokens"], 60, "both requests are counted");
    assert_eq!(usage["outputTokens"], 14);

    let requests = provider.requests.lock().unwrap().clone();
    assert_eq!(requests.len(), 2);
    let first = &requests[0];
    assert_eq!(first["messages"][0]["role"], "system");
    // Sorted by name, so the prompt prefix is the same on every request.
    let tool_names: Vec<&str> = first["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["function"]["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        tool_names,
        [
            "ask_user_question",
            "bash",
            "close_agent",
            "create_background_task",
            "download_attachment",
            "echo",
            "edit",
            "fetch_url",
            "find",
            "grep",
            "im_send",
            "list_agents",
            "load_skill",
            "ls",
            "memory_delete",
            "memory_edit",
            "memory_list",
            "memory_read",
            "memory_search",
            "memory_write",
            "process_list",
            "process_output",
            "process_stop",
            "read",
            "read_instructions",
            "schedule_delete",
            "schedule_followup",
            "schedule_list",
            "schedule_pause",
            "schedule_resume",
            "schedule_update",
            "send_message",
            "session_list",
            "session_read",
            "session_search",
            "session_send",
            "spawn_agent",
            "update_plan",
            "wait_agent",
            "window_list",
            "write"
        ]
    );
    assert_eq!(first["max_tokens"], 1000);
    // The key stored (encrypted) with the provider is what the model call authenticates with.
    assert_eq!(
        *provider.credentials.lock().unwrap(),
        ["Bearer k", "Bearer k"]
    );
    let tool_message = requests[1]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["role"] == "tool")
        .expect("the second request carries the tool result");
    assert_eq!(tool_message["tool_call_id"], "call_1");
    worker.stop().await;
}
