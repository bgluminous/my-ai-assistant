//! Checkpoint durable WAL commits off the caller's thread. An automatic SQLite checkpoint
//! remains enabled as a backstop when a reader pins the WAL or the worker cannot start.
use rusqlite::{Connection, OpenFlags};
use std::{
    path::PathBuf,
    sync::mpsc::{self, RecvTimeoutError, SyncSender},
    thread,
    time::Duration,
};

pub(super) struct Checkpoint {
    signal: Option<SyncSender<()>>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Checkpoint {
    pub(super) fn start(path: PathBuf) -> Option<Self> {
        let (tx, rx) = mpsc::sync_channel(1);
        let worker = thread::Builder::new()
            .name("usage-checkpoint".into())
            .spawn(move || {
                while rx.recv().is_ok() {
                    // Let an interactive burst finish before taking disk bandwidth. A continuous
                    // stream still gets a passive checkpoint at least once per second.
                    let started = std::time::Instant::now();
                    let idle = loop {
                        if started.elapsed() >= Duration::from_secs(1) {
                            break false;
                        }
                        match rx.recv_timeout(Duration::from_millis(250)) {
                            Ok(()) => continue,
                            Err(RecvTimeoutError::Timeout) => break true,
                            Err(RecvTimeoutError::Disconnected) => return,
                        }
                    };
                    let Ok(db) =
                        Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_WRITE)
                    else {
                        continue;
                    };
                    if db.busy_timeout(Duration::ZERO).is_err()
                        || db.execute_batch("PRAGMA user_version").is_err()
                    {
                        continue;
                    }
                    let _ = db.execute_batch("PRAGMA wal_checkpoint(PASSIVE)");
                    if idle {
                        let _ = db.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)");
                    }
                }
            })
            .ok()?;
        Some(Self {
            signal: Some(tx),
            thread: Some(worker),
        })
    }
    pub(super) fn notify(&self) {
        if let Some(tx) = &self.signal {
            let _ = tx.try_send(());
        }
    }
}
impl Drop for Checkpoint {
    fn drop(&mut self) {
        self.signal.take();
        if let Some(worker) = self.thread.take() {
            let _ = worker.join();
        }
    }
}
