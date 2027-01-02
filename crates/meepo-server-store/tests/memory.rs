//! Space memory in PostgreSQL: the entry cap, the search index and cleanup with the space.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;
use meepo_core::{DomainError, MemoryActor};
use meepo_server_domain::{MemoryStore, MemoryWrite, NewSpace, SpaceStore};
use meepo_server_store::{PgStore, SecretKey};
use support::TestDb;

const KEY: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

async fn store_with_space() -> (PgStore, String, TestDb) {
    let dir = TestDb::new().await;
    let key = SecretKey::parse(KEY).unwrap();
    let store = PgStore::open(&dir.url, key).await.unwrap();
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
async fn optional_quota_and_paging_above_500_entries() {
    let (store, space, _dir) = store_with_space().await;
    for i in 0..501 {
        let path = format!("n/e{i}");
        store
            .write_memory(&space, write(&path, "x"), 0, 1)
            .await
            .unwrap();
    }
    assert_eq!(
        store.list_memory(&space, "", 50, 500).await.unwrap().len(),
        1
    );
    let store = store.with_memory_limit(Some(501));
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
        async move {
            store
                .find_memory(
                    &space,
                    meepo_server_domain::MemoryQuery::new(query, 0, 10).unwrap(),
                    "",
                )
                .await
                .unwrap()
                .len()
        }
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

#[tokio::test]
async fn edits_preserve_metadata_and_require_one_exact_match_on_the_expected_revision() {
    use meepo_server_domain::MemoryService;
    use std::sync::Arc;
    let (store, space, _dir) = store_with_space().await;
    let mut input = write("log/weekly", &format!("{} on-call aaa", "月".repeat(50000)));
    input.keywords = Some(vec!["team".into()]);
    input.pinned = Some(true);
    let actor = input.actor.clone();
    store.write_memory(&space, input, 0, 1).await.unwrap();
    let svc = MemoryService::new(Arc::new(store.clone()), Arc::new(meepo_core::SystemClock));
    assert!(
        svc.edit(&space, "log/weekly", 1, "aa", "b", actor.clone())
            .await
            .is_err()
    );
    let edited = svc
        .edit(&space, "log/weekly", 1, "on-call", "更新", actor.clone())
        .await
        .unwrap();
    assert!(edited.pinned);
    assert_eq!(edited.keywords, ["team"]);
    assert!(
        svc.edit(&space, "log/weekly", 1, "", "old", actor.clone())
            .await
            .is_err()
    );
    svc.edit(&space, "log/weekly", 2, "", " 结束", actor)
        .await
        .unwrap();
    let latest = store
        .get_memory(&space, "log/weekly")
        .await
        .unwrap()
        .unwrap();
    assert!(latest.content.ends_with("更新 aaa 结束"));
}

#[tokio::test]
async fn mixed_terms_require_phrases_and_prefer_complete_hits() {
    let (store, space, _dir) = store_with_space().await;
    let body = format!("{}İ 重试 策略 Retry twice", "字".repeat(3000));
    for n in 0..5 {
        store
            .write_memory(&space, write(&format!("ops/deploy-{n}"), &body), 0, n)
            .await
            .unwrap();
    }
    let search = |input: &str| {
        store.find_memory(
            &space,
            meepo_server_domain::MemoryQuery::new(input, 0, 10).unwrap(),
            "ops/",
        )
    };
    let hits = search("deploy-2 重试 retry").await.unwrap();
    assert_eq!(hits.len(), 1);
    assert!(!hits[0].partial);
    assert_eq!(hits[0].matched_fields, ["path", "content"]);
    let s = &hits[0].snippets[0];
    assert!(s.text.contains("Retry twice"));
    assert_eq!(
        s.text,
        body[s.offset as usize..(s.offset + s.length) as usize]
    );
    assert!(search(r#"deploy-2 "重试策略""#).await.unwrap().is_empty());
    assert!(search("ops unrelated").await.unwrap().is_empty());
    let hits = search("deploy 重试 absent").await.unwrap();
    assert_eq!(hits.len(), 3);
    assert!(
        hits.iter()
            .all(|h| h.partial && h.matched_terms == ["deploy", "重试"])
    );
    assert!(search("deploy-2 absent").await.unwrap()[0].partial);
}
