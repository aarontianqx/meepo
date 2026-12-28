//! Verify status and call pairing after each adapter has serialized the request.
mod support;
use meepo_agent::{Message, Part};
use meepo_model_genai::Protocol;
use serde_json::json;
use support::{Reply, client, request, run, serve};

#[tokio::test]
async fn mixed_results_preserve_the_error_only_on_the_failed_call() {
    for protocol in [
        Protocol::Anthropic,
        Protocol::Gemini,
        Protocol::Openai,
        Protocol::OpenaiResp,
    ] {
        let (base, mock) = serve(vec![Reply::error(400, vec![])]).await;
        let client = client(protocol, &base);
        let call = |id: &str| Part::ToolCall {
            id: id.into(),
            name: "echo".into(),
            args: json!({}),
            opaque: None,
        };
        let result = |id: &str, is_error| Message::ToolResult {
            call: id.into(),
            parts: vec![Part::Text {
                text: "same".into(),
            }],
            is_error,
        };
        run(
            &client,
            request(vec![
                Message::user_text("go"),
                Message::Assistant {
                    parts: vec![call("call_a"), call("call_b")],
                    origin: protocol.name().into(),
                },
                result("call_a", true),
                result("call_b", false),
            ]),
        )
        .await;
        let body = mock.body(0);
        let error = "[Tool error]\nsame";
        match protocol {
            Protocol::Anthropic => {
                let results = body["messages"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .flat_map(|m| m["content"].as_array().into_iter().flatten())
                    .filter(|p| p["type"] == "tool_result")
                    .collect::<Vec<_>>();
                assert_eq!(results.len(), 2);
                assert_eq!(results[0]["tool_use_id"], "call_a");
                assert_eq!(results[0]["is_error"], true);
                assert_eq!(results[0]["content"], "same");
                assert_eq!(results[1]["tool_use_id"], "call_b");
                assert!(results[1]["is_error"].is_null());
            }
            Protocol::Gemini => {
                let results = body["contents"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .flat_map(|m| m["parts"].as_array().into_iter().flatten())
                    .filter_map(|p| p.get("functionResponse"))
                    .collect::<Vec<_>>();
                assert_eq!(results.len(), 2);
                assert_eq!(results[0]["response"]["content"], error);
                assert_eq!(results[1]["response"]["content"], "same");
            }
            Protocol::Openai => {
                let results = body["messages"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|m| m["role"] == "tool")
                    .collect::<Vec<_>>();
                assert_eq!(results.len(), 2);
                assert_eq!(results[0]["tool_call_id"], "call_a");
                assert_eq!(results[0]["content"], error);
                assert_eq!(results[1]["content"], "same");
            }
            Protocol::OpenaiResp => {
                let results = body["input"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|m| m["type"] == "function_call_output")
                    .collect::<Vec<_>>();
                assert_eq!(results.len(), 2);
                assert_eq!(results[0]["call_id"], "call_a");
                assert_eq!(results[0]["output"], error);
                assert_eq!(results[1]["output"], "same");
            }
        }
    }
}
