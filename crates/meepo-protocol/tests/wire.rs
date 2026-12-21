//! The worker channel's wire format: framing, golden JSON for each message, and the tolerance
//! rules (requests reject unknown fields, events and results accept them).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use meepo_protocol::contract::contract;
use meepo_protocol::delta::{DeltaChannel, RunDelta};
use meepo_protocol::dispatch::{
    DeliveryMode, DispatchResult, DispatchSource, DispatchTarget, ModelConfig, ModelKind,
    RejectReason, RunDispatchParams, SessionKind,
};
use meepo_protocol::error::ErrorReason;
use meepo_protocol::events::{AppendParams, AppendResult, CanonicalEvent, SequencedEvent};
use meepo_protocol::handshake::{HeartbeatParams, HelloParams, ReconcileParams};
use meepo_protocol::jsonrpc::{
    Frame, RequestId, RpcError, encode_failure, encode_notification, encode_request, encode_success,
};
use meepo_protocol::method::{
    Delta, EventsAppend, Heartbeat, Hello, Notification, PromptPrepare, PromptRecord, Request,
    SessionCompaction, SessionSnapshot, TakeInput,
};
use meepo_protocol::notice::TakeInputParams;
use meepo_protocol::prompt::{
    MemoryMap, PrepareParams, PrepareResult, PromptSnapshot, RecordParams, ToolSummary,
};
use meepo_protocol::reasoning::ReasoningEffort;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

/// Serializes `value`, checks it equals `expected`, and checks it deserializes back unchanged.
fn assert_wire<T>(value: &T, expected: Value)
where
    T: Serialize + DeserializeOwned + PartialEq + std::fmt::Debug,
{
    assert_eq!(serde_json::to_value(value).unwrap(), expected);
    assert_eq!(&serde_json::from_value::<T>(expected).unwrap(), value);
}

mod framing {
    use super::*;

    #[test]
    fn a_request_a_notification_and_both_kinds_of_response_parse() {
        let request =
            Frame::parse(r#"{"jsonrpc":"2.0","id":7,"method":"worker.ready","params":{}}"#);
        assert_eq!(
            request.unwrap(),
            Frame::Request {
                id: RequestId::Number(7),
                method: "worker.ready".to_owned(),
                params: json!({})
            }
        );
        let notification = Frame::parse(r#"{"jsonrpc":"2.0","method":"run.abort","params":{}}"#);
        assert!(matches!(notification.unwrap(), Frame::Notification { .. }));
        let success = Frame::parse(r#"{"jsonrpc":"2.0","id":"a","result":{"x":1}}"#).unwrap();
        assert_eq!(
            success,
            Frame::Response {
                id: Some(RequestId::String("a".to_owned())),
                outcome: Ok(json!({"x": 1}))
            }
        );
        let failure = Frame::parse(
            r#"{"jsonrpc":"2.0","id":1,"error":{"code":-32005,"message":"m","data":{"reason":"fenced","retryable":false}}}"#,
        )
        .unwrap();
        let Frame::Response {
            outcome: Err(error),
            ..
        } = failure
        else {
            panic!("not an error")
        };
        assert_eq!(error.reason(), Some(ErrorReason::Fenced));
    }

    #[test]
    fn malformed_frames_map_to_the_standard_codes() {
        assert_eq!(Frame::parse("{").unwrap_err().code, -32700);
        assert_eq!(Frame::parse("[]").unwrap_err().code, -32600);
        assert_eq!(
            Frame::parse(r#"{"id":1,"method":"x"}"#).unwrap_err().code,
            -32600
        );
        assert_eq!(
            Frame::parse(r#"{"jsonrpc":"2.0","id":1.5,"method":"x"}"#)
                .unwrap_err()
                .code,
            -32600
        );
        assert_eq!(
            Frame::parse(r#"{"jsonrpc":"2.0","id":1}"#)
                .unwrap_err()
                .code,
            -32600
        );
        assert_eq!(
            Frame::parse(r#"{"jsonrpc":"2.0","id":1,"result":1,"error":{"code":1,"message":""}}"#)
                .unwrap_err()
                .code,
            -32600
        );
    }

    #[test]
    fn encoders_produce_the_documented_shapes() {
        let id = RequestId::Number(3);
        let params = HeartbeatParams {
            cleanup_warnings: 0,
            extension_failures: Default::default(),
            active_slots: 1,
            active_run_ids: vec!["r1".to_owned()],
        };
        let frame: Value =
            serde_json::from_str(&encode_request::<Heartbeat>(&id, &params)).unwrap();
        assert_eq!(
            frame,
            json!({"jsonrpc":"2.0","id":3,"method":"worker.heartbeat","params":{"cleanupWarnings":0,"extensionFailures":{},"activeSlots":1,"activeRunIds":["r1"]}})
        );
        let delta = RunDelta {
            run_id: "r1".to_owned(),
            channel: DeltaChannel::Text {
                text: "hi".to_owned(),
            },
        };
        let frame: Value = serde_json::from_str(&encode_notification::<Delta>(&delta)).unwrap();
        assert_eq!(
            frame,
            json!({"jsonrpc":"2.0","method":"run.delta","params":{"runId":"r1","channel":"text","text":"hi"}})
        );
        let ok: Value = serde_json::from_str(&encode_success(&id, &json!({}))).unwrap();
        assert_eq!(ok, json!({"jsonrpc":"2.0","id":3,"result":{}}));
        let error =
            RpcError::new(ErrorReason::SequenceGap, "gap").with_detail(json!({"ackedThrough": 4}));
        let failed: Value = serde_json::from_str(&encode_failure(None, &error)).unwrap();
        assert_eq!(failed["id"], Value::Null);
        assert_eq!(failed["error"]["code"], -32006);
        assert_eq!(failed["error"]["data"]["detail"]["ackedThrough"], 4);
    }

    #[test]
    fn only_transient_reasons_are_retryable() {
        let retryable = |reason| RpcError::new(reason, "").data.unwrap().retryable;
        assert!(retryable(ErrorReason::Unavailable));
        assert!(retryable(ErrorReason::RateLimited));
        assert!(!retryable(ErrorReason::Fenced));
        assert!(!retryable(ErrorReason::SequenceGap));
    }

    #[test]
    fn method_names_match_the_protocol() {
        assert_eq!(Hello::METHOD, "worker.hello");
        assert_eq!(EventsAppend::METHOD, "events.append");
        assert_eq!(Delta::METHOD, "run.delta");
        assert_eq!(PromptPrepare::METHOD, "prompt.prepare");
        assert_eq!(PromptRecord::METHOD, "prompt.record");
        assert_eq!(TakeInput::METHOD, "run.takeInput");
        assert_eq!(SessionSnapshot::METHOD, "session.snapshot");
        assert_eq!(SessionCompaction::METHOD, "session.compaction");
    }
}

mod golden {
    use super::*;

    #[test]
    fn input_request() {
        assert_wire(
            &TakeInputParams {
                run_id: "r".into(),
                dispatch_epoch: 2,
                batch_id: "batch".into(),
            },
            json!({"runId": "r", "dispatchEpoch": 2, "batchId":"batch"}),
        );
    }

    #[test]
    fn prompt_messages() {
        assert_wire(
            &PrepareParams {
                run_id: "r".into(),
                dispatch_epoch: 1,
            },
            json!({"runId": "r", "dispatchEpoch": 1}),
        );
        assert_wire(
            &PrepareResult {
                base: "You are Meepo.".into(),
                timezone: "Asia/Shanghai".into(),
                memory_map: None,
            },
            json!({"base": "You are Meepo.", "timezone": "Asia/Shanghai"}),
        );
        let snapshot = PromptSnapshot {
            current_memory_version: None,
            base: "b".into(),
            memory_map: Some(MemoryMap {
                text: "- a".into(),
                version: "abc".into(),
            }),
            system_prompt: "s".into(),
            tools: vec![ToolSummary {
                name: "read".into(),
                description: "Reads".into(),
            }],
        };
        assert_wire(
            &RecordParams {
                run_id: "r".into(),
                dispatch_epoch: 1,
                snapshot,
            },
            json!({"runId": "r", "dispatchEpoch": 1, "snapshot": {
                "base": "b", "memoryMap": {"text": "- a", "version": "abc"},
                "systemPrompt": "s", "tools": [{"name": "read", "description": "Reads"}]}}),
        );
    }

    #[test]
    fn hello() {
        let params = serde_json::from_value::<HelloParams>(json!({
            "protocol": {"min": 7, "max": 7}, "workerId": "w1", "hostname": "h", "os": "linux",
            "arch": "aarch64", "tags": ["gpu"], "capacity": {"maxSlots": 4}, "version": "0.1.0",
            "features": []
        }))
        .unwrap();
        assert_eq!(params.worker_id, "w1");
        assert_wire(&params, serde_json::to_value(&params).unwrap());
    }

    #[test]
    fn events_append_and_canonical_events() {
        let params = AppendParams {
            run_id: "r1".to_owned(),
            dispatch_epoch: 2,
            events: vec![
                SequencedEvent {
                    seq: 1,
                    event: CanonicalEvent::RunStarted {
                        worker_id: "w1".to_owned(),
                        session_id: Some("s1".to_owned()),
                        ticket_id: None,
                    },
                },
                SequencedEvent {
                    seq: 2,
                    event: CanonicalEvent::ToolCall {
                        tool_call_id: "c1".to_owned(),
                        tool_name: "echo".to_owned(),
                        args: json!({"v": 1}),
                    },
                },
                SequencedEvent {
                    seq: 3,
                    event: CanonicalEvent::RunDropped {},
                },
            ],
        };
        assert_wire(
            &params,
            json!({"runId":"r1","dispatchEpoch":2,"events":[
                {"seq":1,"event":{"type":"run_started","workerId":"w1","sessionId":"s1"}},
                {"seq":2,"event":{"type":"tool_call","toolCallId":"c1","toolName":"echo","args":{"v":1}}},
                {"seq":3,"event":{"type":"run_dropped"}}
            ]}),
        );
        assert_wire(
            &AppendResult {
                remaining_ms: None,
                acked_through: 3,
            },
            json!({"ackedThrough": 3}),
        );
    }

    #[test]
    fn dispatch_and_its_answers() {
        let params = RunDispatchParams {
            run_id: "r1".to_owned(),
            dispatch_epoch: 1,
            space_id: "sp".to_owned(),
            target: DispatchTarget::Turn {
                session_id: "s1".to_owned(),
                session_kind: SessionKind::Main,
                prompt: "hi".to_owned(),
                workspace_epoch: 0,
                more_queued: false,
                merged_source_ids: vec![],
                attachments: vec![],
            },
            source: DispatchSource::UserMessage {
                message_id: "m1".to_owned(),
            },
            delivery: DeliveryMode::Wait,
            current_time: 1_700_000_000_000,
            system_prompt_contribution: None,
            model: ModelConfig {
                kind: ModelKind::OpenaiResp,
                base_url: "https://example.invalid".to_owned(),
                api_key: "k".to_owned(),
                model: "m".to_owned(),
                context_window: 128_000,
                max_tokens: 8_192,
                reasoning_efforts: vec![ReasoningEffort::Low, ReasoningEffort::High],
                default_effort: Some(ReasoningEffort::Low),
                thinking_level: None,
                image_input: false,
            },
            server_tools: vec![],
            private_share: None,
            timeout_seconds: None,
        };
        let value = serde_json::to_value(&params).unwrap();
        assert_eq!(value["target"]["kind"], "turn");
        assert_eq!(value["target"]["sessionId"], "s1");
        assert_eq!(value["model"]["kind"], "openai_resp");
        assert_eq!(
            value["source"],
            json!({"kind":"user_message","messageId":"m1"})
        );
        assert_wire(&params, value);

        assert_wire(&DispatchResult::Accepted, json!({"status":"accepted"}));
        assert_wire(
            &DispatchResult::Rejected {
                reason: RejectReason::Draining,
                message: "bye".to_owned(),
            },
            json!({"status":"rejected","reason":"draining","message":"bye"}),
        );
    }

    #[test]
    fn deltas_flatten_their_channel() {
        assert_wire(
            &RunDelta {
                run_id: "r1".to_owned(),
                channel: DeltaChannel::Tool {
                    tool_call_id: "c1".to_owned(),
                    partial: json!("..."),
                },
            },
            json!({"runId":"r1","channel":"tool","toolCallId":"c1","partial":"..."}),
        );
    }
}

mod tolerance {
    use super::*;

    #[test]
    fn requests_reject_unknown_fields() {
        let reconcile = json!({"active": [], "recentlyFinished": [], "typo": 1});
        assert!(serde_json::from_value::<ReconcileParams>(reconcile).is_err());
        let append = json!({"runId":"r","dispatchEpoch":1,"events":[],"extra":true});
        assert!(serde_json::from_value::<AppendParams>(append).is_err());
    }

    #[test]
    fn events_and_results_accept_fields_added_later() {
        let event = json!({"type":"assistant_text","content":"x","addedLater":1});
        assert!(serde_json::from_value::<CanonicalEvent>(event).is_ok());
        assert!(serde_json::from_value::<AppendResult>(json!({"ackedThrough":1,"x":2})).is_ok());
    }

    #[test]
    fn only_completions_failures_merges_and_drops_end_a_run() {
        let completed = CanonicalEvent::RunCompleted {
            result_summary: None,
            usage: None,
        };
        let text = CanonicalEvent::AssistantText {
            content: String::new(),
        };
        assert!(completed.is_terminal());
        assert!(CanonicalEvent::RunDropped {}.is_terminal());
        assert!(!text.is_terminal());
    }
}

mod secrets_and_contract {
    use super::*;

    #[test]
    fn the_api_key_never_appears_in_debug_output() {
        let model = ModelConfig {
            kind: ModelKind::Anthropic,
            base_url: "u".to_owned(),
            api_key: "sk-secret-value".to_owned(),
            model: "m".to_owned(),
            context_window: 1,
            max_tokens: 1,
            reasoning_efforts: vec![],
            default_effort: None,
            thinking_level: None,
            image_input: false,
        };
        assert!(!format!("{model:?}").contains("sk-secret-value"));
    }

    #[test]
    fn the_contract_bundle_defines_every_wire_type() {
        let bundle = contract();
        let definitions = bundle["definitions"].as_object().unwrap();
        for name in [
            "HelloParams",
            "HelloResult",
            "ReconcileParams",
            "ReconcileResult",
            "HeartbeatParams",
            "AppendParams",
            "AppendResult",
            "CanonicalEvent",
            "RunDelta",
            "RunDispatchParams",
            "DispatchResult",
            "ToolCallParams",
            "ToolCallResult",
            "PrepareParams",
            "PrepareResult",
            "PromptSnapshot",
            "RecordParams",
            "RunAbortParams",
            "TakeInputParams",
            "SessionCloseParams",
            "RpcError",
            "ErrorData",
            "ReasoningEffort",
            "ModelConfig",
            "ServerToolSpec",
        ] {
            assert!(
                definitions.contains_key(name),
                "{name} missing from the contract"
            );
        }
    }
}
