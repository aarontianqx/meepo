//! The console-facing ports of the store: the upgrade from the first schema, space deletion,
//! rebinding and the derived session state.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::num::NonZeroUsize;

use meepo_core::{RunStatus, SessionStatus};
use meepo_server_domain::{
    EnrollmentStore, IssueEnrollment, NewSpace, SessionStore, SpaceStore, Turn, WorkerInfo,
    WorkerStore, hash_token,
};
use meepo_server_store::{Connection, SecretKey, SqliteStore};

const KEY: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

async fn open(path: &std::path::Path) -> SqliteStore {
    let key = SecretKey::parse(KEY).unwrap();
    SqliteStore::open(path, NonZeroUsize::new(2).unwrap(), key)
        .await
        .unwrap()
}

fn user_turn(text: &str) -> Turn {
    Turn::User {
        text: text.to_owned(),
        author_id: "u".to_owned(),
        author_name: "U".to_owned(),
    }
}

fn info(worker_id: &str) -> WorkerInfo {
    WorkerInfo {
        worker_id: worker_id.to_owned(),
        hostname: "h".to_owned(),
        os: "linux".to_owned(),
        arch: "x86_64".to_owned(),
        tags: vec![],
        max_slots: 2,
        version: meepo_protocol::limits::BUILD_ID.to_owned(),
    }
}

/// A worker `id` enrolled for `space_id` and authenticated.
async fn enroll(store: &SqliteStore, space_id: &str, id: &str) {
    let input = IssueEnrollment {
        space_ids: vec![space_id.to_owned()],
        issued_by: "owner".to_owned(),
        label: None,
        expires_at: None,
    };
    let hash = hash_token(&format!("token-{id}"));
    store.issue_enrollment(input, &hash, 0).await.unwrap();
    store
        .authenticate_worker(&hash, &info(id), 0)
        .await
        .unwrap();
}

async fn space(store: &SqliteStore) -> String {
    let input = NewSpace {
        name: "s".to_owned(),
        ..NewSpace::default()
    };
    store.create_space("owner", input, 0).await.unwrap().id
}

#[tokio::test]
async fn a_database_from_the_first_schema_upgrades_with_its_history() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("old.db");
    {
        let conn = Connection::open(&path).unwrap();
        for sql in [
            include_str!("../migrations/0001_init.sql"),
            include_str!("../migrations/0002_prompt.sql"),
            include_str!("../migrations/0003_registry.sql"),
        ] {
            conn.execute_batch(sql).unwrap();
        }
        conn.pragma_update(None, "user_version", 3).unwrap();
        conn.execute_batch(
            "INSERT INTO spaces (id, name, created_at) VALUES ('sp', 'old', 100);
             INSERT INTO sessions (id, space_id, created_at) VALUES ('ses', 'sp', 100);
             INSERT INTO mailbox (session_id, role, content, created_at) VALUES
               ('ses', 'user', 'hi', 101), ('ses', 'assistant', 'hello', 102);
             INSERT INTO enrollments (id, space_id, token_hash, worker_id, created_at)
               VALUES ('en', 'sp', 'h', 'w1', 100);",
        )
        .unwrap();
    }
    let store = open(&path).await;

    let events = store.session_events("ses", 0, 100).await.unwrap();
    let shown: Vec<_> = events
        .iter()
        .map(|e| {
            (
                e.seq,
                e.kind.as_str(),
                e.payload["content"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        shown,
        [(1, "user_message", "hi"), (2, "assistant_text", "hello")]
    );
    let session = store.get_session("ses").await.unwrap();
    assert_eq!(session.status, SessionStatus::Idle);
    let tokens = store.list_enrollments("sp").await.unwrap();
    assert_eq!(tokens[0].space_ids, ["sp"]);
    assert_eq!(tokens[0].worker_id.as_deref(), Some("w1"));
    assert_eq!(store.get_space("sp").await.unwrap().updated_at, 100);
}

#[tokio::test]
async fn deleting_a_space_removes_everything_and_names_what_to_stop() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(&dir.path().join("t.db")).await;
    let space_id = space(&store).await;
    enroll(&store, &space_id, "w1").await;
    let session = store.create_session(&space_id, "u", 1).await.unwrap();
    let (_, run) = store
        .post_turn(&session.id, user_turn("go"), 2)
        .await
        .unwrap();

    let fallout = store.delete_space(&space_id).await.unwrap();
    assert_eq!(fallout.closed_sessions.len(), 1);
    assert!(store.get_space(&space_id).await.is_err());
    assert!(store.get_session(&session.id).await.is_err());
    assert!(store.get_run(&run.id).await.is_err());
    assert!(store.list_spaces("owner").await.unwrap().is_empty());
}

#[tokio::test]
async fn closing_a_session_drops_queued_runs_and_marks_it_closed() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(&dir.path().join("t.db")).await;
    let space_id = space(&store).await;
    let session = store.create_session(&space_id, "u", 1).await.unwrap();
    let (_, run) = store
        .post_turn(&session.id, user_turn("go"), 2)
        .await
        .unwrap();
    assert_eq!(
        store.get_session(&session.id).await.unwrap().status,
        SessionStatus::Active
    );

    let (closed, fallout) = store.close_session(&session.id, 3).await.unwrap();
    assert_eq!(closed.status, SessionStatus::Closed);
    assert!(
        fallout.interrupted.is_empty(),
        "nothing was held by a worker"
    );
    assert_eq!(
        store.get_run(&run.id).await.unwrap().status,
        RunStatus::Dropped
    );
    let (_, again) = store.close_session(&session.id, 4).await.unwrap();
    assert!(
        again.closed_sessions.is_empty(),
        "closing twice changes nothing"
    );
}

#[tokio::test]
async fn the_first_worker_binds_the_space_and_an_explicit_switch_needs_an_enrolled_one() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(&dir.path().join("t.db")).await;
    let space_id = space(&store).await;
    assert!(
        store
            .get_space(&space_id)
            .await
            .unwrap()
            .bound_worker_id
            .is_none()
    );
    enroll(&store, &space_id, "w1").await;
    enroll(&store, &space_id, "w2").await;
    assert_eq!(
        store
            .get_space(&space_id)
            .await
            .unwrap()
            .bound_worker_id
            .as_deref(),
        Some("w1")
    );

    let session = store.create_session(&space_id, "u", 1).await.unwrap();
    let (space, fallout) = store.switch_binding(&space_id, "w2", 2).await.unwrap();
    assert_eq!(space.bound_worker_id.as_deref(), Some("w2"));
    assert!(fallout.interrupted.is_empty());
    let moved = store.get_session(&session.id).await.unwrap();
    assert_eq!(moved.bound_worker_id.as_deref(), Some("w2"));
    // Moving back tells the worker that held the session to drop it, and the transcript says
    // the context moved.
    let (_, fallout) = store.switch_binding(&space_id, "w1", 3).await.unwrap();
    let told: Vec<_> = fallout
        .closed_sessions
        .iter()
        .map(|closed| (closed.session_id.as_str(), closed.worker_id.as_deref()))
        .collect();
    assert_eq!(told, [(session.id.as_str(), Some("w2"))]);
    let events = store.session_events(&session.id, 0, 10).await.unwrap();
    assert!(events.iter().any(|event| event.kind == "system_note"));
    assert!(
        store
            .switch_binding(&space_id, "stranger", 3)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn extension_credentials_are_owner_managed_and_bound_to_one_space_and_installation() {
    use meepo_server_domain::extensions::{BindingInput, ExtensionStore};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("store.db");
    let store = open(&path).await;
    let choose = |revision, id: &str, key: Option<&str>| BindingInput {
        alias: "lookup".into(),
        revision,
        installation_id: Some(id.into()),
        export_name: Some("search".into()),
        credential: key.map(str::to_owned),
        clear_credential: false,
    };
    let mut ids = vec![];
    for user in ["first", "second"] {
        let space = store
            .create_space(
                user,
                NewSpace {
                    name: user.into(),
                    ..Default::default()
                },
                0,
            )
            .await
            .unwrap();
        let value = format!("sample-{user}");
        assert!(
            store
                .select(&space.id, "outsider", choose(0, "docs", Some(&value)), 1)
                .await
                .is_err()
        );
        store
            .select(&space.id, user, choose(0, "docs", Some(&value)), 2)
            .await
            .unwrap();
        let view = store.selections(&space.id, false).await.unwrap();
        assert!(view[0].view.has_key && view[0].key.is_none());
        assert_eq!(
            store.selections(&space.id, true).await.unwrap()[0]
                .key
                .as_deref(),
            Some(value.as_str())
        );
        ids.push(space.id);
    }
    let db = Connection::open(&path).unwrap();
    let ciphertext: Vec<u8> = db
        .query_row(
            "SELECT credential FROM extension_bindings WHERE space_id=?",
            [&ids[0]],
            |r| r.get(0),
        )
        .unwrap();
    assert_ne!(ciphertext, b"sample-first");
    db.execute(
        "UPDATE extension_bindings SET credential=? WHERE space_id=?",
        rusqlite::params![ciphertext, ids[1]],
    )
    .unwrap();
    assert!(store.selections(&ids[1], true).await.is_err());
    store
        .select(&ids[0], "first", choose(1, "other", None), 3)
        .await
        .unwrap();
    assert!(
        store.selections(&ids[0], true).await.unwrap()[0]
            .key
            .is_none()
    );
    store.delete_space(&ids[0]).await.unwrap();
    assert!(store.selections(&ids[0], false).await.unwrap().is_empty());
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM extension_changes WHERE space_id=?",
            [&ids[0]],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        0
    );
}
