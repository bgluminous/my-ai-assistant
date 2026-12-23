//! 安装更新时关闭业务入口，并等已经开始的操作（含异步写盘）结束。
use std::sync::{atomic::{AtomicBool, Ordering}, Mutex};
use std::time::Duration;

#[derive(Default)]
struct Gate { active: usize, paused: bool }
static GATE: Coordinator = Coordinator::new();
static REQUIRED: AtomicBool = AtomicBool::new(false);
static STORAGE_REQUIRED: AtomicBool = AtomicBool::new(false);
pub fn require_storage(required: bool) {
    STORAGE_REQUIRED.store(required, Ordering::SeqCst);
}
pub fn storage_required() -> bool {
    STORAGE_REQUIRED.load(Ordering::SeqCst)
}
// Background settings and audit writes can originate outside a user operation.
static DATA_FILES: std::sync::RwLock<()> = std::sync::RwLock::new(());
pub(crate) fn writing_data_file() -> std::sync::RwLockReadGuard<'static, ()> {
    DATA_FILES.read().unwrap_or_else(|e| e.into_inner())
}
pub(crate) fn freeze_data_files() -> std::sync::RwLockWriteGuard<'static, ()> {
    DATA_FILES.write().unwrap_or_else(|e| e.into_inner())
}

struct Coordinator { state: Mutex<Gate> }
pub struct Operation<'a>(&'a Coordinator);
impl Drop for Operation<'_> {
    fn drop(&mut self) {
        let mut gate = self.0.state.lock().unwrap_or_else(|e| e.into_inner());
        gate.active -= 1;
    }
}

pub struct Pause<'a>(&'a Coordinator);
impl Drop for Pause<'_> {
    fn drop(&mut self) { self.0.state.lock().unwrap_or_else(|e| e.into_inner()).paused = false; }
}
impl Coordinator {
    const fn new() -> Self { Self { state: Mutex::new(Gate { active: 0, paused: false }) } }
    fn begin(&self) -> Result<Operation<'_>, String> {
        let mut gate = self.state.lock().map_err(|_| "operation_lock_failed")?;
        if gate.paused { return Err("update_in_progress".into()); }
        gate.active += 1;
        Ok(Operation(self))
    }
    async fn pause(&self, timeout: Duration) -> Result<Pause<'_>, String> {
        {
            let mut gate = self.state.lock().map_err(|_| "operation_lock_failed")?;
            if gate.paused { return Err("update_in_progress".into()); }
            gate.paused = true;
        }
        let pause = Pause(self);
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            if self.state.lock().map_err(|_| "operation_lock_failed")?.active == 0 { return Ok(pause); }
            if tokio::time::Instant::now() >= deadline { return Err("update_busy".into()); }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
}
pub fn begin() -> Result<Operation<'static>, String> {
    if storage_required() { return Err("storage_upgrade_required".into()); }
    GATE.begin()
}
pub async fn pause(timeout: Duration) -> Result<Pause<'static>, String> { GATE.pause(timeout).await }
pub fn require_update(required: bool) { REQUIRED.store(required, Ordering::SeqCst); }
pub fn required() -> bool { REQUIRED.load(Ordering::SeqCst) }
pub fn paused() -> bool { GATE.state.lock().map(|g| g.paused).unwrap_or(true) }

/// 更新、代理与备份导出是恢复入口；不开放通用的 updater 插件 IPC 权限。
pub fn rejection(command: &str) -> Option<&'static str> {
    // 更新等待已有后台操作结束期间，也允许用户中止长时间的只读搜索。
    if command == "client_scan_cancel" {
        return None;
    }
    if storage_required() {
        return storage_rejection(command);
    }
    rejection_for(command, paused(), required())
}
fn storage_rejection(command: &str) -> Option<&'static str> {
    if matches!(
        command,
        "storage_upgrade_status"
            | "storage_upgrade_start"
            | "ui_language_get"
            | "app_info"
            | "launch_info"
            | "tray_open_main"
    ) {
        None
    } else {
        Some("storage_upgrade_required")
    }
}
fn rejection_for(command: &str, paused: bool, required: bool) -> Option<&'static str> {
    if command.starts_with("app_update_") || matches!(command, "app_info" | "launch_info" | "tray_open_main" | "storage_upgrade_status") {
        return None;
    }
    if paused { return Some("update_in_progress"); }
    if required && !matches!(command, "proxy_get" | "proxy_set" | "proxy_test" | "backup_export" | "audit_list") {
        return Some("update_required");
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mandatory_storage_allows_only_upgrade_and_window_controls() {
        for cmd in ["accounts_list","codex_usage_query","codex_usage_sync_now","backup_import_apply","app_update_install"] {
            assert_eq!(storage_rejection(cmd),Some("storage_upgrade_required"));
        }
        for cmd in ["storage_upgrade_start","storage_upgrade_status","ui_language_get","launch_info","tray_open_main"] {
            assert_eq!(storage_rejection(cmd),None);
        }
    }
    #[tokio::test]
    async fn pause_waits_for_work_and_reopens_after_timeout_or_drop() {
        let gate = Coordinator::new();
        let work = gate.begin().unwrap();
        assert!(gate.pause(Duration::from_millis(1)).await.is_err());
        assert!(!gate.state.lock().unwrap().paused);
        drop(work);
        let p = gate.pause(Duration::from_secs(1)).await.unwrap();
        assert!(gate.begin().is_err());
        drop(p);
        assert!(gate.begin().is_ok());
        assert_eq!(rejection_for("accounts_add", false, true), Some("update_required"));
        assert_eq!(rejection_for("proxy_set", false, true), None);
        assert_eq!(rejection_for("app_update_check", true, true), None);
    }
    #[tokio::test]
    async fn cancelled_wait_drops_pause_and_never_overlaps_a_write() {
        let gate = Coordinator::new();
        let work = gate.begin().unwrap();
        tokio::select! {
            _ = gate.pause(Duration::from_secs(2)) => panic!("must wait for write"),
            _ = tokio::time::sleep(Duration::from_millis(5)) => {},
        }
        assert!(gate.begin().is_ok());
        drop(work);
        let pause = gate.pause(Duration::from_secs(1)).await.unwrap();
        assert!(gate.begin().is_err());
        drop(pause);
        assert!(gate.begin().is_ok());
    }
}
