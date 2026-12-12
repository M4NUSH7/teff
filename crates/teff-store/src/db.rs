//! A project's `teff.db`: one writer thread fed by a channel, readers on their own connections.

use std::collections::HashSet;
use std::io::ErrorKind;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use rusqlite::{Connection, Transaction, TransactionBehavior};

use crate::error::{Result, StoreError, io};
use crate::migrations;

/// Receives the failures of `Db::submit`.
pub type ErrorSink = Box<dyn Fn(StoreError) + Send>;

type Job = Box<dyn FnOnce(&mut Connection) + Send>;

pub const WRITER_THREAD: &str = "teff-store-writer";

/// [SOT:store:wal-limit] Most bytes a `-wal` file keeps; a larger one is checkpointed (passive) after the write that grew it, and truncated at close.
pub const WAL_SIZE_LIMIT: u64 = 32 * 1024 * 1024;

pub struct Db {
    path: PathBuf,
    jobs: Option<Sender<Job>>,
    writer: Option<JoinHandle<()>>,
    sink: Arc<Mutex<ErrorSink>>,
}

impl Db {
    /// Opens or creates the database, applies the pragmas and every pending migration, and
    /// starts the writer thread. Re-opening an up-to-date database changes nothing.
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent).map_err(io("create", parent))?;
        }
        let mut conn = connect(path)?;
        let backup = backup_before_upgrade(&conn, path);
        migrations::project().to_latest(&mut conn)?;
        let wal = wal_path(path);

        let sink: Arc<Mutex<ErrorSink>> = Arc::new(Mutex::new(default_sink()));
        // A failed copy never stops the open.
        if let Err(e) = backup {
            lock(&sink)(e);
        }
        let (jobs, rx) = mpsc::channel::<Job>();
        let writer = std::thread::Builder::new()
            .name(WRITER_THREAD.into())
            .spawn(move || {
                // Ends when every sender is gone and the queue is empty.
                for job in rx {
                    job(&mut conn);
                    if std::fs::metadata(&wal).is_ok_and(|m| m.len() > WAL_SIZE_LIMIT) {
                        checkpoint_wal(&conn);
                    }
                }
                truncate_wal(&conn);
            })
            .map_err(io("spawn writer for", path))?;
        Ok(Self {
            path: path.to_path_buf(),
            jobs: Some(jobs),
            writer: Some(writer),
            sink,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Replaces the sink that receives `submit` failures.
    pub fn on_error(&self, sink: ErrorSink) {
        *lock(&self.sink) = sink;
    }

    /// Runs `f` in its own transaction on the writer thread and waits for the result.
    /// An `Err` rolls the transaction back.
    pub fn write<T: Send + 'static>(
        &self,
        f: impl FnOnce(&Transaction) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let (tx, rx) = mpsc::sync_channel(1);
        self.send(Box::new(move |conn| {
            let _ = tx.send(run(conn, f));
        }))?;
        rx.recv().map_err(|_| StoreError::WriterGone)?
    }

    /// Queues `f` to run in its own transaction. Failures go to the error sink.
    pub fn submit(&self, f: impl FnOnce(&Transaction) -> Result<()> + Send + 'static) {
        let sink = Arc::clone(&self.sink);
        let sent = self.send(Box::new(move |conn| {
            if let Err(e) = run(conn, f) {
                lock(&sink)(e);
            }
        }));
        if let Err(e) = sent {
            lock(&self.sink)(e);
        }
    }

    /// Runs `f` on a fresh read connection; WAL lets it run beside the writer.
    pub fn read<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        let conn = connect(&self.path)?;
        f(&conn)
    }

    /// Returns once every earlier `submit` has committed or failed.
    pub fn flush(&self) -> Result<()> {
        let (tx, rx) = mpsc::sync_channel(1);
        self.send(Box::new(move |_| {
            let _ = tx.send(());
        }))?;
        rx.recv().map_err(|_| StoreError::WriterGone)
    }

    fn send(&self, job: Job) -> Result<()> {
        self.jobs
            .as_ref()
            .ok_or(StoreError::WriterGone)?
            .send(job)
            .map_err(|_| StoreError::WriterGone)
    }
}

impl Drop for Db {
    /// Drains the queue, then joins the writer thread.
    fn drop(&mut self) {
        drop(self.jobs.take());
        if let Some(writer) = self.writer.take() {
            let _ = writer.join();
        }
    }
}

/// Opens a connection with the pragmas every connection of this crate carries.
pub(crate) fn connect(path: &Path) -> Result<Connection> {
    let conn = Connection::open(path)?;
    conn.pragma_update_and_check(None, "journal_mode", "WAL", |_| Ok(()))?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    conn.pragma_update(None, "busy_timeout", 5000)?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    conn.pragma_update(None, "journal_size_limit", WAL_SIZE_LIMIT as i64)?;
    Ok(conn)
}

/// [SOT:store:rename-batch] Copies a database that holds data to `<file>.bak`, replacing an older one, when a migration is pending.
fn backup_before_upgrade(conn: &Connection, path: &Path) -> Result<()> {
    let version: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
    if version == 0 || migrations::project().pending_migrations(conn)? <= 0 {
        return Ok(());
    }
    let mut name = path.as_os_str().to_owned();
    name.push(".bak");
    let bak = PathBuf::from(name);
    let mut name = bak.as_os_str().to_owned();
    name.push(".tmp");
    let tmp = PathBuf::from(name);
    // `VACUUM INTO` refuses an existing file.
    match std::fs::remove_file(&tmp) {
        Err(e) if e.kind() != ErrorKind::NotFound => return Err(io("replace", tmp)(e)),
        _ => {}
    }
    if let Err(e) = conn.execute("VACUUM INTO ?1", [tmp.to_string_lossy()]) {
        // A half-written copy must not pass for a good one.
        let _ = std::fs::remove_file(&tmp);
        return Err(io("back up to", bak)(std::io::Error::other(e)));
    }
    // Only a complete copy replaces the previous one.
    if let Err(e) = std::fs::rename(&tmp, &bak) {
        let _ = std::fs::remove_file(&tmp);
        return Err(io("replace", bak)(e));
    }
    Ok(())
}

fn wal_path(db: &Path) -> PathBuf {
    let mut name = db.as_os_str().to_owned();
    name.push("-wal");
    PathBuf::from(name)
}

/// Copies what it can of the log into the database without waiting for any reader; the next write restarts the log within the size limit.
fn checkpoint_wal(conn: &Connection) {
    let _ = conn.query_row("PRAGMA wal_checkpoint(PASSIVE)", [], |_| Ok(()));
}

/// Folds the log into the database and empties the file; a reader that blocks it only leaves the log for later.
fn truncate_wal(conn: &Connection) {
    let _ = conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()));
}

/// One transaction around `f`; a panic in `f` becomes an error instead of killing the writer.
fn run<T>(conn: &mut Connection, f: impl FnOnce(&Transaction) -> Result<T>) -> Result<T> {
    // IMMEDIATE takes the write lock up front, so busy_timeout applies instead of a BUSY upgrade failure.
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let value = catch_unwind(AssertUnwindSafe(|| f(&tx)))
        .map_err(|_| StoreError::Invalid("a store write panicked".into()))??;
    tx.commit()?;
    Ok(value)
}

/// Prints each distinct message once.
fn default_sink() -> ErrorSink {
    let seen = Mutex::new(HashSet::new());
    Box::new(move |e: StoreError| {
        let msg = e.to_string();
        if lock(&seen).insert(msg.clone()) {
            eprintln!("teff-store: {msg}");
        }
    })
}

fn lock<T: ?Sized>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}
