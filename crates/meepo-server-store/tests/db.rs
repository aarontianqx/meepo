//! The writer actor must give every `Tx*` port the semantics the control plane relies on:
//! all-or-nothing commits, serialized read-modify-write, and reads that never wait for writes.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::num::NonZeroUsize;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::time::Duration;

use meepo_server_store::{Db, TxError};
use rusqlite::Connection;

#[derive(Debug, thiserror::Error)]
enum TestError {
    #[error(transparent)]
    Sqlite(#[from] rusqlite::Error),
    #[error("domain error")]
    Domain,
}

fn open(readers: usize) -> (tempfile::TempDir, Db) {
    let dir = tempfile::tempdir().unwrap();
    let readers = NonZeroUsize::new(readers).unwrap();
    let db = Db::open(&dir.path().join("test.db"), readers).unwrap();
    (dir, db)
}

async fn count(db: &Db, sql: &'static str) -> i64 {
    db.read(move |c: &Connection| Ok::<_, TestError>(c.query_row(sql, [], |r| r.get(0))?))
        .await
        .unwrap()
}

async fn with_log_table(db: &Db) {
    db.write(|tx| {
        tx.execute_batch("CREATE TABLE log(n INTEGER)")
            .map_err(TestError::from)
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn domain_error_rolls_back_every_statement() {
    let (_dir, db) = open(2);
    with_log_table(&db).await;
    let result = db
        .write(|tx| {
            tx.execute("INSERT INTO log VALUES (1)", [])?;
            tx.execute("INSERT INTO log VALUES (2)", [])?;
            Err::<(), _>(TestError::Domain)
        })
        .await;
    assert!(matches!(result, Err(TxError::Domain(TestError::Domain))));
    assert_eq!(count(&db, "SELECT count(*) FROM log").await, 0);
}

#[tokio::test]
async fn panicking_job_rolls_back_and_the_writer_keeps_serving() {
    let (_dir, db) = open(2);
    with_log_table(&db).await;
    let result = db
        .write(|tx| -> Result<(), TestError> {
            tx.execute("INSERT INTO log VALUES (3)", [])?;
            panic!("boom");
        })
        .await;
    assert!(matches!(result, Err(TxError::Panicked)));
    assert_eq!(count(&db, "SELECT count(*) FROM log").await, 0);

    db.write(|tx| {
        tx.execute("INSERT INTO log VALUES (4)", [])
            .map_err(TestError::from)
    })
    .await
    .unwrap();
    assert_eq!(count(&db, "SELECT count(*) FROM log").await, 1);
}

#[tokio::test]
async fn cancelled_caller_does_not_leave_a_half_applied_transaction() {
    let (_dir, db) = open(2);
    with_log_table(&db).await;
    let writer = db.clone();
    let caller = tokio::spawn(async move {
        writer
            .write(|tx| {
                std::thread::sleep(Duration::from_millis(100));
                tx.execute("INSERT INTO log VALUES (100)", [])?;
                tx.execute("INSERT INTO log VALUES (101)", [])?;
                Ok::<_, TestError>(())
            })
            .await
    });
    tokio::time::sleep(Duration::from_millis(20)).await;
    caller.abort();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        count(&db, "SELECT count(*) FROM log WHERE n >= 100").await,
        2
    );
}

/// `TxClaimTicket` shape: read a capacity counter, claim a ticket, bump the counter. Serialized
/// writes must never let a worker exceed its slots or claim a ticket twice.
#[tokio::test]
async fn contended_claims_never_exceed_capacity_or_double_claim() {
    let (_dir, db) = open(2);
    db.write(|tx| {
        tx.execute_batch(
            "CREATE TABLE tickets(id INTEGER PRIMARY KEY, status TEXT NOT NULL, worker INTEGER);
             CREATE TABLE workers(id INTEGER PRIMARY KEY, active INTEGER NOT NULL, max INTEGER NOT NULL);
             CREATE TABLE runs(id INTEGER PRIMARY KEY AUTOINCREMENT, ticket INTEGER NOT NULL);",
        )?;
        for id in 1..=400 {
            tx.execute("INSERT INTO tickets(id, status) VALUES (?, 'pending')", [id])?;
        }
        for id in 1..=3 {
            tx.execute("INSERT INTO workers VALUES (?, 0, 2)", [id])?;
        }
        Ok::<_, TestError>(())
    })
    .await
    .unwrap();

    let max_active = Arc::new(AtomicI64::new(0));
    let mut claims = vec![];
    for k in 0..3000i64 {
        let db = db.clone();
        let max_active = max_active.clone();
        claims.push(tokio::spawn(async move {
            let (ticket, worker) = ((k % 400) + 1, (k % 3) + 1);
            db.write(move |tx| {
                let (active, max): (i64, i64) = tx.query_row(
                    "SELECT active, max FROM workers WHERE id = ?",
                    [worker],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?;
                if active >= max {
                    return Ok::<_, TestError>(false);
                }
                let claimed = tx.execute(
                    "UPDATE tickets SET status='claimed', worker=? WHERE id=? AND status='pending'",
                    [worker, ticket],
                )?;
                if claimed == 0 {
                    return Ok(false);
                }
                tx.execute(
                    "UPDATE workers SET active = active + 1 WHERE id = ?",
                    [worker],
                )?;
                tx.execute("INSERT INTO runs(ticket) VALUES (?)", [ticket])?;
                let now: i64 =
                    tx.query_row("SELECT active FROM workers WHERE id = ?", [worker], |r| {
                        r.get(0)
                    })?;
                max_active.fetch_max(now, Ordering::Relaxed);
                Ok(true)
            })
            .await
        }));
    }
    let mut winners = 0;
    for claim in claims {
        if claim.await.unwrap().unwrap() {
            winners += 1;
        }
    }
    assert_eq!(winners, 6, "3 workers x 2 slots");
    assert_eq!(
        count(&db, "SELECT count(*) FROM tickets WHERE status='claimed'").await,
        6
    );
    assert_eq!(count(&db, "SELECT count(*) FROM runs").await, 6);
    assert_eq!(
        count(&db, "SELECT count(*) FROM workers WHERE active > max").await,
        0
    );
    assert!(max_active.load(Ordering::Relaxed) <= 2);
}

#[tokio::test]
async fn readers_keep_working_while_a_write_burst_runs() {
    let (_dir, db) = open(4);
    with_log_table(&db).await;
    let stop = Arc::new(AtomicBool::new(false));
    let mut readers = vec![];
    for _ in 0..4 {
        let (db, stop) = (db.clone(), stop.clone());
        readers.push(tokio::spawn(async move {
            let mut last = 0;
            let mut reads = 0u64;
            while !stop.load(Ordering::Relaxed) {
                let n = count(&db, "SELECT count(*) FROM log").await;
                assert!(n >= last, "a read went backwards");
                last = n;
                reads += 1;
            }
            reads
        }));
    }
    for chunk in 0..100i64 {
        db.write(move |tx| {
            for i in 0..100 {
                tx.execute("INSERT INTO log VALUES (?)", [chunk * 100 + i])?;
            }
            Ok::<_, TestError>(())
        })
        .await
        .unwrap();
    }
    stop.store(true, Ordering::Relaxed);
    for reader in readers {
        assert!(reader.await.unwrap() > 0);
    }
    assert_eq!(count(&db, "SELECT count(*) FROM log").await, 10_000);
}

#[tokio::test]
async fn fts5_trigram_search_matches_cjk_and_latin() {
    let (_dir, db) = open(1);
    db.write(|tx| {
        tx.execute_batch("CREATE VIRTUAL TABLE memory USING fts5(body, tokenize='trigram');")?;
        tx.execute(
            "INSERT INTO memory VALUES ('部署流程说明 deploy runbook')",
            [],
        )?;
        Ok::<_, TestError>(())
    })
    .await
    .unwrap();
    assert_eq!(
        count(
            &db,
            "SELECT count(*) FROM memory WHERE memory MATCH '部署流程'"
        )
        .await,
        1
    );
    assert_eq!(
        count(
            &db,
            "SELECT count(*) FROM memory WHERE memory MATCH 'runbook'"
        )
        .await,
        1
    );
}
