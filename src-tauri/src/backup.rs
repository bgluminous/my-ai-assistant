//! 全量数据备份：settings.json 全部内容（设置 + 账号）+ 前端界面偏好 + 已删除 Cursor 账户
//! 保留的用量事件库及 OpenCode 全部工作区归档，单 JSON 文件。
//! 在用 Cursor 账户的事件库不随备份携带（导入后可自行重新同步）。
//!
//! 导出：可选密码加密——PBKDF2-SHA256（随机盐）派生 256 位密钥，AES-256-GCM
//! 加密 data 段整体；明文导出时 data 段直接内联。
//! 导入：合并语义——账号按身份去重后合并（同身份跳过），其余设置整体以备份为准；
//! 已删除账户的用量数据按身份合并（本机同身份仍在用则跳过，已有保留记录则取较新的一份）；
//! 写盘后广播 accounts-changed，各窗口热更新，无需重启。
//! 流程拆两步：inspect 弹文件框并解析文件头（是否加密），apply 才真正解密合并，
//! 前端据此在两步之间向用户要密码。

use base64::Engine;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tauri::{AppHandle, Emitter};

use aes_gcm::aead::Aead;
use aes_gcm::{Aes256Gcm, Key, KeyInit, Nonce};
use pbkdf2::pbkdf2_hmac;
use sha2::Sha256;

use crate::accounts::{self, Account};
use crate::audit;
use crate::settings::{self, Settings};
use crate::usage_archive;

const FORMAT: &str = "my-ai-assistant-backup";
const VERSION: u32 = 1;
/// PBKDF2-HMAC-SHA256 迭代次数（本地文件加密，量级对齐 OWASP 建议）。
const KDF_ITERATIONS: u32 = 600_000;
const KDF_ALGO: &str = "pbkdf2-sha256";
const CIPHER_ALGO: &str = "aes-256-gcm";

// ---------------------------------------------------------------------------
// 文件结构
// ---------------------------------------------------------------------------

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct KdfParams {
    algo: String,
    iterations: u32,
    /// base64 随机盐（16 字节）。
    salt: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CipherParams {
    algo: String,
    /// base64 随机 nonce（12 字节）。
    nonce: String,
    /// base64 密文（data 段 JSON 的 AES-256-GCM 加密结果，含认证标签）。
    data: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BackupFile {
    format: String,
    version: u32,
    /// unix 秒。
    exported_at: i64,
    encrypted: bool,
    /// 明文导出时的数据段：{ settings, uiPrefs }。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    data: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    kdf: Option<KdfParams>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cipher: Option<CipherParams>,
}

// ---------------------------------------------------------------------------
// 加解密
// ---------------------------------------------------------------------------

fn b64() -> base64::engine::GeneralPurpose {
    base64::engine::general_purpose::STANDARD
}

fn random_bytes<const N: usize>() -> Result<[u8; N], String> {
    let mut buf = [0u8; N];
    getrandom::getrandom(&mut buf).map_err(|_| "random_failed".to_string())?;
    Ok(buf)
}

fn derive_key(password: &str, salt: &[u8], iterations: u32) -> [u8; 32] {
    let mut key = [0u8; 32];
    pbkdf2_hmac::<Sha256>(password.as_bytes(), salt, iterations, &mut key);
    key
}

/// 组装备份文件体；带密码时加密 data 段（密钥派生较慢，调用方放阻塞线程执行）。
fn build_backup_file(data: Value, password: Option<String>) -> Result<BackupFile, String> {
    let exported_at = Utc::now().timestamp();
    let Some(password) = password else {
        return Ok(BackupFile {
            format: FORMAT.into(),
            version: VERSION,
            exported_at,
            encrypted: false,
            data: Some(data),
            kdf: None,
            cipher: None,
        });
    };
    let salt: [u8; 16] = random_bytes()?;
    let nonce: [u8; 12] = random_bytes()?;
    let key = derive_key(&password, &salt, KDF_ITERATIONS);
    let plaintext = serde_json::to_vec(&data).map_err(|e| e.to_string())?;
    let cipher = Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(&key));
    let ciphertext = cipher
        .encrypt(Nonce::from_slice(&nonce), plaintext.as_slice())
        .map_err(|_| "encrypt_failed".to_string())?;
    Ok(BackupFile {
        format: FORMAT.into(),
        version: VERSION,
        exported_at,
        encrypted: true,
        data: None,
        kdf: Some(KdfParams {
            algo: KDF_ALGO.into(),
            iterations: KDF_ITERATIONS,
            salt: b64().encode(salt),
        }),
        cipher: Some(CipherParams {
            algo: CIPHER_ALGO.into(),
            nonce: b64().encode(nonce),
            data: b64().encode(&ciphertext),
        }),
    })
}

/// 解密 data 段。密码错误（GCM 认证失败）报 wrong_password，参数缺失/损坏报 invalid_format。
fn decrypt_backup(kdf: &KdfParams, cipher: &CipherParams, password: &str) -> Result<Value, String> {
    if kdf.algo != KDF_ALGO || cipher.algo != CIPHER_ALGO || kdf.iterations == 0 {
        return Err("invalid_format".into());
    }
    let salt = b64().decode(&kdf.salt).map_err(|_| "invalid_format".to_string())?;
    let nonce = b64().decode(&cipher.nonce).map_err(|_| "invalid_format".to_string())?;
    let ciphertext = b64().decode(&cipher.data).map_err(|_| "invalid_format".to_string())?;
    if nonce.len() != 12 || salt.is_empty() {
        return Err("invalid_format".into());
    }
    let key = derive_key(password, &salt, kdf.iterations);
    let aead = Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(&key));
    let plaintext = aead
        .decrypt(Nonce::from_slice(&nonce), ciphertext.as_slice())
        .map_err(|_| "wrong_password".to_string())?;
    serde_json::from_slice(&plaintext).map_err(|_| "invalid_format".to_string())
}

/// 解析并校验备份文件外层结构（容忍 BOM）。
fn parse_backup(text: &str) -> Result<BackupFile, String> {
    let parsed: BackupFile = serde_json::from_str(text.trim_start_matches('\u{feff}'))
        .map_err(|_| "invalid_format".to_string())?;
    if parsed.format != FORMAT || parsed.version != VERSION {
        return Err("invalid_format".into());
    }
    if parsed.encrypted && (parsed.kdf.is_none() || parsed.cipher.is_none()) {
        return Err("invalid_format".into());
    }
    if !parsed.encrypted && parsed.data.is_none() {
        return Err("invalid_format".into());
    }
    Ok(parsed)
}

fn normalize_password(password: Option<String>) -> Option<String> {
    password
        .map(|p| p.trim().to_string())
        .filter(|p| !p.is_empty())
}

// ---------------------------------------------------------------------------
// 导出
// ---------------------------------------------------------------------------

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupExportResult {
    pub cancelled: bool,
    pub path: String,
    pub encrypted: bool,
}

/// 导出全部数据（设置 + 账号 + 界面偏好）为单个 JSON 文件；密码非空则加密。
/// ui_prefs 由前端收集（主题、数字单位等存于 localStorage，后端读不到）。
#[tauri::command]
pub async fn backup_export(
    app: AppHandle,
    password: Option<String>,
    ui_prefs: Value,
) -> Result<BackupExportResult, String> {
    let _operation = crate::operations::begin()?;
    settings::ensure_loaded()?;
    let password = normalize_password(password);
    let encrypted = password.is_some();
    // 与落盘形态一致：ChatGPT 账户只带加密副本，不带明文 token
    let settings_value = settings::read(|s| {
        let mut portable = settings::persisted_form(s);
        portable.codex_usage_sync = portable.codex_usage_sync.portable();
        serde_json::to_value(portable).map_err(|e| e.to_string())
    })??;
    let account_count = settings_value
        .get("accounts")
        .and_then(Value::as_array)
        .map(Vec::len)
        .unwrap_or(0);
    let usage_archives = usage_archive::export_deleted()?;
    let opencode_usage = crate::opencode_store::export_archives()?;
    let usage_count = usage_archives.len();
    let data = json!({
        "settings": settings_value,
        "uiPrefs": ui_prefs,
        "usageArchives": usage_archives,
        "opencodeUsage": opencode_usage,
    });

    let file_name = format!(
        "my-ai-assistant-backup-{}.json",
        chrono::Local::now().format("%Y%m%d")
    );
    let app_for_dialog = app.clone();
    let picked = tokio::task::spawn_blocking(move || {
        accounts::pick_json_path(&app_for_dialog, "dialog.exportBackup", Some(&file_name), true)
    })
    .await
    .map_err(|e| e.to_string())?;
    let Some(path) = picked else {
        return Ok(BackupExportResult {
            cancelled: true,
            path: String::new(),
            encrypted,
        });
    };
    let path = accounts::ensure_json_ext(path);

    let file = tokio::task::spawn_blocking(move || build_backup_file(data, password))
        .await
        .map_err(|e| e.to_string())??;
    let text = serde_json::to_string_pretty(&file).map_err(|e| e.to_string())?;
    std::fs::write(&path, text).map_err(|e| e.to_string())?;

    let shown = path.to_string_lossy().to_string();
    let usage_text = if usage_count > 0 {
        format!("、{usage_count} 个已删除账户的统计数据")
    } else {
        String::new()
    };
    audit::log(
        "backup_export",
        format!(
            "导出全量备份（{account_count} 个账号{usage_text}，{}）：{shown}",
            if encrypted { "已加密" } else { "明文" }
        ),
        Some(json!({
            "path": shown,
            "accounts": account_count,
            "usageArchives": usage_count,
            "encrypted": encrypted,
        })),
    );
    Ok(BackupExportResult {
        cancelled: false,
        path: shown,
        encrypted,
    })
}

// ---------------------------------------------------------------------------
// 导入（inspect 选文件 → apply 解密合并）
// ---------------------------------------------------------------------------

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupInspectResult {
    pub cancelled: bool,
    pub path: String,
    pub encrypted: bool,
}

/// 弹文件框选择备份并校验文件头，返回是否加密；不改动任何数据。
#[tauri::command]
pub async fn backup_import_inspect(app: AppHandle) -> Result<BackupInspectResult, String> {
    let _operation = crate::operations::begin()?;
    settings::ensure_loaded()?;
    let app_for_dialog = app.clone();
    let picked = tokio::task::spawn_blocking(move || {
        accounts::pick_json_path(&app_for_dialog, "dialog.importBackup", None, false)
    })
    .await
    .map_err(|e| e.to_string())?;
    let Some(path) = picked else {
        return Ok(BackupInspectResult {
            cancelled: true,
            path: String::new(),
            encrypted: false,
        });
    };
    let text = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
    let parsed = parse_backup(&text)?;
    Ok(BackupInspectResult {
        cancelled: false,
        path: path.to_string_lossy().to_string(),
        encrypted: parsed.encrypted,
    })
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupApplyResult {
    /// 新增账号数。
    pub imported: usize,
    /// 新增账号 id（前端据此后台刷新验证）。
    pub imported_ids: Vec<String>,
    /// 同身份已存在而跳过的账号数。
    pub skipped_exists: usize,
    /// 凭据无法解析而跳过的账号数。
    pub skipped_invalid: usize,
    /// 恢复的已删除账户统计数据条数。
    pub usage_restored: usize,
    /// 恢复的 OpenCode 请求明细条数。
    pub opencode_events_restored: usize,
    /// 设置与 Cursor 归档已经处理，但 OpenCode 归档恢复失败；原有归档未改变，可重试。
    pub opencode_usage_error: Option<String>,
    /// 备份携带的界面偏好（主题、数字单位），由前端应用到 localStorage。
    pub ui_prefs: Value,
}

struct SettingsImport {
    imported_ids: Vec<String>,
    added: Vec<(String, String, String, String)>,
    skipped_exists: usize,
    skipped_invalid: usize,
    live_identities: Vec<String>,
}

fn merge_settings(s: &mut Settings, incoming: Settings, has_sync_config: bool) -> SettingsImport {
    let backup_order = match &incoming.account_order {
        Some(order) => crate::account_order::complete(order, &incoming.accounts),
        None => crate::account_order::legacy(&[], &incoming.accounts),
    };
    let local_order = s.account_order.clone().unwrap_or_else(|| crate::account_order::legacy(&[], &s.accounts));
    let mut restored_ids = std::collections::HashMap::new();
    let mut imported_ids = Vec::new();
    let mut added = Vec::new();
    let mut skipped_exists = 0;
    let mut skipped_invalid = 0;
    // 账号合并：同身份（离线解析，解析不出回退 token 全等）跳过；
    // 逐个推入 s.accounts，天然覆盖备份文件内部的重复项。
    for acc in incoming.accounts {
        let Ok(kind) = accounts::sanitize_kind(&acc.kind) else {
            skipped_invalid += 1;
            continue;
        };
        let Ok(token) = accounts::sanitize_token(&kind, &acc.token) else {
            skipped_invalid += 1;
            continue;
        };
        if kind == "opencode" && acc.opencode_auth.as_deref().is_some_and(|blob| crate::opencode::decode(blob,&token).is_none()) {
            skipped_invalid += 1;
            continue;
        }
        if let Some(existing) = accounts::duplicate_account(&s.accounts, &kind, &token, None) {
            restored_ids.insert(acc.id, existing.id.clone());
            skipped_exists += 1;
            continue;
        }
        // 重新生成 id，避免与本机现有账号冲突；状态摘要与刷新时间随备份保留。
        // ChatGPT 的加密副本已在 sanitize_loaded 里解出 token，这里连副本一起带过来
        let refresh_token = if kind == "cursor" || kind == "opencode" { None } else { acc.refresh_token };
        let codex_auth = if kind == "codex" { acc.codex_auth } else { None };
        let opencode_auth = if kind == "opencode" { acc.opencode_auth } else { None };
        let entry = Account {
            id: accounts::new_id(),
            ignore_api_models: kind == "cursor" && acc.ignore_api_models,
            kind,
            note: acc.note,
            note_auto: acc.note_auto,
            token,
            refresh_token,
            codex_auth,
            opencode_auth,
            refresh_interval_minutes: acc.refresh_interval_minutes,
            auto_refresh_token: acc.auto_refresh_token,
            last_refresh_at: acc.last_refresh_at,
            status: acc.status,
        };
        imported_ids.push(entry.id.clone());
        restored_ids.insert(acc.id, entry.id.clone());
        added.push((
            entry.id.clone(),
            entry.kind.clone(),
            entry.token.clone(),
            accounts::display_name(&entry.kind, &entry.note, &entry.token),
        ));
        s.accounts.push(entry);
    }
    let order: Vec<_> = backup_order.iter().filter_map(|id| restored_ids.get(id).cloned())
        .chain(local_order).collect();
    s.set_account_order(Some(crate::account_order::complete(&order, &s.accounts)));
    // 其余设置整体以备份为准（已在 sanitize_loaded 归一化）
    s.interval_minutes = incoming.interval_minutes;
    s.proxy = incoming.proxy;
    s.pricing = incoming.pricing;
    s.pricing_remote = incoming.pricing_remote;
    s.app_update = incoming.app_update;
    if let Some(language) = incoming.ui_language {
        s.ui_language = Some(language);
    }
    s.cursor_client = incoming.cursor_client;
    s.codex_client = incoming.codex_client;
    s.claude_client = incoming.claude_client;
    s.opencode_client = incoming.opencode_client;
    s.autostart_silent = incoming.autostart_silent;
    // 旧备份没有该字段时反序列化为默认值，直接覆盖即可
    s.codex_local_sync_minutes = incoming.codex_local_sync_minutes;
    if has_sync_config {
        s.codex_usage_sync = incoming.codex_usage_sync.restore_local_fields(&s.codex_usage_sync);
    }
    let live_identities = s.accounts.iter().filter(|a| a.kind == "cursor")
        .filter_map(|a| accounts::account_identity(&a.kind, &a.token)).collect();
    SettingsImport { imported_ids, added, skipped_exists, skipped_invalid, live_identities }
}

/// 解析（必要时解密）备份并合并到本机：账号去重合并，其余设置整体覆盖。
/// 成功后广播 accounts-changed，各窗口热更新。
#[tauri::command]
pub async fn backup_import_apply(
    app: AppHandle,
    path: String,
    password: Option<String>,
) -> Result<BackupApplyResult, String> {
    let _operation = crate::operations::begin()?;
    settings::ensure_loaded()?;
    let text = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
    let parsed = parse_backup(&text)?;
    let data: Value = if parsed.encrypted {
        let password =
            normalize_password(password).ok_or_else(|| "password_required".to_string())?;
        let (kdf, cipher) = match (parsed.kdf, parsed.cipher) {
            (Some(k), Some(c)) => (k, c),
            _ => return Err("invalid_format".into()),
        };
        // 密钥派生 + 解密较慢，放阻塞线程
        tokio::task::spawn_blocking(move || decrypt_backup(&kdf, &cipher, &password))
            .await
            .map_err(|e| e.to_string())??
    } else {
        parsed.data.ok_or_else(|| "invalid_format".to_string())?
    };

    let settings_value = data
        .get("settings")
        .cloned()
        .ok_or_else(|| "invalid_format".to_string())?;
    let has_sync_config = settings_value.get("codexUsageSync").is_some();
    let incoming: Settings =
        serde_json::from_value(settings_value).map_err(|_| "invalid_format".to_string())?;
    let mut incoming = settings::sanitize_loaded(incoming);
    if has_sync_config {
        incoming.codex_usage_sync = crate::codex_sync::validate_saved_config(incoming.codex_usage_sync)?;
    }
    let ui_prefs = data.get("uiPrefs").cloned().unwrap_or(Value::Null);
    if incoming.account_order.is_none() {
        let groups = serde_json::from_value::<Vec<String>>(ui_prefs["accountGroupOrder"].clone()).unwrap_or_default();
        incoming.account_order = Some(crate::account_order::legacy(&groups, &incoming.accounts));
    }
    let usage_archives: Vec<Value> = data
        .get("usageArchives")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    let opencode_usage = data.get("opencodeUsage").cloned().unwrap_or(Value::Null);
    crate::opencode_store::validate_archives(&opencode_usage)?;
    // 在任何账户、设置或归档写入前检查原生授权；持锁到设置保存完成，避免检查后启动授权。
    let import_settings = || settings::mutate(|s| Ok(merge_settings(s, incoming, has_sync_config)));
    let SettingsImport { imported_ids, added, skipped_exists, skipped_invalid, live_identities } =
        crate::opencode_local::with_client_config_update(|| {
        let _claude_lease = crate::linked_clients::lease("claude")?;
        #[cfg(target_os = "linux")]
        let _cursor_lease = crate::linked_clients::lease("cursor")?;
        #[cfg(target_os = "linux")]
        crate::desktop_profiles::Client::Cursor.ensure_idle()?;
        crate::claude_desktop::ensure_idle()?;
            if has_sync_config {
                crate::codex_sync::update_configuration(import_settings)
            } else {
                import_settings()
            }
        })?;
    accounts::broadcast_changed(&app);
    crate::ui_language::publish(&app);
    crate::app_update::settings_changed(&app);
    if has_sync_config { crate::codex_sync::configuration_changed(&app); }
    // 先恢复备份里的已删除统计数据（同身份在用账户已跳过），再让新增账户接管本机同身份的保留记录
    let usage_restored = usage_archive::import_deleted(&usage_archives, &live_identities).await;
    let (opencode_events_restored, opencode_usage_error) = match crate::opencode_store::import_archives(&opencode_usage).await {
        Ok(count) => {
            let _ = app.emit("opencode-usage-changed", serde_json::json!({}));
            (count, None)
        }
        Err(error) => (0, Some(error)),
    };
    let adopted = accounts::adopt_deleted_usage(&app, &added).await;
    if usage_restored > 0 && !adopted {
        accounts::notify_usage_archive_changed(&app);
    }

    let usage_text = if usage_restored > 0 {
        format!("，恢复 {usage_restored} 个已删除账户的统计数据")
    } else {
        String::new()
    };
    audit::log_at(
        if opencode_usage_error.is_some() { audit::Level::Warn } else { audit::Level::Info },
        "backup_import",
        format!(
            "导入全量备份：新增 {} 个账号（{} 个已存在、{} 个无效已跳过）{usage_text}，其余设置已覆盖{}",
            imported_ids.len(),
            skipped_exists,
            skipped_invalid,
            if opencode_usage_error.is_some() { "；OpenCode 归档未恢复，原归档保留，可重试导入" } else { "" }
        ),
        Some(json!({
            "path": path,
            "imported": imported_ids.len(),
            "skippedExists": skipped_exists,
            "skippedInvalid": skipped_invalid,
            "usageRestored": usage_restored,
            "opencodeEventsRestored": opencode_events_restored,
            "opencodeUsageError": opencode_usage_error,
        })),
    );
    Ok(BackupApplyResult {
        imported: imported_ids.len(),
        imported_ids,
        skipped_exists,
        skipped_invalid,
        usage_restored,
        opencode_events_restored,
        opencode_usage_error,
        ui_prefs,
    })
}

#[cfg(test)]
#[path = "tests/backup.rs"]
mod tests;
