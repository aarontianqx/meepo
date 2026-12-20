//! The IM port of the store: windows, once-only message handling, `/new` and run cards.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::num::NonZeroUsize;

use meepo_core::{RunStatus, SessionKind, SessionStatus};
use meepo_server_domain::{
    CardRecord, ChatMessage, HistoryEntry, ImStore, NewSpace, OpenWindow, SessionStore, SpaceStore,
};
use meepo_server_store::{SecretKey, SqliteStore};
use serde_json::json;

const KEY: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const CHANNEL: &str = "chn_1";

async fn open() -> (SqliteStore, String, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let key = SecretKey::parse(KEY).unwrap();
    let store = SqliteStore::open(
        &dir.path().join("im.db"),
        NonZeroUsize::new(2).unwrap(),
        key,
    )
    .await
    .unwrap();
    let input = NewSpace {
        name: "s".to_owned(),
        ..NewSpace::default()
    };
    let space = store.create_space("owner", input, 0).await.unwrap().id;
    (store, space, dir)
}

fn window(space_id: &str, thread: &str, anchor: &str) -> OpenWindow {
    OpenWindow {
        space_id: space_id.to_owned(),
        channel_id: CHANNEL.to_owned(),
        chat_id: "oc_1".to_owned(),
        thread_id: thread.to_owned(),
        kind: SessionKind::Main,
        anchor_message_id: Some(anchor.to_owned()),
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
        chat_label: Some("私聊".to_owned()),
        sent_at: Some(5),
        attachments: vec![],
    }
}

#[tokio::test]
async fn a_window_keeps_one_open_session_and_its_first_anchor() {
    let (store, space, _dir) = open().await;
    let first = store
        .open_window(window(&space, "t", "om_1"), 1)
        .await
        .unwrap();
    let again = store
        .open_window(window(&space, "t", "om_2"), 2)
        .await
        .unwrap();
    assert_eq!(first.id, again.id);
    assert_eq!(again.anchor_message_id.as_deref(), Some("om_1"));
    let found = store
        .find_window(&space, CHANNEL, "oc_1", "t")
        .await
        .unwrap();
    assert_eq!(found.map(|session| session.id), Some(first.id));
    assert!(
        store
            .find_window(&space, CHANNEL, "oc_1", "other")
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn a_message_becomes_work_once() {
    let (store, space, _dir) = open().await;
    let session = store
        .open_window(window(&space, "t", "om_1"), 1)
        .await
        .unwrap();

    let run = store
        .post_chat_turn(CHANNEL, &session.id, message("om_1", "hello"), 2)
        .await
        .unwrap()
        .expect("queued");
    assert_eq!(run.session_id.as_deref(), Some(session.id.as_str()));
    assert!(run.prompt.contains("hello") && run.prompt.contains("Ann"));
    assert!(store.message_processed(CHANNEL, "om_1").await.unwrap());
    assert!(
        store
            .post_chat_turn(CHANNEL, &session.id, message("om_1", "hello"), 3)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(store.run_initiators(&run.id).await.unwrap(), ["ou_a"]);
}

#[tokio::test]
async fn new_replaces_the_session_and_only_once_per_message() {
    let (store, space, _dir) = open().await;
    let old = store
        .open_window(window(&space, "t", "om_1"), 1)
        .await
        .unwrap();
    let queued = store
        .post_chat_turn(CHANNEL, &old.id, message("om_1", "hello"), 2)
        .await
        .unwrap()
        .expect("queued");

    let (fresh, fallout) = store
        .reset_window(CHANNEL, &old.id, "om_9", 3)
        .await
        .unwrap()
        .expect("reset");
    assert_ne!(fresh.id, old.id);
    assert_eq!(fresh.anchor_message_id.as_deref(), Some("om_9"));
    assert_eq!(fresh.thread_id, "t");
    assert_eq!(
        store.get_run(&queued.id).await.unwrap().status,
        RunStatus::Dropped
    );
    assert!(
        fallout
            .closed_sessions
            .iter()
            .any(|closed| closed.session_id == old.id)
    );
    assert_eq!(
        store.get_session(&old.id).await.unwrap().status,
        SessionStatus::Closed
    );
    assert!(
        store
            .reset_window(CHANNEL, &fresh.id, "om_9", 4)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn history_entries_are_added_once_by_their_external_id() {
    let (store, space, _dir) = open().await;
    let session = store
        .open_window(window(&space, "t", "om_1"), 1)
        .await
        .unwrap();
    let entry = |id: &str| HistoryEntry {
        external_id: id.to_owned(),
        kind: "user_message".to_owned(),
        payload: json!({ "content": id }),
    };
    let added = store
        .append_history(&session.id, vec![entry("a"), entry("b")], 2)
        .await
        .unwrap();
    assert_eq!(added.len(), 2);
    let added = store
        .append_history(&session.id, vec![entry("b"), entry("c")], 3)
        .await
        .unwrap();
    assert_eq!(added.len(), 1);
}

#[tokio::test]
async fn the_prewarm_card_goes_to_the_first_claimant_only() {
    let (store, space, _dir) = open().await;
    let mut spawn = window(&space, "t", "om_1");
    spawn.kind = SessionKind::Thread;
    spawn.prewarm_card_id = Some("card_1".to_owned());
    let session = store.open_window(spawn, 1).await.unwrap();
    assert_eq!(
        store
            .claim_prewarm_card(&session.id)
            .await
            .unwrap()
            .as_deref(),
        Some("card_1")
    );
    assert_eq!(store.claim_prewarm_card(&session.id).await.unwrap(), None);
}

#[tokio::test]
async fn runs_with_unsettled_cards_stay_live_and_cards_round_trip() {
    let (store, space, _dir) = open().await;
    let session = store
        .open_window(window(&space, "t", "om_1"), 1)
        .await
        .unwrap();
    let run = store
        .post_chat_turn(CHANNEL, &session.id, message("om_1", "hello"), 2)
        .await
        .unwrap()
        .expect("queued");

    let live = store.live_runs(CHANNEL, 0).await.unwrap();
    assert_eq!(live.len(), 1);
    assert_eq!(live[0].run.id, run.id);
    assert!(store.live_runs("chn_other", 0).await.unwrap().is_empty());

    let record = CardRecord {
        run_id: run.id.clone(),
        channel_id: CHANNEL.to_owned(),
        settled: false,
        state: json!({ "lastSeq": 3 }),
    };
    store.save_card(record.clone(), 4).await.unwrap();
    assert_eq!(store.load_card(&run.id).await.unwrap(), Some(record));
}

#[tokio::test]
async fn processed_records_are_forgotten_after_their_retention() {
    let (store, _space, _dir) = open().await;
    store.mark_processed(CHANNEL, "om_old", 10).await.unwrap();
    store
        .mark_processed(CHANNEL, "om_new", 1_000)
        .await
        .unwrap();
    assert_eq!(store.forget_processed_before(500).await.unwrap(), 1);
    assert!(!store.message_processed(CHANNEL, "om_old").await.unwrap());
    assert!(store.message_processed(CHANNEL, "om_new").await.unwrap());
}

#[tokio::test]
async fn the_inbox_keeps_events_in_order_until_they_are_done() {
    let (store, _space, _dir) = open().await;
    store
        .inbox_put(CHANNEL, "om_2", &json!({"n": 2}), 20)
        .await
        .unwrap();
    store
        .inbox_put(CHANNEL, "om_1", &json!({"n": 1}), 10)
        .await
        .unwrap();
    // A repeated id keeps the first copy; another channel's events are not ours.
    store
        .inbox_put(CHANNEL, "om_1", &json!({"n": 99}), 30)
        .await
        .unwrap();
    store
        .inbox_put("chn_other", "om_x", &json!({}), 10)
        .await
        .unwrap();

    let pending = store.inbox_pending(CHANNEL, 0).await.unwrap();
    assert_eq!(
        pending,
        [
            ("om_1".to_owned(), json!({"n": 1})),
            ("om_2".to_owned(), json!({"n": 2}))
        ]
    );

    store.inbox_done(CHANNEL, "om_1").await.unwrap();
    let ids = |pending: Vec<(String, serde_json::Value)>| {
        pending.into_iter().map(|(id, _)| id).collect::<Vec<_>>()
    };
    assert_eq!(
        ids(store.inbox_pending(CHANNEL, 0).await.unwrap()),
        ["om_2"]
    );

    // Events received before the cut-off are dropped, not returned.
    assert!(store.inbox_pending(CHANNEL, 21).await.unwrap().is_empty());
    assert!(store.inbox_pending(CHANNEL, 0).await.unwrap().is_empty());
    assert_eq!(
        ids(store.inbox_pending("chn_other", 0).await.unwrap()),
        ["om_x"]
    );
}
