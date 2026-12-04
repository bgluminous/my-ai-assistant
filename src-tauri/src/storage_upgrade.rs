use crate::{
    codex_store::migration::{self, Outcome, Progress},
    operations, paths, ui_language,
};
use serde::Serialize;
use std::{
    path::PathBuf,
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_dialog::DialogExt;

#[derive(Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct View {
    revision: u64,
    phase: &'static str,
    old_bytes: u64,
    progress: Option<Progress>,
    outcome: Option<Outcome>,
    error: Option<String>,
}

fn state() -> &'static Mutex<View> {
    static VALUE: OnceLock<Mutex<View>> = OnceLock::new();
    VALUE.get_or_init(|| Mutex::new(View::default()))
}

pub(crate) fn initialize() {
    let ready = storage_upgrade_status().is_ok_and(|view| view.phase == "ready");
    operations::require_storage(!ready);
}

fn publish(app: &AppHandle, update: impl FnOnce(&mut View)) -> View {
    let view = {
        let mut v = state().lock().unwrap_or_else(|e| e.into_inner());
        update(&mut v);
        v.revision += 1;
        v.clone()
    };
    let _ = app.emit("storage-upgrade-progress", &view);
    view
}

#[tauri::command]
pub(crate) fn storage_upgrade_status() -> Result<View, String> {
    let mut v = state().lock().unwrap_or_else(|e| e.into_inner());
    if v.phase.is_empty() {
        let root = paths::app_dir().ok_or("home_dir_unavailable")?;
        let size = match migration::pending(&root) {
            Ok(size) => size,
            Err(error) => {
                v.phase = "failed";
                v.error = Some(error);
                return Ok(v.clone());
            }
        };
        v.phase = if size.is_some() { "pending" } else { "ready" };
        v.old_bytes = size.unwrap_or_default();
    }
    Ok(v.clone())
}

fn choose_zip(app: &AppHandle) -> Result<Option<PathBuf>, String> {
    let mut builder = app
        .dialog()
        .file()
        .set_title(ui_language::current().text("storage.exportTitle"))
        .add_filter("ZIP", &["zip"])
        .set_file_name(format!(
            "my-ai-assistant-history-{}.zip",
            chrono::Local::now().format("%Y%m%d-%H%M%S")
        ));
    if let Some(window) = app.get_webview_window("main") {
        builder = builder.set_parent(&window);
    }
    builder
        .blocking_save_file()
        .map(|file| {
            file.simplified()
                .into_path()
                .map_err(|_| "storage_path".to_string())
        })
        .transpose()
}

#[tauri::command]
pub(crate) async fn storage_upgrade_start(app: AppHandle, archive: bool) -> Result<View, String> {
    static JOB: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _job = JOB.try_lock().map_err(|_| "storage_busy")?;
    let initial = storage_upgrade_status()?;
    if !matches!(initial.phase, "pending" | "failed") {
        return Ok(initial);
    }
    let task = async {
        let root = paths::app_dir().ok_or("home_dir_unavailable")?;
        let destination = if archive {
            let handle = app.clone();
            publish(&app, |v| {
                v.phase = "choosing";
                v.error = None;
            });
            match tauri::async_runtime::spawn_blocking(move || choose_zip(&handle))
                .await
                .map_err(|_| "storage_io")??
            {
                Some(path) => Some(path),
                None => {
                    return Ok(publish(&app, |v| {
                        v.phase = "pending";
                        v.progress = None;
                    }))
                }
            }
        } else {
            None
        };
        publish(&app, |v| {
            v.phase = "running";
            v.error = None;
            v.progress = Some(Progress {
                stage: "waiting",
                done: 0,
                total: None,
            });
        });
        let _pause = operations::pause(Duration::from_secs(30))
            .await
            .map_err(|_| "storage_busy")?;
        let handle = app.clone();
        let outcome = tauri::async_runtime::spawn_blocking(move || {
            let _files = operations::freeze_data_files();
            let mut last = Instant::now();
            let mut stage = "";
            migration::run(&root, destination.as_deref(), |p| {
                if stage != p.stage
                    || last.elapsed() >= Duration::from_millis(90)
                    || Some(p.done) == p.total
                {
                    stage = p.stage;
                    last = Instant::now();
                    publish(&handle, |v| v.progress = Some(p));
                }
            })
        })
        .await
        .map_err(|_| "storage_io")??;
        drop(_pause);
        operations::require_storage(false);
        Ok(publish(&app, |v| {
            v.phase = "complete";
            v.old_bytes = outcome.old_bytes;
            v.outcome = Some(outcome);
            v.progress = None;
        }))
    }
    .await;
    match task {
        Ok(view) => Ok(view),
        Err(ref error)
            if error == "storage_changed"
                && paths::app_dir()
                    .is_some_and(|root| matches!(migration::pending(&root), Ok(None))) =>
        {
            operations::require_storage(false);
            Ok(publish(&app, |v| {
                v.phase = "ready";
                v.progress = None;
                v.error = None;
            }))
        }
        Err(error) => Ok(publish(&app, |v| {
            v.phase = "failed";
            v.error = Some(error);
            v.progress = None;
        })),
    }
}
