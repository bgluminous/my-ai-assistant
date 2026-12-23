mod accounts;
mod account_order;
mod app_update;
mod operations;
mod opencode;
mod opencode_local;
mod opencode_clients;
mod opencode_store;
mod update_protocol;
mod audit;
mod backup;
mod claude;
mod claude_local;
mod claude_oauth;
mod codex;
mod codex_store;
mod storage_upgrade;
mod codex_sync;
mod codex_local;
mod cursor;
mod cursor_local;
mod http;
mod launch;
mod local_client;
mod client_scan;
mod linked_clients;
#[cfg_attr(target_os = "linux", path = "claude_desktop_linux.rs")]
mod claude_desktop;
#[cfg(target_os = "linux")]
mod desktop_profiles;
mod codex_auth_store;
mod local_crypto;
mod main_window;
mod model_match;
mod paths;
mod pricing;
mod process;
mod proxy;
mod session_scan;
mod settings;
mod tray;
mod ui_language;
mod usage_archive;

use serde::Serialize;
use tauri::Manager;

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct AppInfo {
    version: String,
    authors: String,
}

#[tauri::command]
fn app_info() -> AppInfo {
    AppInfo {
        version: env!("CARGO_PKG_VERSION").into(),
        authors: env!("CARGO_PKG_AUTHORS").into(),
    }
}

pub fn run() {
    #[cfg(target_os = "linux")]
    tray::linux::prefer_xembed_display();
    // 是否由开机自启动拉起（注册自启动项时写入 --autostart 参数）
    let autostart_launch = launch::launched_by_autostart();
    // 指向独立数据目录时跳过单实例：否则会唤出已在跑的默认实例，改不到隔离数据。
    let isolated = paths::env_nonempty("MYAI_ASSISTANT_HOME").is_some();
    let mut builder = tauri::Builder::default();
    if !isolated {
        builder = builder.plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            main_window::show(app);
        }));
    }
    builder
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_autostart::init(
            tauri_plugin_autostart::MacosLauncher::LaunchAgent,
            Some(vec!["--autostart"]),
        ))
        .setup(move |app| {
            // 【过渡期临时代码，到期删除】旧用户目录（xilore/ 无点号）迁到 .xilore/，
            // 必须先于 settings::load 与任何 audit::log（它们会创建新目录，导致迁移被跳过）
            let migration = paths::migrate_legacy_app_dir();
            storage_upgrade::initialize();
            settings::load();
            match migration {
                Ok(Some(m)) => {
                    let leftover = m
                        .leftover_error
                        .as_deref()
                        .map(|e| format!("；旧目录删除失败，请手动清理：{e}"))
                        .unwrap_or_default();
                    // 迁移本身成功；旧目录没删干净需要用户动手，记 warn
                    let level = if m.leftover_error.is_some() {
                        audit::Level::Warn
                    } else {
                        audit::Level::Info
                    };
                    audit::log_at(
                        level,
                        "data_dir_migrated",
                        format!(
                            "用户数据目录已从 {} 迁移到 {}（{}）{leftover}",
                            m.from.display(),
                            m.to.display(),
                            if m.method == "rename" { "整体移动" } else { "复制后删除旧目录" }
                        ),
                        Some(serde_json::json!({
                            "from": m.from.to_string_lossy(),
                            "to": m.to.to_string_lossy(),
                            "method": m.method,
                            "leftoverError": m.leftover_error,
                        })),
                    );
                }
                Ok(None) => {}
                Err(e) => audit::log(
                    "data_dir_migrate_failed",
                    format!("旧用户数据目录迁移失败（{e}），本次以新目录空数据运行；旧数据仍在原目录，可手动移动到新目录后重启"),
                    None,
                ),
            }
            // 静默启动 = 开机自启动拉起 + 设置勾选静默；需在设置载入后判定
            #[cfg(target_os = "linux")]
            if tray::setup(app.handle()).is_err() {
                eprintln!("Desktop tray unavailable");
            }
            #[cfg(not(target_os = "linux"))]
            tray::setup(app.handle())?;
            let silent = autostart_launch && settings::read(|s| s.autostart_silent).unwrap_or(false)
                && tray::can_start_hidden(app.handle());
            launch::set_silent_launch(silent);
            // 本机 Codex 客户端改写 auth.json 后，把同账号账户的凭据副本跟上（每分钟看一次修改时间）
            app_update::start(app.handle().clone());
            codex_local::start_local_sync(app.handle().clone());
            // 最小窗口尺寸运行时兜底（与 tauri.conf.json 的 minWidth/minHeight 一致），
            // 防止个别环境下窗口配置未生效导致界面被压得过小。
            if let Some(win) = app.get_webview_window(main_window::LABEL) {
                let _ = win.set_min_size(Some(tauri::LogicalSize::new(1180.0, 640.0)));
                // 主窗口以隐藏状态创建（消除启动白闪），正常由前端首帧渲染后调用 show()；
                // 若前端初始化异常没能显示，这里兜底拉起，避免窗口永远不可见。
                // 静默启动（开机自启动 + 仅托盘）时不兜底，保持隐藏。
                if !silent {
                    let win = win.clone();
                    tauri::async_runtime::spawn(async move {
                        tokio::time::sleep(std::time::Duration::from_secs(3)).await;
                        if !win.is_visible().unwrap_or(true) {
                            let _ = win.show();
                        }
                    });
                }
            }
            Ok(())
        })
        .on_window_event(|window, event| {
            match event {
                // 关闭按钮 = 缩到托盘继续后台运行（定时刷新不中断），托盘菜单「退出」才结束进程
                tauri::WindowEvent::CloseRequested { api, .. } => {
                    if window.label() == main_window::LABEL && operations::storage_required() {
                        api.prevent_close();
                        if !operations::paused() { window.app_handle().exit(0); }
                        return;
                    }
                    if window.label() == main_window::LABEL && !tray::available(window.app_handle()) {
                        api.prevent_close();
                        if !operations::paused() { window.app_handle().exit(0); }
                        return;
                    }
                    let _ = window.hide();
                    api.prevent_close();
                }
                // 托盘账户面板失焦自动隐藏
                tauri::WindowEvent::Focused(false) if window.label() == "tray" => {
                    let _ = window.hide();
                    tray::note_panel_hidden();
                }
                // 主窗口：记录首次显示位置，从任务栏还原时复位
                _ if window.label() == main_window::LABEL => main_window::on_event(window, event),
                _ => {}
            }
        })
        .invoke_handler(|invoke| {
            if let Some(reason) = operations::rejection(invoke.message.command()) {
                invoke.resolver.reject(reason);
                return true;
            }
            let handler: fn(tauri::ipc::Invoke<tauri::Wry>) -> bool = tauri::generate_handler![
            app_update::app_update_status,
            app_update::app_update_history,
            app_update::app_update_changelog,
            app_update::app_update_check,
            app_update::app_update_install,
            app_update::app_update_cancel,
            app_update::app_update_settings_set,
            app_update::app_update_open_releases,
            app_update::app_update_open_pricing,
            app_update::app_update_open_link,
            usage_archive::cursor_usage_fetch,
            usage_archive::cursor_usage_slice,
            usage_archive::cursor_usage_deleted_list,
            usage_archive::cursor_usage_deleted_remove,
            usage_archive::cursor_usage_deleted_set_note,
            usage_archive::cursor_usage_deleted_update,
            usage_archive::cursor_usage_deleted_set_membership,
            usage_archive::cursor_usage_events,
            usage_archive::cursor_usage_clear,
            usage_archive::usage_events_export,
            cursor_local::cursor_switch_local,
            cursor_local::cursor_logout_local,
            cursor_local::cursor_client_get,
            cursor_local::cursor_client_set,
            cursor_local::cursor_client_detect,
            client_scan::client_scan_targets,
            client_scan::client_scan_prepare,
            client_scan::client_scan_run,
            client_scan::client_scan_cancel,
            cursor_local::cursor_client_status,
            cursor_local::cursor_client_close,
            cursor_local::cursor_client_launch,
            cursor_local::cursor_profile_switch,
            codex::codex_scan_sessions,
            codex_sync::codex_usage_sync_get,
            codex_sync::codex_usage_sync_set,
            codex_sync::codex_usage_sync_test,
            codex_sync::codex_usage_sync_now,
            codex_sync::codex_usage_sync_status,
            codex_sync::codex_usage_devices,
            codex_sync::codex_usage_query,
            codex_sync::codex_usage_cache_clear,
            codex_sync::codex_usage_reset_device,
            storage_upgrade::storage_upgrade_status,
            storage_upgrade::storage_upgrade_start,
            codex_local::codex_switch_local,
            codex_local::codex_force_write_local,
            codex_local::codex_logout_local,
            codex_local::local_sync_get,
            codex_local::local_sync_set,
            codex_local::codex_client_get,
            codex_local::codex_client_set,
            codex_local::codex_client_detect,
            codex_local::codex_client_status,
            codex_local::codex_client_close,
            codex_local::codex_client_launch,
            claude::claude_scan_sessions,
            claude_local::claude_switch_local,
            claude_local::claude_logout_local,
            claude_local::claude_client_get,
            claude_local::claude_client_set,
            claude_local::claude_client_detect,
            claude_local::claude_client_status,
            claude_local::claude_client_close,
            claude_local::claude_client_launch,
            claude_oauth::claude_oauth_begin,
            accounts::claude_oauth_finish,
            pricing::pricing_get,
            pricing::pricing_save,
            pricing::pricing_reset,
            pricing::pricing_update_check,
            pricing::pricing_update_apply,
            proxy::proxy_get,
            proxy::proxy_set,
            proxy::proxy_test,
            accounts::accounts_list,
            accounts::accounts_move,
            accounts::accounts_add,
            accounts::accounts_update,
            accounts::accounts_delete,
            accounts::accounts_import_local,
            accounts::auth_edit::codex_auth_read,
            accounts::auth_edit::codex_auth_pick_file,
            accounts::auth_edit::codex_auth_project,
            accounts::accounts_export_all,
            accounts::account_export_one,
            accounts::accounts_import_file,
            accounts::accounts_set_interval,
            accounts::account_refresh,
            opencode::opencode_oauth_start,
            opencode::opencode_oauth_poll,
            opencode::opencode_oauth_cancel,
            linked_clients::local_clients_status,
            linked_clients::local_clients_switch,
            claude_desktop::claude_desktop_binding_start,
            claude_desktop::claude_desktop_binding_finish,
            claude_desktop::claude_desktop_binding_cancel,
            opencode_local::opencode_client_get,
            opencode_local::opencode_local_accounts,
            opencode_local::opencode_client_set,
            opencode_local::opencode_client_detect,
            opencode_local::opencode_switch_local,
            opencode_local::opencode_client_oauth_poll,
            opencode_store::opencode_usage_fetch,
            opencode_store::opencode_usage_events,
            audit::audit_list,
            audit::audit_clear,
            usage_archive::usage_snapshot_save,
            tray::tray_open_main,
            tray::tray_take_add_request,
            launch::autostart_get,
            launch::autostart_set,
            launch::launch_info,
            backup::backup_export,
            backup::backup_import_inspect,
            backup::backup_import_apply,
            app_info,
            ui_language::ui_language_get,
            ui_language::ui_language_open_folder,
            ui_language::ui_language_set,
            ];
            handler(invoke)
        })
        .build(tauri::generate_context!())
        .expect("error while building tauri application")
        .run(|_, event| {
            if matches!(event, tauri::RunEvent::Exit) {
                codex_store::close_store();
                opencode_clients::shutdown();
                #[cfg(target_os = "linux")]
                opencode_local::appimage_engine::clear();
            }
        });
}
