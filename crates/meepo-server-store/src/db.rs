//! The single-writer actor and the read pool.

use std::num::NonZeroUsize;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, TryLockError};
use std::time::Duration;

use rusqlite::{Connection, OpenFlags, Transaction, TransactionBehavior};
use tokio::sync::{Semaphore, mpsc, oneshot};

use crate::error::{OpenError, TxError};

type Job = Box<dyn FnOnce(&mut Connection) + Send>;

const WRITE_QUEUE: usize = 1024;
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// Handle to the database. Cheap to clone; the writer thread stops when the last clone drops.
#[derive(Clone)]
pub struct Db {
    writer: mpsc::Sender<Job>,
    readers: Arc<Vec<Mutex<Connection>>>,
    free_readers: Arc<Semaphore>,
    next_reader: Arc<AtomicUsize>,
}

impl Db {
    /// Opens (creating if needed) the database at `path` in WAL mode with `readers` read-only
    /// connections.
    pub fn open(path: &Path, readers: NonZeroUsize) -> Result<Db, OpenError> {
        let readers = readers.get();
        let mut writer_conn = Connection::open(path)?;
        writer_conn.pragma_update(None, "journal_mode", "WAL")?;
        writer_conn.pragma_update(None, "synchronous", "NORMAL")?;
        writer_conn.pragma_update(None, "foreign_keys", "ON")?;
        writer_conn.busy_timeout(BUSY_TIMEOUT)?; // another process, e.g. a backup, may hold a lock

        let (writer, mut jobs) = mpsc::channel::<Job>(WRITE_QUEUE);
        std::thread::Builder::new()
            .name("db-writer".into())
            .spawn(move || {
                while let Some(job) = jobs.blocking_recv() {
                    job(&mut writer_conn);
                }
            })?;

        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let mut pool = Vec::with_capacity(readers);
        for _ in 0..readers {
            let conn = Connection::open_with_flags(path, flags)?;
            conn.busy_timeout(BUSY_TIMEOUT)?;
            pool.push(Mutex::new(conn));
        }
        Ok(Db {
            writer,
            readers: Arc::new(pool),
            free_readers: Arc::new(Semaphore::new(readers)),
            next_reader: Arc::new(AtomicUsize::new(0)),
        })
    }

    /// Runs `f` in a `BEGIN IMMEDIATE` transaction on the writer thread: commit on `Ok`, rollback
    /// on `Err` or panic.
    ///
    /// Once submitted the job runs to completion even if the caller's future is dropped; the
    /// caller then only loses the result. `f` must not block on I/O or wait on anything, because
    /// it holds up every other write.
    pub async fn write<T, E>(
        &self,
        f: impl FnOnce(&Transaction) -> Result<T, E> + Send + 'static,
    ) -> Result<T, TxError<E>>
    where
        T: Send + 'static,
        E: std::error::Error + Send + 'static,
    {
        let (reply, response) = oneshot::channel();
        let job: Job = Box::new(move |conn| {
            let outcome = catch_unwind(AssertUnwindSafe(|| run_transaction(conn, f)));
            // The receiver is gone when the caller was cancelled; the commit already happened.
            let _ = reply.send(outcome.unwrap_or(Err(TxError::Panicked)));
        });
        self.writer.send(job).await.map_err(|_| TxError::Closed)?;
        response.await.map_err(|_| TxError::Closed)?
    }

    /// Like [`Db::write`] with foreign key enforcement off for the transaction: a schema
    /// migration may rebuild a table other tables point at, and checks the result itself.
    /// (`PRAGMA foreign_keys` is a no-op inside a transaction, so it is set around it.)
    pub async fn write_unchecked<T, E>(
        &self,
        f: impl FnOnce(&Transaction) -> Result<T, E> + Send + 'static,
    ) -> Result<T, TxError<E>>
    where
        T: Send + 'static,
        E: std::error::Error + Send + 'static,
    {
        let (reply, response) = oneshot::channel();
        let job: Job = Box::new(move |conn| {
            let outcome = catch_unwind(AssertUnwindSafe(|| {
                conn.pragma_update(None, "foreign_keys", "OFF")?;
                let result = run_transaction(conn, f);
                conn.pragma_update(None, "foreign_keys", "ON")?;
                result
            }));
            let _ = reply.send(outcome.unwrap_or(Err(TxError::Panicked)));
        });
        self.writer.send(job).await.map_err(|_| TxError::Closed)?;
        response.await.map_err(|_| TxError::Closed)?
    }

    /// Runs `f` on a read-only connection from the pool.
    pub async fn read<T, E>(
        &self,
        f: impl FnOnce(&Connection) -> Result<T, E> + Send + 'static,
    ) -> Result<T, TxError<E>>
    where
        T: Send + 'static,
        E: std::error::Error + Send + 'static,
    {
        let permit = self
            .free_readers
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| TxError::Closed)?;
        let readers = self.readers.clone();
        let start = self.next_reader.fetch_add(1, Ordering::Relaxed);
        let joined = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            // One permit per connection guarantees a free reader exists.
            for offset in 0..readers.len() {
                let guard = match readers[(start + offset) % readers.len()].try_lock() {
                    Ok(guard) => guard,
                    Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
                    Err(TryLockError::WouldBlock) => continue,
                };
                return Some(f(&guard));
            }
            None
        })
        .await;
        match joined {
            Ok(Some(result)) => result.map_err(TxError::Domain),
            Ok(None) => Err(TxError::Closed),
            Err(_) => Err(TxError::Panicked),
        }
    }
}

fn run_transaction<T, E: std::error::Error + 'static>(
    conn: &mut Connection,
    f: impl FnOnce(&Transaction) -> Result<T, E>,
) -> Result<T, TxError<E>> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let value = f(&tx).map_err(TxError::Domain)?; // dropping `tx` rolls back
    tx.commit()?;
    Ok(value)
}
