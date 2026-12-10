#[path = "codex_tier.rs"]
pub(crate) mod tier;
#[path = "codex_performance.rs"]
pub(crate) mod performance;

use chrono::{DateTime, TimeZone, Utc};
use serde::Serialize;
use serde_json::Value;
#[cfg(test)]
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::OnceLock;
use walkdir::WalkDir;

use crate::http;
use crate::paths;
use crate::pricing::{DailyUsage, HourlyUsage, TokenRow, UsageAggregate};
#[cfg(test)]
use crate::session_scan::TimeRange;
use crate::session_scan::{self, FileCache};

const WHAM_USAGE: &str = "https://chatgpt.com/backend-api/wham/usage";
/// 订阅起止时间（access_token JWT 经常没有 chatgpt_subscription_active_*，以此接口为准）。
const SUBSCRIPTIONS: &str = "https://chatgpt.com/backend-api/subscriptions";
/// 额度重置次数明细（逐条的状态与过期时间）；wham/usage 只给可用总数。
const RESET_CREDITS: &str = "https://chatgpt.com/backend-api/wham/rate-limit-reset-credits";

// ---------------------------------------------------------------------------
// 额度窗口（来自官方 wham/usage）
// ---------------------------------------------------------------------------

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageWindow {
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label_name: Option<String>,
    pub used_percent: Option<f64>,
    pub limit_window_seconds: Option<i64>,
    pub reset_at: Option<i64>,
    pub resets_in_seconds: Option<i64>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResetCreditDetail {
    pub status: Option<String>,
    pub granted_at: Option<String>,
    pub expires_at: Option<String>,
    pub used_at: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexUsage {
    pub alive: bool,
    pub email: Option<String>,
    pub plan: Option<String>,
    /// 仅供账户刷新判断是否可用缓存替代 JWT，不写入账户状态。
    #[serde(skip)]
    pub plan_from_api: bool,
    /// 套餐订阅生效时间（RFC3339）。优先 subscriptions.active_start，否则 JWT。
    pub plan_active_start: Option<String>,
    /// 套餐订阅到期时间（RFC3339）。优先 subscriptions.active_until，否则 JWT。
    pub plan_active_until: Option<String>,
    /// 订阅是否到期自动续期（来自 subscriptions.will_renew，可能缺失）。
    pub plan_will_renew: Option<bool>,
    pub account_id: Option<String>,
    pub exp: Option<i64>,
    pub windows: Vec<UsageWindow>,
    pub credits: Option<Value>,
    /// 剩余可用的额度重置次数（wham/usage 的 rate_limit_reset_credits.available_count；
    /// 消耗一次可立即重置 5 小时与每周窗口）。套餐不提供或字段缺失为 None。
    pub reset_credits_available: Option<i64>,
    /// 可用重置次数中最早一次的过期时间（RFC3339，来自明细接口）；次数为 0 或明细拉取失败为 None。
    pub reset_credits_expires_at: Option<String>,
    /// 接口返回的全部重置次数记录（含已使用 / 已过期）；None 表示未获取，空数组表示没有记录。
    pub reset_credits_details: Option<Vec<ResetCreditDetail>>,
    pub status: u16,
    pub raw: Value,
}

fn window_label(seconds: Option<i64>) -> &'static str {
    match seconds {
        Some(18000) => "quota.fiveHours",
        Some(604800) => "quota.weekly",
        Some(2_592_000) => "quota.monthly",
        Some(s) if s % 3600 == 0 => "quota.hoursWindow",
        Some(_) => "quota.secondsWindow",
        None => "quota.window",
    }
}

fn gi(v: &Value, keys: &[&str]) -> Option<i64> {
    for k in keys {
        if let Some(x) = v.get(k).and_then(|x| x.as_i64()) {
            return Some(x);
        }
        if let Some(x) = v.get(k).and_then(|x| x.as_f64()) {
            return Some(x as i64);
        }
    }
    None
}

fn gf(v: &Value, keys: &[&str]) -> Option<f64> {
    for k in keys {
        if let Some(x) = v.get(k).and_then(|x| x.as_f64()) {
            return Some(x);
        }
    }
    None
}

fn window_from_obj(v: &Value) -> UsageWindow {
    let seconds = gi(
        v,
        &["limit_window_seconds", "limitWindowSeconds", "window_size_seconds"],
    );
    UsageWindow {
        label: window_label(seconds).into(),
        label_name: v.get("name").and_then(Value::as_str).filter(|name| !name.is_empty()).map(String::from),
        used_percent: gf(v, &["used_percent", "usedPercent"]),
        limit_window_seconds: seconds,
        reset_at: gi(v, &["reset_at", "resetAt"]),
        resets_in_seconds: gi(v, &["reset_after_seconds", "resets_in_seconds", "resetsInSeconds"]),
    }
}

/// 首选官方结构：顶层 rate_limit 的 primary_window / secondary_window。
/// additional_rate_limits 等嵌套结构里会出现重复窗口，因此不做全量递归收集。
fn windows_from_rate_limit(raw: &Value) -> Vec<UsageWindow> {
    let mut out = Vec::new();
    if let Some(rl) = raw.get("rate_limit") {
        for key in ["primary_window", "secondary_window"] {
            if let Some(w) = rl.get(key) {
                if w.is_object()
                    && (w.get("used_percent").is_some() || w.get("usedPercent").is_some())
                {
                    out.push(window_from_obj(w));
                }
            }
        }
    }
    out
}

/// 兜底：接口结构变化时递归收集所有含 used_percent 的对象。
fn collect_windows(v: &Value, out: &mut Vec<UsageWindow>) {
    match v {
        Value::Object(map) => {
            if map.contains_key("used_percent") || map.contains_key("usedPercent") {
                out.push(window_from_obj(v));
            }
            for (_, child) in map {
                collect_windows(child, out);
            }
        }
        Value::Array(arr) => {
            for child in arr {
                collect_windows(child, out);
            }
        }
        _ => {}
    }
}

/// unix 秒或毫秒 → RFC3339（UTC）。无法识别则返回 None。
fn unix_to_rfc3339(n: f64) -> Option<String> {
    if !n.is_finite() || n <= 0.0 {
        return None;
    }
    let secs = if n > 10_000_000_000.0 {
        (n / 1000.0) as i64
    } else {
        n as i64
    };
    Utc.timestamp_opt(secs, 0).single().map(|d| d.to_rfc3339())
}

/// 从 JSON 对象取日期字段：RFC3339 字符串、数字 unix 秒/毫秒、数字字符串均可。
fn json_date(v: &Value, keys: &[&str]) -> Option<String> {
    for k in keys {
        let Some(x) = v.get(*k) else { continue };
        if let Some(s) = x.as_str().map(str::trim).filter(|s| !s.is_empty()) {
            if DateTime::parse_from_rfc3339(s).is_ok() {
                return Some(s.to_string());
            }
            if let Ok(n) = s.parse::<f64>() {
                if let Some(iso) = unix_to_rfc3339(n) {
                    return Some(iso);
                }
            }
            return Some(s.to_string());
        }
        let n = x.as_f64().or_else(|| x.as_i64().map(|i| i as f64));
        if let Some(n) = n {
            if let Some(iso) = unix_to_rfc3339(n) {
                return Some(iso);
            }
        }
    }
    None
}

struct SubscriptionInfo {
    plan_type: Option<String>,
    active_start: Option<String>,
    active_until: Option<String>,
    will_renew: Option<bool>,
}

fn api_plan(raw: &Value) -> Option<String> {
    ["plan_type", "planType"].iter().find_map(|key| {
        raw.get(*key).and_then(Value::as_str).map(str::trim)
            .filter(|s| !s.is_empty()).map(str::to_string)
    })
}

/// 在线用量 > 在线订阅 > JWT；保留 pro / prolite / promax 的原始档位。
fn resolve_plan(raw: &Value, subscription: Option<String>, jwt: Option<String>) -> (Option<String>, bool) {
    let online = api_plan(raw).or(subscription);
    let from_api = online.is_some();
    (online.or(jwt), from_api)
}

/// 拉取 ChatGPT 订阅信息。失败不影响主流程（JWT 兜底）。
async fn fetch_subscription(jwt: &str, account_id: &str) -> Option<SubscriptionInfo> {
    let resp = http::client()
        .get(SUBSCRIPTIONS)
        .query(&[("account_id", account_id)])
        .header("Authorization", format!("Bearer {jwt}"))
        .header("Accept", "application/json")
        .header("Origin", "https://chatgpt.com")
        .header("Referer", "https://chatgpt.com/")
        .header("ChatGPT-Account-Id", account_id)
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let raw: Value = resp.json().await.ok()?;
    Some(SubscriptionInfo {
        plan_type: api_plan(&raw),
        active_start: json_date(&raw, &["active_start", "activeStart"]),
        active_until: json_date(&raw, &["active_until", "activeUntil"]),
        will_renew: raw
            .get("will_renew")
            .or_else(|| raw.get("willRenew"))
            .and_then(|x| x.as_bool()),
    })
}

/// 保留全部明细，不按 available 筛选；最早有效期另行计算供紧凑摘要使用。
fn parse_reset_credits(raw: &Value) -> Option<Vec<ResetCreditDetail>> {
    Some(
        raw.get("credits")?.as_array()?.iter()
            .filter(|c| c.is_object())
            .map(|c| ResetCreditDetail {
                status: c.get("status").and_then(Value::as_str).map(|s| s.trim().to_string()),
                granted_at: json_date(c, &[
                    "granted_at", "grantedAt", "earned_at", "earnedAt", "created_at", "createdAt",
                ]),
                expires_at: json_date(c, &["expires_at", "expiresAt"]),
                used_at: json_date(c, &["used_at", "usedAt", "consumed_at", "consumedAt"]),
            })
            .collect(),
    )
}

fn reset_credits_earliest_expiry(details: &[ResetCreditDetail]) -> Option<String> {
    details.iter()
        .filter(|c| {
            c.status.as_deref().is_some_and(|s| s.eq_ignore_ascii_case("available"))
        })
        .filter_map(|c| c.expires_at.as_ref())
        .filter_map(|iso| DateTime::parse_from_rfc3339(iso).ok().map(|dt| (dt, iso)))
        .min_by_key(|(dt, _)| *dt)
        .map(|(_, iso)| iso.clone())
}

/// 拉取额度重置次数的全部明细；接口失败或结构不符返回 None，不影响主流程。
async fn fetch_reset_credits(jwt: &str, account_id: Option<&str>) -> Option<Vec<ResetCreditDetail>> {
    let mut req = http::client()
        .get(RESET_CREDITS)
        .header("Authorization", format!("Bearer {jwt}"))
        .header("Accept", "application/json")
        .header("Origin", "https://chatgpt.com")
        .header("Referer", "https://chatgpt.com/");
    if let Some(acc) = account_id {
        req = req.header("ChatGPT-Account-Id", acc);
    }
    let resp = req.send().await.ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let raw: Value = resp.json().await.ok()?;
    parse_reset_credits(&raw)
}

pub async fn codex_usage(jwt: String) -> Result<CodexUsage, String> {
    let jwt = jwt.trim().to_string();
    if jwt.is_empty() {
        return Err("empty_jwt".into());
    }
    let claims = http::decode_jwt_payload(&jwt);
    let auth = claims.as_ref().and_then(|c| c.get("https://api.openai.com/auth"));
    let profile = claims
        .as_ref()
        .and_then(|c| c.get("https://api.openai.com/profile"));
    let account_id = auth
        .and_then(|a| a.get("chatgpt_account_id"))
        .and_then(|x| x.as_str())
        .map(str::to_string);
    let plan = auth
        .and_then(|a| a.get("chatgpt_plan_type"))
        .and_then(|x| x.as_str())
        .map(str::to_string);
    // JWT 兜底：access_token 经常没有这两个字段，或给的是 unix 数字而非 RFC3339
    let mut plan_active_start = json_date(
        auth.unwrap_or(&Value::Null),
        &[
            "chatgpt_subscription_active_start",
            "chatgptSubscriptionActiveStart",
        ],
    );
    let mut plan_active_until = json_date(
        auth.unwrap_or(&Value::Null),
        &[
            "chatgpt_subscription_active_until",
            "chatgptSubscriptionActiveUntil",
        ],
    );
    let mut plan_will_renew = None;
    let email = profile
        .and_then(|p| p.get("email"))
        .and_then(|x| x.as_str())
        .map(str::to_string);
    let exp = claims.as_ref().and_then(|c| c.get("exp")).and_then(|x| x.as_i64());

    let client = http::client();
    let mut req = client
        .get(WHAM_USAGE)
        .header("Authorization", format!("Bearer {jwt}"))
        .header("Accept", "application/json")
        .header("Origin", "https://chatgpt.com")
        .header("Referer", "https://chatgpt.com/");
    if let Some(acc) = &account_id {
        req = req.header("ChatGPT-Account-Id", acc.clone());
    }
    let resp = req.send().await.map_err(|e| e.to_string())?;
    let status = resp.status();
    let text = resp.text().await.map_err(|e| e.to_string())?;

    if status.as_u16() == 401 || status.as_u16() == 403 {
        return Ok(CodexUsage {
            alive: false,
            email,
            plan,
            plan_from_api: false,
            plan_active_start,
            plan_active_until,
            plan_will_renew,
            account_id,
            exp,
            windows: vec![],
            credits: None,
            reset_credits_available: None,
            reset_credits_expires_at: None,
            reset_credits_details: None,
            status: status.as_u16(),
            raw: Value::Null,
        });
    }

    if !status.is_success() {
        return Err(format!("usage_http_{}", status.as_u16()));
    }

    // 用量接口成功后再拉订阅：access_token JWT 通常不含到期日，以此为准覆盖 JWT 兜底。
    let mut subscription_plan = None;
    if let Some(acc) = &account_id {
        if let Some(sub) = fetch_subscription(&jwt, acc).await {
            subscription_plan = sub.plan_type;
            if sub.active_start.is_some() {
                plan_active_start = sub.active_start;
            }
            if sub.active_until.is_some() {
                plan_active_until = sub.active_until;
            }
            plan_will_renew = sub.will_renew;
        }
    }

    let raw: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    let (plan, plan_from_api) = resolve_plan(&raw, subscription_plan, plan);
    let mut windows = windows_from_rate_limit(&raw);
    if windows.is_empty() {
        // 老结构 / 结构漂移兜底：递归收集后按窗口时长去重
        let mut collected = Vec::new();
        collect_windows(&raw, &mut collected);
        let mut seen = std::collections::HashSet::new();
        for w in collected {
            if seen.insert(w.limit_window_seconds) {
                windows.push(w);
            }
        }
    }
    let credits = raw
        .get("credits")
        .cloned()
        .or_else(|| raw.pointer("/balance").cloned());
    // 以 available_count 为准（total_earned_count 可能为 0 却仍有可用次数，不可用）；
    // 整个对象为 null / 缺失表示套餐不提供
    let reset_credits_available = raw
        .get("rate_limit_reset_credits")
        .filter(|v| v.is_object())
        .and_then(|v| gi(v, &["available_count", "availableCount"]))
        .map(|n| n.max(0));
    // 套餐提供重置次数时拉全部明细；剩余为 0 时仍可查看已使用 / 已过期的历史。
    let reset_credits_details = if reset_credits_available.is_some() {
        fetch_reset_credits(&jwt, account_id.as_deref()).await
    } else {
        None
    };
    let reset_credits_expires_at = reset_credits_details
        .as_deref()
        .filter(|_| reset_credits_available.is_some_and(|n| n > 0))
        .and_then(reset_credits_earliest_expiry);

    Ok(CodexUsage {
        alive: status.is_success(),
        email,
        plan,
        plan_from_api,
        plan_active_start,
        plan_active_until,
        plan_will_renew,
        account_id,
        exp,
        windows,
        credits,
        reset_credits_available,
        reset_credits_expires_at,
        reset_credits_details,
        status: status.as_u16(),
        raw,
    })
}

// ---------------------------------------------------------------------------
// 本地会话日志扫描（每模型 token + 等价费用）
// ---------------------------------------------------------------------------

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexScan {
    pub aggregate: UsageAggregate,
    pub device_breakdown: Vec<DeviceUsage>,
    pub model_performance: std::collections::BTreeMap<String, performance::ModelPerformance>,
    pub files_scanned: usize,
    pub sessions: usize,
    pub roots: Vec<String>,
    pub days: Option<i64>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceUsage {
    pub device_id: Option<String>,
    pub total_tokens: f64,
    pub total_equivalent_usd: f64,
    pub daily: Vec<DailyUsage>,
    pub hourly: Vec<HourlyUsage>,
}

impl DeviceUsage {
    pub fn from_aggregate(device_id: Option<String>, aggregate: &UsageAggregate) -> Self {
        // 模型明细已在总计返回。设备趋势只需要每日合计，避免重复缓存完整的模型序列。
        let daily = aggregate
            .daily
            .iter()
            .map(|day| DailyUsage {
                date: day.date.clone(),
                tokens: day.tokens,
                equivalent_usd: day.equivalent_usd,
                actual_usd: day.actual_usd,
                models: Vec::new(),
            })
            .collect();
        Self {
            device_id,
            total_tokens: aggregate.total_tokens,
            total_equivalent_usd: aggregate.total_equivalent_usd,
            daily,
            hourly: aggregate.hourly.clone(),
        }
    }
}

fn codex_roots(home: Option<String>) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(h) = home {
        let h = h.trim();
        if !h.is_empty() {
            roots.push(PathBuf::from(h));
        }
    }
    if roots.is_empty() {
        if let Ok(env) = std::env::var("CODEX_HOME") {
            if !env.trim().is_empty() {
                roots.push(PathBuf::from(env.trim()));
            }
        }
        if let Some(home_dir) = paths::home_dir() {
            roots.push(home_dir.join(".codex"));
        }
    }
    roots.sort();
    roots.dedup();
    roots
}

/// token_count 事件里累计计数器（info.total_token_usage）的快照。它在一个线程内单调递增，
/// 因此同一会话谱系里两条快照相同的记录必然指向同一次消耗——要么是重复上报，要么是分叉时复制的历史。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct UsageKey {
    pub input: i64,
    pub cached: i64,
    pub output: i64,
    pub reasoning: i64,
    pub total: i64,
}

fn usage_key(total: &Value) -> Option<UsageKey> {
    if !total.is_object() {
        return None;
    }
    let n = |key: &str| {
        total
            .get(key)
            .and_then(|x| x.as_i64().or_else(|| x.as_f64().map(|f| f as i64)))
            .unwrap_or(0)
    };
    Some(UsageKey {
        input: n("input_tokens"),
        cached: n("cached_input_tokens"),
        output: n("output_tokens"),
        reasoning: n("reasoning_output_tokens"),
        total: n("total_tokens"),
    })
}

/// 已解析的单条记录（保留时间戳，扫描时再按范围过滤，缓存因此与时间范围无关）。
#[derive(Clone)]
pub(crate) struct CachedRow {
    pub ts: Option<DateTime<Utc>>,
    /// 累计计数器快照；老版本日志没有 total_token_usage 时为 None，这类记录不参与去重。
    pub key: Option<UsageKey>,
    pub attribution: tier::Attribution,
    pub row: TokenRow,
}

/// 单个会话文件的解析结果。
#[derive(Clone, Default)]
pub(crate) struct ParsedFile {
    /// 文件首条 session_meta 的线程 id。文件里后续的 session_meta 要么是恢复会话时追加的（同 id），
    /// 要么是分叉时随历史一起复制进来的父任务 meta（异 id），都不代表本文件的身份。
    pub thread_id: Option<String>,
    /// 分叉来源线程 id。子 Agent（thread_spawn）与手动分叉都带此字段，且日志开头是父任务
    /// 全部历史的复制件；guardian 等未分叉的子线程只有 parent_thread_id，不复制历史。
    pub forked_from_id: Option<String>,
    /// 首条 session_meta 的时间，用于保证父任务先于它的分叉被处理。
    pub created: Option<DateTime<Utc>>,
    /// 是否含会话元信息（用于计会话数）。
    pub had_meta: bool,
    pub rows: Vec<CachedRow>,
    pub performance: Vec<performance::Observation>,
}

fn scan_cache() -> &'static FileCache<ParsedFile> {
    static CACHE: OnceLock<FileCache<ParsedFile>> = OnceLock::new();
    CACHE.get_or_init(FileCache::new)
}

fn json_str(v: &Value, key: &str) -> Option<String> {
    v.get(key)
        .and_then(|x| x.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn parse_file(path: &std::path::Path) -> ParsedFile {
    let mut file = ParsedFile::default();
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(_) => return file,
    };
    let mut current_model = String::new();
    let mut identity_taken = false;
    let mut context = tier::TurnState::default();
    let mut turn_models = performance::TurnModels::default();
    let mut compactions = performance::CompactionTimings::default();
    let mut model_outputs = performance::ResponseWindow::default();
    let mut request = None;
    let mut counted = std::collections::HashMap::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let v: Value = match serde_json::from_str(line) {
            Ok(v) => v,
            Err(_) => continue,
        };
        let typ = v.get("type").and_then(|x| x.as_str()).unwrap_or("");
        let payload = v.get("payload").cloned().unwrap_or(Value::Null);
        model_outputs.record(typ, &v, &context, &turn_models, file.thread_id.as_deref());
        match typ {
            "session_meta" | "turn_context" => {
                file.had_meta = true;
                request = None;
                if typ == "session_meta" {
                    context.thread = json_str(&payload, "id");
                    turn_models.session = json_str(&payload, "model");
                    context.turn = None;
                } else {
                    context.turn = json_str(&payload, "turn_id");
                }
                if typ == "session_meta" && !identity_taken {
                    identity_taken = true;
                    file.thread_id = json_str(&payload, "id");
                    file.forked_from_id = json_str(&payload, "forked_from_id");
                    file.created = json_str(&v, "timestamp")
                        .or_else(|| json_str(&payload, "timestamp"))
                        .and_then(|s| session_scan::parse_ts(&s));
                }
                if let Some(m) = payload.get("model").and_then(|x| x.as_str()) {
                    if !m.is_empty() {
                        current_model = m.to_string();
                        if let Some(turn) = &context.turn {
                            turn_models.record(turn, m);
                        }
                    }
                }
            }
            "token_usage_record" => {
                let attribution = context.attribution(
                    payload["thread_id"].as_str(),
                    payload["turn_id"].as_str(),
                    &current_model,
                );
                let total = usage_key(&payload["thread_token_usage"]);
                request = usage_key(&payload["usage"]).map(|usage| (usage, total, attribution));
            }
            "event_msg" => {
                let event = payload["type"].as_str();
                compactions.record(&payload, v["timestamp"].as_str());
                if let Some(sample) = performance::observation(
                    &payload, v["timestamp"].as_str(), &context, &turn_models,
                ) {
                    file.performance.push(sample);
                }
                if event == Some("thread_settings_applied") {
                    context.apply(&payload);
                }
                if matches!(event, Some("task_started" | "task_complete")) {
                    request = None;
                    context.turn = if event == Some("task_started") {
                        json_str(&payload, "turn_id")
                    } else {
                        None
                    };
                }
                if event != Some("token_count") {
                    continue;
                }
                let ts = v
                    .get("timestamp")
                    .and_then(|x| x.as_str())
                    .and_then(session_scan::parse_ts);
                if let Some(last) = payload.pointer("/info/last_token_usage") {
                    let input_total = session_scan::json_f64(last, "input_tokens");
                    let cached = session_scan::json_f64(last, "cached_input_tokens");
                    let output = session_scan::json_f64(last, "output_tokens");
                    // 上下文压缩 / 回滚后 Codex 会上报一条输入输出皆 0、仅 total_tokens 为当前上下文
                    // 体积的记录，不是真实消耗
                    if input_total == 0.0 && output == 0.0 && cached == 0.0 {
                        continue;
                    }
                    let non_cached = (input_total - cached).max(0.0);
                    let model = if current_model.is_empty() {
                        "unknown".to_string()
                    } else {
                        current_model.clone()
                    };
                    let key = payload
                        .pointer("/info/total_token_usage")
                        .and_then(usage_key);
                    let mut attribution = request
                        .take()
                        .filter(|(usage, total, tag)| {
                            tag.turn.is_some() && Some(*usage) == usage_key(last)
                                && total.zip(key).is_none_or(|(a, b)| a == b)
                        })
                        .map(|(_, _, tag)| tag)
                        .unwrap_or_else(|| {
                            context.attribution(
                                context.thread.as_deref(),
                                context.turn.as_deref(),
                                &model,
                            )
                        });
                    // Replayed counters can appear after a different turn starts. Keep the original attribution.
                    if let Some(total) = key {
                        attribution = counted
                            .entry((context.thread.clone(), total))
                            .or_insert(attribution)
                            .clone();
                    }
                    file.rows.push(CachedRow {
                        ts,
                        key,
                        attribution,
                        row: TokenRow {
                            model,
                            input: non_cached,
                            output,
                            cache_read: cached,
                            cache_write: 0.0,
                            actual_cents: 0.0,
                            timestamp_ms: ts.map(|t| t.timestamp_millis()),
                        },
                    });
                }
            }
            _ => {}
        }
    }
    compactions.apply(&mut file.performance);
    model_outputs.finish(&mut file.performance);
    file
}

/// 沿 forked_from_id 追溯到谱系根的线程 id。父文件不存在（已删除）时以找不到的那个 id 为根，
/// 同一父任务的多个分叉仍落在同一谱系内互相去重；没有 session_meta 的文件自成一系。
#[cfg(test)]
fn lineage_root(files: &[ParsedFile], by_id: &HashMap<&str, usize>, start: usize) -> String {
    let mut idx = start;
    let mut hops = 0usize;
    loop {
        let Some(parent) = files[idx].forked_from_id.as_deref() else {
            break;
        };
        hops += 1;
        match by_id.get(parent) {
            // hops 上限只是防御畸形日志里的引用环
            Some(&p) if p != idx && hops < 64 => idx = p,
            _ => return parent.to_string(),
        }
    }
    files[idx]
        .thread_id
        .clone()
        .unwrap_or_else(|| format!("file#{idx}"))
}

/// 跨文件去重后按时间范围过滤。Codex 会把同一次消耗写进日志多遍：
/// - 同一文件内重复上报：额度信息更新、恢复会话、上下文压缩 / 回滚时再发一条 token_count，
///   累计值与上一条相同；
/// - 分叉 / 子 Agent：新线程日志的开头是父任务全部历史的复制件（含全部 token_count），
///   时间戳改写为分叉时刻，累计值与父任务逐条相同，之后子任务自己的消耗在此基础上继续累加。
///
/// 因此以「谱系根 + 累计值快照」为记录身份，每个身份只计第一次出现的那条。文件按创建时间先后处理，
/// 父任务总在分叉之前，保留的是父任务里带真实时间戳的那条；父任务日志已删除时，复制件按最早的分叉
/// 计一次（时间只能落在分叉时刻）。去重必须先于时间过滤，否则范围外的父记录挡不住范围内的复制件。
#[cfg(test)]
fn dedupe_rows(mut files: Vec<ParsedFile>, range: &TimeRange) -> Vec<TokenRow> {
    files.sort_by_key(|f| (f.created.is_none(), f.created));
    let by_id: HashMap<&str, usize> = files
        .iter()
        .enumerate()
        .filter_map(|(i, f)| f.thread_id.as_deref().map(|id| (id, i)))
        .collect();
    let mut seen: HashMap<String, HashSet<UsageKey>> = HashMap::new();
    let mut rows = Vec::new();
    for (i, file) in files.iter().enumerate() {
        let lineage = seen.entry(lineage_root(&files, &by_id, i)).or_default();
        for cr in &file.rows {
            if cr.key.is_some_and(|key| !lineage.insert(key)) {
                continue;
            }
            if range.contains(cr.ts) {
                rows.push(cr.row.clone());
            }
        }
    }
    rows
}

/// 扫描本地会话并折算等价费用。时间范围语义见 [`session_scan::TimeRange`]（since_ms 优先于 days，
/// until_ms 为开区间终点，与 since_ms 搭配可表达「昨天」这类完整自然日）。
/// 同步命令会在主线程执行，全量解析大量 jsonl 时会把 UI 冻住，
/// 因此这里声明为 async 并把重活丢到阻塞线程池。
#[tauri::command]
pub async fn codex_scan_sessions(
    days: Option<i64>,
    since_ms: Option<i64>,
    until_ms: Option<i64>,
    require_timestamp: Option<bool>,
    home: Option<String>,
    device_id: Option<String>,
    device_ids: Option<Vec<String>>,
) -> Result<CodexScan, String> {
    let _operation = crate::operations::begin()?;
    let selected = device_ids.unwrap_or_else(|| device_id.into_iter().collect());
    crate::codex_sync::query(days, since_ms, until_ms, require_timestamp.unwrap_or(false), home, selected, true).await
}

pub(crate) fn collect_sessions(home: Option<String>) -> (Vec<(String, ParsedFile)>, Vec<String>) {
    collect_sessions_with_progress(home, |_| {})
}

pub(crate) fn collect_sessions_with_progress(
    home: Option<String>,
    mut report: impl FnMut(crate::codex_sync::StageProgress),
) -> (Vec<(String, ParsedFile)>, Vec<String>) {
    use crate::codex_sync::StageProgress;
    let mut entries = Vec::new();
    let mut groups = Vec::new();
    report(StageProgress::Discovering { done: 0 });
    for root in codex_roots(home) {
        let first = entries.len();
        let mut used = false;
        for sub in ["sessions", "archived_sessions"] {
            let dir = root.join(sub);
            if !dir.exists() {
                continue;
            }
            used = true;
            for entry in WalkDir::new(dir).into_iter().filter_map(|e| e.ok()) {
                if session_scan::is_jsonl_file(&entry) {
                    entries.push(entry);
                    report(StageProgress::Discovering {
                        done: entries.len(),
                    });
                }
            }
        }
        if used {
            groups.push((root, first..entries.len()));
        }
    }
    let total = entries.len();
    let mut files = Vec::with_capacity(total);
    report(StageProgress::Files { done: 0, total });
    for entry in entries {
        files.push((
            entry.path().to_string_lossy().into_owned(),
            scan_cache().get_or_parse(&entry, parse_file),
        ));
        report(StageProgress::Files {
            done: files.len(),
            total,
        });
    }

    let mut feedback = Vec::new();
    let mut threads_total = 0;
    let mut scanned_roots = Vec::new();
    for (root, range) in groups {
        scanned_roots.push(root.to_string_lossy().into_owned());
        if root.join("logs_2.sqlite").is_file() {
            let threads = tier::feedback_threads(&files[range.clone()]);
            threads_total += threads.len();
            feedback.push((root, range, threads));
        }
    }
    if threads_total > 0 {
        let mut done = 0;
        report(StageProgress::Feedback {
            done,
            total: threads_total,
        });
        for (root, range, threads) in feedback {
            let _ = tier::apply_feedback(&root, &mut files[range], threads, || {
                done += 1;
                report(StageProgress::Feedback {
                    done,
                    total: threads_total,
                });
            });
        }
    }
    (files, scanned_roots)
}

#[cfg(test)]
#[path = "tests/codex.rs"]
mod tests;
