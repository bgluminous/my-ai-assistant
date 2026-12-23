//! 本地 Claude 集成：读写 Claude Code 登录凭据（Windows/Linux 为
//! ~/.claude/.credentials.json，macOS 为 Keychain），实现本机登录导入与切号；
//! 并提供 Claude Desktop 客户端的探测 / 运行检测 / 关闭 / 启动。
//!
//! CLI 凭据与 Desktop 的本机登录快照分别切换，由 linked_clients 统一串行提交。

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;
use tauri::AppHandle;

use crate::local_client::{
    kill_pids, launch_detached_windows, path_starts_with_ci, wait_exit, CloseResult, LaunchResult,
    LogoutResult, SwitchResult,
};
use crate::{accounts, audit, claude_oauth, paths, process, settings};

// ---------------------------------------------------------------------------
// 可执行文件路径配置（写入统一 settings.json）
// ---------------------------------------------------------------------------

/// 用户手动指定的 Claude Desktop 路径；空串 = 未配置（走自动搜索）。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaudeClientConfig {
    #[serde(default)]
    pub exe_path: String,
    #[serde(default)]
    pub cli_exe_path: String,
    #[serde(default)]
    pub desktop_data_path: String,
}

fn current() -> ClaudeClientConfig {
    settings::read(|s| s.claude_client.clone()).unwrap_or_default()
}

// ---------------------------------------------------------------------------
// 凭据读写（.credentials.json / macOS Keychain）
// ---------------------------------------------------------------------------

/// Keychain 条目名（Claude Code 官方使用的 service 名）。
const KEYCHAIN_SERVICE: &str = "Claude Code-credentials";

/// 凭据文件路径：$CLAUDE_CONFIG_DIR（取第一个逗号段）/.credentials.json，
/// 否则 ~/.claude/.credentials.json。
fn credentials_path() -> Option<PathBuf> {
    let dir = std::env::var("CLAUDE_CONFIG_DIR")
        .ok()
        .and_then(|s| {
            s.split(',')
                .map(str::trim)
                .find(|p| !p.is_empty())
                .map(PathBuf::from)
        })
        .or_else(|| paths::home_dir().map(|h| h.join(".claude")))?;
    Some(dir.join(".credentials.json"))
}

/// macOS：从 Keychain 读取凭据 JSON。先按当前用户账户名查，再退回任意账户。
fn keychain_read() -> Option<String> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    let mut attempts: Vec<Vec<String>> = Vec::new();
    if let Ok(user) = std::env::var("USER") {
        if !user.trim().is_empty() {
            attempts.push(vec![
                "find-generic-password".into(),
                "-a".into(),
                user.trim().to_string(),
                "-s".into(),
                KEYCHAIN_SERVICE.into(),
                "-w".into(),
            ]);
        }
    }
    attempts.push(vec![
        "find-generic-password".into(),
        "-s".into(),
        KEYCHAIN_SERVICE.into(),
        "-w".into(),
    ]);
    for args in attempts {
        let output = Command::new("security").args(&args).output().ok()?;
        if output.status.success() {
            let s = String::from_utf8_lossy(&output.stdout).trim().to_string();
            if !s.is_empty() {
                return Some(s);
            }
        }
    }
    None
}

/// macOS：把凭据 JSON 写入 Keychain（-U 存在则更新）。
fn keychain_write(json_text: &str) -> bool {
    if !cfg!(target_os = "macos") {
        return false;
    }
    let user = std::env::var("USER").unwrap_or_default();
    let account = if user.trim().is_empty() { "claude" } else { user.trim() };
    Command::new("security")
        .args([
            "add-generic-password",
            "-U",
            "-a",
            account,
            "-s",
            KEYCHAIN_SERVICE,
            "-w",
            json_text,
        ])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// macOS：删除 Keychain 里的凭据条目。先按当前用户账户名删，再退回任意账户；任一成功即成功。
fn keychain_delete() -> bool {
    if !cfg!(target_os = "macos") {
        return false;
    }
    let mut attempts: Vec<Vec<String>> = Vec::new();
    if let Ok(user) = std::env::var("USER") {
        if !user.trim().is_empty() {
            attempts.push(vec![
                "delete-generic-password".into(),
                "-a".into(),
                user.trim().to_string(),
                "-s".into(),
                KEYCHAIN_SERVICE.into(),
            ]);
        }
    }
    attempts.push(vec![
        "delete-generic-password".into(),
        "-s".into(),
        KEYCHAIN_SERVICE.into(),
    ]);
    attempts.into_iter().any(|args| {
        Command::new("security")
            .args(&args)
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    })
}

/// 写凭据文件：先写临时文件再 rename 原子替换；Unix 下 0600 权限。
fn write_credentials_file(path: &Path, text: &str) -> Result<(), String> {
    crate::codex_auth_store::atomic_write(path,text.as_bytes())
        .map_err(|_|"claude_creds_write_failed".into())
}

fn keychain_read_checked() -> Result<Option<String>, String> {
    if !cfg!(target_os="macos") { return Ok(None); }
    let output=Command::new("security").args(["find-generic-password","-s",KEYCHAIN_SERVICE,"-w"])
        .output().map_err(|_|"claude_keychain_unavailable")?;
    if output.status.success() { return Ok(Some(String::from_utf8_lossy(&output.stdout).trim().into())); }
    if output.status.code()==Some(44) { return Ok(None); }
    Err("claude_keychain_unavailable".into())
}

fn merge_oauth(existing: Option<&str>, oauth: &Map<String,Value>) -> Result<String,String> {
    let mut value=match existing {
        Some(text)=>serde_json::from_str::<Value>(text).ok().filter(Value::is_object).ok_or("claude_creds_read_failed")?,
        None=>json!({}),
    };
    value["claudeAiOauth"]=Value::Object(oauth.clone());
    serde_json::to_string_pretty(&value).map_err(|_|"claude_creds_write_failed".into())
}

/// 从 credentials JSON 文本解析 claudeAiOauth 段。
fn parse_credentials(text: &str) -> Option<(String, Option<String>)> {
    let v: Value = serde_json::from_str(text).ok()?;
    let oauth = v.get("claudeAiOauth")?;
    let access = oauth
        .get("accessToken")
        .and_then(|x| x.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .to_string();
    let refresh = oauth
        .get("refreshToken")
        .and_then(|x| x.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    Some((access, refresh))
}

/// 从凭据 JSON 文本里去掉 claudeAiOauth 段（Claude Code 的账号登录），返回
/// (原本是否有登录, 剩余内容)。剩余内容为其它条目（如 MCP 服务器的 OAuth 凭据）重新序列化的
/// 文本，去掉后为空对象则 None，表示整份凭据可以删除。解析不了的文本视为有登录残留、无可保留内容。
pub(crate) fn strip_claude_login(text: &str) -> (bool, Option<String>) {
    let Ok(Value::Object(mut map)) = serde_json::from_str::<Value>(text) else {
        return (true, None);
    };
    let had_login = map.remove("claudeAiOauth").is_some();
    if map.is_empty() {
        return (had_login, None);
    }
    (had_login, serde_json::to_string_pretty(&Value::Object(map)).ok())
}

/// 读取本机 Claude Code 登录凭据。macOS 先查 Keychain 再退回文件；
/// 文件与 Keychain 均无视为从未登录；有内容但解析不出关键字段视为 invalid。
pub fn read_local_login() -> accounts::LocalLoginRead {
    let mut found_source = false;
    if cfg!(target_os = "macos") {
        if let Some(text) = keychain_read() {
            found_source = true;
            if let Some((access, refresh)) = parse_credentials(&text) {
                return accounts::LocalLoginRead::Found(accounts::LocalLogin {
                    kind: "claude".into(),
                    token: access,
                    refresh_token: refresh,
                    note_hint: String::new(),
                    raw: None,
                });
            }
        }
    }
    if let Some(path) = credentials_path() {
        if path.exists() {
            found_source = true;
            if let Ok(text) = std::fs::read_to_string(&path) {
                if let Some((access, refresh)) = parse_credentials(&text) {
                    return accounts::LocalLoginRead::Found(accounts::LocalLogin {
                        kind: "claude".into(),
                        token: access,
                        refresh_token: refresh,
                        note_hint: String::new(),
                        raw: None,
                    });
                }
            }
        }
    }
    if found_source {
        accounts::LocalLoginRead::Invalid
    } else {
        accounts::LocalLoginRead::Missing
    }
}

/// 组装并写入本机凭据（macOS 写 Keychain，文件存在也同步更新；其它平台写文件）。
fn write_local_credentials(
    access_token: &str,
    refresh_token: &str,
    expires_at_ms: Option<i64>,
    subscription_type: Option<&str>,
) -> Result<(), String> {
    let mut oauth = Map::new();
    oauth.insert("accessToken".into(), json!(access_token));
    oauth.insert("refreshToken".into(), json!(refresh_token));
    if let Some(ms) = expires_at_ms {
        oauth.insert("expiresAt".into(), json!(ms));
    }
    let scopes: Vec<&str> = claude_oauth::SCOPE.split(' ').collect();
    oauth.insert("scopes".into(), json!(scopes));
    if let Some(sub) = subscription_type.map(str::trim).filter(|s| !s.is_empty()) {
        oauth.insert("subscriptionType".into(), json!(sub));
    }
    let path=credentials_path().ok_or("home_dir_unavailable")?;
    let previous_file=match std::fs::read_to_string(&path) {
        Ok(text)=>Some(text),
        Err(error) if error.kind()==std::io::ErrorKind::NotFound=>None,
        Err(_)=>return Err("claude_creds_read_failed".into()),
    };
    let file_text=merge_oauth(previous_file.as_deref(),&oauth)?;
    if previous_file.is_some() {
        std::fs::copy(&path,path.with_extension("json.bak")).map_err(|_|"claude_creds_backup_failed")?;
    }
    if cfg!(target_os="macos") {
        let previous=keychain_read_checked()?;
        let keychain_text=merge_oauth(previous.as_deref(),&oauth)?;
        if !keychain_write(&keychain_text) {
            // A known absent entry can use Claude Code's file fallback. Never leave
            // an existing authoritative Keychain login pointing at another account.
            if previous.is_some(){return Err("claude_keychain_write_failed".into());}
            return write_credentials_file(&path,&file_text);
        }
        if previous_file.is_some() {
            if let Err(error)=write_credentials_file(&path,&file_text) {
                let restored=match previous {Some(text)=>keychain_write(&text),None=>keychain_delete()};
                if !restored{return Err("claude_keychain_rollback_failed".into());}
                return Err(error);
            }
        }
        return Ok(());
    }
    write_credentials_file(&path,&file_text)
}

// ---------------------------------------------------------------------------
// Claude Desktop 客户端探测 / 进程 / 关闭 / 启动
// ---------------------------------------------------------------------------

const CLAUDE_BUNDLE_ID: &str = "com.anthropic.claudefordesktop";

/// Windows：AnthropicClaude 安装目录下最新的 app-x.y.z 版本目录。
fn windows_latest_app_dir(base: &Path) -> Option<PathBuf> {
    let mut best: Option<(String, PathBuf)> = None;
    for entry in std::fs::read_dir(base).ok()?.filter_map(|e| e.ok()) {
        let name = entry.file_name().to_string_lossy().to_string();
        if !name.starts_with("app-") || !entry.path().is_dir() {
            continue;
        }
        match &best {
            Some((bn, _)) if bn.as_str() >= name.as_str() => {}
            _ => best = Some((name, entry.path())),
        }
    }
    best.map(|(_, p)| p)
}

/// 常见安装位置候选（按优先级，不检查存在性）。
#[cfg(target_os = "linux")]
fn detect_candidates() -> Vec<PathBuf> {
    crate::local_client::linux::candidates(
        &["/opt/Claude/claude-desktop", "/opt/Claude/Claude", "/opt/Claude/claude", "/opt/claude-desktop/claude-desktop",
          "/usr/lib/claude-desktop/claude-desktop", "/usr/bin/claude-desktop"], "claude-desktop", "Claude")
}

#[cfg(not(target_os = "linux"))]
fn detect_candidates() -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    if cfg!(target_os = "windows") {
        for package in store_packages() {
            if let Some(root) = package["InstallLocation"].as_str() {
                for relative in ["app/Claude.exe", "Claude.exe"] { out.push(PathBuf::from(root).join(relative)); }
            }
        }
        if let Some(local) = paths::env_nonempty("LOCALAPPDATA").or_else(paths::data_local_dir) {
            let base = local.join("AnthropicClaude");
            out.push(base.join("claude.exe"));
            if let Some(app) = windows_latest_app_dir(&base) {
                out.push(app.join("claude.exe"));
                out.push(app.join("Claude.exe"));
            }
        }
    } else if cfg!(target_os = "macos") {
        out.push(PathBuf::from("/Applications/Claude.app"));
        if let Some(home) = paths::home_dir() {
            out.push(home.join("Applications").join("Claude.app"));
        }
    }
    out
}

pub(crate) fn resolve_exe_path() -> Result<PathBuf, String> {
    let cfg = current();
    let configured = cfg.exe_path.trim();
    if !configured.is_empty() {
        let p = PathBuf::from(configured);
        if crate::local_client::desktop_for_cli(&p, "claude", &cfg.cli_exe_path) { return Ok(p); }
        return Err("claude_exe_invalid".into());
    }
    detect_candidates()
        .into_iter()
        .find(|p| crate::local_client::desktop_for_cli(p, "claude", &cfg.cli_exe_path))
        .ok_or_else(|| "claude_exe_not_found".to_string())
}

fn matches_desktop(p: &process::ProcessInfo) -> bool {
    let Some(exe) = p.exe.as_ref() else {
        return false;
    };
    if cfg!(target_os = "windows") {
        if exe.to_string_lossy().to_ascii_lowercase().replace('/', "\\").contains(r"\resources\") { return false; }
        if !exe.file_name().is_some_and(|n|n.to_string_lossy().eq_ignore_ascii_case("claude.exe")) { return false; }
        if resolve_exe_path().ok().is_some_and(|p|crate::local_client::same_path(&p, exe)) { return true; }
        let lower = exe.to_string_lossy().replace('/', "\\").to_ascii_lowercase();
        if lower.contains(r"\anthropicclaude\") {
            return true;
        }
        let configured = current().exe_path.trim().to_string();
        if !configured.is_empty() {
            let cfg_path = PathBuf::from(&configured);
            if cfg_path.exists() {
                if exe == cfg_path.as_path() || path_starts_with_ci(exe, &cfg_path) {
                    return true;
                }
                if let Some(parent) = cfg_path.parent() {
                    if path_starts_with_ci(exe, parent) {
                        return true;
                    }
                }
            }
        }
        false
    } else if cfg!(target_os = "macos") {
        exe.to_string_lossy()
            .to_ascii_lowercase()
            .contains("/claude.app/") && exe.to_string_lossy().to_ascii_lowercase().contains("/contents/macos/")
    } else {
        false
    }
}

fn desktop_pids() -> Vec<u32> {
    #[cfg(target_os = "linux")]
    return resolve_exe_path().map(|exe| crate::local_client::linux::desktop_pids(
        &exe, &["claude", "Claude", "claude-desktop"])).unwrap_or_default();
    #[cfg(not(target_os = "linux"))]
    process::list_processes()
        .into_iter()
        .filter(matches_desktop)
        .map(|p| p.pid)
        .collect()
}

pub(crate) fn is_desktop_running() -> bool {
    !desktop_pids().is_empty()
}

/// 关闭 Claude Desktop：先优雅退出，约 8 秒超时后强制结束，再等约 3 秒确认。
pub(crate) fn close_desktop() -> bool {
    let roots=desktop_pids();
    crate::local_client::close_family(&roots,|| {
        if cfg!(any(windows, target_os = "linux")) { kill_pids(&roots,false); }
        else if cfg!(target_os="macos") {
            let _=Command::new("osascript").args(["-e",&format!("tell application id \"{CLAUDE_BUNDLE_ID}\" to quit")]).output();
        }
    })
}

pub(crate) fn launch_desktop() -> bool {
    launch_desktop_unchecked() && wait_exit(||!is_desktop_running(),Duration::from_secs(15))
}
fn launch_desktop_unchecked() -> bool {
    let Ok(exe) = resolve_exe_path() else {
        return false;
    };
    #[cfg(target_os = "linux")]
    return crate::claude_desktop::launch_selected(&exe);
    #[cfg(not(target_os = "linux"))]
    if cfg!(target_os = "windows") {
        for package in store_packages() {
            if package["InstallLocation"].as_str().is_some_and(|p|path_starts_with_ci(&exe, Path::new(p))) {
                if let (Some(family), Some(id)) = (package["PackageFamilyName"].as_str(), package["AppId"].as_str()) {
                    return Command::new("explorer.exe").arg(format!("shell:AppsFolder\\{family}!{id}")).spawn().is_ok();
                }
            }
        }
        launch_detached_windows(&exe)
    } else if cfg!(target_os = "macos") {
        Command::new("open").arg(&exe).spawn().is_ok()
    } else {
        false
    }
}

// ---------------------------------------------------------------------------
// 命令
// ---------------------------------------------------------------------------

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaudeClientView {
    pub exe_path: String,
    pub cli_exe_path: String,
    pub desktop_data_path: String,
    pub path: String,
}

fn view(cfg: &ClaudeClientConfig) -> ClaudeClientView {
    ClaudeClientView {
        exe_path: cfg.exe_path.clone(),
        cli_exe_path: cfg.cli_exe_path.clone(),
        desktop_data_path: cfg.desktop_data_path.clone(),
        path: settings::path_display(),
    }
}

#[tauri::command]
pub fn claude_client_get() -> Result<ClaudeClientView, String> {
    let _operation = crate::operations::begin()?;
    settings::ensure_loaded()?;
    Ok(view(&current()))
}

#[tauri::command]
pub fn claude_client_set(exe_path: String, cli_exe_path: Option<String>, desktop_data_path: Option<String>) -> Result<ClaudeClientView, String> {
    let _operation = crate::operations::begin()?;
    let exe_path = exe_path.trim().to_string();
    let _lease = crate::linked_clients::lease("claude")?;
    crate::claude_desktop::ensure_idle()?;
    let mut cfg = current(); cfg.exe_path = exe_path;
    if let Some(path) = cli_exe_path {
        crate::local_client::validate_optional_path(&path, false)?;
        cfg.cli_exe_path = path.trim().into();
    }
    if !cfg.exe_path.is_empty() && !crate::local_client::desktop_for_cli(Path::new(&cfg.exe_path), "claude", &cfg.cli_exe_path) {
        return Err("claude_exe_invalid".into());
    }
    if let Some(path) = desktop_data_path {
        crate::local_client::validate_optional_path(&path, true)?;
        cfg.desktop_data_path = path.trim().into();
    }
    settings::mutate(|s| {
        s.claude_client = cfg.clone();
        Ok(())
    })?;
    Ok(view(&cfg))
}

/// 探测常见安装位置，不写配置。
#[tauri::command]
pub fn claude_client_detect() -> Value {
    #[cfg(windows)]
    {
        let cfg = current();
        crate::client_scan::windows::detect_pair(
            crate::client_scan::Client::Claude, &cfg.exe_path, &cfg.cli_exe_path, detect_candidates,
        )
    }
    #[cfg(not(windows))]
    {
        let desktop = resolve_exe_path().ok();
        let cli = crate::local_client::independent_cli("claude", "", desktop.as_deref());
        json!({
            "exePath": desktop.map(|p| p.to_string_lossy().into_owned()),
            "cliExePath": cli.map(|p| p.to_string_lossy().into_owned())
        })
    }
}

#[tauri::command]
pub async fn claude_client_status() -> Result<Value, String> {
    let _operation=crate::operations::begin()?;
    tauri::async_runtime::spawn_blocking(||Ok(linked_status())).await.map_err(|_|"client_status_failed")?
}

#[tauri::command]
pub async fn claude_client_close() -> Result<CloseResult, String> {
    let _operation = crate::operations::begin()?;
    let closed = tauri::async_runtime::spawn_blocking(close_desktop)
        .await
        .map_err(|e| e.to_string())?;
    Ok(CloseResult { closed })
}

#[tauri::command]
pub fn claude_client_launch() -> Result<LaunchResult, String> {
    let _operation = crate::operations::begin()?;
    Ok(LaunchResult {
        launched: launch_desktop(),
    })
}

/// 切换本机 Claude Code 登录：用账户 refresh_token 换取全新凭据组后写入本机
/// （macOS Keychain / 其它平台 .credentials.json）。Desktop 使用独立登录快照，
/// CLI 写入不要求 Desktop 关闭；选中 Desktop 时由统一切换入口管理其生命周期。
pub(crate) async fn switch_credentials(app: AppHandle, id: String) -> Result<SwitchResult, String> {
    let _operation = crate::operations::begin()?;
    if !cfg!(any(windows, target_os = "macos", target_os = "linux")) {
        return Err("unsupported_platform".into());
    }

    // 与 Claude 账户刷新共用队列：切换同样会消费并轮换 refresh_token。


    let acc = accounts::account_snapshot(&id)?;
    if acc.kind != "claude" {
        return Err("not_claude_account".into());
    }

    let alive = acc
        .status
        .as_ref()
        .and_then(|s| s.get("alive"))
        .and_then(|x| x.as_bool());
    if alive != Some(true) {
        return Err("account_not_verified".into());
    }

    let rt = match acc.refresh_token.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(rt) => rt.to_string(),
        None => return Err("claude_no_refresh_token".into()),
    };

    let name = accounts::short_display_name(&acc);
    let subscription = acc
        .status
        .as_ref()
        .and_then(|s| s.get("plan"))
        .and_then(|x| x.as_str())
        .map(str::to_string);

    let (token, new_rt, expires_at_ms) = match claude_oauth::request_claude_refresh(&rt).await? {
        claude_oauth::ClaudeRefreshOutcome::Denied { body } => {
            audit::log(
                "claude_renew_failed",
                format!("Claude 续期被拒绝：{name}（{body}）"),
                Some(json!({ "id": id })),
            );
            return Err("claude_refresh_denied".into());
        }
        claude_oauth::ClaudeRefreshOutcome::Success {
            access_token,
            refresh_token,
            expires_at_ms,
            ..
        } => (access_token, refresh_token, expires_at_ms),
    };

    // 轮换后旧 refresh_token 已作废，无论后续成败先把新凭据写回账户。
    let refresh_token = new_rt.unwrap_or(rt);
    accounts::persist_tokens(&app, &id, &token, &Some(refresh_token.clone()))?;

    write_local_credentials(&token, &refresh_token, expires_at_ms, subscription.as_deref())?;

    audit::log(
        "claude_switch_local",
        format!("切换本机 Claude Code 登录：{name}"),
        Some(json!({ "id": id })),
    );

    Ok(SwitchResult {
        switched: true,
        message: "accounts.localLoginWritten".into(),
        exchanged: None,
    })
}

/// 退出本机 Claude Code 登录：从 macOS Keychain 与 .credentials.json 里去掉账号登录段
/// （其它条目保留；全空则删掉整份凭据），文件改动前备份为 .credentials.json.bak。
/// 与切换一样要求 Claude Desktop 已关闭（关闭由 claude_client_close 单独负责）。
/// 只动本机凭据，托管的账户不受影响。
#[tauri::command]
pub async fn claude_logout_local() -> Result<LogoutResult, String> {
    let _operation = crate::operations::begin()?;
    if !cfg!(any(windows, target_os = "macos", target_os = "linux")) {
        return Err("unsupported_platform".into());
    }
    // 与刷新 / 切换共用同一队列，避免与正在进行的切号写入交错
    let _queued = accounts::refresh_queue("claude")?.lock().await;
    let _lease = crate::linked_clients::lease("claude")?;
    crate::claude_desktop::ensure_idle()?;
    if is_desktop_running() {
        return Err("claude_running".into());
    }

    let mut was_logged_in = false;
    if cfg!(target_os = "macos") {
        if let Some(text) = keychain_read() {
            let (had_login, rest) = strip_claude_login(&text);
            if had_login {
                was_logged_in = true;
                let ok = match rest {
                    Some(rest) => keychain_write(&rest),
                    None => keychain_delete(),
                };
                if !ok {
                    return Err("claude_creds_write_failed: keychain_failed".into());
                }
            }
        }
    }
    if let Some(path) = credentials_path() {
        if path.exists() {
            let text = std::fs::read_to_string(&path)
                .map_err(|e| format!("claude_creds_read_failed: {e}"))?;
            let (had_login, rest) = strip_claude_login(&text);
            if had_login {
                was_logged_in = true;
                let backup = path.with_extension("json.bak");
                std::fs::copy(&path, &backup)
                    .map_err(|e| format!("claude_creds_write_failed: backup_failed: {e}"))?;
                match rest {
                    Some(rest) => write_credentials_file(&path, &rest)?,
                    None => std::fs::remove_file(&path)
                        .map_err(|e| format!("claude_creds_write_failed: {e}"))?,
                }
            }
        }
    }

    if !was_logged_in {
        return Ok(LogoutResult {
            was_logged_in: false,
            message: "native.claudeCodeIsAlreadySignedOutLocally".into(),
        });
    }
    audit::log(
        "claude_logout_local",
        "退出本机 Claude Code 登录：已清除本机凭据中的账号登录".to_string(),
        None,
    );
    Ok(LogoutResult {
        was_logged_in: true,
        message: "native.signedOutOfClaudeCodeLocallySign".into(),
    })
}

#[cfg(test)]
#[path = "tests/claude_local.rs"]
mod tests;

#[tauri::command]
pub async fn claude_switch_local(app: AppHandle, id: String, close_desktop: Option<bool>) -> Result<Value, String> {
    crate::linked_clients::local_clients_switch(app, "claude".into(), id, close_desktop.unwrap_or(false), None, None).await
}

pub(crate) fn desktop_data_path() -> String { current().desktop_data_path }

pub(crate) fn linked_status() -> Value {
    let cfg = current();
    let desktop = resolve_exe_path().ok();
    let cli = crate::local_client::independent_cli("claude", &cfg.cli_exe_path, desktop.as_deref());
    let mut status = crate::local_client::linked_status(cli, desktop, is_desktop_running());
    if !cfg.exe_path.is_empty() && status["desktop"]["installed"] != true { status["desktop"]["error"] = json!("claude_exe_invalid"); }
    if !cfg.cli_exe_path.is_empty() && status["cli"]["installed"] != true { status["cli"]["error"] = json!("client_path_invalid"); }
    status
}

pub(crate) fn store_packages() -> Vec<Value> {
    if !cfg!(windows) { return Vec::new(); }
    static PACKAGES: std::sync::OnceLock<Vec<Value>> = std::sync::OnceLock::new();
    PACKAGES.get_or_init(|| {
        let script = r#"$items = @(Get-AppxPackage | Where-Object { $_.Name -match '^(Claude|AnthropicClaude|Anthropic\.Claude)$' } | ForEach-Object { $package = $_; $manifest = Get-AppxPackageManifest -Package $package; [pscustomobject]@{ InstallLocation=$package.InstallLocation; PackageFamilyName=$package.PackageFamilyName; AppId=@($manifest.Package.Applications.Application)[0].Id } }); ConvertTo-Json -InputObject $items -Compress"#;
        crate::local_client::run_hidden(Command::new("powershell.exe").args(["-NoProfile","-NonInteractive","-Command",script]))
            .ok().filter(|o|o.status.success()).and_then(|o|serde_json::from_slice(&o.stdout).ok()).unwrap_or_default()
    }).clone()
}
