use crate::{accounts, desktop_profiles::Client, linked_clients, operations};
use serde_json::Value;
use std::path::Path;

const DESKTOP: Client = Client::Claude;

pub fn launch_selected(exe: &Path) -> bool {
    DESKTOP.launch_selected(exe)
}
pub fn ensure_idle() -> Result<(), String> {
    DESKTOP.ensure_idle()
}
pub fn binding_status(id: Option<&str>) -> Result<Value, String> {
    DESKTOP.status(id)
}

pub fn require_binding(id: &str) -> Result<(), String> {
    if binding_status(Some(id))?["state"] == "bound" {
        Ok(())
    } else {
        Err("claude_desktop_binding_required".into())
    }
}

#[tauri::command]
pub async fn claude_desktop_binding_start(
    id: String,
    close_desktop: bool,
) -> Result<Value, String> {
    let operation = operations::begin()?;
    let _lease = linked_clients::lease("claude")?;
    let _queue = accounts::refresh_queue("claude")?.lock().await;
    let result = tauri::async_runtime::spawn_blocking(move || DESKTOP.begin(id, close_desktop))
        .await
        .map_err(|_| "claude_desktop_binding_failed")??;
    if let Some(id) = result["id"].as_str() {
        DESKTOP.expire_later(id.into(), operation)?;
    }
    Ok(result)
}

#[tauri::command]
pub async fn claude_desktop_binding_finish(id: String) -> Result<Value, String> {
    let _operation = operations::begin()?;
    let _lease = linked_clients::lease("claude")?;
    tauri::async_runtime::spawn_blocking(move || DESKTOP.finish(&id, false))
        .await
        .map_err(|_| "claude_desktop_binding_failed")?
}

#[tauri::command]
pub async fn claude_desktop_binding_cancel(id: String) -> Result<Value, String> {
    let _operation = operations::begin()?;
    let _lease = linked_clients::lease("claude")?;
    tauri::async_runtime::spawn_blocking(move || DESKTOP.cancel(&id))
        .await
        .map_err(|_| "client_profile_restore_failed")?
}

pub fn switch_bound(id: &str, was_running: bool) -> Result<(), String> {
    let result = DESKTOP.begin(id.into(), was_running)?;
    let operation = result["id"]
        .as_str()
        .ok_or("claude_desktop_operation_stale")?;
    DESKTOP.finish(operation, true).map(|_| ())
}
