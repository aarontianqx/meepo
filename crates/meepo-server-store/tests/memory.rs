//! Space memory in SQLite: the entry cap, the search index and cleanup with the space.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::num::NonZeroUsize;

use meepo_core::{DomainError, MemoryActor};
use meepo_server_domain::{MemoryStore, MemoryWrite, NewSpace, SpaceStore};
use meepo_server_store::{SecretKey, SqliteStore};

const KEY: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

async fn store_with_space() -> (SqliteStore, String, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let key = SecretKey::parse(KEY).unwrap();
    let store = SqliteStore::open(&dir.path().join("m.db"), NonZeroUsize::new(2).unwrap(), key)
        .await
        .unwrap();
    let input = NewSpace {
        name: "s".to_owned(),
        ..NewSpace::default()
    };
    let id = store.create_space("owner", input, 0).await.unwrap().id;
    (store, id, dir)
}

fn write(path: &str, content: &str) -> MemoryWrite {
    MemoryWrite {
        path: path.to_owned(),
        description: "d".to_owned(),
        content: content.to_owned(),
        keywords: None,
        pinned: None,
        actor: MemoryActor::Console {
            user_id: "u".to_owned(),
        },
    }
}

#[tokio::test]
async fn a_space_holds_at_most_500_active_entries() {
    let (store, space, _dir) = store_with_space().await;
    for i in 0..500 {
        let path = format!("n/e{i}");
        store
            .write_memory(&space, write(&path, "x"), 0, 1)
            .await
            .unwrap();
    }
    let over = store.write_memory(&space, write("n/over", "x"), 0, 1).await;
    assert!(matches!(
        over,
        Err(DomainError::Refused {
            code: "too_many_entries",
            ..
        })
    ));
    // Updating an existing entry is not a new one, and deleting frees a place.
    store
        .write_memory(&space, write("n/e0", "y"), 1, 2)
        .await
        .unwrap();
    store.delete_memory(&space, "n/e1", 1).await.unwrap();
    store
        .write_memory(&space, write("n/over", "x"), 0, 3)
        .await
        .unwrap();
}

#[tokio::test]
async fn the_index_follows_updates_tombstones_and_space_deletion() {
    let (store, space, _dir) = store_with_space().await;
    store
        .write_memory(&space, write("a/one", "部署流程说明 and a runbook"), 0, 1)
        .await
        .unwrap();
    let found = |query: &'static str| {
        let (store, space) = (store.clone(), space.clone());
        async move { store.find_memory(&space, query, "").await.unwrap().len() }
    };
    assert_eq!(found("部署流程").await, 1);
    assert_eq!(found("RUNBOOK").await, 1);
    assert_eq!(found("部署").await, 1);

    store
        .write_memory(&space, write("a/one", "something else"), 1, 2)
        .await
        .unwrap();
    assert_eq!(found("部署流程").await, 0);

    store.delete_memory(&space, "a/one", 2).await.unwrap();
    assert_eq!(found("something").await, 0);

    store
        .write_memory(&space, write("a/two", "findable text"), 0, 3)
        .await
        .unwrap();
    store.delete_space(&space).await.unwrap();
    assert_eq!(found("findable").await, 0);
}
