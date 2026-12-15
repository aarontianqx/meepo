//! Anthropic Messages: signed thinking, tool use and cache accounting.

mod support;

use meepo_agent::{Message, ModelEvent, Opaque, Part, Stop};
use meepo_model_genai::Protocol;
use serde_json::{Value, json};
use support::{Reply, client, done, named_events, parts, request, run, serve};

fn message_start() -> (&'static str, Value) {
    (
        "message_start",
        json!({"type": "message_start", "message": {"id": "m1", "type": "message",
            "role": "assistant", "content": [], "model": "test-model",
            "usage": {"input_tokens": 10, "cache_creation_input_tokens": 3,
                      "cache_read_input_tokens": 5, "output_tokens": 1}}}),
    )
}

fn block_start(index: u32, block: Value) -> (&'static str, Value) {
    (
        "content_block_start",
        json!({"type": "content_block_start", "index": index, "content_block": block}),
    )
}

fn block_delta(index: u32, delta: Value) -> (&'static str, Value) {
    (
        "content_block_delta",
        json!({"type": "content_block_delta", "index": index, "delta": delta}),
    )
}

fn block_stop(index: u32) -> (&'static str, Value) {
    (
        "content_block_stop",
        json!({"type": "content_block_stop", "index": index}),
    )
}

fn message_end(reason: &str) -> Vec<(&'static str, Value)> {
    vec![
        (
            "message_delta",
            json!({"type": "message_delta", "delta": {"stop_reason": reason, "stop_sequence": null},
                   "usage": {"output_tokens": 21}}),
        ),
        ("message_stop", json!({"type": "message_stop"})),
    ]
}

/// Thinking with a signature, a sentence, and a tool call.
fn thinking_then_tool_use() -> Reply {
    let mut events = vec![
        message_start(),
        block_start(0, json!({"type": "thinking", "thinking": ""})),
        block_delta(0, json!({"type": "thinking_delta", "thinking": "hmm"})),
        block_delta(0, json!({"type": "signature_delta", "signature": "sig=="})),
        block_stop(0),
        block_start(1, json!({"type": "text", "text": ""})),
        block_delta(1, json!({"type": "text_delta", "text": "Checking."})),
        block_stop(1),
        block_start(
            2,
            json!({"type": "tool_use", "id": "toolu_1", "name": "echo", "input": {}}),
        ),
        block_delta(
            2,
            json!({"type": "input_json_delta", "partial_json": "{\"v\":"}),
        ),
        block_delta(2, json!({"type": "input_json_delta", "partial_json": "1}"})),
        block_stop(2),
    ];
    events.extend(message_end("tool_use"));
    Reply::sse(named_events(&events))
}

fn plain_answer() -> Reply {
    let mut events = vec![
        message_start(),
        block_start(0, json!({"type": "text", "text": ""})),
        block_delta(0, json!({"type": "text_delta", "text": "done"})),
        block_stop(0),
    ];
    events.extend(message_end("end_turn"));
    Reply::sse(named_events(&events))
}

#[tokio::test]
async fn thinking_signature_and_tool_call_survive_a_round_trip() {
    let (base, mock) = serve(vec![thinking_then_tool_use(), plain_answer()]).await;
    let client = client(Protocol::Anthropic, &base);

    let first = run(&client, request(vec![Message::user_text("go")])).await;
    assert!(
        first
            .iter()
            .any(|e| matches!(e, ModelEvent::ReasoningDelta(t) if t == "hmm"))
    );
    let (assistant, usage, stop) = done(&first);
    assert_eq!(stop, Stop::End);
    // Anthropic reports 10 fresh input tokens apart from 5 cache reads and 3 cache writes.
    assert_eq!(
        (
            usage.input,
            usage.cache_read,
            usage.cache_write,
            usage.output
        ),
        (10, 5, 3, 21)
    );
    let kept = parts(assistant);
    assert_eq!(
        kept[0],
        Part::Reasoning {
            text: Some("hmm".to_owned()),
            opaque: Some(Opaque {
                provider: "anthropic".to_owned(),
                kind: "thought_signature".to_owned(),
                data: json!("sig==")
            })
        }
    );
    assert_eq!(
        kept[1],
        Part::Text {
            text: "Checking.".to_owned()
        }
    );
    assert!(matches!(&kept[2], Part::ToolCall { id, name, args, .. }
        if id == "toolu_1" && name == "echo" && args == &json!({"v": 1})));

    let result = Message::ToolResult {
        call: "toolu_1".to_owned(),
        parts: vec![Part::Text {
            text: "echo:1".to_owned(),
        }],
        is_error: false,
    };
    run(
        &client,
        request(vec![Message::user_text("go"), assistant.clone(), result]),
    )
    .await;

    let body = mock.body(1);
    assert_eq!(mock.path(1), "/v1/messages");
    assert_eq!(body["system"], "Be brief.");
    let replayed = &body["messages"][1]["content"];
    assert_eq!(
        replayed[0],
        json!({"type": "thinking", "thinking": "hmm", "signature": "sig=="}),
        "the signed thinking block comes first, unchanged"
    );
    assert_eq!(replayed[1]["type"], "text");
    assert_eq!(replayed[2]["type"], "tool_use");
    assert_eq!(replayed[2]["id"], "toolu_1");
    let answer = &body["messages"][2]["content"][0];
    assert_eq!(answer["type"], "tool_result");
    assert_eq!(answer["tool_use_id"], "toolu_1");
}

#[tokio::test]
async fn thinking_signed_by_another_provider_is_dropped() {
    let (base, mock) = serve(vec![plain_answer()]).await;
    let foreign = Message::Assistant {
        parts: vec![
            Part::Reasoning {
                text: Some("gpt thoughts".to_owned()),
                opaque: None,
            },
            Part::Text {
                text: "hello".to_owned(),
            },
        ],
        origin: "openai".to_owned(),
    };
    run(
        &client(Protocol::Anthropic, &base),
        request(vec![
            Message::user_text("a"),
            foreign,
            Message::user_text("b"),
        ]),
    )
    .await;
    let content = &mock.body(0)["messages"][1]["content"];
    assert!(
        !content.to_string().contains("thinking"),
        "foreign reasoning would be rejected without a valid signature: {content}"
    );
}

#[tokio::test]
async fn overload_reported_inside_the_stream_is_a_transient_failure() {
    let overloaded = named_events(&[
        message_start(),
        (
            "error",
            json!({"type": "error", "error": {"type": "overloaded_error", "message": "Overloaded"}}),
        ),
    ]);
    let (base, _mock) = serve(vec![Reply::sse(overloaded)]).await;
    let events = run(
        &client(Protocol::Anthropic, &base),
        request(vec![Message::user_text("hi")]),
    )
    .await;
    assert!(
        matches!(
            events.last(),
            Some(ModelEvent::Failed(
                meepo_agent::ModelError::Retryable { .. }
            ))
        ),
        "{events:?}"
    );
}

#[tokio::test]
async fn an_image_in_a_user_message_is_sent_as_a_base64_source() {
    let (base, mock) = serve(vec![Reply::sse(named_events(&[message_start()]))]).await;
    let picture = Message::User {
        parts: vec![
            Part::Text {
                text: "what is this".to_owned(),
            },
            Part::Image {
                mime: "image/jpeg".to_owned(),
                data: "QUJD".to_owned(),
            },
        ],
    };
    run(&client(Protocol::Anthropic, &base), request(vec![picture])).await;

    let content = mock.body(0)["messages"][0]["content"].clone();
    assert_eq!(content[0]["text"], "what is this");
    assert_eq!(content[1]["type"], "image");
    assert_eq!(content[1]["source"]["type"], "base64");
    assert_eq!(content[1]["source"]["media_type"], "image/jpeg");
    assert_eq!(content[1]["source"]["data"], "QUJD");
}
