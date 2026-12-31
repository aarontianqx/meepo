#![allow(clippy::unwrap_used)]
use crate::{PgStore, SecretKey, support::TestDb};
use std::{sync::Arc, time::Duration};
use tokio::sync::Notify;

async fn fixture() -> (TestDb, PgStore) {
    let db = TestDb::new().await;
    let store = PgStore::open(&db.url, SecretKey::parse(&"12".repeat(32)).unwrap())
        .await
        .unwrap();
    (db, store)
}

async fn count(store: &PgStore) -> i64 {
    store
        .read(|tx| {
            Box::pin(async move {
                Ok(tx
                    .one("SELECT count(*) FROM settings", &[], |r| r.get(0))
                    .await?)
            })
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn failed_or_panicking_writes_rollback() {
    let (_db, store) = fixture().await;
    for panic in [false, true] {
        let result: Result<(), _> = store
            .write(move |tx| {
                Box::pin(async move {
                    tx.execute("INSERT INTO settings VALUES ('a','b')", &[])
                        .await?;
                    assert!(!panic);
                    Err(meepo_core::DomainError::Conflict("rejected".into()).into())
                })
            })
            .await;
        assert!(result.is_err());
        assert_eq!(count(&store).await, 0);
    }
}

#[tokio::test]
async fn readers_see_only_the_commit_even_if_the_writer_disconnects() {
    let (_db, store) = fixture().await;
    let started = Arc::new(Notify::new());
    let proceed = Arc::new(Notify::new());
    let caller = tokio::spawn({
        let (started, proceed, store) = (started.clone(), proceed.clone(), store.clone());
        async move {
            store
                .write(move |tx| {
                    Box::pin(async move {
                        tx.execute("INSERT INTO settings VALUES ('a','b')", &[])
                            .await?;
                        started.notify_one();
                        proceed.notified().await;
                        tx.execute("INSERT INTO settings VALUES ('c','d')", &[])
                            .await?;
                        Ok(())
                    })
                })
                .await
        }
    });
    tokio::time::timeout(Duration::from_secs(5), started.notified())
        .await
        .unwrap();
    caller.abort();
    assert_eq!(count(&store).await, 0);
    proceed.notify_one();
    tokio::time::timeout(Duration::from_secs(5), async {
        while count(&store).await == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(count(&store).await, 2);
}

#[tokio::test]
async fn raw_events_keep_nul_while_metadata_remains_queryable() {
    let (db, _) = fixture().await;
    let raw = r#"{"type":"tool_result","body":"\u0000\u0000","literal":"\\u0000"}"#;
    let (original, kind, literal): (String, String, String) = sqlx::query_as(
        "SELECT $1::json::text, event_fields($1::json)->>'type', event_fields($1::json)->>'literal'"
    ).bind(raw).fetch_one(&db.pool).await.unwrap();
    assert_eq!(original, raw);
    assert_eq!(kind, "tool_result");
    assert_eq!(literal, r"\u0000");
}

#[tokio::test]
async fn startup_detects_missing_indexes_and_does_not_repair_them() {
    let db = TestDb::new().await;
    assert!(crate::schema::init(&db.url).await.is_err());
    crate::schema::verify(&db.url).await.unwrap();
    sqlx::query("DROP INDEX memory_pairs")
        .execute(&db.pool)
        .await
        .unwrap();
    assert!(crate::schema::verify(&db.url).await.is_err());
}
