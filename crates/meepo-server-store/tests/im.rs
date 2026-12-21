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

    let live = store.live_runs(CHANNEL).await.unwrap();
    assert_eq!(live.len(), 1);
    assert_eq!(live[0].run.id, run.id);
    assert!(store.live_runs("chn_other").await.unwrap().is_empty());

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
async fn the_inbox_orders_windows_retries_and_preserves_the_first_deadline() {
    use meepo_server_domain::{InboxEntry, Receipt};
    let (store, _space, _dir) = open().await;
    let item = |id: &str, window: &str, time| InboxEntry {
        id: id.into(),
        window: window.into(),
        urgent: false,
        body: json!({"n":time}),
        received_at: time,
        sent_at: time,
        expires_at: time + 80,
        attempts: 0,
    };
    for event in [
        item("a", "x", 10),
        item("b", "x", 20),
        item("c", "y", 22),
        item("a", "x", 40),
    ] {
        store.inbox_put(CHANNEL, event).await.unwrap();
    }
    assert_eq!(
        store.inbox_pending(CHANNEL, 40).await.unwrap(),
        [item("a", "x", 10), item("c", "y", 22)]
    );
    store
        .inbox_done(CHANNEL, "a", Receipt::Retry("platform", 120))
        .await
        .unwrap();
    assert_eq!(
        store.inbox_pending(CHANNEL, 60).await.unwrap(),
        [item("c", "y", 22)]
    );
    assert_eq!(
        store.inbox_pending(CHANNEL, 90).await.unwrap()[0].attempts,
        1
    );
    store
        .inbox_done(CHANNEL, "a", Receipt::Failed("expired"))
        .await
        .unwrap();
    store.inbox_put(CHANNEL, item("a", "x", 100)).await.unwrap();
    assert_eq!(
        store.inbox_pending(CHANNEL, 100).await.unwrap(),
        [item("b", "x", 20), item("c", "y", 22)]
    );
    assert!(store.inbox_pending("other", 100).await.unwrap().is_empty());
}
