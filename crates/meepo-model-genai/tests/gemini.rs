//! Gemini: calls without ids and thought signatures.

mod support;

use meepo_agent::{Message, Part};
use meepo_model_genai::Protocol;
use serde_json::{Value, json};
use support::{Reply, client, data_lines, done, parts, request, run, serve};

fn call_reply(signature: Option<&str>) -> Reply {
    let mut part = json!({"functionCall": {"name": "echo", "args": {"v": 1}}});
    if let Some(signature) = signature {
        part["thoughtSignature"] = json!(signature);
    }
    Reply::sse(data_lines(&[json!({
        "candidates": [{"content": {"role": "model", "parts": [part]}, "finishReason": "STOP"}],
        "usageMetadata": {"promptTokenCount": 10, "candidatesTokenCount": 3,
                          "thoughtsTokenCount": 2, "totalTokenCount": 15}
    })]))
}

fn text_reply(text: &str) -> Reply {
    Reply::sse(data_lines(&[json!({
        "candidates": [{"content": {"role": "model", "parts": [{"text": text}]},
                        "finishReason": "STOP"}],
        "usageMetadata": {"promptTokenCount": 12, "candidatesTokenCount": 1, "totalTokenCount": 13}
    })]))
}

fn result_of(call: &str) -> Message {
    Message::ToolResult {
        call: call.to_owned(),
        parts: vec![Part::Text {
            text: "echo:1".to_owned(),
        }],
        is_error: false,
    }
}

#[tokio::test]
async fn a_call_without_an_id_gets_a_unique_one_and_its_result_names_the_function() {
    let (base, mock) = serve(vec![call_reply(None), text_reply("ok"), call_reply(None)]).await;
    let client = client(Protocol::Gemini, &base);

    let first = run(&client, request(vec![Message::user_text("go")])).await;
    let (assistant, usage, _) = done(&first);
    let Part::ToolCall { id, opaque, .. } = &parts(assistant)[0] else {
        panic!("a tool call");
    };
    assert!(
        !id.starts_with("call#"),
        "genai's stand-in repeats across turns: {id}"
    );
    assert!(
        opaque.is_some(),
        "the provider's own id is kept for the way back"
    );
    // thoughtsTokenCount is part of the output: 3 candidates + 2 thoughts.
    assert_eq!((usage.input, usage.output, usage.reasoning), (10, 5, 2));

    run(
        &client,
        request(vec![
            Message::user_text("go"),
            assistant.clone(),
            result_of(id),
        ]),
    )
    .await;
    let body: Value = mock.body(1);
    assert!(mock.path(1).ends_with(":streamGenerateContent"));
    assert_eq!(
        body["contents"][1]["parts"][0]["functionCall"]["name"],
        "echo"
    );
    assert_eq!(
        body["contents"][2]["parts"][0]["functionResponse"]["name"],
        "echo"
    );

    // The same stand-in on a later turn must not collide with the first.
    let again = run(&client, request(vec![Message::user_text("again")])).await;
    let (second, _, _) = done(&again);
    let Part::ToolCall { id: later, .. } = &parts(second)[0] else {
        panic!("a tool call");
    };
    assert_ne!(later, id);
}

#[tokio::test]
async fn a_thought_signature_comes_back_attached_to_its_call() {
    let (base, mock) = serve(vec![call_reply(Some("sigG==")), text_reply("ok")]).await;
    let client = client(Protocol::Gemini, &base);
    let first = run(&client, request(vec![Message::user_text("go")])).await;
    let (assistant, _, _) = done(&first);
    let Some(Part::ToolCall { id, .. }) = parts(assistant)
        .iter()
        .find(|part| matches!(part, Part::ToolCall { .. }))
    else {
        panic!("a tool call");
    };
    run(
        &client,
        request(vec![
            Message::user_text("go"),
            assistant.clone(),
            result_of(id),
        ]),
    )
    .await;
    assert!(
        mock.body(1)["contents"][1].to_string().contains("sigG=="),
        "the signature is sent back: {}",
        mock.body(1)["contents"][1]
    );
}
