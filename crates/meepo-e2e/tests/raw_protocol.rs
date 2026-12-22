//! The worker channel as a wire protocol: a hand-written worker sends sequences a real one never
#![allow(clippy::unwrap_used, clippy::expect_used)] // test helpers, not #[test] items
//! would and checks the server's answers.

mod support;

use std::time::Duration;

use serde_json::{Value, json};
use support::raw::{RawWorker, assistant_text, completed, started};
use support::{Space, Stack, eventually};

const WORKER: &str = "w_raw";

/// A server, a space, a greeted raw worker and one dispatched run it has accepted.
struct Setup {
    stack: Stack,
    space: Space,
    worker: RawWorker,
    run_id: String,
    epoch: u64,
}

async fn setup() -> Setup {
    let stack = Stack::start().await;
    let space = stack.space().await;
    let mut worker = RawWorker::open(stack.addr(), Some(&space.token))
        .await
        .unwrap();
    worker.greet(WORKER).await;
    let run_id = stack.console.send(&space.session_id, "go").await;
    let dispatch = worker.accept_dispatch().await;
    assert_eq!(dispatch["runId"], run_id);
    let epoch = dispatch["dispatchEpoch"].as_u64().unwrap();
    Setup {
        stack,
        space,
        worker,
        run_id,
        epoch,
    }
}

#[tokio::test]
async fn media_upload_requires_a_valid_token_and_live_epoch_and_caps_bytes() {
    let mut s = setup().await;
    s.worker
        .append(&s.run_id, s.epoch, vec![(1, started(WORKER))])
        .await
        .unwrap();
    let client = reqwest::Client::new();
    let request = |epoch: u64| {
        client.post(format!("http://{}/worker/media/send?workerId={WORKER}&runId={}&dispatchEpoch={epoch}&idempotencyKey=k&kind=file&fileName=a.txt",s.stack.addr(),s.run_id))
    };
    assert_eq!(
        request(s.epoch)
            .bearer_auth("invalid")
            .body("a")
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    assert_eq!(
        request(s.epoch + 1)
            .bearer_auth(&s.space.token)
            .body("a")
            .send()
            .await
            .unwrap()
            .status(),
        409
    );
    assert_eq!(
        request(s.epoch)
            .bearer_auth(&s.space.token)
            .body(vec![0; meepo_protocol::limits::MEDIA_MAX_BYTES + 1])
            .send()
            .await
            .unwrap()
            .status(),
        413
    );
    assert_eq!(
        request(s.epoch)
            .bearer_auth(&s.space.token)
            .body("")
            .send()
            .await
            .unwrap()
            .status(),
        400
    );
}

mod handshake {
    use super::*;

    #[tokio::test]
    async fn a_socket_without_a_bearer_token_is_refused() {
        let stack = Stack::start().await;
        assert!(RawWorker::open(stack.addr(), None).await.is_err());
    }

    #[tokio::test]
    async fn an_unknown_token_is_unauthorized_at_hello() {
        let stack = Stack::start().await;
        let mut worker = RawWorker::open(stack.addr(), Some("not-a-token"))
            .await
            .unwrap();
        let failure = worker
            .hello(WORKER, meepo_protocol::limits::BUILD_ID)
            .await
            .unwrap_err();
        assert_eq!(failure.reason, "unauthorized");
    }

    #[tokio::test]
    async fn requests_before_hello_are_unauthorized() {
        let stack = Stack::start().await;
        let space = stack.space().await;
        let mut worker = RawWorker::open(stack.addr(), Some(&space.token))
            .await
            .unwrap();
        let failure = worker
            .call(
                "run.reconcile",
                json!({"active": [], "recentlyFinished": []}),
            )
            .await
            .unwrap_err();
        assert_eq!(failure.reason, "unauthorized");
    }

    #[tokio::test]
    async fn a_different_development_build_is_refused() {
        let stack = Stack::start().await;
        let space = stack.space().await;
        let mut worker = RawWorker::open(stack.addr(), Some(&space.token))
            .await
            .unwrap();
        let failure = worker.hello(WORKER, "dev-other").await.unwrap_err();
        assert_eq!(failure.reason, "validation");
        let node = stack.console.get(&format!("/api/workers/{WORKER}")).await;
        assert_eq!(node["version"], "dev-other");
        assert_eq!(node["serverVersion"], meepo_protocol::limits::BUILD_ID);
        assert_eq!(node["status"], "offline");
        assert!(
            stack
                .console
                .get(&format!("/api/spaces/{}", space.id))
                .await["boundWorkerId"]
                .is_null()
        );
        assert_eq!(
            worker
                .call("worker.ready", json!({}))
                .await
                .unwrap_err()
                .reason,
            "unauthorized"
        );
    }

    #[tokio::test]
    async fn nothing_is_dispatched_before_worker_ready() {
        let stack = Stack::start().await;
        let space = stack.space().await;
        stack.console.send(&space.session_id, "go").await;
        let mut worker = RawWorker::open(stack.addr(), Some(&space.token))
            .await
            .unwrap();
        worker
            .hello(WORKER, meepo_protocol::limits::BUILD_ID)
            .await
            .unwrap();
        assert_eq!(
            worker
                .call("worker.ready", json!({}))
                .await
                .unwrap_err()
                .reason,
            "conflict"
        );
        worker
            .call(
                "run.reconcile",
                json!({"active": [], "recentlyFinished": []}),
            )
            .await
            .unwrap();
        assert!(
            worker
                .expect("run.dispatch", Duration::from_millis(1_500))
                .await
                .is_none()
        );

        worker.call("worker.ready", json!({})).await.unwrap();
        assert!(
            worker
                .expect("run.dispatch", Duration::from_secs(10))
                .await
                .is_some()
        );
    }

    #[tokio::test]
    async fn a_second_socket_of_the_same_worker_replaces_the_first() {
        let stack = Stack::start().await;
        let space = stack.space().await;
        let mut first = RawWorker::open(stack.addr(), Some(&space.token))
            .await
            .unwrap();
        first.greet(WORKER).await;
        let mut second = RawWorker::open(stack.addr(), Some(&space.token))
            .await
            .unwrap();
        second.greet(WORKER).await;
        assert!(first.closed_within(Duration::from_secs(5)).await);
    }
}

mod event_plane {
    use super::*;

    #[tokio::test]
    async fn duplicates_are_skipped_and_the_acknowledgement_is_cumulative() {
        let mut s = setup().await;
        let first = s
            .worker
            .append(
                &s.run_id,
                s.epoch,
                vec![(1, started(WORKER)), (2, assistant_text("a"))],
            )
            .await
            .unwrap();
        assert_eq!(first["ackedThrough"], 2);
        let replay = s
            .worker
            .append(
                &s.run_id,
                s.epoch,
                vec![
                    (1, started(WORKER)),
                    (2, assistant_text("a")),
                    (3, assistant_text("b")),
                ],
            )
            .await
            .unwrap();
        assert_eq!(replay["ackedThrough"], 3);
        assert_eq!(s.stack.console.events(&s.run_id).await.len(), 3);
    }

    #[tokio::test]
    async fn a_gap_is_reported_with_the_acknowledged_position_and_can_be_filled() {
        let mut s = setup().await;
        s.worker
            .append(&s.run_id, s.epoch, vec![(1, started(WORKER))])
            .await
            .unwrap();
        let gap = s
            .worker
            .append(&s.run_id, s.epoch, vec![(3, assistant_text("c"))])
            .await
            .unwrap_err();
        assert_eq!(gap.reason, "sequence_gap");
        assert_eq!(gap.detail["ackedThrough"], 1);

        let filled = s
            .worker
            .append(
                &s.run_id,
                s.epoch,
                vec![(2, assistant_text("b")), (3, assistant_text("c"))],
            )
            .await
            .unwrap();
        assert_eq!(filled["ackedThrough"], 3);
    }

    #[tokio::test]
    async fn a_stale_epoch_and_another_worker_are_fenced() {
        let mut s = setup().await;
        let stale = s
            .worker
            .append(&s.run_id, s.epoch + 1, vec![(1, started(WORKER))])
            .await
            .unwrap_err();
        assert_eq!(stale.reason, "fenced");

        let other_token = s.stack.worker_token(&s.space.id).await;
        let mut other = RawWorker::open(s.stack.addr(), Some(&other_token))
            .await
            .unwrap();
        other.greet("w_other").await;
        let foreign = other
            .append(&s.run_id, s.epoch, vec![(1, started("w_other"))])
            .await
            .unwrap_err();
        assert_eq!(foreign.reason, "fenced");
    }

    #[tokio::test]
    async fn content_before_run_started_is_invalid() {
        let mut s = setup().await;
        let failure = s
            .worker
            .append(&s.run_id, s.epoch, vec![(1, assistant_text("early"))])
            .await
            .unwrap_err();
        assert_eq!(failure.reason, "validation");
    }

    #[tokio::test]
    async fn a_retried_terminal_batch_succeeds_but_new_events_after_it_are_fenced() {
        let mut s = setup().await;
        let batch = || vec![(1, started(WORKER)), (2, completed())];
        s.worker.append(&s.run_id, s.epoch, batch()).await.unwrap();
        let retry = s.worker.append(&s.run_id, s.epoch, batch()).await.unwrap();
        assert_eq!(retry["ackedThrough"], 2);
        let late = s
            .worker
            .append(&s.run_id, s.epoch, vec![(3, assistant_text("late"))])
            .await
            .unwrap_err();
        assert_eq!(late.reason, "fenced");
        assert_eq!(s.stack.console.status(&s.run_id).await, "completed");
    }
}

mod tool_calls {
    use super::*;

    fn echo(run_id: &str, epoch: u64, key: &str, args: Value) -> Value {
        json!({"runId": run_id, "dispatchEpoch": epoch, "name": "echo", "args": args, "idempotencyKey": key})
    }

    #[tokio::test]
    async fn a_write_tool_returns_its_first_result_for_a_repeated_key() {
        let mut s = setup().await;
        s.worker
            .append(&s.run_id, s.epoch, vec![(1, started(WORKER))])
            .await
            .unwrap();
        let first = s
            .worker
            .call("tool.call", echo(&s.run_id, s.epoch, "k1", json!({"a": 1})))
            .await
            .unwrap();
        let repeat = s
            .worker
            .call("tool.call", echo(&s.run_id, s.epoch, "k1", json!({"a": 2})))
            .await
            .unwrap();
        assert_eq!(
            first, repeat,
            "the retry must get the first result, not run again"
        );
        let other = s
            .worker
            .call("tool.call", echo(&s.run_id, s.epoch, "k2", json!({"a": 2})))
            .await
            .unwrap();
        assert_ne!(first, other);
    }

    #[tokio::test]
    async fn an_unknown_tool_is_not_found_and_an_unstarted_run_may_not_call_tools() {
        let mut s = setup().await;
        let before_start = s
            .worker
            .call("tool.call", echo(&s.run_id, s.epoch, "k1", json!({})))
            .await
            .unwrap_err();
        assert_eq!(before_start.reason, "fenced");

        s.worker
            .append(&s.run_id, s.epoch, vec![(1, started(WORKER))])
            .await
            .unwrap();
        let unknown = s
            .worker
            .call(
                "tool.call",
                json!({"runId": s.run_id, "dispatchEpoch": s.epoch, "name": "nope", "args": {}, "idempotencyKey": "k"}),
            )
            .await
            .unwrap_err();
        assert_eq!(unknown.reason, "not_found");
    }

    #[tokio::test]
    async fn a_finished_run_may_not_call_tools() {
        let mut s = setup().await;
        s.worker
            .append(
                &s.run_id,
                s.epoch,
                vec![(1, started(WORKER)), (2, completed())],
            )
            .await
            .unwrap();
        let failure = s
            .worker
            .call("tool.call", echo(&s.run_id, s.epoch, "k1", json!({})))
            .await
            .unwrap_err();
        assert_eq!(failure.reason, "fenced");
    }
}

mod reconcile {
    use super::*;

    async fn reconnect(s: &Setup, active: Value) -> (RawWorker, Value) {
        let mut worker = RawWorker::open(s.stack.addr(), Some(&s.space.token))
            .await
            .unwrap();
        worker
            .hello(WORKER, meepo_protocol::limits::BUILD_ID)
            .await
            .unwrap();
        let verdict = worker
            .call(
                "run.reconcile",
                json!({"active": active, "recentlyFinished": []}),
            )
            .await
            .unwrap();
        (worker, verdict)
    }

    #[tokio::test]
    async fn a_run_the_worker_no_longer_reports_as_running_is_failed_as_lost() {
        let mut s = setup().await;
        s.worker
            .append(&s.run_id, s.epoch, vec![(1, started(WORKER))])
            .await
            .unwrap();
        let old = std::mem::replace(
            &mut s.worker,
            RawWorker::open(s.stack.addr(), Some(&s.space.token))
                .await
                .unwrap(),
        );
        drop(old);
        let (_worker, verdict) = reconnect(&s, json!([])).await;
        assert_eq!(verdict["valid"], json!([]));
        eventually("the run to be failed", || async {
            s.stack.console.status(&s.run_id).await == "failed"
        })
        .await;
        assert_eq!(
            s.stack.console.run(&s.run_id).await["terminalReason"],
            "worker_lost"
        );
    }

    #[tokio::test]
    async fn a_dispatch_the_worker_never_started_goes_back_to_the_queue() {
        let s = setup().await;
        let (mut worker, _verdict) = reconnect(&s, json!([])).await;
        assert_eq!(s.stack.console.status(&s.run_id).await, "queued");
        worker.call("worker.ready", json!({})).await.unwrap();
        let again = worker.accept_dispatch().await;
        assert_eq!(again["dispatchEpoch"].as_u64().unwrap(), s.epoch + 1);
    }

    #[tokio::test]
    async fn a_reported_run_stays_valid_with_its_acknowledged_position_and_a_wrong_epoch_is_invalid()
     {
        let mut s = setup().await;
        s.worker
            .append(
                &s.run_id,
                s.epoch,
                vec![(1, started(WORKER)), (2, assistant_text("a"))],
            )
            .await
            .unwrap();
        let (_worker, verdict) =
            reconnect(&s, json!([{"runId": s.run_id, "dispatchEpoch": s.epoch}])).await;
        assert_eq!(verdict["valid"], json!([s.run_id]));
        assert_eq!(verdict["ackedThrough"][&s.run_id], 2);

        let (_worker, verdict) = reconnect(
            &s,
            json!([{"runId": s.run_id, "dispatchEpoch": s.epoch + 1}]),
        )
        .await;
        assert_eq!(verdict["invalid"], json!([s.run_id]));
    }
}

#[tokio::test]
async fn a_server_extension_is_space_scoped_event_gated_and_revocable() {
    let stack = Stack::start().await;
    let space = stack.space().await;
    let other = stack
        .console
        .post("/api/spaces", json!({"name":"other"}))
        .await;
    let path = format!("/api/spaces/{}/extensions", space.id);
    let other_path = format!("/api/spaces/{}/extensions", other["id"].as_str().unwrap());
    let stack = stack
        .restart_after(|db| {
            let dir = db.parent().unwrap();
            std::fs::write(
                dir.join("extensions.toml"),
                format!(
                    r#"
[mcp.demo]
command = "{}"
cwd = "{}"
spaces = ["{}"]
exports = ["echo"]
[mcp.demo.aliases]
echo = "repeat_text"
"#,
                    env!("CARGO_BIN_EXE_mcp-fixture"),
                    dir.display(),
                    space.id
                ),
            )
            .unwrap();
        })
        .await;
    let input =
        json!({"alias":"repeat_text","installationId":"demo","exportName":"echo","revision":0});
    assert_eq!(stack.console.get(&other_path).await["options"], json!([]));
    assert_eq!(
        stack
            .console
            .attempt(reqwest::Method::PUT, &other_path, input.clone())
            .await
            .0,
        400
    );
    let selected = stack.console.put(&path, input.clone()).await;
    assert_eq!(selected["bindings"][0]["revision"], 1);
    assert_eq!(
        stack
            .console
            .attempt(reqwest::Method::PUT, &path, input)
            .await
            .0,
        409
    );
    let mut worker = RawWorker::open(stack.addr(), Some(&space.token))
        .await
        .unwrap();
    worker.greet(WORKER).await;
    let run = stack.console.send(&space.session_id, "go").await;
    let d = worker.accept_dispatch().await;
    let epoch = d["dispatchEpoch"].as_u64().unwrap();
    let spec = d["serverTools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "repeat_text")
        .unwrap();
    assert_eq!(spec["binding"]["source"], "mcp");
    let mut p = json!({"runId":run,"dispatchEpoch":epoch,"name":"repeat_text","bindingId":spec["binding"]["id"],"args":{"text":"hello"},"idempotencyKey":"k"});
    worker
        .append(&run, epoch, vec![(1, started(WORKER))])
        .await
        .unwrap();
    worker.call("tool.call", p.clone()).await.unwrap_err();
    worker.append(&run,epoch,vec![(2,json!({"type":"tool_call","toolCallId":"k","toolName":"repeat_text","args":p["args"]}))]).await.unwrap();
    let first = worker.call("tool.call", p.clone()).await.unwrap();
    assert!(first.to_string().contains("hello"));
    assert_eq!(first, worker.call("tool.call", p.clone()).await.unwrap());
    assert_eq!(stack.console.get(&path).await["bindings"][0]["calls"], 1);
    p["args"]["text"] = "different".into();
    worker.call("tool.call", p.clone()).await.unwrap_err();
    stack
        .console
        .put(&path, json!({"alias":"repeat_text","revision":1}))
        .await;
    p["args"]["text"] = "hello".into();
    assert_eq!(
        worker.call("tool.call", p).await.unwrap_err().reason,
        "fenced"
    );
    stack.server.stop().await;
}
