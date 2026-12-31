//! What an agent in a chat window learns and does besides its turns: imported history that rides
//! in the next prompt, the bot's own posts, structured questions, and the attachments a run may fetch.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::num::NonZeroUsize;

use meepo_core::{
    DomainError, Question, QuestionAnswer, QuestionOption, QuestionStatus, SessionKind,
};
use meepo_protocol::dispatch::Attachment;
use meepo_server_domain::{
    BotPost, ChatMessage, Effect, HistoryEntry, ImStore, NewCompaction, NewSpace, OpenWindow,
    OutboundStore, QuestionEffects, QuestionStore, Resolution, SessionStore, SpaceStore,
    WorkerStore,
};
use meepo_server_store::{SecretKey, SqliteStore};
use serde_json::json;

const KEY: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const CHANNEL: &str = "chn_1";

async fn open() -> (SqliteStore, String, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteStore::open(
        &dir.path().join("chat.db"),
        NonZeroUsize::new(2).unwrap(),
        SecretKey::parse(KEY).unwrap(),
    )
    .await
    .unwrap();
    let space = store
        .create_space(
            "owner",
            NewSpace {
                name: "s".to_owned(),
                ..NewSpace::default()
            },
            0,
        )
        .await
        .unwrap()
        .id;
    (store, space, dir)
}

fn window(space_id: &str, thread: &str) -> OpenWindow {
    OpenWindow {
        space_id: space_id.to_owned(),
        channel_id: CHANNEL.to_owned(),
        chat_id: "oc_1".to_owned(),
        thread_id: thread.to_owned(),
        kind: SessionKind::Thread,
        anchor_message_id: Some("om_anchor".to_owned()),
        prewarm_card_id: None,
    }
}

fn message(id: &str, text: &str) -> ChatMessage {
    ChatMessage {
        direct: None,
        message_id: id.to_owned(),
        text: text.to_owned(),
        author_id: "ou_a".to_owned(),
        author_name: "Ann".to_owned(),
        chat_label: None,
        sent_at: Some(5),
        attachments: vec![],
    }
}

fn history(id: &str, content: &str) -> HistoryEntry {
    HistoryEntry {
        external_id: id.to_owned(),
        kind: "message".to_owned(),
        payload: json!({
            "role": "user", "author": "Bea", "authorOpenId": "ou_b",
            "content": content, "sentAt": 1,
        }),
    }
}

mod history_only_entries {
    use super::*;

    #[tokio::test]
    async fn ride_in_the_next_prompt_once() {
        let (store, space, _dir) = open().await;
        let session = store.open_window(window(&space, "t"), 1).await.unwrap();
        store
            .append_history(&session.id, vec![history("h1", "from the thread")], 2)
            .await
            .unwrap();

        let first = store
            .post_chat_turn(CHANNEL, &session.id, message("om_1", "hello"), 3)
            .await
            .unwrap()
            .unwrap();
        assert!(first.prompt.contains("from the thread"), "{}", first.prompt);
        assert!(first.prompt.contains("hello"));
        assert!(
            first.prompt.find("from the thread") < first.prompt.find("hello"),
            "context comes before the turn"
        );

        let second = store
            .post_chat_turn(CHANNEL, &session.id, message("om_2", "again"), 4)
            .await
            .unwrap()
            .unwrap();
        assert!(
            !second.prompt.contains("from the thread"),
            "{}",
            second.prompt
        );
    }

    #[tokio::test]
    async fn a_snapshot_holds_the_past_of_its_run_and_not_what_its_prompt_carried_or_what_follows()
    {
        let (store, space, _dir) = open().await;
        let session = store.open_window(window(&space, "t"), 1).await.unwrap();
        store
            .append_history(&session.id, vec![history("h1", "from the thread")], 2)
            .await
            .unwrap();
        let first = store
            .post_chat_turn(CHANNEL, &session.id, message("om_1", "hello"), 3)
            .await
            .unwrap()
            .unwrap();
        let second = store
            .post_chat_turn(CHANNEL, &session.id, message("om_2", "again"), 4)
            .await
            .unwrap()
            .unwrap();

        // The first run's prompt already carried the import, and the second turn queued behind it.
        let past = store
            .session_snapshot(&first.id, 0, 100)
            .await
            .unwrap()
            .events;
        assert!(past.is_empty(), "{past:?}");

        // The second run follows the first turn and the import that turn carried.
        let past = store
            .session_snapshot(&second.id, 0, 100)
            .await
            .unwrap()
            .events;
        let kinds: Vec<&str> = past.iter().map(|event| event.kind.as_str()).collect();
        assert_eq!(kinds, ["message", "user_message"]);
        let rest = store
            .session_snapshot(&second.id, past[0].seq, 100)
            .await
            .unwrap();
        assert_eq!(rest.events.len(), 1);
    }

    #[tokio::test]
    async fn a_summary_replaces_the_prefix_it_covers_for_the_next_rebuild() {
        let (store, space, _dir) = open().await;
        let session = store.open_window(window(&space, "t"), 1).await.unwrap();
        let mut runs = vec![];
        for (n, id) in ["om_1", "om_2", "om_3"].into_iter().enumerate() {
            let run = store
                .post_chat_turn(CHANNEL, &session.id, message(id, "turn"), 2 + n as i64)
                .await
                .unwrap()
                .unwrap();
            runs.push(run);
        }
        let third = &runs[2].id;
        let before = store.session_snapshot(third, 0, 100).await.unwrap();
        assert!(before.summary.is_none());
        let seqs: Vec<u64> = before.events.iter().map(|event| event.seq).collect();
        assert_eq!(seqs.len(), 2);
        let summary = |covers, degraded| NewCompaction {
            covers_through_seq: covers,
            summary: format!("through {covers}"),
            degraded,
        };

        // It must end inside the history before the run's own input.
        for covers in [0, seqs[1] + 1, 99] {
            let refused = store
                .save_compaction(third, summary(covers, false), 9)
                .await;
            assert!(
                matches!(refused, Err(DomainError::Validation(_))),
                "{covers}"
            );
        }
        store
            .save_compaction(third, summary(seqs[0], false), 9)
            .await
            .unwrap();

        let after = store.session_snapshot(third, 0, 100).await.unwrap();
        let kept = after.summary.unwrap();
        assert_eq!(
            (kept.covers_through_seq, kept.summary.as_str()),
            (seqs[0], format!("through {}", seqs[0]).as_str())
        );
        let rest: Vec<u64> = after.events.iter().map(|event| event.seq).collect();
        assert_eq!(rest, [seqs[1]]);
        // A page that continues does not repeat the summary.
        let next = store.session_snapshot(third, seqs[0], 100).await.unwrap();
        assert!(next.summary.is_none());

        // An excerpt never replaces a summary, is not read back, and leaves a note.
        store
            .save_compaction(third, summary(seqs[0], true), 10)
            .await
            .unwrap();
        store
            .save_compaction(third, summary(seqs[1], true), 11)
            .await
            .unwrap();
        let kept = store.session_snapshot(third, 0, 100).await.unwrap().summary;
        assert_eq!(kept.unwrap().covers_through_seq, seqs[0]);
        let notes = store
            .session_events(&session.id, 0, 100)
            .await
            .unwrap()
            .into_iter()
            .filter(|event| event.kind == "system_note")
            .count();
        assert_eq!(
            notes, 1,
            "the excerpt that stored got a note, the repeat did not"
        );
    }

    #[tokio::test]
    async fn the_cursor_tells_a_fresh_session_from_a_running_one() {
        let (store, space, _dir) = open().await;
        let session = store.open_window(window(&space, "t"), 1).await.unwrap();
        let fresh = store.turn_cursor(&session.id).await.unwrap();
        assert!(!fresh.started);

        store
            .post_chat_turn(CHANNEL, &session.id, message("om_1", "hello"), 3)
            .await
            .unwrap();
        let running = store.turn_cursor(&session.id).await.unwrap();
        assert!(running.started);
        assert_eq!(running.last_sent_at, Some(5));
    }

    #[tokio::test]
    async fn a_system_turn_runs_once_per_key() {
        let (store, space, _dir) = open().await;
        let session = store.open_window(window(&space, "t"), 1).await.unwrap();
        let first = store
            .post_system_turn(CHANNEL, &session.id, "k1", "it timed out", 2)
            .await
            .unwrap();
        assert!(first.is_some_and(|run| run.prompt.contains("it timed out")));
        assert!(
            store
                .post_system_turn(CHANNEL, &session.id, "k1", "it timed out", 3)
                .await
                .unwrap()
                .is_none()
        );
    }
}

mod bot_posts {
    use super::*;

    fn post(key: &str, sub_id: &str, text: &str) -> BotPost {
        BotPost {
            idempotency_key: key.to_owned(),
            channel_id: CHANNEL.to_owned(),
            chat_id: "oc_1".to_owned(),
            sub_id: sub_id.to_owned(),
            external_message_id: format!("om_{key}"),
            author: "bot (bot)".to_owned(),
            text: text.to_owned(),
            created_at: 10,
        }
    }

    #[tokio::test]
    async fn a_post_is_found_by_its_key_and_reaches_the_window_it_names() {
        let (store, space, _dir) = open().await;
        let session = store.open_window(window(&space, "t"), 1).await.unwrap();
        store
            .record_bot_post(post("k1", "t", "deployed"), Some(&session.id))
            .await
            .unwrap();

        assert_eq!(
            store
                .bot_post("k1")
                .await
                .unwrap()
                .map(|post| post.external_message_id),
            Some("om_k1".to_owned())
        );
        assert!(store.bot_post("k2").await.unwrap().is_none());
        let run = store
            .post_chat_turn(CHANNEL, &session.id, message("om_1", "what happened?"), 11)
            .await
            .unwrap()
            .unwrap();
        assert!(run.prompt.contains("deployed"), "{}", run.prompt);
    }

    #[tokio::test]
    async fn a_post_into_a_window_without_a_session_waits_and_is_delivered_once() {
        let (store, space, _dir) = open().await;
        store
            .record_bot_post(post("k1", "t", "first"), None)
            .await
            .unwrap();
        store
            .record_bot_post(post("k2", "_group", "second"), None)
            .await
            .unwrap();
        store
            .record_bot_post(post("k3", "elsewhere", "not for us"), None)
            .await
            .unwrap();
        let session = store.open_window(window(&space, "t"), 20).await.unwrap();

        let windows = vec!["t".to_owned(), "_group".to_owned()];
        let delivered = store
            .deliver_bot_posts(CHANNEL, "oc_1", &windows, &session.id, 21)
            .await
            .unwrap();
        assert_eq!(delivered, 2);
        let again = store
            .deliver_bot_posts(CHANNEL, "oc_1", &windows, &session.id, 22)
            .await
            .unwrap();
        assert_eq!(again, 0);

        let run = store
            .post_chat_turn(CHANNEL, &session.id, message("om_1", "status?"), 23)
            .await
            .unwrap()
            .unwrap();
        assert!(run.prompt.contains("first") && run.prompt.contains("second"));
        assert!(!run.prompt.contains("not for us"));
    }
}

mod questions {
    use super::*;

    fn question(id: &str, session_id: &str, expires_at: i64) -> Question {
        Question {
            id: id.to_owned(),
            session_id: session_id.to_owned(),
            run_id: "run_1".to_owned(),
            idempotency_key: format!("run_1:{id}"),
            prompt: "Which?".to_owned(),
            options: vec![
                QuestionOption {
                    label: "a".to_owned(),
                    description: None,
                },
                QuestionOption {
                    label: "b".to_owned(),
                    description: Some("second".to_owned()),
                },
            ],
            multi_select: false,
            allow_other: false,
            status: QuestionStatus::Open,
            created_at: 10,
            expires_at,
            resolved_at: None,
            answer: None,
            card_id: "card_1".to_owned(),
            card_message_id: "om_card".to_owned(),
        }
    }

    fn answer() -> Resolution {
        Resolution::Answered(QuestionAnswer {
            selected: vec!["a".to_owned()],
            other: None,
            answered_by_open_id: "ou_a".to_owned(),
            answered_by: "Ann".to_owned(),
            answered_at: 20,
        })
    }

    #[tokio::test]
    async fn a_question_round_trips_and_is_found_by_key() {
        let (store, space, _dir) = open().await;
        let session = store.open_window(window(&space, "t"), 1).await.unwrap();
        let asked = question("q1", &session.id, 1_000);
        store.open_question(asked.clone(), 10).await.unwrap();

        assert_eq!(store.question("q1").await.unwrap(), Some(asked.clone()));
        assert_eq!(
            store.question_by_key("run_1:q1").await.unwrap(),
            Some(asked)
        );
        assert!(store.question("nope").await.unwrap().is_none());
    }

    #[tokio::test]
    async fn a_new_question_supersedes_the_open_one() {
        let (store, space, _dir) = open().await;
        let session = store.open_window(window(&space, "t"), 1).await.unwrap();
        store
            .open_question(question("q1", &session.id, 1_000), 10)
            .await
            .unwrap();
        let superseded = store
            .open_question(question("q2", &session.id, 1_000), 11)
            .await
            .unwrap();

        assert_eq!(superseded.len(), 1);
        assert_eq!(superseded[0].id, "q1");
        assert_eq!(
            store.question("q1").await.unwrap().unwrap().status,
            QuestionStatus::Superseded
        );
        assert_eq!(
            store.question("q2").await.unwrap().unwrap().status,
            QuestionStatus::Open
        );
    }

    #[tokio::test]
    async fn of_two_answers_exactly_one_wins() {
        let (store, space, _dir) = open().await;
        let session = store.open_window(window(&space, "t"), 1).await.unwrap();
        store
            .open_question(question("q1", &session.id, 1_000), 10)
            .await
            .unwrap();

        let won = store.resolve_question("q1", answer(), 20).await.unwrap();
        assert_eq!(won.map(|q| q.status), Some(QuestionStatus::Answered));
        assert!(
            store
                .resolve_question("q1", answer(), 21)
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            store
                .resolve_question("q1", Resolution::Expired, 22)
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn a_resolution_owes_its_effects_until_they_are_marked_done() {
        let (store, space, _dir) = open().await;
        let session = store.open_window(window(&space, "t"), 1).await.unwrap();
        store
            .open_question(question("q1", &session.id, 1_000), 10)
            .await
            .unwrap();
        store.resolve_question("q1", answer(), 20).await.unwrap();

        let owed = |effects: &[QuestionEffects]| (effects[0].wake, effects[0].card);
        let pending = store.pending_question_effects().await.unwrap();
        assert_eq!(owed(&pending), (true, true));
        store.mark_effect_done("q1", Effect::Card).await.unwrap();
        let pending = store.pending_question_effects().await.unwrap();
        assert_eq!(owed(&pending), (true, false));
        store.mark_effect_done("q1", Effect::Wake).await.unwrap();
        assert!(store.pending_question_effects().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_superseded_question_owes_a_card_but_no_wake() {
        let (store, space, _dir) = open().await;
        let session = store.open_window(window(&space, "t"), 1).await.unwrap();
        store
            .open_question(question("q1", &session.id, 1_000), 10)
            .await
            .unwrap();
        let ended = store
            .supersede_open_question(&session.id, 12)
            .await
            .unwrap();
        assert_eq!(ended.map(|q| q.id), Some("q1".to_owned()));
        // Nothing left open to withdraw.
        assert!(
            store
                .supersede_open_question(&session.id, 13)
                .await
                .unwrap()
                .is_none()
        );
        let pending = store.pending_question_effects().await.unwrap();
        assert_eq!((pending[0].wake, pending[0].card), (false, true));
    }

    #[tokio::test]
    async fn only_questions_past_their_expiry_are_expired() {
        let (store, space, _dir) = open().await;
        let session = store.open_window(window(&space, "t"), 1).await.unwrap();
        store
            .open_question(question("q1", &session.id, 100), 10)
            .await
            .unwrap();

        assert!(store.expired_questions(99).await.unwrap().is_empty());
        let due = store.expired_questions(100).await.unwrap();
        assert_eq!(due.len(), 1);
        let ended = store
            .resolve_question("q1", Resolution::Expired, 100)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(ended.status, QuestionStatus::Expired);
        let pending = store.pending_question_effects().await.unwrap();
        assert_eq!((pending[0].wake, pending[0].card), (true, true));
    }

    #[tokio::test]
    async fn a_question_of_a_closed_session_is_found_for_cancelling() {
        let (store, space, _dir) = open().await;
        let session = store.open_window(window(&space, "t"), 1).await.unwrap();
        store
            .open_question(question("q1", &session.id, 1_000), 10)
            .await
            .unwrap();
        assert!(
            store
                .questions_of_closed_sessions()
                .await
                .unwrap()
                .is_empty()
        );

        store
            .reset_window(CHANNEL, &session.id, "om_new", 30)
            .await
            .unwrap();
        let closed = store.questions_of_closed_sessions().await.unwrap();
        assert_eq!(closed.len(), 1);
        let ended = store
            .resolve_question("q1", Resolution::Cancelled, 31)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(ended.status, QuestionStatus::Cancelled);
        // A cancelled question's agent is gone: no wake-up is owed.
        let pending = store.pending_question_effects().await.unwrap();
        assert_eq!((pending[0].wake, pending[0].card), (false, true));
    }
}

mod run_attachments {
    use super::*;

    #[tokio::test]
    async fn directory_is_paged_deduplicated_and_never_grants_queued_or_other_session_files() {
        let (store, space, _dir) = open().await;
        let session = store
            .open_window(window(&space, "directory"), 1)
            .await
            .unwrap();
        let mut m = message("outer", "files");
        m.attachments = (0..22)
            .map(|i| Attachment {
                message_id: "outer".into(),
                file_key: format!("key{i}"),
                file_name: Some(format!("file{i}")),
                kind: meepo_protocol::dispatch::MediaKind::File,
            })
            .collect();
        m.attachments.push(m.attachments[0].clone());
        let later = m.attachments[21].clone();
        let run = store
            .post_chat_turn(CHANNEL, &session.id, m, 2)
            .await
            .unwrap()
            .unwrap();
        let first = store.list_attachments(&run.id, None, 0).await.unwrap();
        assert_eq!(first.items.len(), 20);
        assert_eq!(first.next_offset, Some(20));
        assert!(!serde_json::to_string(&first).unwrap().contains("fileKey"));
        let rest = store
            .list_attachments(&run.id, Some("outer".into()), 20)
            .await
            .unwrap();
        assert_eq!(rest.items.len(), 2);
        assert_eq!(rest.items[1].id, later.reference());
        assert_eq!(rest.next_offset, None);
        assert!(
            store
                .run_attachment(&run.id, &later.reference())
                .await
                .unwrap()
                .is_some()
        );
        assert!(
            store
                .list_attachments(&run.id, Some("different".into()), 0)
                .await
                .unwrap()
                .items
                .is_empty()
        );
        let other = store.open_window(window(&space, "other"), 3).await.unwrap();
        for target in [other.id, session.id] {
            let next = store
                .post_chat_turn(
                    CHANNEL,
                    &target,
                    message(&format!("next-{target}"), "read"),
                    4,
                )
                .await
                .unwrap()
                .unwrap();
            assert!(
                store
                    .list_attachments(&next.id, None, 0)
                    .await
                    .unwrap()
                    .items
                    .is_empty()
            );
            assert!(
                store
                    .run_attachment(&next.id, &later.reference())
                    .await
                    .unwrap()
                    .is_none()
            );
        }
    }

    #[tokio::test]
    async fn a_run_may_fetch_exactly_the_attachments_its_turn_carries() {
        let (store, space, _dir) = open().await;
        let session = store.open_window(window(&space, "t"), 1).await.unwrap();
        let mut with_image = message("om_1", "look");
        with_image.attachments = vec![Attachment {
            message_id: "om_pic".to_owned(),
            file_key: "img_1".to_owned(),
            file_name: None,
            kind: meepo_protocol::dispatch::MediaKind::Image,
        }];
        let run = store
            .post_chat_turn(CHANNEL, &session.id, with_image, 2)
            .await
            .unwrap()
            .unwrap();

        let mut resource = Attachment {
            message_id: "om_pic".into(),
            file_key: "img_1".into(),
            kind: meepo_protocol::dispatch::MediaKind::Image,
            file_name: None,
        };
        let id = resource.reference();
        assert_eq!(
            store.run_attachment(&run.id, &id).await.unwrap(),
            Some((CHANNEL.into(), resource.clone()))
        );
        assert!(
            store
                .run_attachment("run_other", &id)
                .await
                .unwrap()
                .is_none()
        );
        resource.kind = meepo_protocol::dispatch::MediaKind::File;
        assert!(
            store
                .run_attachment(&run.id, &resource.reference())
                .await
                .unwrap()
                .is_none()
        );
        resource.file_key = "other".into();
        assert!(
            store
                .run_attachment(&run.id, &resource.reference())
                .await
                .unwrap()
                .is_none()
        );
    }
}
