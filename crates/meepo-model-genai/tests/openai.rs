//! OpenAI Chat Completions, and the many services that copy it.

mod support;

use std::time::Duration;

use meepo_agent::{Effort, Message, ModelError, ModelEvent, Opaque, Part, Stop};
use meepo_model_genai::Protocol;
use serde_json::{Value, json};
use support::{Reply, client, data_lines, done, parts, request, run, serve};

fn chunk(delta: Value, finish: Value) -> Value {
    json!({"id": "c1", "object": "chat.completion.chunk", "created": 1, "model": "test-model",
           "choices": [{"index": 0, "delta": delta, "finish_reason": finish}]})
}

fn usage_chunk() -> Value {
    json!({"id": "c1", "object": "chat.completion.chunk", "created": 1, "model": "test-model",
           "choices": [],
           "usage": {"prompt_tokens": 20, "completion_tokens": 9, "total_tokens": 29,
                     "prompt_tokens_details": {"cached_tokens": 8},
                     "completion_tokens_details": {"reasoning_tokens": 4}}})
}

fn stream(chunks: Vec<Value>) -> Reply {
    Reply::sse(format!("{}data: [DONE]\n\n", data_lines(&chunks)))
}

mod responses {
    use super::*;

    #[tokio::test]
    async fn text_streams_in_fragments_and_ends_with_the_whole_message() {
        let (base, mock) = serve(vec![stream(vec![
            chunk(json!({"role": "assistant", "content": "Hel"}), Value::Null),
            chunk(json!({"content": "lo"}), Value::Null),
            chunk(json!({}), json!("stop")),
            usage_chunk(),
        ])])
        .await;
        let events = run(
            &client(Protocol::Openai, &base),
            request(vec![Message::user_text("hi")]),
        )
        .await;

        let deltas: Vec<_> = events
            .iter()
            .filter_map(|e| match e {
                ModelEvent::TextDelta(text) => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(deltas, ["Hel", "lo"]);
        let (message, usage, stop) = done(&events);
        assert_eq!(
            parts(message),
            [Part::Text {
                text: "Hello".to_owned()
            }]
        );
        assert_eq!(stop, Stop::End);
        // 20 prompt tokens include 8 cached ones; 9 output tokens include 4 of reasoning.
        assert_eq!(
            (usage.input, usage.cache_read, usage.output, usage.reasoning),
            (12, 8, 9, 4)
        );
        assert!(matches!(message, Message::Assistant { origin, .. } if origin == "openai"));

        assert_eq!(mock.path(0), "/v1/chat/completions");
        let body = mock.body(0);
        assert_eq!(body["model"], "test-model");
        assert_eq!(body["stream"], true);
        assert_eq!(
            body["messages"][0],
            json!({"role": "system", "content": "Be brief."})
        );
        assert_eq!(body["tools"][0]["function"]["name"], "echo");
    }

    #[tokio::test]
    async fn a_tool_call_arrives_whole_with_parsed_arguments() {
        let (base, _mock) = serve(vec![stream(vec![
            chunk(
                json!({"role": "assistant", "tool_calls": [{"index": 0, "id": "call_1",
                    "type": "function", "function": {"name": "echo", "arguments": "{\"v\":"}}]}),
                Value::Null,
            ),
            chunk(
                json!({"tool_calls": [{"index": 0, "function": {"arguments": "1}"}}]}),
                Value::Null,
            ),
            chunk(json!({}), json!("tool_calls")),
            usage_chunk(),
        ])])
        .await;
        let events = run(
            &client(Protocol::Openai, &base),
            request(vec![Message::user_text("hi")]),
        )
        .await;
        let (message, _, _) = done(&events);
        assert_eq!(
            parts(message),
            [Part::ToolCall {
                id: "call_1".to_owned(),
                name: "echo".to_owned(),
                args: json!({"v": 1}),
                opaque: None,
            }]
        );
    }

    #[tokio::test]
    async fn reasoning_is_kept_and_sent_back_with_the_next_request() {
        let (base, mock) = serve(vec![
            stream(vec![
                chunk(
                    json!({"role": "assistant", "reasoning_content": "let me think"}),
                    Value::Null,
                ),
                chunk(json!({"content": "42"}), Value::Null),
                chunk(json!({}), json!("stop")),
                usage_chunk(),
            ]),
            stream(vec![
                chunk(json!({"role": "assistant", "content": "ok"}), Value::Null),
                chunk(json!({}), json!("stop")),
                usage_chunk(),
            ]),
        ])
        .await;
        let client = client(Protocol::Openai, &base);
        let first = run(&client, request(vec![Message::user_text("q")])).await;
        let (answer, _, _) = done(&first);
        assert_eq!(
            parts(answer)[0],
            Part::Reasoning {
                text: Some("let me think".to_owned()),
                opaque: None
            }
        );

        run(
            &client,
            request(vec![
                Message::user_text("q"),
                answer.clone(),
                Message::user_text("again"),
            ]),
        )
        .await;
        assert_eq!(
            mock.body(1)["messages"][2]["reasoning_content"],
            "let me think"
        );
    }

    #[tokio::test]
    async fn a_response_cut_at_the_token_limit_says_so() {
        let (base, _mock) = serve(vec![stream(vec![
            chunk(
                json!({"role": "assistant", "content": "partial"}),
                Value::Null,
            ),
            chunk(json!({}), json!("length")),
            usage_chunk(),
        ])])
        .await;
        let events = run(
            &client(Protocol::Openai, &base),
            request(vec![Message::user_text("hi")]),
        )
        .await;
        assert_eq!(done(&events).2, Stop::MaxTokens);
    }

    #[tokio::test]
    async fn the_effort_reaches_the_provider() {
        let (base, mock) = serve(vec![stream(vec![
            chunk(json!({"role": "assistant", "content": "ok"}), Value::Null),
            chunk(json!({}), json!("stop")),
            usage_chunk(),
        ])])
        .await;
        let mut asked = request(vec![Message::user_text("hi")]);
        asked.effort = Some(Effort::High);
        run(&client(Protocol::Openai, &base), asked).await;
        assert_eq!(mock.body(0)["reasoning_effort"], "high");
    }

    #[tokio::test]
    async fn reasoning_from_another_provider_is_not_replayed() {
        let (base, mock) = serve(vec![stream(vec![
            chunk(json!({"role": "assistant", "content": "ok"}), Value::Null),
            chunk(json!({}), json!("stop")),
            usage_chunk(),
        ])])
        .await;
        let foreign = Message::Assistant {
            parts: vec![
                Part::Reasoning {
                    text: Some("claude thoughts".to_owned()),
                    opaque: Some(Opaque {
                        provider: "anthropic".to_owned(),
                        kind: "thought_signature".to_owned(),
                        data: json!("sig"),
                    }),
                },
                Part::Text {
                    text: "hello".to_owned(),
                },
            ],
            origin: "anthropic".to_owned(),
        };
        run(
            &client(Protocol::Openai, &base),
            request(vec![
                Message::user_text("a"),
                foreign,
                Message::user_text("b"),
            ]),
        )
        .await;
        let body = mock.body(0);
        assert_eq!(body["messages"][2]["content"], "hello");
        assert!(body["messages"][2].get("reasoning_content").is_none());
    }
}

mod failures {
    use super::*;

    async fn failure_of(reply: Reply) -> ModelError {
        let (base, _mock) = serve(vec![reply]).await;
        let events = run(
            &client(Protocol::Openai, &base),
            request(vec![Message::user_text("hi")]),
        )
        .await;
        match events.into_iter().last() {
            Some(ModelEvent::Failed(error)) => error,
            other => panic!("expected a failure, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn a_rate_limit_is_retryable_and_carries_the_providers_delay() {
        let error = failure_of(Reply::error(429, vec![("retry-after", "3".to_owned())])).await;
        assert!(matches!(
            error,
            ModelError::Retryable { after: Some(after), .. } if after == Duration::from_secs(3)
        ));
    }

    #[tokio::test]
    async fn a_millisecond_hint_wins_over_the_second_hint() {
        let error = failure_of(Reply::error(
            429,
            vec![
                ("retry-after", "30".to_owned()),
                ("retry-after-ms", "250".to_owned()),
            ],
        ))
        .await;
        assert!(matches!(
            error,
            ModelError::Retryable { after: Some(after), .. } if after == Duration::from_millis(250)
        ));
    }

    #[tokio::test]
    async fn a_server_error_is_retryable() {
        let error = failure_of(Reply::error(503, vec![])).await;
        assert!(matches!(error, ModelError::Retryable { after: None, .. }));
    }

    #[tokio::test]
    async fn a_rejected_key_is_fatal() {
        let error = failure_of(Reply::error(401, vec![])).await;
        assert!(matches!(error, ModelError::Fatal(_)));
    }

    #[tokio::test]
    async fn a_stream_that_just_ends_is_a_truncated_answer_not_a_finished_one() {
        let error = failure_of(stream_without_end()).await;
        assert_eq!(error, ModelError::Truncated);
    }

    fn stream_without_end() -> Reply {
        Reply::sse(data_lines(&[chunk(
            json!({"role": "assistant", "content": "Hal"}),
            Value::Null,
        )]))
    }

    #[tokio::test]
    async fn the_error_text_never_contains_the_key() {
        let error = failure_of(Reply::error(400, vec![])).await;
        let ModelError::Fatal(reason) = error else {
            panic!("expected Fatal");
        };
        assert!(!reason.contains("test-key"));
        assert!(
            reason.starts_with("HTTP 400"),
            "the provider's status is shown: {reason}"
        );
    }
}

mod cancellation {
    use std::convert::Infallible;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use axum::Router;
    use axum::body::Body;
    use axum::extract::State;
    use axum::http::header::CONTENT_TYPE;
    use axum::response::Response;
    use futures::stream;
    use tokio::net::TcpListener;

    use super::*;

    /// Sets a flag when the response body is dropped, which is when the connection goes away.
    struct DropFlag(Arc<AtomicBool>);

    impl Drop for DropFlag {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    async fn endless(State(closed): State<Arc<AtomicBool>>) -> Response {
        let first = format!(
            "data: {}\n\n",
            chunk(json!({"role": "assistant", "content": "Hel"}), Value::Null)
        );
        let flag = DropFlag(closed);
        let body = stream::unfold((Some(first), flag), |(first, flag)| async move {
            match first {
                Some(first) => Some((Ok::<_, Infallible>(first), (None, flag))),
                None => std::future::pending().await, // never ends: the client must hang up
            }
        });
        Response::builder()
            .header(CONTENT_TYPE, "text/event-stream")
            .body(Body::from_stream(body))
            .unwrap_or_default()
    }

    #[tokio::test]
    async fn dropping_the_receiver_hangs_up_on_the_provider() {
        let closed = Arc::new(AtomicBool::new(false));
        let app = Router::new().fallback(endless).with_state(closed.clone());
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let base = format!(
            "http://{}/v1/",
            listener.local_addr().unwrap_or_else(|e| panic!("{e}"))
        );
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let client = client(Protocol::Openai, &base);
        let mut rx =
            meepo_agent::ModelClient::stream(&client, request(vec![Message::user_text("hi")]));
        assert!(matches!(rx.recv().await, Some(ModelEvent::TextDelta(_))));
        drop(rx);

        for _ in 0..100 {
            if closed.load(Ordering::SeqCst) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("the connection stayed open after the request was cancelled");
    }
}

#[tokio::test]
async fn an_image_in_a_user_message_is_sent_as_a_data_url() {
    let (base, mock) = serve(vec![stream(vec![
        chunk(json!({"role": "assistant", "content": "ok"}), json!("stop")),
        usage_chunk(),
    ])])
    .await;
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
    run(&client(Protocol::Openai, &base), request(vec![picture])).await;

    let content = mock.body(0)["messages"][1]["content"].clone();
    assert_eq!(content[0], json!({"type": "text", "text": "what is this"}));
    assert_eq!(content[1]["type"], "image_url");
    assert_eq!(
        content[1]["image_url"]["url"],
        "data:image/jpeg;base64,QUJD"
    );
}

#[tokio::test]
async fn consecutive_dispatches_reuse_transport_with_separate_authorization() {
    use axum::{Router, extract::ConnectInfo, http::HeaderMap};
    use meepo_model_genai::{Endpoint, GenaiClient};
    use std::net::SocketAddr;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}/v1/", listener.local_addr().unwrap());
    let (tx, mut rx) = tokio::sync::mpsc::channel(2);
    let app = Router::new().fallback(
        move |ConnectInfo(peer): ConnectInfo<SocketAddr>, headers: HeaderMap| {
            let tx = tx.clone();
            async move {
                tx.send((peer, headers["authorization"].clone()))
                    .await
                    .unwrap();
                let body = stream(vec![chunk(json!({"content":"ok"}), json!("stop"))]).body;
                ([("content-type", "text/event-stream")], body)
            }
        },
    );
    let task = tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .unwrap();
    });
    let mut previous = None;
    for key in ["first", "second"] {
        let client = GenaiClient::new(&Endpoint {
            protocol: Protocol::Openai,
            base_url: base_url.clone(),
            api_key: key.into(),
            model: "example".into(),
        })
        .unwrap();
        let events = run(&client, request(vec![Message::user_text("test")])).await;
        done(&events);
        let (peer, header) = rx.recv().await.unwrap();
        assert_eq!(header, format!("Bearer {key}"));
        if let Some(last) = previous {
            assert_eq!(peer, last);
        }
        previous = Some(peer);
    }
    task.abort();
}
