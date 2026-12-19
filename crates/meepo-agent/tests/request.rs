//! What the loop asks of the model, and how it reacts to the model's failures.

mod support;

use std::time::Duration;

use meepo_agent::{
    Agent, AgentEvent, AgentSettings, Effort, Message, ModelError, ModelEvent, Outcome, Part, Stop,
    Usage,
};
use serde_json::json;
use support::{Scripted, assistant, call, no_cancellations, settings, text, tools};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

fn failed(error: ModelError) -> Vec<(u64, ModelEvent)> {
    vec![(0, ModelEvent::Failed(error))]
}

fn transient(after: Option<Duration>) -> ModelError {
    ModelError::Retryable {
        reason: "rate limited".to_owned(),
        after,
    }
}

mod request_content {
    use super::*;

    #[tokio::test]
    async fn every_request_carries_the_system_prompt_sorted_tools_and_options() {
        let dir = tempfile::tempdir().unwrap();
        let model = Scripted::new(vec![
            vec![(0, assistant(vec![call("e1", "echo", json!({"v": 1}))]))],
            vec![(0, assistant(vec![text("done")]))],
        ]);
        let settings = AgentSettings {
            effort: Some(Effort::High),
            max_output: 2048,
            ..settings()
        };
        let (mut agent, _steer) = Agent::resume(
            model.clone(),
            tools(no_cancellations()),
            &dir.path().join("session.jsonl"),
            1_000_000,
            settings,
        )
        .unwrap();
        agent.run_turn("hi", CancellationToken::new(), |_| {}).await;

        let requests = model.requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        for request in requests.iter() {
            assert_eq!(request.system, "You are a test agent.");
            assert_eq!(request.effort, Some(Effort::High));
            assert_eq!(request.max_output, Some(2048));
            let names: Vec<_> = request.tools.iter().map(|t| t.name.as_str()).collect();
            assert_eq!(
                names,
                ["camera", "echo", "sleep"],
                "tools are sorted for a stable prefix"
            );
        }
    }

    #[tokio::test]
    async fn usage_adds_up_over_the_requests_of_a_turn() {
        let dir = tempfile::tempdir().unwrap();
        let model = Scripted::new(vec![
            vec![(0, assistant(vec![call("e1", "echo", json!({"v": 1}))]))],
            vec![(0, assistant(vec![text("done")]))],
        ]);
        let (mut agent, _steer) = Agent::resume(
            model,
            tools(no_cancellations()),
            &dir.path().join("session.jsonl"),
            1_000_000,
            settings(),
        )
        .unwrap();
        agent.run_turn("hi", CancellationToken::new(), |_| {}).await;
        assert_eq!(
            agent.usage(),
            Usage {
                input: 20,
                output: 10,
                ..Usage::default()
            }
        );
    }

    #[tokio::test]
    async fn reasoning_fragments_reach_the_sink() {
        let dir = tempfile::tempdir().unwrap();
        let model = Scripted::new(vec![vec![
            (0, ModelEvent::ReasoningDelta("hmm".to_owned())),
            (0, assistant(vec![text("ok")])),
        ]]);
        let (mut agent, _steer) = Agent::resume(
            model,
            tools(no_cancellations()),
            &dir.path().join("session.jsonl"),
            1_000_000,
            settings(),
        )
        .unwrap();
        let mut seen = vec![];
        agent
            .run_turn("hi", CancellationToken::new(), |event| {
                if let AgentEvent::ReasoningDelta(text) = event {
                    seen.push(text);
                }
            })
            .await;
        assert_eq!(seen, ["hmm"]);
    }
}

mod failures {
    use super::*;

    #[allow(clippy::unwrap_used)] // a test helper, not a #[test] item
    fn agent(model: std::sync::Arc<Scripted>, dir: &std::path::Path) -> Agent {
        Agent::resume(
            model,
            tools(no_cancellations()),
            &dir.join("session.jsonl"),
            1_000_000,
            settings(),
        )
        .unwrap()
        .0
    }

    #[tokio::test(start_paused = true)]
    async fn a_transient_failure_waits_for_the_provider_hint_and_retries() {
        let dir = tempfile::tempdir().unwrap();
        let model = Scripted::new(vec![
            failed(transient(Some(Duration::from_secs(7)))),
            vec![(0, assistant(vec![text("ok")]))],
        ]);
        let mut agent = agent(model, dir.path());
        let started = Instant::now();
        let outcome = agent.run_turn("hi", CancellationToken::new(), |_| {}).await;
        assert_eq!(outcome, Outcome::Completed);
        assert_eq!(started.elapsed(), Duration::from_secs(7));
    }

    #[tokio::test(start_paused = true)]
    async fn without_a_hint_the_wait_grows_and_the_turn_fails_after_the_budget() {
        let dir = tempfile::tempdir().unwrap();
        let model = Scripted::new(vec![
            failed(transient(None)),
            failed(transient(None)),
            failed(transient(None)),
            failed(transient(None)),
        ]);
        let mut agent = agent(model.clone(), dir.path());
        let started = Instant::now();
        let outcome = agent.run_turn("hi", CancellationToken::new(), |_| {}).await;
        assert!(matches!(outcome, Outcome::Failed(_)));
        assert_eq!(started.elapsed(), Duration::from_secs(1 + 2 + 4));
        assert_eq!(model.requests.lock().unwrap().len(), 4);
    }

    #[tokio::test(start_paused = true)]
    async fn a_hint_beyond_the_limit_fails_the_turn_instead_of_waiting() {
        let dir = tempfile::tempdir().unwrap();
        let model = Scripted::new(vec![failed(transient(Some(Duration::from_secs(3600))))]);
        let mut agent = agent(model.clone(), dir.path());
        let outcome = agent.run_turn("hi", CancellationToken::new(), |_| {}).await;
        assert_eq!(outcome, Outcome::Failed("rate limited".to_owned()));
        assert_eq!(model.requests.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn a_fatal_failure_is_not_retried() {
        let dir = tempfile::tempdir().unwrap();
        let model = Scripted::new(vec![failed(ModelError::Fatal("bad key".to_owned()))]);
        let mut agent = agent(model.clone(), dir.path());
        let outcome = agent.run_turn("hi", CancellationToken::new(), |_| {}).await;
        assert_eq!(outcome, Outcome::Failed("bad key".to_owned()));
        assert_eq!(model.requests.lock().unwrap().len(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn cancelling_during_the_wait_ends_the_turn_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let model = Scripted::new(vec![failed(transient(Some(Duration::from_secs(30))))]);
        let mut agent = agent(model, dir.path());
        let cancel = CancellationToken::new();
        let trigger = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(1)).await;
            trigger.cancel();
        });
        let started = Instant::now();
        let outcome = agent.run_turn("hi", cancel, |_| {}).await;
        assert_eq!(outcome, Outcome::Cancelled);
        assert_eq!(started.elapsed(), Duration::from_secs(1));
    }

    #[tokio::test]
    async fn a_response_cut_at_the_limit_fails_the_turn_and_runs_no_half_written_call() {
        let dir = tempfile::tempdir().unwrap();
        let cut = ModelEvent::Done {
            message: Message::Assistant {
                parts: vec![text("I will"), call("c1", "echo", json!({"v": "tru"}))],
                origin: "anthropic".to_owned(),
            },
            usage: Usage::default(),
            stop: Stop::MaxTokens,
        };
        let model = Scripted::new(vec![vec![(0, cut)]]);
        let mut agent = agent(model, dir.path());
        let outcome = agent.run_turn("hi", CancellationToken::new(), |_| {}).await;
        assert_eq!(outcome, Outcome::Failed("output_limit".to_owned()));
        let Some(Message::Assistant { parts, .. }) = agent.messages().last() else {
            panic!("the cut message is kept");
        };
        assert!(
            parts
                .iter()
                .all(|part| !matches!(part, Part::ToolCall { .. }))
        );
    }
}

#[tokio::test(start_paused = true)]
async fn a_stalled_visible_stream_is_never_reissued() {
    let dir = tempfile::tempdir().unwrap();
    let model = Scripted::new(vec![vec![
        (0, ModelEvent::TextDelta("partial".into())),
        (125000, assistant(vec![text("late")])),
    ]]);
    let (mut agent, _) = Agent::resume(
        model.clone(),
        tools(no_cancellations()),
        &dir.path().join("j"),
        8192,
        settings(),
    )
    .unwrap();
    assert_eq!(
        agent.run_turn("q", CancellationToken::new(), |_| {}).await,
        Outcome::Failed("model_stream_idle".into())
    );
    assert_eq!(model.requests.lock().unwrap().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn first_packet_timeout_releases_the_stream_for_retry() {
    let dir = tempfile::tempdir().unwrap();
    let model = Scripted::new(vec![
        vec![(190000, assistant(vec![text("late")]))],
        vec![(0, assistant(vec![text("good")]))],
    ]);
    let (mut agent, _) = Agent::resume(
        model.clone(),
        tools(no_cancellations()),
        &dir.path().join("j"),
        8192,
        settings(),
    )
    .unwrap();
    assert_eq!(
        agent.run_turn("q", CancellationToken::new(), |_| {}).await,
        Outcome::Completed
    );
    assert_eq!(agent.final_answer(), Some("good"));
    assert_eq!(model.requests.lock().unwrap().len(), 2);
}
