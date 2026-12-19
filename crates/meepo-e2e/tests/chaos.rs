//! Seeded link chaos against the real server and worker: whatever the link does, a run's events
//! are stored exactly once, in order, and the run completes.
//!
//! The link between worker and server is one TCP connection at a time, so requests cannot be
//! reordered or duplicated inside it; what can happen is that the connection dies at any moment
//! and that bytes in flight are lost, in either direction, before it does. The chaos below does
//! exactly that, at random moments while the model's replies are released one by one.
#![allow(clippy::unwrap_used, clippy::expect_used)] // test helpers, not #[test] items

mod support;

use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use support::models::{ScriptedModels, call, gated, text};
use support::proxy::Proxy;
use support::{Stack, TestWorker};
use tokio::sync::Notify;

const SEEDS: u64 = 12;
const TOOL_ROUNDS: usize = 4;

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Rng {
        Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }

    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    /// A value in `low..high`.
    fn between(&mut self, low: u64, high: u64) -> u64 {
        low + self.next() % (high - low)
    }
}

mod hostile_link {
    use super::*;

    #[tokio::test]
    async fn a_run_is_stored_exactly_once_under_random_link_failures() {
        for seed in 1..=SEEDS {
            run_with_chaos(seed).await;
        }
    }
}

async fn run_with_chaos(seed: u64) {
    let stack = Stack::start().await;
    let space = stack.space().await;
    let proxy = Arc::new(Proxy::start(stack.addr()).await);

    let gates: Vec<Arc<Notify>> = (0..=TOOL_ROUNDS).map(|_| Arc::new(Notify::new())).collect();
    let mut steps: Vec<_> = (0..TOOL_ROUNDS)
        .map(|round| {
            gated(
                &gates[round],
                vec![call(&format!("c{round}"), "echo", json!({"v": round}))],
            )
        })
        .collect();
    steps.push(gated(&gates[TOOL_ROUNDS], vec![text("final")]));
    let models = ScriptedModels::new(steps);
    let worker = TestWorker::start(
        format!("ws://{}", proxy.addr),
        &space.token,
        models.provider(),
    );
    worker.connected().await;
    let run_id = stack.console.send(&space.session_id, "go").await;

    // The model answers at random moments; the link fails at other random moments.
    let release = tokio::spawn({
        let mut rng = Rng::new(seed);
        async move {
            for gate in gates {
                tokio::time::sleep(Duration::from_millis(rng.between(20, 250))).await;
                gate.notify_one();
            }
        }
    });
    let chaos = tokio::spawn({
        let proxy = proxy.clone();
        let mut rng = Rng::new(seed ^ 0xC4A0_5000);
        async move {
            loop {
                tokio::time::sleep(Duration::from_millis(rng.between(10, 120))).await;
                match rng.between(0, 3) {
                    0 => proxy.cut(),
                    1 => {
                        proxy.mute_downstream(true); // acknowledgements are lost
                        tokio::time::sleep(Duration::from_millis(rng.between(5, 60))).await;
                        proxy.cut();
                        proxy.mute_downstream(false);
                    }
                    _ => {
                        proxy.mute_upstream(true); // requests are lost
                        tokio::time::sleep(Duration::from_millis(rng.between(5, 60))).await;
                        proxy.cut();
                        proxy.mute_upstream(false);
                    }
                }
            }
        }
    });

    stack.console.wait_for_status(&run_id, "completed").await;
    release.abort();
    chaos.abort();

    let context = format!("seed {seed}");
    let events = stack.console.events(&run_id).await;
    let seqs: Vec<u64> = events
        .iter()
        .map(|event| event["seq"].as_u64().unwrap())
        .collect();
    let expected_seqs: Vec<u64> = (1..=events.len() as u64).collect();
    assert_eq!(seqs, expected_seqs, "{context}: seq must be gapless");

    let mut expected_types = vec!["run_started".to_owned()];
    for _ in 0..TOOL_ROUNDS {
        expected_types.extend([
            "run_metric".to_owned(),
            "tool_call".to_owned(),
            "tool_result".to_owned(),
        ]);
    }
    expected_types.extend([
        "run_metric".to_owned(),
        "assistant_text".to_owned(),
        "run_completed".to_owned(),
    ]);
    assert_eq!(
        stack.console.event_types(&run_id).await,
        expected_types,
        "{context}: every event exactly once, in order"
    );

    let replies = stack
        .console
        .transcript(&space.session_id)
        .await
        .into_iter()
        .filter(|event| event["type"] == "assistant_text")
        .count();
    assert_eq!(replies, 1, "{context}: one reply in the transcript");
    worker.stop().await;
}
