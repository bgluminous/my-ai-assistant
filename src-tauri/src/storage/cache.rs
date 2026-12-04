use super::{checkpoint, compact, db_err, Result, Store};
use crate::paths;
use rusqlite::Connection;
use std::sync::{Mutex, OnceLock};

#[derive(Default)]
pub(crate) struct StoreCache {
    active: Option<(std::path::PathBuf, Store)>,
    checkpoint: Option<checkpoint::Checkpoint>,
}

impl StoreCache {
    #[cfg(test)]
    pub(crate) fn benchmark_operation<T>(
        &mut self,
        path: &std::path::Path,
        compact: bool,
        f: impl FnOnce(&mut Store) -> Result<T>,
    ) -> Result<T> {
        // v1 opened, initialized, and closed a connection for every with_store callback.
        if compact {
            self.with_path(path, f)
        } else {
            let mut legacy = Store::legacy(Connection::open(path).map_err(db_err)?)?;
            f(&mut legacy)
        }
    }
    pub(crate) fn with_path<T>(
        &mut self,
        path: &std::path::Path,
        f: impl FnOnce(&mut Store) -> Result<T>,
    ) -> Result<T> {
        if self.active.as_ref().is_none_or(|(p, _)| p != path) {
            let parent = path.parent().ok_or("home_dir_unavailable")?;
            std::fs::create_dir_all(parent).map_err(|_| "sync_store_failed")?;
            self.checkpoint = None;
            self.active = Some((
                path.to_owned(),
                Store::init(Connection::open(path).map_err(db_err)?)?,
            ));
        }
        let store = &mut self.active.as_mut().expect("initialized store").1;
        let before = store.db.total_changes();
        let result = f(store);
        if result.is_ok() && before != store.db.total_changes() {
            let mut wal = path.as_os_str().to_owned();
            wal.push("-wal");
            if std::fs::metadata(wal).is_ok_and(|m| m.len() >= 1024 * 1024) {
                if self.checkpoint.is_none() {
                    self.checkpoint = checkpoint::Checkpoint::start(path.to_owned());
                }
                if let Some(worker) = &self.checkpoint {
                    worker.notify();
                }
            }
        }
        if result.is_err() {
            self.checkpoint = None;
            self.active = None;
        }
        result
    }
}

static STORE_CACHE: OnceLock<Mutex<StoreCache>> = OnceLock::new();
pub(crate) fn close_store() {
    if let Some(cache) = STORE_CACHE.get() {
        *cache.lock().unwrap_or_else(|e| e.into_inner()) = StoreCache::default();
    }
}
pub fn with_store<T>(f: impl FnOnce(&mut Store) -> Result<T>) -> Result<T> {
    if crate::operations::storage_required() {
        return Err("storage_upgrade_required".into());
    }
    let dir = paths::app_dir().ok_or("home_dir_unavailable")?;
    STORE_CACHE
        .get_or_init(Mutex::default)
        .lock()
        .map_err(|_| "sync_lock_failed")?
        .with_path(&dir.join(compact::DATABASE), f)
}
