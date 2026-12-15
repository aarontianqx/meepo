//! OpenAI Responses: stateless replay of encrypted reasoning.

mod support;

use meepo_agent::{Message, Opaque, Part, Stop};
use meepo_model_genai::Protocol;
use serde_json::{Value, json};
use support::{Reply, client, done, named_events, parts, request, run, serve};

fn answer_with_reasoning() -> Reply {
    Reply::sse(named_events(&[
        (
            "response.created",
            json!({"type": "response.created", "response": {"id": "resp_1"}}),
        ),
        (
            "response.output_item.done",
            json!({"type": "response.output_item.done", "output_index": 0,
                   "item": {"type": "reasoning", "id": "rs_1",
                            "summary": [{"type": "summary_text", "text": "thinking"}],
                            "encrypted_content": "enc=="}}),
        ),
        (
            "response.output_text.delta",
            json!({"type": "response.output_text.delta", "output_index": 1, "content_index": 0, "delta": "Hi"}),
        ),
        (
            "response.completed",
            json!({"type": "response.completed", "response": {
                "id": "resp_1", "status": "completed", "model": "test-model",
                "output": [
                    {"type": "reasoning", "id": "rs_1",
                     "summary": [{"type": "summary_text", "text": "thinking"}],
                     "encrypted_content": "enc=="},
                    {"type": "message", "role": "assistant",
                     "content": [{"type": "output_text", "text": "Hi"}]}],
                "usage": {"input_tokens": 20, "output_tokens": 9,
                          "input_tokens_details": {"cached_tokens": 8},
                          "output_tokens_details": {"reasoning_tokens": 4}}}}),
        ),
    ]))
}

#[tokio::test]
async fn encrypted_reasoning_is_replayed_once_and_nothing_is_stored_remotely() {
    let (base, mock) = serve(vec![answer_with_reasoning(), answer_with_reasoning()]).await;
    let client = client(Protocol::OpenaiResp, &base);

    let first = run(&client, request(vec![Message::user_text("q")])).await;
    let (assistant, usage, stop) = done(&first);
    assert_eq!(stop, Stop::End);
    assert_eq!(
        (usage.input, usage.cache_read, usage.output, usage.reasoning),
        (12, 8, 9, 4)
    );
    let kept = parts(assistant);
    assert!(
        kept.contains(&Part::Reasoning {
            text: None,
            opaque: Some(Opaque {
                provider: "openai_resp".to_owned(),
                kind: "thought_signature".to_owned(),
                data: json!("enc==")
            })
        }),
        "{kept:?}"
    );
    assert!(kept.contains(&Part::Text {
        text: "Hi".to_owned()
    }));

    run(
        &client,
        request(vec![
            Message::user_text("q"),
            assistant.clone(),
            Message::user_text("again"),
        ]),
    )
    .await;
    assert_eq!(mock.path(1), "/v1/responses");
    let body = mock.body(1);
    assert_eq!(body["store"], false);
    assert!(
        body["include"]
            .to_string()
            .contains("reasoning.encrypted_content")
    );
    let input = body["input"].as_array().cloned().unwrap_or_default();
    let reasoning: Vec<&Value> = input.iter().filter(|i| i["type"] == "reasoning").collect();
    assert_eq!(reasoning.len(), 1, "replayed exactly once: {input:?}");
    assert_eq!(reasoning[0]["encrypted_content"], "enc==");
}
