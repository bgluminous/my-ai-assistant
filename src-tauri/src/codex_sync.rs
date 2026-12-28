//! 中心同步客户端。后台只传规范化用量，不传登录凭据、路径或原会话文件。
use crate::{
    audit, codex,
    codex_store::{
        self as store, Device, DeviceView, RemoteRecord, Result, TierFact, TierStream, WireRecord, MAX_BYTES,
        MAX_RECORDS,
    },
    local_crypto, pricing,
    session_scan::TimeRange,
    settings,
};
use crate::codex::performance::{Sample, SourcedSample, Stream as PerformanceStream};
use serde::{Deserialize, Serialize};
use std::sync::{atomic::{AtomicBool, Ordering}, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter};

#[path = "codex_sync_progress.rs"]
mod progress;
pub(crate) use progress::StageProgress;
use progress::{DownloadProgress, ExchangeProgress, PageMetrics, SyncStream};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SyncConfig {
    pub server_url: String,
    pub sealed_key: String,
    pub use_proxy: bool,
    pub source_home: String,
    pub device_name: String,
}
impl Default for SyncConfig {
    fn default() -> Self {
        Self {
            server_url: String::new(),
            sealed_key: String::new(),
            use_proxy: default_use_proxy(),
            source_home: String::new(),
            device_name: String::new(),
        }
    }
}
fn default_use_proxy() -> bool {
    true
}
impl SyncConfig {
    pub fn portable(&self) -> Self {
        Self {
            source_home: String::new(),
            device_name: String::new(),
            ..self.clone()
        }
    }
    pub fn restore_local_fields(mut self, current: &Self) -> Self {
        self.source_home = current.source_home.clone();
        self.device_name = current.device_name.clone();
        self
    }
    fn key(&self) -> Result<String> {
        local_crypto::open(&self.sealed_key)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "sync_key_required".into())
    }
    fn configured(&self) -> bool {
        !self.server_url.is_empty() && !self.sealed_key.is_empty()
    }
    fn profile(&self) -> Result<String> {
        if !self.configured() {
            return Ok(String::new());
        }
        Ok(store::hash(
            serde_json::to_string(&[&self.server_url, &self.key()?])
                .map_err(|_| "sync_invalid_config")?
                .as_bytes(),
        ))
    }
}
pub fn current() -> Result<SyncConfig> {
    settings::ensure_loaded()?;
    settings::read(|s| s.codex_usage_sync.clone())
}
fn default_device_name(id: &str) -> String {
    format!("MAA-{}-{}", std::env::consts::OS, &id[..8])
}
fn device(cfg: &SyncConfig) -> Result<Device> {
    store::with_store(|s| {
        let id = s.device_id()?;
        let name = if cfg.device_name.trim().is_empty() {
            default_device_name(&id)
        } else {
            cfg.device_name.clone()
        };
        Ok(Device {
            device_id: id,
            name,
        })
    })
}
pub fn normalize_url(text: &str) -> Result<String> {
    if text.trim().is_empty() {
        return Ok(String::new());
    }
    let url = reqwest::Url::parse(text.trim()).map_err(|_| "sync_invalid_url")?;
    if url.scheme() != "https"
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err("sync_invalid_url".into());
    }
    Ok(url.as_str().trim_end_matches('/').to_string())
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigInput {
    pub server_url: String,
    /// None 保留，空串清除，非空替换。读取设置永不返回密钥或密文。
    pub key: Option<String>,
    #[serde(default = "default_use_proxy")]
    pub use_proxy: bool,
    pub source_home: String,
    pub device_name: String,
}
fn config_from(input: ConfigInput, old: &SyncConfig) -> Result<SyncConfig> {
    let sealed_key = match input.key {
        None => old.sealed_key.clone(),
        Some(k) if k.trim().is_empty() => String::new(),
        Some(k) => {
            let k = k.trim();
            if k.len() > 4096 || !k.bytes().all(|b| (33..=126).contains(&b)) {
                return Err("sync_invalid_key".into());
            }
            local_crypto::seal(k)?
        }
    };
    validate_saved_config(SyncConfig {
        server_url: normalize_url(&input.server_url)?,
        sealed_key,
        use_proxy: input.use_proxy,
        source_home: input.source_home.trim().into(),
        device_name: input.device_name.trim().into(),
    })
}
/// 备份导入也使用同一校验；旧配置中的独立周期由 serde 忽略。
pub fn validate_saved_config(mut cfg: SyncConfig) -> Result<SyncConfig> {
    cfg.server_url = normalize_url(&cfg.server_url)?;
    if cfg.device_name.len() > 128 || cfg.device_name.chars().any(char::is_control) {
        return Err("sync_invalid_device".into());
    }
    if !cfg.server_url.is_empty() || !cfg.sealed_key.is_empty() {
        let key = cfg.key()?;
        if key.len() > 4096 || !key.bytes().all(|b| (33..=126).contains(&b)) {
            return Err("sync_invalid_key".into());
        }
    }
    Ok(cfg)
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigView {
    server_url: String,
    has_key: bool,
    use_proxy: bool,
    source_home: String,
    device_id: String,
    device_name: String,
    default_device_name: String,
}
fn config_view(cfg: &SyncConfig) -> Result<ConfigView> {
    let id = store::with_store(|s| s.device_id())?;
    Ok(ConfigView {
        server_url: cfg.server_url.clone(),
        has_key: !cfg.sealed_key.is_empty(),
        use_proxy: cfg.use_proxy,
        source_home: cfg.source_home.clone(),
        default_device_name: default_device_name(&id),
        device_id: id,
        device_name: cfg.device_name.clone(),
    })
}

#[derive(Clone, Copy, Default, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub enum SyncTrigger {
    #[default]
    Manual,
    Interval,
    Viewing,
}

type RoundReceiver = tokio::sync::watch::Receiver<Option<Result<()>>>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum SyncPhase {
    Waiting,
    Scanning,
    Storing,
    Connecting,
    Uploading,
    Downloading,
    ServiceTiers,
    ModelPerformance,
    Recovering,
    Completed,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncProgress {
    pub round_id: u64,
    pub phase: SyncPhase,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failed_during: Option<SyncPhase>,
    pub uploaded_records: usize,
    pub upload_total: Option<usize>,
    pub downloaded_records: usize,
    pub downloaded_pages: usize,
    pub detail: Option<StageProgress>,
    pub stage_started_at: i64,
    pub finished_at: Option<i64>,
}

#[derive(Clone, Copy)]
struct RoundKey {
    generation: u64,
    id: u64,
}

#[derive(Clone, Copy)]
struct StoreStatus {
    configured: bool,
    pending: usize,
    last_success: Option<i64>,
}

#[derive(Default)]
struct Runtime {
    running_store: Option<StoreStatus>,
    generation: u64,
    sequence: u64,
    round_id: u64,
    progress: Option<SyncProgress>,
    active: Option<(u64, RoundReceiver)>,
    paused: bool,
    error: Option<String>,
    failures: usize,
    next: Option<Instant>,
}
impl Runtime {
    fn begin_progress(&mut self) -> RoundKey {
        self.round_id += 1;
        self.sequence += 1;
        self.error = None;
        self.progress = Some(SyncProgress {
            round_id: self.round_id,
            phase: SyncPhase::Waiting,
            failed_during: None,
            uploaded_records: 0,
            upload_total: None,
            downloaded_records: 0,
            downloaded_pages: 0,
            detail: None,
            stage_started_at: chrono::Utc::now().timestamp_millis(),
            finished_at: None,
        });
        RoundKey {
            generation: self.generation,
            id: self.round_id,
        }
    }
    fn update_progress(
        &mut self,
        key: RoundKey,
        change: impl FnOnce(&mut SyncProgress),
    ) -> Result<bool> {
        if self.generation != key.generation {
            return Err("sync_cancelled".into());
        }
        let p = self
            .progress
            .as_mut()
            .filter(|p| p.round_id == key.id)
            .ok_or("sync_cancelled")?;
        let before = p.clone();
        change(p);
        let changed = *p != before;
        if changed {
            if let (Some(store), Some(StageProgress::Upload { stream: SyncStream::Usage, done, total })) =
                (&mut self.running_store, p.detail)
            {
                store.pending = total.saturating_sub(done);
            }
            self.sequence += 1;
        }
        Ok(changed)
    }
    fn invalidate(&mut self) {
        self.generation += 1;
        self.sequence += 1;
        self.progress = None;
        self.running_store = None;
    }
    fn clear_failures(&mut self) {
        self.error = None;
        self.failures = 0;
        self.paused = false;
        self.next = None;
    }
    fn reset_sync_state(&mut self) {
        self.invalidate();
        self.clear_failures();
    }
    fn join(&self) -> Option<RoundReceiver> {
        self.active
            .as_ref()
            .filter(|(generation, done)| {
                *generation == self.generation
                    && done.borrow().is_none()
                    && done.has_changed().is_ok()
            })
            .map(|(_, done)| done.clone())
    }
    fn start(
        &mut self,
        work: impl std::future::Future<Output = Result<()>> + Send + 'static,
        finished: impl FnOnce() + Send + 'static,
    ) -> RoundReceiver {
        if let Some(done) = self.join() {
            return done;
        }
        let (sender, done) = tokio::sync::watch::channel(None);
        self.active = Some((self.generation, done.clone()));
        // 同步任务独立于 IPC 等待者；关闭窗口不会取消写盘或使其它入口提前返回。
        tauri::async_runtime::spawn(async move {
            sender.send_replace(Some(work.await));
            finished();
        });
        done
    }
    fn should_sync(
        &self,
        trigger: SyncTrigger,
        interval: u32,
        last: Option<i64>,
        now: i64,
    ) -> bool {
        if trigger == SyncTrigger::Manual {
            return true;
        }
        if self.paused || self.next.is_some_and(|t| Instant::now() < t) {
            return false;
        }
        match trigger {
            SyncTrigger::Interval => interval > 0,
            SyncTrigger::Viewing => last.is_none_or(|at| now.saturating_sub(at) >= 5 * 60_000),
            SyncTrigger::Manual => true,
        }
    }
    fn record_result(&mut self, result: &Result<()>) {
        self.running_store = None;
        self.sequence += 1;
        if let Some(p) = self.progress.as_mut() {
            p.failed_during = result.is_err().then_some(p.phase);
            p.phase = if result.is_ok() {
                SyncPhase::Completed
            } else {
                SyncPhase::Failed
            };
            p.finished_at = Some(chrono::Utc::now().timestamp_millis());
        }
        match result {
            Ok(()) => self.clear_failures(),
            Err(e) => {
                self.paused = matches!(
                    e.as_str(),
                    "sync_unauthorized"
                        | "sync_forbidden"
                        | "sync_device_deleted"
                        | "sync_upgrade_required"
                        | "sync_protocol_version"
                        | "sync_protocol_invalid"
                        | "sync_invalid_record"
                        | "sync_invalid_device"
                        | "sync_invalid_url"
                        | "sync_key_required"
                        | "sync_response_too_large"
                );
                // v1 使用固定退避阶梯；429 的 Retry-After 不改变 30 分钟上限。
                self.next = Some(
                    Instant::now()
                        + Duration::from_secs([300, 600, 1200, 1800][self.failures.min(3)]),
                );
                self.failures = self.failures.saturating_add(1);
                self.error = Some(e.clone());
            }
        }
    }
}
fn runtime() -> &'static Mutex<Runtime> {
    static R: OnceLock<Mutex<Runtime>> = OnceLock::new();
    R.get_or_init(|| Mutex::new(Runtime::default()))
}
fn gate() -> &'static tokio::sync::Mutex<()> {
    static G: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    G.get_or_init(|| tokio::sync::Mutex::new(()))
}
// Serialize configuration changes and DB writes without holding the progress mutex during I/O.
fn configuration_gate() -> &'static Mutex<()> {
    static G: OnceLock<Mutex<()>> = OnceLock::new();
    G.get_or_init(|| Mutex::new(()))
}
fn checked<T>(generation: u64, f: impl FnOnce() -> Result<T>) -> Result<T> {
    let _guard = configuration_gate().lock().map_err(|_| "sync_lock_failed")?;
    if runtime().lock().map_err(|_| "sync_lock_failed")?.generation != generation {
        return Err("sync_cancelled".into());
    }
    f()
}
pub fn notify_changed(app: &AppHandle, reason: &str) {
    let _ = app.emit("codex-usage-changed", serde_json::json!({"reason":reason}));
}
pub fn update_configuration<T>(update: impl FnOnce() -> Result<T>) -> Result<T> {
    let _guard = configuration_gate().lock().map_err(|_| "sync_lock_failed")?;
    let mut r = runtime().lock().map_err(|_| "sync_lock_failed")?;
    let result = update();
    // settings::mutate 写盘失败时内存可能已变化，因此错误分支也必须作废旧请求。
    r.reset_sync_state();
    result
}
pub fn configuration_changed(app: &AppHandle) {
    emit_status(app);
    notify_changed(app, "config");
    // 保存与备份恢复后仅同步一次，不再维护独立周期或失败重试定时器。
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let _ = synchronize(&app, SyncTrigger::Manual).await;
    });
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncStatus {
    pub sequence: u64,
    pub state: String,
    pub last_success_at: Option<i64>,
    pub pending_records: usize,
    pub error: Option<String>,
    pub progress: Option<SyncProgress>,
}
#[tauri::command]
pub fn codex_usage_sync_status() -> Result<SyncStatus> {
    let _operation = crate::operations::begin()?;
    status_snapshot()
}
fn status_snapshot() -> Result<SyncStatus> {
    let r = runtime().lock().map_err(|_| "sync_lock_failed")?;
    let store = match r.running_store {
        Some(snapshot) => snapshot,
        None => read_store_status(&current()?)?,
    };
    let state = if !store.configured {
        "disabled"
    } else if r.join().is_some() && r.progress.as_ref().is_none_or(|p| p.finished_at.is_none()) {
        "running"
    } else if r.paused {
        "paused"
    } else if r.error.is_some() {
        "error"
    } else {
        "idle"
    };
    Ok(SyncStatus {
        sequence: r.sequence,
        state: state.into(),
        last_success_at: store.last_success,
        pending_records: store.pending,
        error: r.error.clone(),
        progress: r.progress.clone(),
    })
}
fn read_store_status(cfg: &SyncConfig) -> Result<StoreStatus> {
    let profile = cfg.profile()?;
    store::with_store(|s| {
        Ok(StoreStatus {
            configured: cfg.configured(),
            pending: s.pending_count(&profile)?,
            last_success: s.success(&profile)?,
        })
    })
}

fn emit_status(app: &AppHandle) {
    // 构造快照之后已释放所有锁；进度通知不触发统计缓存失效。
    if let Ok(snapshot) = status_snapshot() {
        let _ = app.emit("codex-usage-sync-status", snapshot);
    }
}
fn report_progress(
    app: &AppHandle,
    key: RoundKey,
    change: impl FnOnce(&mut SyncProgress),
) -> Result<()> {
    let changed = runtime()
        .lock()
        .map_err(|_| "sync_lock_failed")?
        .update_progress(key, change)?;
    if changed {
        emit_status(app);
    }
    Ok(())
}
#[tauri::command]
pub fn codex_usage_sync_get() -> Result<ConfigView> {
    let _operation = crate::operations::begin()?;
    config_view(&current()?)
}
#[tauri::command]
pub fn codex_usage_reset_device(app: AppHandle, device_id: String) -> Result<Device> {
    let _operation = crate::operations::begin()?;
    let now = chrono::Utc::now().timestamp_millis();
    let next = {
        // 与所有写回共用 generation 锁；提交成功才使旧请求失效。
        let _guard = configuration_gate().lock().map_err(|_| "sync_lock_failed")?;
        let mut r = runtime().lock().map_err(|_| "sync_lock_failed")?;
        let id = store::with_store(|s| s.reset_device(&device_id, now))?;
        r.reset_sync_state();
        id
    };
    audit::log("codex_usage_reset_device", "重置本机 GPT 设备 ID 和历史统计".into(), None);
    notify_changed(&app, "reset");
    emit_status(&app);
    Ok(Device {
        name: default_device_name(&next),
        device_id: next,
    })
}
#[tauri::command]
pub fn codex_usage_sync_set(app: AppHandle, config: ConfigInput) -> Result<ConfigView> {
    let _operation = crate::operations::begin()?;
    let next = config_from(config, &current()?)?;
    // 配置变更与响应落库互斥，旧请求不能继续确认或写入新空间。
    update_configuration(|| {
        settings::mutate(|s| {
            s.codex_usage_sync = next.clone();
            Ok(())
        })
    })?;
    audit::log(
        "codex_usage_sync_config",
        "更新 GPT 用量同步设置".into(),
        None,
    );
    configuration_changed(&app);
    config_view(&next)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Handshake {
    pub protocol_version: u32,
    pub space_id: String,
    pub epoch: String,
    #[serde(default)]
    pub capabilities: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deleted_device_ids: Vec<String>,
}
const DEVICE_STATUS: &str = "device-status-v2";
const LARGE_DOWNLOAD_PAGES: &str = "large-download-pages-v1";
// 用量带完整来源和 Token 明细，约 2500 条就接近 1 MiB。小记录可用更大的页。
const USAGE_PAGE: usize = 2500;
const STREAM_PAGE: usize = 5000;
const SERVICE_TIERS: &str = "service-tiers-v1";
const SERVICE_TIER_SAMPLES: &str = "service-tier-samples-v1";
impl TierStream {
    fn endpoint(self) -> &'static str {
        match self {
            Self::Legacy => "tiers",
            Self::Sampling => "tiers/samples",
        }
    }
}
const EXCLUDE_DEVICE_RECORDS: &str = "exclude-device-records-v1";
impl Handshake {
    fn page_limit(&self, requested: usize) -> usize {
        if self.capabilities.iter().any(|c| c == LARGE_DOWNLOAD_PAGES) {
            requested
        } else {
            MAX_RECORDS
        }
    }

    fn can_filter(&self) -> bool {
        self.capabilities.iter().any(|c| c == EXCLUDE_DEVICE_RECORDS)
    }

    fn supports_deletion(&self) -> bool {
        self.capabilities.iter().any(|c| c == DEVICE_STATUS)
    }

    fn validate(&self) -> Result<()> {
        if self.protocol_version != 1 {
            return Err("sync_protocol_version".into());
        }
        if !self.deleted_device_ids.is_empty() && !self.supports_deletion() {
            return Err("sync_protocol_invalid".into());
        }
        for id in &self.deleted_device_ids {
            Device { device_id: id.clone(), name: "device".into() }.validate()?;
        }
        if [&self.space_id, &self.epoch]
            .iter()
            .any(|s| s.is_empty() || s.len() > 256 || s.chars().any(char::is_control))
        {
            return Err("sync_protocol_invalid".into());
        }
        Ok(())
    }
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Push {
    pub protocol_version: u32,
    pub space_id: String,
    pub epoch: String,
    pub device: Device,
    pub records: Vec<WireRecord>,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Acknowledged {
    pub space_id: String,
    pub epoch: String,
    pub acknowledged_ids: Vec<String>,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Page {
    pub space_id: String,
    pub epoch: String,
    pub records: Vec<RemoteRecord>,
    pub devices: Vec<Device>,
    // 不解析服务端游标：中间页固定本轮上界，末页检查点供下一轮捕获新的上界。
    pub next_cursor: String,
    pub has_more: bool,
    #[serde(skip)]
    pub metrics: Option<PageMetrics>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TierBatch {
    pub space_id: String,
    pub epoch: String,
    pub tiers: Vec<TierFact>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TierPage {
    #[serde(flatten)]
    pub batch: TierBatch,
    pub next_cursor: String,
    pub has_more: bool,
    #[serde(skip)]
    pub metrics: Option<PageMetrics>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PerformanceBatch<T> {
    pub space_id: String,
    pub epoch: String,
    pub samples: Vec<T>,
}
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PerformancePage {
    #[serde(flatten)]
    pub batch: PerformanceBatch<SourcedSample>,
    pub next_cursor: String,
    pub has_more: bool,
    #[serde(skip)]
    pub metrics: Option<PageMetrics>,
}

// 泛型传输边界让测试替身与真实 HTTP 走同一同步状态机，无需正式服务端。
pub trait Transport {
    async fn handshake(&self) -> Result<Handshake>;
    async fn push(&self, payload: &Push) -> Result<Acknowledged>;
    async fn changes(
        &self,
        h: &Handshake,
        cursor: Option<&str>,
        exclude_device_id: Option<&str>,
    ) -> Result<Page>;
    async fn push_performance(
        &self,
        _h: &Handshake,
        _stream: PerformanceStream,
        _device: &str,
        _samples: &[Sample],
    ) -> Result<PerformanceBatch<Sample>> {
        Err("sync_protocol_invalid".into())
    }
    async fn performance_changes(
        &self,
        _h: &Handshake,
        _stream: PerformanceStream,
        _cursor: Option<&str>,
    ) -> Result<PerformancePage> {
        Err("sync_protocol_invalid".into())
    }
    async fn push_tiers(
        &self,
        _h: &Handshake,
        _stream: TierStream,
        _device: &str,
        _tiers: &[TierFact],
    ) -> Result<TierBatch> {
        Err("sync_protocol_invalid".into())
    }
    async fn tier_changes(&self, _h: &Handshake, _stream: TierStream, _cursor: Option<&str>) -> Result<TierPage> {
        Err("sync_protocol_invalid".into())
    }
}
struct HttpTransport {
    client: reqwest::Client,
    base: String,
    key: String,
    device_id: String,
    use_v2: AtomicBool,
}
impl HttpTransport {
    fn new(cfg: &SyncConfig, device_id: String) -> Result<Self> {
        let base = normalize_url(&cfg.server_url)?;
        if base.is_empty() {
            return Err("sync_not_configured".into());
        }
        let key = cfg.key()?;
        let builder = Self::client_builder(cfg.use_proxy, &crate::proxy::current())?;
        Ok(Self {
            client: builder.build().map_err(|_| "sync_network")?,
            base,
            key,
            device_id,
            use_v2: AtomicBool::new(false),
        })
    }
    fn client_builder(
        use_proxy: bool,
        proxy: &crate::proxy::ProxyConfig,
    ) -> Result<reqwest::ClientBuilder> {
        let builder = reqwest::Client::builder()
            .timeout(Duration::from_secs(40))
            .redirect(reqwest::redirect::Policy::none());
        // 显式直连优先于全局设置，也禁用系统与环境变量代理。
        if !use_proxy {
            return Ok(builder.no_proxy());
        }
        Ok(match proxy.mode.as_str() {
            "direct" => builder.no_proxy(),
            "custom" => {
                builder.proxy(reqwest::Proxy::all(&proxy.url).map_err(|_| "sync_invalid_proxy")?)
            }
            _ => builder,
        })
    }
    fn request(&self, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        // 先由旧入口协商，支持删除的服务端改走 v2。被拒绝时绝不降级重试。
        let version = if self.use_v2.load(Ordering::Relaxed) { "v2" } else { "v1" };
        self.client
            .request(method, format!("{}/api/{version}/codex-usage/{path}", self.base))
            .bearer_auth(&self.key)
            .header("X-MAA-Device-Id", &self.device_id)
            .header("Accept", "application/json")
    }
    fn stream_page(
        &self,
        path: &str,
        h: &Handshake,
        cursor: Option<&str>,
    ) -> reqwest::RequestBuilder {
        let mut req = self
            .request(reqwest::Method::GET, path)
            .query(&[("spaceId", &h.space_id), ("epoch", &h.epoch)]);
        let limit = h.page_limit(STREAM_PAGE);
        if limit > MAX_RECORDS {
            req = req.query(&[("limit", limit)]);
        }
        match cursor {
            Some(c) => req.query(&[("cursor", c)]),
            None => req,
        }
    }
    async fn response<T: serde::de::DeserializeOwned>(
        &self,
        req: reqwest::RequestBuilder,
    ) -> Result<T> {
        self.response_with_metrics(req).await.map(|(body, _)| body)
    }
    async fn response_with_metrics<T: serde::de::DeserializeOwned>(
        &self,
        req: reqwest::RequestBuilder,
    ) -> Result<(T, Option<PageMetrics>)> {
        let mut res = req.send().await.map_err(|_| "sync_network")?;
        let status = res.status().as_u16();
        if status != 200 {
            return Err(match status {
                401 => "sync_unauthorized",
                403 => "sync_forbidden",
                409 => "sync_reset_required",
                410 => "sync_device_deleted",
                426 => "sync_upgrade_required",
                429 => "sync_rate_limited",
                500..=599 => "sync_server",
                _ => "sync_protocol_invalid",
            }
            .into());
        }
        if res.content_length().is_some_and(|n| n > MAX_BYTES as u64) {
            return Err("sync_response_too_large".into());
        }
        let metrics = PageMetrics::from_headers(res.headers());
        let mut bytes = Vec::new();
        while let Some(chunk) = res.chunk().await.map_err(|_| "sync_network")? {
            if bytes.len() + chunk.len() > MAX_BYTES {
                return Err("sync_response_too_large".into());
            }
            bytes.extend_from_slice(&chunk);
        }
        let body = serde_json::from_slice(&bytes).map_err(|_| "sync_protocol_invalid")?;
        Ok((body, metrics))
    }
}
impl Transport for HttpTransport {
    async fn handshake(&self) -> Result<Handshake> {
        let h: Handshake = self.response(self.request(reqwest::Method::GET, "handshake")).await?;
        self.use_v2.store(h.supports_deletion(), Ordering::Relaxed);
        Ok(h)
    }
    async fn push(&self, payload: &Push) -> Result<Acknowledged> {
        self.response(self.request(reqwest::Method::POST, "push").json(payload))
            .await
    }
    async fn changes(
        &self,
        h: &Handshake,
        cursor: Option<&str>,
        exclude_device_id: Option<&str>,
    ) -> Result<Page> {
        let mut req = self.request(reqwest::Method::GET, "changes").query(&[
            ("spaceId", h.space_id.as_str()),
            ("epoch", h.epoch.as_str()),
        ]).query(&[("limit", h.page_limit(USAGE_PAGE))]);
        if let Some(c) = cursor {
            req = req.query(&[("cursor", c)]);
        }
        if let Some(id) = exclude_device_id {
            req = req.query(&[("excludeDeviceId", id)]);
        }
        let (mut page, metrics) = self.response_with_metrics::<Page>(req).await?;
        page.metrics = metrics;
        Ok(page)
    }
    async fn push_tiers(
        &self,
        h: &Handshake,
        stream: TierStream,
        device: &str,
        tiers: &[TierFact],
    ) -> Result<TierBatch> {
        self.response(
            self.request(reqwest::Method::POST, stream.endpoint())
                .json(&serde_json::json!({
                    "spaceId": h.space_id, "epoch": h.epoch, "deviceId": device, "tiers": tiers
                })),
        )
        .await
    }
    async fn tier_changes(&self, h: &Handshake, stream: TierStream, cursor: Option<&str>) -> Result<TierPage> {
        let (mut page, metrics) = self.response_with_metrics::<TierPage>(self.stream_page(stream.endpoint(), h, cursor)).await?;
        page.metrics = metrics;
        Ok(page)
    }
    async fn push_performance(
        &self,
        h: &Handshake,
        stream: PerformanceStream,
        device: &str,
        samples: &[Sample],
    ) -> Result<PerformanceBatch<Sample>> {
        self.response(
            self.request(reqwest::Method::POST, stream.endpoint())
                .json(&serde_json::json!({
                    "spaceId": h.space_id, "epoch": h.epoch, "deviceId": device, "samples": samples
                })),
        )
        .await
    }
    async fn performance_changes(
        &self,
        h: &Handshake,
        stream: PerformanceStream,
        cursor: Option<&str>,
    ) -> Result<PerformancePage> {
        let (mut page, metrics) = self.response_with_metrics::<PerformancePage>(self.stream_page(stream.endpoint(), h, cursor)).await?;
        page.metrics = metrics;
        Ok(page)
    }

}

/// DB 回调包含代次检查；测试可注入内存库。每页事务与每次确认独立提交，失败从断点恢复。
#[cfg(test)]
pub async fn exchange<T: Transport>(
    transport: &T,
    profile: &str,
    device: Device,
    db: impl FnMut(DbAction) -> Result<DbReply>,
) -> Result<()> {
    exchange_progress(transport, profile, device, db, &mut |_| Ok(())).await
}

async fn exchange_progress<T: Transport>(
    transport: &T,
    profile: &str,
    device: Device,
    mut db: impl FnMut(DbAction) -> Result<DbReply>,
    progress: &mut impl FnMut(ExchangeProgress) -> Result<()>,
) -> Result<()> {
    progress(ExchangeProgress::Connecting)?;
    let h = transport.handshake().await?;
    h.validate()?;
    if h.deleted_device_ids.contains(&device.device_id) {
        return Err("sync_device_deleted".into());
    }
    db(DbAction::Prepare(h.clone()))?;
    let can_filter = h.can_filter();
    let DbReply::DownloadState {
        cursor,
        exclude_self_ready,
    } = db(DbAction::DownloadState)?
    else {
        return Err("sync_protocol_invalid".into());
    };
    let mut downloaded = (0, 0);
    if !can_filter && exclude_self_ready {
        db(DbAction::ResetDownload)?;
    }
    if can_filter && (!exclude_self_ready || cursor.is_none()) {
        // 先恢复历史，再上传本轮新记录；恢复中断时持久模式仍是完整下载。
        download_pages(transport, &h, None, &mut db, progress, &mut downloaded).await?;
    }
    let mut sent_metadata = false;
    let mut uploaded = 0;
    let mut total = 0;
    loop {
        let DbReply::Pending(records) = db(DbAction::Pending)? else {
            return Err("sync_protocol_invalid".into());
        };
        // 不满一批就是全部待传记录。满批触及预计总量时再核对，避免并发采集让进度提前到顶。
        if records.len() < MAX_RECORDS {
            total = uploaded + records.len();
        } else if uploaded + records.len() >= total {
            let DbReply::Count(pending) = db(DbAction::PendingCount)? else {
                return Err("sync_protocol_invalid".into());
            };
            total = uploaded + pending.max(records.len());
        }
        progress(ExchangeProgress::Uploading { uploaded, total })?;
        if records.is_empty() && sent_metadata {
            break;
        }
        // 首轮空 push 仍登记设备或改名；handshake（含“测试连接”）只验证身份。
        let had_records = !records.is_empty();
        let mut payload = Push {
            protocol_version: 1,
            space_id: h.space_id.clone(),
            epoch: h.epoch.clone(),
            device: device.clone(),
            records: Vec::new(),
        };
        // 空封装已包含 []，随后只累计每条记录本身及逗号，避免反复序列化整批。
        let mut buf = serde_json::to_vec(&payload).map_err(|_| "sync_invalid_record")?;
        let mut bytes = buf.len();
        for record in records {
            buf.clear();
            serde_json::to_writer(&mut buf, &record).map_err(|_| "sync_invalid_record")?;
            bytes += buf.len() + usize::from(!payload.records.is_empty());
            if bytes > MAX_BYTES {
                break;
            }
            payload.records.push(record);
        }
        if had_records && payload.records.is_empty() {
            return Err("sync_invalid_record".into());
        }
        // 服务端整批持久提交后才确认，包含已存在的 ID 且每个恰好一次；响应丢失可幂等重传。
        let ack = transport.push(&payload).await?;
        if ack.space_id != h.space_id || ack.epoch != h.epoch {
            return Err("sync_reset_required".into());
        }
        let mut expected: Vec<_> = payload
            .records
            .iter()
            .map(|r| r.record_id.clone())
            .collect();
        expected.sort();
        let mut actual = ack.acknowledged_ids;
        actual.sort();
        if actual != expected {
            return Err("sync_protocol_invalid".into());
        }
        let count = payload.records.len();
        db(DbAction::Ack(payload.records))?;
        uploaded += count;
        progress(ExchangeProgress::Uploading { uploaded, total })?;
        sent_metadata = true;
    }
    download_pages(transport, &h, Some(&device.device_id), &mut db, progress, &mut downloaded).await?;
    if h.capabilities.iter().any(|c| c == SERVICE_TIERS) {
        for stream in [TierStream::Legacy, TierStream::Sampling] {
            if stream == TierStream::Sampling && !h.capabilities.iter().any(|c| c == SERVICE_TIER_SAMPLES) {
                continue;
            }
            exchange_tiers(transport, &h, stream, &device.device_id, &mut db, progress, &mut downloaded).await?;
        }
    }
    for stream in PerformanceStream::ALL {
        if h.capabilities.iter().any(|c| c == stream.capability()) {
            exchange_performance(transport, &h, stream, &device.device_id, &mut db, progress)
                .await?;
        }
    }
    let _ = profile; // 空间只由上层的固定 DB 回调选择，服务端不能控制本地存储命名空间。
    db(DbAction::Finish)?;
    Ok(())
}

// Tier annotations have their own acknowledgements and checkpoint. An older client's
// usage cursor may already be past every event that is being backfilled.
async fn exchange_tiers<T: Transport>(
    transport: &T,
    h: &Handshake,
    stream: TierStream,
    device: &str,
    db: &mut impl FnMut(DbAction) -> Result<DbReply>,
    progress: &mut impl FnMut(ExchangeProgress) -> Result<()>,
    downloaded: &mut (usize, usize),
) -> Result<()> {
    let check = |batch: &TierBatch| {
        if batch.space_id == h.space_id && batch.epoch == h.epoch {
            Ok(())
        } else {
            Err("sync_reset_required".to_string())
        }
    };
    let mut uploaded = 0;
    let channel = SyncStream::from(stream);
    loop {
        let DbReply::Tiers(mut sent, pending) = db(DbAction::PendingTiers(stream))? else {
            return Err("sync_protocol_invalid".into());
        };
        let total = uploaded + pending;
        progress(ExchangeProgress::StreamUpload {
            stream: channel,
            done: uploaded,
            total,
        })?;
        if sent.is_empty() {
            break;
        }
        let mut ack = transport.push_tiers(h, stream, device, &sent).await?;
        check(&ack)?;
        sent.sort();
        ack.tiers.sort();
        if sent != ack.tiers {
            return Err("sync_protocol_invalid".into());
        }
        let count = sent.len();
        db(DbAction::AckTiers(stream, sent))?;
        uploaded += count;
        progress(ExchangeProgress::StreamUpload {
            stream: channel,
            done: uploaded,
            total,
        })?;
    }
    let mut counts = DownloadProgress::default();
    progress(ExchangeProgress::StreamDownload {
        stream: channel,
        counts,
    })?;
    let DbReply::StreamCursor(mut cursor) = db(DbAction::TierCursor(stream))? else {
        return Err("sync_protocol_invalid".into());
    };
    let mut seen = std::collections::HashSet::new();
    if let Some(c) = &cursor {
        seen.insert(c.clone());
    }
    // 同一条档位流的所有分页共享上界，补读一次就覆盖了本轮可能先到的档位。
    let mut usage_caught_up = false;
    loop {
        let page = transport.tier_changes(h, stream, cursor.as_deref()).await?;
        check(&page.batch)?;
        let limit = h.page_limit(STREAM_PAGE);
        if page.batch.tiers.len() > limit
            || page.next_cursor.is_empty()
            || page.next_cursor.len() > 4096
            || (page.has_more
                && ((!h.supports_deletion() && page.batch.tiers.is_empty()) || !seen.insert(page.next_cursor.clone())))
        {
            return Err("sync_protocol_invalid".into());
        }
        let returned = page.batch.tiers.len();
        cursor = Some(page.next_cursor.clone());
        let more = page.has_more;
        let metrics = page.metrics;
        let mut result = db(DbAction::TierPage(stream, page, usage_caught_up))?;
        if let DbReply::NeedUsage(page) = result {
            download_pages(transport, h, Some(device), db, progress, downloaded).await?;
            usage_caught_up = true;
            result = db(DbAction::TierPage(stream, page, usage_caught_up))?;
        }
        let DbReply::Count(received) = result else { return Err("sync_protocol_invalid".into()) };
        counts.saved(received, 0, h.supports_deletion() || received < returned, more, metrics, limit);
        progress(ExchangeProgress::StreamDownload {
            stream: channel,
            counts,
        })?;
        if !more {
            return Ok(());
        }
    }
}

async fn exchange_performance<T: Transport>(
    transport: &T,
    h: &Handshake,
    stream: PerformanceStream,
    device: &str,
    db: &mut impl FnMut(DbAction) -> Result<DbReply>,
    progress: &mut impl FnMut(ExchangeProgress) -> Result<()>,
) -> Result<()> {
    let mut uploaded = 0;
    let channel = SyncStream::from(stream);
    loop {
        let DbReply::Performance(mut sent, pending) = db(DbAction::PendingPerformance(stream))?
        else {
            return Err("sync_protocol_invalid".into());
        };
        let total = uploaded + pending;
        progress(ExchangeProgress::StreamUpload {
            stream: channel,
            done: uploaded,
            total,
        })?;
        if sent.is_empty() {
            break;
        }
        let mut ack = transport.push_performance(h, stream, device, &sent).await?;
        if ack.space_id != h.space_id || ack.epoch != h.epoch {
            return Err("sync_reset_required".into());
        }
        sent.sort();
        ack.samples.sort();
        if sent != ack.samples {
            return Err("sync_protocol_invalid".into());
        }
        let count = sent.len();
        db(DbAction::AckPerformance(stream, sent))?;
        uploaded += count;
        progress(ExchangeProgress::StreamUpload {
            stream: channel,
            done: uploaded,
            total,
        })?;
    }
    let mut counts = DownloadProgress::default();
    progress(ExchangeProgress::StreamDownload {
        stream: channel,
        counts,
    })?;
    let DbReply::StreamCursor(mut cursor) = db(DbAction::PerformanceCursor(stream))? else {
        return Err("sync_protocol_invalid".into());
    };
    let mut seen: std::collections::HashSet<_> = cursor.iter().cloned().collect();
    loop {
        let page = transport
            .performance_changes(h, stream, cursor.as_deref())
            .await?;
        if page.batch.space_id != h.space_id || page.batch.epoch != h.epoch {
            return Err("sync_reset_required".into());
        }
        let limit = h.page_limit(STREAM_PAGE);
        if page.batch.samples.len() > limit
            || page.next_cursor.is_empty()
            || page.next_cursor.len() > 4096
            || (page.has_more
                && ((!h.supports_deletion() && page.batch.samples.is_empty()) || !seen.insert(page.next_cursor.clone())))
        {
            return Err("sync_protocol_invalid".into());
        }
        let returned = page.batch.samples.len();
        cursor = Some(page.next_cursor.clone());
        let DbReply::Count(received) = db(DbAction::PerformancePage(
            stream,
            page.batch.samples,
            page.next_cursor,
        ))? else { return Err("sync_protocol_invalid".into()) };
        counts.saved(received, 0, h.supports_deletion() || received < returned, page.has_more, page.metrics, limit);
        progress(ExchangeProgress::StreamDownload {
            stream: channel,
            counts,
        })?;
        if !page.has_more {
            return Ok(());
        }
    }
}

// 上传确认不能推进下载游标；恢复与过滤下载共用计数，每页提交后才计入。
async fn download_pages<T: Transport>(
    transport: &T,
    h: &Handshake,
    local_device: Option<&str>,
    db: &mut impl FnMut(DbAction) -> Result<DbReply>,
    progress: &mut impl FnMut(ExchangeProgress) -> Result<()>,
    downloaded: &mut (usize, usize),
) -> Result<()> {
    let can_filter = h.can_filter();
    let exclude_device_id = local_device.filter(|_| can_filter);
    let mut counts = DownloadProgress::default();
    progress(ExchangeProgress::Downloading {
        records: downloaded.0,
        pages: downloaded.1,
        counts,
    })?;
    let DbReply::DownloadState { mut cursor, .. } = db(DbAction::DownloadState)? else {
        return Err("sync_protocol_invalid".into());
    };
    let mut seen = std::collections::HashSet::new();
    if let Some(c) = &cursor {
        seen.insert(c.clone());
    }
    loop {
        let page = transport
            .changes(h, cursor.as_deref(), exclude_device_id)
            .await?;
        if page.space_id != h.space_id || page.epoch != h.epoch {
            return Err("sync_reset_required".into());
        }
        let limit = h.page_limit(USAGE_PAGE);
        if page.records.len() + page.devices.len() > limit
            || exclude_device_id.is_some_and(|id| page.records.iter().any(|r| r.device_id == id))
            || page.next_cursor.is_empty()
            || page.next_cursor.len() > 4096
            || (page.has_more
                && ((!h.supports_deletion() && exclude_device_id.is_none()
                    && page.records.is_empty()
                    && page.devices.is_empty())
                    || !seen.insert(page.next_cursor.clone())))
        {
            return Err("sync_protocol_invalid".into());
        }
        cursor = Some(page.next_cursor.clone());
        let more = page.has_more;
        let returned = page.records.len();
        let devices = page.devices.len();
        let metrics = page.metrics;
        let DbReply::Count(count) = db(DbAction::Page(
            page,
            exclude_device_id.is_some() || (can_filter && !more),
        ))? else { return Err("sync_protocol_invalid".into()) };
        let filtered = exclude_device_id.is_some() || h.supports_deletion() || count < returned;
        counts.saved(count, devices, filtered, more, metrics, limit);
        downloaded.0 += count;
        downloaded.1 += 1;
        progress(ExchangeProgress::Downloading {
            records: downloaded.0,
            pages: downloaded.1,
            counts,
        })?;
        if !more {
            break;
        }
    }
    Ok(())
}

/// 409 最多恢复一次；本机原始记录保留，清除确认和游标后重新握手。
#[cfg(test)]
async fn exchange_with_recovery<T: Transport>(
    transport: &T,
    profile: &str,
    device: Device,
    db: impl FnMut(DbAction) -> Result<DbReply>,
) -> Result<()> {
    exchange_recovery_progress(transport, profile, device, db, |_| Ok(())).await
}
async fn exchange_recovery_progress<T: Transport>(
    transport: &T,
    profile: &str,
    device: Device,
    mut db: impl FnMut(DbAction) -> Result<DbReply>,
    mut progress: impl FnMut(ExchangeProgress) -> Result<()>,
) -> Result<()> {
    let result =
        exchange_progress(transport, profile, device.clone(), &mut db, &mut progress).await;
    if result.as_ref().err().map(String::as_str) == Some("sync_reset_required") {
        progress(ExchangeProgress::Recovering)?;
        db(DbAction::Reset)?;
        return exchange_progress(transport, profile, device, db, &mut progress).await;
    }
    result
}
pub enum DbAction {
    Prepare(Handshake),
    Reset,
    ResetDownload,
    Pending,
    PendingCount,
    Ack(Vec<WireRecord>),
    DownloadState,
    Page(Page, bool),
    PendingPerformance(PerformanceStream),
    AckPerformance(PerformanceStream, Vec<Sample>),
    PerformanceCursor(PerformanceStream),
    PerformancePage(PerformanceStream, Vec<SourcedSample>, String),
    PendingTiers(TierStream),
    AckTiers(TierStream, Vec<TierFact>),
    TierCursor(TierStream),
    TierPage(TierStream, TierPage, bool),
    Finish,
}
pub enum DbReply {
    Done,
    Pending(Vec<WireRecord>),
    Tiers(Vec<TierFact>, usize),
    NeedUsage(TierPage),
    Performance(Vec<Sample>, usize),
    StreamCursor(Option<String>),
    Count(usize),
    DownloadState {
        cursor: Option<String>,
        exclude_self_ready: bool,
    },
}
pub fn apply_action(s: &mut store::Store, profile: &str, action: DbAction) -> Result<DbReply> {
    match action {
        DbAction::Prepare(h) => {
            s.prepare_profile(profile, &h.space_id, &h.epoch)?;
            s.remove_remote_devices(profile, &h.deleted_device_ids)?;
        }
        DbAction::Reset => s.reset_sync(profile)?,
        DbAction::ResetDownload => s.reset_download(profile)?,
        DbAction::Pending => return Ok(DbReply::Pending(s.pending(profile)?)),
        DbAction::PendingCount => return Ok(DbReply::Count(s.pending_count(profile)?)),
        DbAction::Ack(records) => s.acknowledge(profile, &records)?,
        DbAction::DownloadState => {
            return Ok(DbReply::DownloadState {
                cursor: s.cursor(profile)?,
                exclude_self_ready: s.exclude_self_ready(profile)?,
            })
        }
        DbAction::Page(p, exclude_self_ready) => {
            return s.apply_sync_page(
                profile,
                &p.records,
                &p.devices,
                &p.next_cursor,
                exclude_self_ready,
            ).map(DbReply::Count);
        }
        DbAction::PendingPerformance(stream) => {
            let batch = s.pending_performance(stream, profile)?;
            let pending = if batch.len() == MAX_RECORDS {
                s.pending_performance_count(stream, profile)?
            } else {
                batch.len()
            };
            return Ok(DbReply::Performance(batch, pending));
        }
        DbAction::AckPerformance(stream, samples) => s.acknowledge_performance(stream, profile, &samples)?,
        DbAction::PerformanceCursor(stream) => {
            return Ok(DbReply::StreamCursor(s.performance_cursor(stream, profile)?))
        }
        DbAction::PerformancePage(stream, samples, cursor) => {
            return s.apply_performance(stream, profile, &samples, &cursor).map(DbReply::Count);
        }
        DbAction::PendingTiers(stream) => {
            let batch = s.pending_tiers(profile, stream)?;
            let pending = if batch.len() == MAX_RECORDS {
                s.pending_tier_count(profile, stream)?
            } else {
                batch.len()
            };
            return Ok(DbReply::Tiers(batch, pending));
        }
        DbAction::AckTiers(stream, facts) => s.acknowledge_tiers(profile, stream, &facts)?,
        DbAction::TierCursor(stream) => return Ok(DbReply::StreamCursor(s.tier_cursor(profile, stream)?)),
        DbAction::TierPage(stream, page, usage_caught_up) => {
            return Ok(match s.apply_tiers(profile, stream, &page.batch.tiers, &page.next_cursor, usage_caught_up)? {
                Some(count) => DbReply::Count(count),
                None => DbReply::NeedUsage(page),
            });
        }
        DbAction::Finish => s.finish(profile)?,
    }
    Ok(DbReply::Done)
}

async fn wait_for_round(mut done: RoundReceiver) -> Result<()> {
    loop {
        if let Some(result) = done.borrow().clone() {
            return result;
        }
        done.changed().await.map_err(|_| "sync_task_failed")?;
    }
}

async fn synchronize(app: &AppHandle, trigger: SyncTrigger) -> Result<()> {
    if crate::operations::required() {
        return Err("update_required".into());
    }
    let done = {
        let mut r = runtime().lock().map_err(|_| "sync_lock_failed")?;
        if let Some(done) = r.join() {
            done
        } else {
            let cfg = current()?;
            let interval = settings::read(|s| s.interval_minutes)?;
            let store = read_store_status(&cfg)?;
            if !r.should_sync(
                trigger,
                interval,
                store.last_success,
                chrono::Utc::now().timestamp_millis(),
            ) {
                return Ok(());
            }
            let key = r.begin_progress();
            r.running_store = Some(store);
            let app = app.clone();
            let finished_app = app.clone();
            r.start(
                async move {
                    // 新配置可排队，但旧请求退出前不并发执行另一轮网络交换。
                    let _gate = gate().lock().await;
                    let result = async {
                        checked(key.generation, || Ok(()))?;
                        let _operation = crate::operations::begin()?;
                        sync_round(&app, &cfg, key).await
                    }
                    .await;
                    let result = {
                        let mut r = runtime().lock().map_err(|_| "sync_lock_failed")?;
                        if r.generation != key.generation || r.round_id != key.id {
                            Err("sync_cancelled".into())
                        } else {
                            r.record_result(&result);
                            result
                        }
                    };
                    if result.as_ref().err().map(String::as_str) != Some("sync_cancelled") {
                        audit::log(
                            if result.is_ok() {
                                "codex_usage_sync_ok"
                            } else {
                                "codex_usage_sync_failed"
                            },
                            match &result {
                                Ok(()) => "GPT 用量同步完成".into(),
                                Err(e) => format!("GPT 用量同步失败：{e}"),
                            },
                            None,
                        );
                        // 网络失败时本机采集仍可能已入库，同样通知界面读取存档。
                        notify_changed(&app, "sync");
                    }
                    result
                },
                move || {
                    emit_status(&finished_app);
                },
            )
        }
    };
    emit_status(app);
    wait_for_round(done).await
}
fn local_reporter(
    app: &AppHandle,
    key: RoundKey,
    phase: SyncPhase,
) -> impl FnMut(StageProgress) + '_ {
    let mut last: Option<(StageProgress, Instant)> = None;
    move |detail| {
        let now = Instant::now();
        let complete = matches!(detail, StageProgress::Files { done, total } | StageProgress::Feedback { done, total } if done == total);
        if !complete
            && last.is_some_and(|(prior, at)| {
                prior.same_activity(detail) && now.duration_since(at) < Duration::from_millis(200)
            })
        {
            return;
        }
        last = Some((detail, now));
        let _ = report_progress(app, key, |p| p.stage(phase, Some(detail)));
    }
}

async fn sync_round(app: &AppHandle, cfg: &SyncConfig, key: RoundKey) -> Result<()> {
    report_progress(app, key, |p| {
        p.stage(
            SyncPhase::Scanning,
            Some(StageProgress::Discovering { done: 0 }),
        )
    })?;
    let home = cfg.source_home.clone();
    let scan_app = app.clone();
    let (files, _) = tauri::async_runtime::spawn_blocking(move || {
        codex::collect_sessions_with_progress(
            Some(home),
            local_reporter(&scan_app, key, SyncPhase::Scanning),
        )
    })
    .await
    .map_err(|_| "sync_scan_failed")?;
    let total = files.len();
    report_progress(app, key, |p| {
        p.stage(
            SyncPhase::Storing,
            Some(StageProgress::Files { done: 0, total }),
        )
    })?;
    let write_app = app.clone();
    let profile = cfg.profile()?;
    let write_profile = profile.clone();
    let pending = tauri::async_runtime::spawn_blocking(move || {
        checked(key.generation, || {
            store::with_store(|s| {
                s.ingest_with_progress(files, local_reporter(&write_app, key, SyncPhase::Storing))?;
                s.pending_count(&write_profile)
            })
        })
    })
    .await
    .map_err(|_| "sync_task_failed")??;
    // 本机数据落库即通知图表，不让后续网络交换阻塞本地统计展示。
    checked(key.generation, || {
        {
            let mut r = runtime().lock().map_err(|_| "sync_lock_failed")?;
            if let Some(store) = &mut r.running_store {
                store.pending = pending;
                r.sequence += 1;
            }
        }
        notify_changed(app, "local");
        Ok(())
    })?;
    if !cfg.configured() {
        return Ok(());
    }
    report_progress(app, key, |p| p.stage(SyncPhase::Connecting, None))?;
    let own = device(&cfg)?;
    let transport = HttpTransport::new(&cfg, own.device_id.clone())?;
    exchange_recovery_progress(
        &transport,
        &profile,
        own,
        |a| {
            checked(key.generation, || {
                store::with_store(|s| apply_action(s, &profile, a))
            })
        },
        |event| report_progress(app, key, |p| p.exchange(event)),
    )
    .await
}

#[tauri::command]
pub async fn codex_usage_sync_now(
    app: AppHandle,
    trigger: Option<SyncTrigger>,
) -> Result<SyncStatus> {
    let _operation = crate::operations::begin()?;
    synchronize(&app, trigger.unwrap_or_default()).await?;
    codex_usage_sync_status()
}
#[tauri::command]
pub async fn codex_usage_sync_test(config: ConfigInput) -> Result<Handshake> {
    let _operation = crate::operations::begin()?;
    let cfg = config_from(config, &current()?)?;
    let h = HttpTransport::new(&cfg, device(&cfg)?.device_id)?.handshake().await?;
    h.validate()?;
    Ok(h)
}
pub async fn query(
    days: Option<i64>,
    since_ms: Option<i64>,
    until_ms: Option<i64>,
    require_timestamp: bool,
    home: Option<String>,
    device_ids: Vec<String>,
    scan: bool,
) -> Result<codex::CodexScan> {
    let (cfg, generation) = {
        let r = runtime().lock().map_err(|_| "sync_lock_failed")?;
        (current()?, r.generation)
    };
    tauri::async_runtime::spawn_blocking(move || {
        let (files, roots) = if scan {
            codex::collect_sessions(home.or(Some(cfg.source_home.clone())))
        } else {
            (Vec::new(), Vec::new())
        };
        let count = files.len();
        let profile = cfg.profile()?;
        let range = TimeRange::new(days, since_ms, until_ms).with_required_timestamp(require_timestamp);
        let (records, tiers, performance, model_outputs) = checked(generation, || {
            store::with_store(|s| {
                if scan {
                    s.ingest(files)?;
                }
                Ok((
                    s.records(&profile)?,
                    s.tiers(&profile)?,
                    s.performance_samples(PerformanceStream::Performance, &profile, &range)?,
                    s.performance_samples(PerformanceStream::ModelOutput, &profile, &range)?,
                ))
            })
        })?;
        let (groups, sessions) = store::group_usage_rows(
            records,
            &tiers,
            &device_ids,
            &range,
        );
        let hourly = pricing::hourly_dates_for(since_ms, until_ms.map(|u| u - 1));
        let prices = pricing::load();
        let model_performance = codex::performance::aggregate(performance, model_outputs, &device_ids, &range, &prices);
        let (aggregate, device_breakdown) = price_device_groups(groups, &prices, hourly.as_deref());
        checked(generation, || {
            Ok(codex::CodexScan {
                aggregate,
                device_breakdown,
                model_performance,
                files_scanned: count,
                sessions,
                roots,
                days,
            })
        })
    })
    .await
    .map_err(|_| "sync_scan_failed")?
}

fn price_device_groups(
    groups: std::collections::BTreeMap<Option<String>, Vec<pricing::TokenRow>>,
    prices: &pricing::PricingTable,
    hourly: Option<&[String]>,
) -> (pricing::UsageAggregate, Vec<codex::DeviceUsage>) {
    let price = |rows| pricing::aggregate_and_price_for(rows, prices, hourly);
    let single = groups.len() == 1;
    let mut breakdown = Vec::with_capacity(groups.len());
    let mut all_rows = Vec::new();
    for (device, rows) in groups {
        if !single {
            all_rows.extend_from_slice(&rows);
        }
        let aggregate = price(rows);
        if device.is_some() || aggregate.total_tokens > 0.0 {
            breakdown.push(codex::DeviceUsage::from_aggregate(device, &aggregate));
        }
        if single {
            return (aggregate, breakdown);
        }
    }
    (price(all_rows), breakdown)
}
#[tauri::command]
pub async fn codex_usage_query(
    days: Option<i64>,
    since_ms: Option<i64>,
    until_ms: Option<i64>,
    require_timestamp: Option<bool>,
    device_id: Option<String>,
    device_ids: Option<Vec<String>>,
) -> Result<codex::CodexScan> {
    let _operation = crate::operations::begin()?;
    let selected = device_ids.unwrap_or_else(|| device_id.into_iter().collect());
    query(days, since_ms, until_ms, require_timestamp.unwrap_or(false), None, selected, false).await
}
#[tauri::command]
pub fn codex_usage_devices() -> Result<Vec<DeviceView>> {
    let _operation = crate::operations::begin()?;
    let cfg = current()?;
    let own = device(&cfg)?;
    store::with_store(|s| s.devices(&cfg.profile()?, &own.name))
}
#[tauri::command]
pub fn codex_usage_cache_clear(app: AppHandle, device_id: String) -> Result<usize> {
    let _operation = crate::operations::begin()?;
    let n = {
        let _guard = configuration_gate().lock().map_err(|_| "sync_lock_failed")?;
        let mut r = runtime().lock().map_err(|_| "sync_lock_failed")?;
        let cfg = current()?;
        let n = store::with_store(|s| s.clear_device(&cfg.profile()?, &device_id))?;
        r.invalidate();
        n
    };
    audit::log(
        "codex_usage_cache_clear",
        "清理当前 MAA 的 GPT 设备用量缓存（中心数据保留）".into(),
        None,
    );
    notify_changed(&app, "clear");
    emit_status(&app);
    Ok(n)
}

#[cfg(test)]
#[path = "tests/codex_sync.rs"]
mod tests;
