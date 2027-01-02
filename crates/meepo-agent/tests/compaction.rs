//! Context compaction: trigger, safe tail boundary and journal replay.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::sync::Arc;

use meepo_agent::{
    Agent, AgentEvent, Journal, Message, ModelError, ModelEvent, Outcome, Part, Stop, Usage,
};
use serde_json::json;
use support::{Scripted, assistant, call, no_cancellations, settings, text, tools};
use tokio_util::sync::CancellationToken;

mod trigger_and_boundary {
    use super::*;

    #[tokio::test]
    async fn compaction_keeps_a_safe_tail_and_replays_to_the_live_context() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.jsonl");
        let (mut journal, _) = Journal::open(&path).unwrap();
        for i in 0..4 {
            journal
                .append_message(&Message::user_text(&"x".repeat(684)))
                .unwrap();
            journal
                .append_message(&Message::Assistant {
                    parts: vec![call(&format!("t{i}"), "echo", json!({"v":"hi"}))],
                    origin: "p".into(),
                })
                .unwrap();
            journal
                .append_message(&Message::ToolResult {
                    call: format!("t{i}"),
                    parts: vec![text("hi")],
                    is_error: false,
                })
                .unwrap();
        }
        drop(journal);
        let model = Scripted::new(vec![
            vec![(0, assistant(vec![text("SUMMARY")]))],
            vec![(0, assistant(vec![text("final")]))],
        ]);
        let (mut agent, _steer) =
            Agent::resume(model, tools(no_cancellations()), &path, 1_000, settings()).unwrap();
        let mut compacted = None;
        let outcome = agent
            .run_turn("last", CancellationToken::new(), |event| {
                if let AgentEvent::Compacted { kept, .. } = event {
                    compacted = Some(kept);
                }
            })
            .await;
        assert_eq!(outcome, Outcome::Completed);
        assert!(compacted.is_some(), "compaction should have triggered");
        assert!(matches!(
            &agent.messages()[0],
            Message::User { parts } if matches!(&parts[0], Part::Text { text } if text.contains("SUMMARY"))
        ));
        assert!(
            !matches!(agent.messages()[1], Message::ToolResult { .. }),
            "the tail never starts on a tool result"
        );
        let live = agent.messages().to_vec();
        drop(agent);
        let (_, replayed) = Journal::open(&path).unwrap();
        assert_eq!(replayed, live, "journal replay equals the live context");
    }
}

mod cancellation {
    use super::*;

    #[tokio::test]
    async fn cancelling_during_the_summary_request_keeps_the_history() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.jsonl");
        let big = "x".repeat(400);
        let mut script = vec![];
        for i in 0..4 {
            script.push(vec![(
                0,
                assistant(vec![text(&format!("answer {i} {big}"))]),
            )]);
        }
        script.push(vec![(5_000, assistant(vec![text("SUMMARY")]))]); // a slow compaction request
        let model = Scripted::new(script);
        let (mut agent, _steer) =
            Agent::resume(model, tools(no_cancellations()), &path, 1_200, settings()).unwrap();
        for i in 0..4 {
            agent
                .run_turn(&format!("q{i} {big}"), CancellationToken::new(), |_| {})
                .await;
        }
        let before = agent.messages().len();

        let cancel = CancellationToken::new();
        let trigger = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            trigger.cancel();
        });
        let started = std::time::Instant::now();
        let outcome = agent.run_turn("last", cancel, |_| {}).await;

        assert_eq!(outcome, Outcome::Cancelled);
        assert!(started.elapsed() < std::time::Duration::from_millis(500));
        assert_eq!(
            agent.messages().len(),
            before + 1,
            "no compaction, only the new input"
        );
    }
}

/// Four turns of 400-character exchanges: about 800 of the 1,000 tokens of the window.
async fn filled_agent(
    path: &std::path::Path,
    next: Vec<Vec<(u64, ModelEvent)>>,
) -> (Agent, Arc<Scripted>) {
    let big = "x".repeat(400);
    let mut script: Vec<Vec<(u64, ModelEvent)>> = (0..4)
        .map(|i| vec![(0, assistant(vec![text(&format!("answer {i} {big}"))]))])
        .collect();
    script.extend(next);
    let model = Scripted::new(script);
    let (mut agent, _steer) = Agent::resume(
        model.clone(),
        tools(no_cancellations()),
        path,
        1_120,
        settings(),
    )
    .unwrap();
    for i in 0..4 {
        agent
            .run_turn(&format!("q{i} {big}"), CancellationToken::new(), |_| {})
            .await;
    }
    (agent, model)
}

fn note_text(agent: &Agent) -> String {
    match &agent.messages()[0] {
        Message::User { parts } => match &parts[0] {
            Part::Text { text } => text.clone(),
            other => panic!("{other:?}"),
        },
        other => panic!("{other:?}"),
    }
}

mod summary_request {
    use super::*;

    #[tokio::test]
    async fn it_is_a_bounded_plain_request_without_tools() {
        let dir = tempfile::tempdir().unwrap();
        let (mut agent, model) = filled_agent(
            &dir.path().join("s.jsonl"),
            vec![
                vec![(0, assistant(vec![text("SUMMARY")]))],
                vec![(0, assistant(vec![text("final")]))],
            ],
        )
        .await;
        let mut seen = vec![];
        agent
            .run_turn("last", CancellationToken::new(), |event| seen.push(event))
            .await;

        let requests = model.requests.lock().unwrap();
        let summary = &requests[4];
        assert!(summary.system.contains("summarization assistant"));
        assert!(summary.tools.is_empty());
        assert!(matches!(summary.max_output, Some(64..=224)));
        assert_eq!(summary.messages.len(), 1);
        let Message::User { parts } = &summary.messages[0] else {
            panic!()
        };
        let Part::Text { text } = &parts[0] else {
            panic!()
        };
        assert!(text.starts_with("<conversation>\n[User]: q0 "));
        assert!(text.contains("[Assistant]: answer 0 "));
        assert!(text.contains("## Critical context"));
        // The streamed summary is not shown to anyone.
        assert!(
            !seen
                .iter()
                .any(|event| matches!(event, AgentEvent::TextDelta(_))),
            "{seen:?}"
        );
        assert!(note_text(&agent).starts_with("<system_note>[Summary of earlier events]\nSUMMARY"));
        assert!(requests[5].max_output.is_some_and(|n| n > 0 && n < 1120));
    }
}

mod failed_summary {
    use super::*;

    async fn compacted_after(failure: Vec<(u64, ModelEvent)>) -> (Agent, Vec<AgentEvent>) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.jsonl");
        let (mut agent, _) = filled_agent(
            &path,
            vec![failure, vec![(0, assistant(vec![text("final")]))]],
        )
        .await;
        let mut seen = vec![];
        let outcome = agent
            .run_turn("last", CancellationToken::new(), |event| seen.push(event))
            .await;
        assert_eq!(outcome, Outcome::Completed, "the turn goes on");
        let live = agent.messages().to_vec();
        let (_, replayed) = Journal::open(&path).unwrap();
        assert_eq!(replayed, live, "journal replay equals the live context");
        (agent, seen)
    }

    fn assert_dropped(agent: &Agent, seen: &[AgentEvent]) {
        let note = note_text(agent);
        assert!(note.contains("could not be summarized"), "{note}");
        assert!(
            seen.iter()
                .any(|event| matches!(event, AgentEvent::Compacted { .. })),
            "the console is told"
        );
        assert!(
            agent.messages().len() < 10,
            "older messages are gone: {}",
            agent.messages().len()
        );
    }

    #[tokio::test]
    async fn a_provider_error_drops_the_old_messages_and_keeps_the_tail() {
        let (agent, seen) = compacted_after(vec![(
            0,
            ModelEvent::Failed(ModelError::Fatal("boom".into())),
        )])
        .await;
        assert_dropped(&agent, &seen);
        assert!(!note_text(&agent).contains("excerpt"));
    }

    #[tokio::test]
    async fn an_empty_summary_counts_as_a_failure() {
        let (agent, seen) = compacted_after(vec![(0, assistant(vec![text("  ")]))]).await;
        assert_dropped(&agent, &seen);
    }

    #[tokio::test]
    async fn a_summary_cut_at_the_token_cap_is_never_kept() {
        let cut = ModelEvent::Done {
            message: Message::Assistant {
                parts: vec![text("half a summ")],
                origin: "p".to_owned(),
            },
            usage: Usage::default(),
            stop: Stop::MaxTokens,
        };
        let (agent, seen) = compacted_after(vec![(0, cut)]).await;
        assert_dropped(&agent, &seen);
        assert!(!note_text(&agent).contains("half a summ"));
    }

    #[tokio::test]
    async fn a_tail_over_the_budget_becomes_an_excerpt_of_the_latest_text() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.jsonl");
        // A 4,000-character last answer alone is 1,000 tokens, over the 200-token tail budget.
        let huge = format!("{}END", "h".repeat(4_000));
        let model = Scripted::new(vec![
            vec![(0, assistant(vec![text(&huge)]))],
            vec![(0, ModelEvent::Failed(ModelError::Fatal("boom".into())))],
            vec![(0, assistant(vec![text("final")]))],
        ]);
        let (mut agent, _) =
            Agent::resume(model, tools(no_cancellations()), &path, 1_000, settings()).unwrap();
        agent.run_turn("q0", CancellationToken::new(), |_| {}).await;
        let outcome = agent.run_turn("q1", CancellationToken::new(), |_| {}).await;
        assert_eq!(outcome, Outcome::Completed);
        let note = note_text(&agent);
        assert!(
            note.contains("[Incomplete recent-history excerpt]"),
            "{note}"
        );
        assert!(note.contains("hhhEND"));
    }
}

mod reported_usage {
    use super::*;

    #[tokio::test]
    async fn a_large_reported_context_triggers_compaction_that_the_text_alone_would_not() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.jsonl");
        let big = "x".repeat(400);
        // The provider says 900 tokens (system prompt and tools included) after one small turn.
        let heavy = ModelEvent::Done {
            message: Message::Assistant {
                parts: vec![text(&format!("answer {big}"))],
                origin: "p".to_owned(),
            },
            usage: Usage {
                input: 880,
                output: 20,
                ..Usage::default()
            },
            stop: Stop::End,
        };
        let model = Scripted::new(vec![
            vec![(0, heavy)],
            vec![(0, assistant(vec![text("SUMMARY")]))],
            vec![(0, assistant(vec![text("final")]))],
        ]);
        let (mut agent, _) =
            Agent::resume(model, tools(no_cancellations()), &path, 1_000, settings()).unwrap();
        agent
            .run_turn(&format!("q0 {big}"), CancellationToken::new(), |_| {})
            .await;
        // One exchange is about 200 tokens by its text: far below the 800 threshold.
        let mut compacted = false;
        agent
            .run_turn("last", CancellationToken::new(), |event| {
                compacted |= matches!(event, AgentEvent::Compacted { .. });
            })
            .await;
        assert!(compacted);
        assert!(note_text(&agent).contains("SUMMARY"));
    }
}

mod carry_over {
    use super::*;

    struct Carrier;
    #[async_trait::async_trait]
    impl meepo_agent::ContextProvider for Carrier {
        async fn refresh(
            &self,
            _: Option<&serde_json::Value>,
            at: meepo_agent::Boundary,
        ) -> meepo_agent::ContextUpdate {
            let compact = at == meepo_agent::Boundary::Compact;
            meepo_agent::ContextUpdate {
                system: if compact { "new" } else { "old" }.into(),
                state: serde_json::json!({"committed":compact}),
                reminder: if compact {
                    "project rules"
                } else {
                    "old update"
                }
                .into(),
                activation: String::new(),
            }
        }
    }

    #[tokio::test]
    async fn short_manual_refresh_commits_once_without_a_summary_request() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("manual.jsonl");
        let model = Scripted::new(vec![vec![(0, assistant(vec![text("answer")]))]]);
        let (mut agent, _) = Agent::resume(
            model.clone(),
            tools(no_cancellations()),
            &path,
            8192,
            settings(),
        )
        .unwrap();
        agent.set_context(Arc::new(Carrier));
        assert_eq!(
            agent
                .run_turn("current", CancellationToken::new(), |_| {})
                .await,
            Outcome::Completed
        );
        let cancel = CancellationToken::new();
        assert!(!agent.manual_compact("", &cancel, |_| {}).await.unwrap());
        assert_eq!(agent.context_state().unwrap()["committed"], true);
        let snapshot = std::fs::read(&path).unwrap();
        assert!(!agent.manual_compact("", &cancel, |_| {}).await.unwrap());
        assert_eq!(std::fs::read(&path).unwrap(), snapshot);
        assert_eq!(model.requests.lock().unwrap().len(), 1);
        assert_eq!(agent.messages(), Journal::open(&path).unwrap().1);
    }

    #[tokio::test]
    async fn carried_text_stays_local_and_out_of_summary_text() {
        let dir = tempfile::tempdir().unwrap();
        let (mut agent, _) = filled_agent(
            &dir.path().join("s.jsonl"),
            vec![
                vec![(0, assistant(vec![text("SUMMARY")]))],
                vec![(0, assistant(vec![text("final")]))],
            ],
        )
        .await;
        agent.set_context(Arc::new(Carrier));
        let mut kept = None;
        agent
            .run_turn("last", CancellationToken::new(), |event| {
                if let AgentEvent::Compacted { kept: k, .. } = event {
                    kept = Some(k);
                }
            })
            .await;

        let note = note_text(&agent);
        assert!(!note.contains("rules"));
        assert!(
            matches!(&agent.messages()[0],meepo_agent::Message::User{parts} if parts.iter().any(|p|matches!(p,meepo_agent::Part::Local{text,..} if text.contains("rules"))))
        );
        assert!(note.contains("SUMMARY"));
        let (_, replayed) = Journal::open(&dir.path().join("s.jsonl")).unwrap();
        assert_eq!(agent.messages(), replayed);
        assert!(!format!("{replayed:?}").contains("old update"));
        // `kept` counts the messages that stay verbatim behind the note: the note, those, and
        // the final answer. The input is already in the retained tail.
        assert_eq!(agent.messages().len(), 1 + kept.unwrap() + 1);
    }
}

#[tokio::test]
async fn a_large_live_input_does_not_rewrite_the_same_summary_after_each_tool() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session.jsonl");
    let (mut journal, _) = Journal::open(&path).unwrap();
    journal
        .append_message(&Message::user_text(&"a".repeat(5000)))
        .unwrap();
    drop(journal);
    let mut script = vec![vec![(0, assistant(vec![text("keep this decision")]))]];
    for id in ["one", "two", "three"] {
        script.push(vec![(
            0,
            assistant(vec![call(id, "echo", json!({"v":"ok"}))]),
        )]);
    }
    script.push(vec![(0, assistant(vec![text("done")]))]);
    let model = Scripted::new(script);
    let (mut agent, _) = Agent::resume(
        model.clone(),
        tools(no_cancellations()),
        &path,
        8192,
        settings(),
    )
    .unwrap();
    // The pinned prompt alone exceeds the soft limit of 80% of 8192 tokens.
    let goal = "x".repeat(26600);
    let mut summaries = 0;
    let outcome = agent
        .run_turn(&goal, CancellationToken::new(), |e| {
            if matches!(e, AgentEvent::SummaryRequest { .. }) {
                summaries += 1;
            }
        })
        .await;
    assert_eq!(summaries, 1);
    assert_eq!(outcome, Outcome::Completed);
    assert_eq!(agent.final_answer(), Some("done"));
    assert_eq!(model.requests.lock().unwrap().len(), 5);
    assert_eq!(agent.messages(), Journal::open(&path).unwrap().1);
}

#[tokio::test]
async fn tight_reply_budget_can_reclaim_a_recent_tool_group_without_losing_the_goal() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session.jsonl");
    // The tool pair fits in the normal 20% tail, but leaves no room for a reply.
    let model = Scripted::new(vec![
        vec![(
            0,
            assistant(vec![call("large", "echo", json!({"v":"z".repeat(2600)}))]),
        )],
        vec![(0, assistant(vec![text("echo succeeded")]))],
        vec![(0, assistant(vec![text("verified")]))],
    ]);
    let (mut agent, _) = Agent::resume(
        model.clone(),
        tools(no_cancellations()),
        &path,
        8192,
        settings(),
    )
    .unwrap();
    let goal = "x".repeat(26600);
    let outcome = agent
        .run_turn(&goal, CancellationToken::new(), |_| {})
        .await;
    assert_eq!(outcome, Outcome::Completed);
    assert_eq!(agent.final_answer(), Some("verified"));
    let requests = model.requests.lock().unwrap();
    assert_eq!(requests.len(), 3);
    let summary = meepo_agent::conversation_text(&requests[1].messages);
    assert!(summary.contains("[Assistant tool calls]: echo("));
    assert!(summary.contains("[Tool result]: echo:"));
    assert!(!summary.contains(&goal));
    assert_eq!(requests[2].messages.len(), 2);
    assert_eq!(requests[2].messages[1], Message::user_text(&goal));
    assert_eq!(agent.messages(), Journal::open(&path).unwrap().1);
}

#[tokio::test]
async fn one_long_turn_preserves_pinned_goal_and_final_answer() {
    let dir = tempfile::tempdir().unwrap();
    let mut script = vec![];
    for i in 0..6 {
        script.push(vec![(
            0,
            assistant(vec![call(
                &format!("e{i}"),
                "echo",
                json!({"v":"x".repeat(3000)}),
            )]),
        )]);
        if i == 4 {
            script.push(vec![(0, assistant(vec![text("work summary")]))]);
        }
    }
    script.push(vec![(0, assistant(vec![text("verified")]))]);
    let model = Scripted::new(script);
    let path = dir.path().join("session.jsonl");
    let (mut agent, _) = Agent::resume(
        model.clone(),
        tools(no_cancellations()),
        &path,
        8192,
        settings(),
    )
    .unwrap();
    let mut compacted = 0;
    let outcome = agent
        .run_turn("do not publish", CancellationToken::new(), |e| {
            if matches!(e, AgentEvent::Compacted { .. }) {
                compacted += 1
            }
        })
        .await;
    assert_eq!(outcome, Outcome::Completed);
    assert_eq!(compacted, 1);
    assert_eq!(agent.final_answer(), Some("verified"));
    assert_eq!(
        agent
            .messages()
            .iter()
            .filter(|m| **m == Message::user_text("do not publish"))
            .count(),
        1
    );
    assert_eq!(agent.messages(), Journal::open(&path).unwrap().1);
    for req in model.requests.lock().unwrap().iter() {
        assert!(
            req.messages.iter().map(Message::approx_tokens).sum::<u64>()
                + u64::from(req.max_output.unwrap())
                <= 8192
        );
    }
}

#[tokio::test]
async fn provider_baseline_survives_recreation_and_final_answer_survives_shrink() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("s");
    let mut last = assistant(vec![text("ok")]);
    if let ModelEvent::Done { usage, .. } = &mut last {
        usage.input = 7000;
    }
    let mut script = vec![vec![(0, assistant(vec![text("ok")]))]; 4];
    script.extend([
        vec![(0, last)],
        vec![(0, assistant(vec![text("summary")]))],
        vec![(0, assistant(vec![text("final")]))],
    ]);
    let model = Scripted::new(script);
    for _ in 0..5 {
        let (mut agent, _) = Agent::resume(
            model.clone(),
            tools(no_cancellations()),
            &path,
            8192,
            settings(),
        )
        .unwrap();
        assert_eq!(
            agent.run_turn("q", CancellationToken::new(), |_| {}).await,
            Outcome::Completed
        );
    }
    let (mut agent, _) =
        Agent::resume(model, tools(no_cancellations()), &path, 8192, settings()).unwrap();
    let old = agent.messages().len();
    assert_eq!(
        agent
            .run_turn("next", CancellationToken::new(), |_| {})
            .await,
        Outcome::Completed
    );
    assert!(agent.messages().len() < old || note_text(&agent).contains("summary"));
    assert_eq!(agent.final_answer(), Some("final"));
}

#[tokio::test]
async fn manual_summary_has_no_tools_and_failure_leaves_the_journal_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("j");
    let (mut agent, model) = filled_agent(
        &path,
        vec![vec![(
            0,
            ModelEvent::Failed(ModelError::Fatal("offline".into())),
        )]],
    )
    .await;
    let original = std::fs::read(&path).unwrap();
    let result = agent
        .manual_compact("keep decisions", &CancellationToken::new(), |_| {})
        .await;
    assert_eq!(result, Err(Outcome::Failed("summary_failed".into())));
    assert_eq!(std::fs::read(&path).unwrap(), original);
    let requests = model.requests.lock().unwrap();
    let request = &requests[4];
    assert!(request.tools.is_empty());
    assert!(format!("{:?}", request.messages).contains("keep decisions"));
}

#[tokio::test]
async fn auto_compaction_preserves_the_current_plan_once_and_keeps_it_local() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("plan.jsonl");
    let mut script = vec![vec![(
        0,
        assistant(vec![call(
            "plan",
            "update_plan",
            json!({"steps":[{"title":"Review","status":"waiting","reason":"Approval"}]}),
        )]),
    )]];
    for i in 0..5 {
        script.push(vec![(
            0,
            assistant(vec![call(
                &format!("e{i}"),
                "echo",
                json!({"v":"x".repeat(3000)}),
            )]),
        )]);
    }
    script.push(vec![(0, assistant(vec![text("summary")]))]);
    script.push(vec![(0, assistant(vec![text("summary continued")]))]);
    script.push(vec![(0, assistant(vec![text("done")]))]);
    let model = Scripted::new(script);
    let mut registry = tools(no_cancellations());
    registry.insert("update_plan".into(), Arc::new(meepo_agent::UpdatePlan));
    let (mut agent, _) = Agent::resume(model.clone(), registry, &path, 8192, settings()).unwrap();
    let outcome = agent
        .run_turn("check", CancellationToken::new(), |_| {})
        .await;
    assert_eq!(outcome, Outcome::Completed);
    let requests = model.requests.lock().unwrap();
    let last = requests.last().unwrap();
    assert_eq!(
        format!("{:?}", last.messages).matches("Approval").count(),
        1
    );
    assert!(!last.system.contains("Approval"));
    assert_eq!(Journal::open(&path).unwrap().1, agent.messages());
}

#[tokio::test]
async fn repeated_compaction_keeps_decisions_out_of_user_turns_after_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session.jsonl");
    for (i, decision) in ["Draft only", "Correction: read only", "Continue read only"]
        .iter()
        .enumerate()
    {
        let (mut journal, _) = Journal::open(&path).unwrap();
        journal
            .append_message(&Message::user_text(decision))
            .unwrap();
        for _ in 0..8 {
            journal
                .append_message(&Message::user_text(&"material ".repeat(100)))
                .unwrap();
        }
        drop(journal);
        let record = format!("## Session decisions\n{decision}\n## Critical context\nprogress {i}");
        let model = Scripted::new(vec![vec![(0, assistant(vec![text(&record)]))]]);
        let (mut agent, _) = Agent::resume(
            model.clone(),
            tools(no_cancellations()),
            &path,
            16384,
            settings(),
        )
        .unwrap();
        assert!(
            agent
                .manual_compact("", &CancellationToken::new(), |_| {})
                .await
                .unwrap()
        );
        let requests = model.requests.lock().unwrap();
        let input = meepo_agent::conversation_text(&requests[0].messages);
        assert!(input.contains(decision));
        if i > 0 {
            assert_eq!(input.matches("<previous-decisions>").count(), 1);
            assert!(input.contains(&format!("progress {}", i - 1)));
            assert!(!input.contains("[Summary of earlier events]"));
        }
        if i == 2 {
            assert!(!input.contains("Draft only"));
        }
    }
}
