//! The console-facing ports of the store: space deletion,
//! rebinding and the derived session state.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;
use meepo_core::{RunStatus, SessionStatus};
use meepo_server_domain::{
    EnrollmentStore, IssueEnrollment, NewSpace, SessionStore, SpaceStore, Turn, WorkerInfo,
    WorkerStore, hash_token,
};
use meepo_server_store::{PgStore, SecretKey};
use support::TestDb;

const KEY: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

async fn open(path: &str) -> PgStore {
    let key = SecretKey::parse(KEY).unwrap();
    PgStore::open(path, key).await.unwrap()
}

fn user_turn(text: &str) -> Turn {
    Turn::User {
        generation: None,
        text: text.to_owned(),
        author_id: "owner".into(),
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
async fn enroll(store: &PgStore, space_id: &str, id: &str) {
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

async fn space(store: &PgStore) -> String {
    let input = NewSpace {
        name: "s".to_owned(),
        ..NewSpace::default()
    };
    store.create_space("owner", input, 0).await.unwrap().id
}

#[tokio::test]
async fn deleting_a_space_removes_everything_and_names_what_to_stop() {
    let dir = TestDb::new().await;
    let store = open(&dir.url).await;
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
    let dir = TestDb::new().await;
    let store = open(&dir.url).await;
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
    let dir = TestDb::new().await;
    let store = open(&dir.url).await;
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
    let dir = TestDb::new().await;
    let path = dir.url.clone();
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
    let db = &dir.pool;
    let ciphertext: Vec<u8> =
        sqlx::query_scalar("SELECT credential FROM extension_bindings WHERE space_id=$1")
            .bind(&ids[0])
            .fetch_one(db)
            .await
            .unwrap();
    assert_ne!(ciphertext, b"sample-first");
    sqlx::query("UPDATE extension_bindings SET credential=$1 WHERE space_id=$2")
        .bind(&ciphertext)
        .bind(&ids[1])
        .execute(db)
        .await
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
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM extension_changes WHERE space_id=$1")
            .bind(&ids[0])
            .fetch_one(db)
            .await
            .unwrap(),
        0
    );
}
