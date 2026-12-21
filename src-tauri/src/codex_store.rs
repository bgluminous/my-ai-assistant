//! GPT 用量存档与 v1 线格式。原日志路径只用于本地旧日志身份表，不进入同步记录。
use crate::{codex::ParsedFile, pricing::TokenRow, session_scan::TimeRange};
#[path = "codex_store_tiers.rs"]
mod tiers;
#[path = "codex_store_performance.rs"]
mod performance;
#[path = "codex_store_compact.rs"]
pub(crate) mod compact;
#[path = "storage/migration.rs"]
pub(crate) mod migration;
#[path = "storage/checkpoint.rs"]
mod checkpoint;
#[path = "storage/cache.rs"]
mod cache;
#[path = "storage/device.rs"]
mod device;
pub(crate) use cache::close_store;
pub use cache::with_store;
#[cfg(test)]
pub(crate) use cache::StoreCache;
use crate::codex::tier::{ObservedTiers, Tier};
use chrono::{DateTime, Utc};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap};
pub use tiers::{TierFact, TierStream};

pub const MAX_RECORDS: usize = 500;
pub const MAX_BYTES: usize = 1_048_576;
const MAX_TOKEN: u64 = 9_007_199_254_740_991;
pub type Result<T> = std::result::Result<T, String>;

pub fn hash(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
pub fn random_id() -> Result<String> {
    let mut bytes = [0u8; 16];
    getrandom::getrandom(&mut bytes).map_err(|_| "sync_random_failed")?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// v1 的同步白名单；不加入路径、对话、凭据或价格。跨语言哈希向量见 tests/codex_store.rs。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
pub enum Record {
    #[serde(rename_all = "camelCase")]
    Session {
        session_id: String,
        forked_from_id: Option<String>,
        created_at: Option<i64>,
    },
    #[serde(rename_all = "camelCase")]
    Usage {
        session_id: String,
        timestamp_ms: Option<i64>,
        model: String,
        // 输入不含缓存；输出已含推理 Token，不能再次累加推理值。
        input_tokens: u64,
        cache_read_tokens: u64,
        output_tokens: u64,
        // 原日志累计快照：[input, cached_input, output, reasoning_output, total]，不得重算。
        total_usage: Option<[u64; 5]>,
        // 有累计快照时为 0；否则区分内容相同但确实重复发生的事件。
        occurrence: u32,
    },
}

impl Record {
    pub fn session_id(&self) -> &str {
        match self {
            Self::Session { session_id, .. } | Self::Usage { session_id, .. } => session_id,
        }
    }
    /// v1 哈希固定为下列有序数组的紧凑 UTF-8 JSON：整数、无 BOM 或换行、不转义斜杠与非 ASCII。
    /// 字符串不归一化，未知值保留 null；设备不参与哈希，相同内容的来源另外保存。
    pub fn id(&self) -> String {
        let value = match self {
            Self::Session {
                session_id,
                forked_from_id,
                created_at,
            } => json!([1, "session", session_id, forked_from_id, created_at]),
            Self::Usage {
                session_id,
                timestamp_ms,
                model,
                input_tokens,
                cache_read_tokens,
                output_tokens,
                total_usage,
                occurrence,
            } => json!([
                1,
                "usage",
                session_id,
                timestamp_ms,
                model,
                input_tokens,
                cache_read_tokens,
                output_tokens,
                total_usage,
                occurrence
            ]),
        };
        hash(value.to_string().as_bytes())
    }
    pub fn validate(&self) -> Result<()> {
        let string_ok =
            |s: &str| !s.trim().is_empty() && s.len() <= 512 && !s.chars().any(char::is_control);
        let time_ok = |t: &Option<i64>| {
            t.is_none_or(|ms| ms >= 0 && DateTime::from_timestamp_millis(ms).is_some())
        };
        if !string_ok(self.session_id()) {
            return Err("sync_invalid_record".into());
        }
        let valid = match self {
            Self::Session {
                forked_from_id,
                created_at,
                ..
            } => forked_from_id.as_deref().is_none_or(string_ok) && time_ok(created_at),
            Self::Usage {
                timestamp_ms,
                model,
                input_tokens,
                cache_read_tokens,
                output_tokens,
                total_usage,
                occurrence,
                ..
            } => {
                time_ok(timestamp_ms)
                    && string_ok(model)
                    && [*input_tokens, *cache_read_tokens, *output_tokens]
                        .iter()
                        .all(|n| *n <= MAX_TOKEN)
                    && total_usage
                        .as_ref()
                        .is_none_or(|a| a.iter().all(|n| *n <= MAX_TOKEN) && *occurrence == 0)
            }
        };
        if valid {
            Ok(())
        } else {
            Err("sync_invalid_record".into())
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WireRecord {
    pub record_id: String,
    pub record: Record,
}
impl WireRecord {
    #[cfg(test)]
    pub fn new(record: Record) -> Self {
        Self {
            record_id: record.id(),
            record,
        }
    }
    pub fn validate(&self) -> Result<()> {
        self.record.validate()?;
        if self.record_id != self.record.id() {
            return Err("sync_invalid_record".into());
        }
        Ok(())
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RemoteRecord {
    pub device_id: String,
    pub item: WireRecord,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Device {
    pub device_id: String,
    pub name: String,
}
impl Device {
    pub fn validate(&self) -> Result<()> {
        if self.device_id.len() != 32
            || !self
                .device_id
                .bytes()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
            || self.name.trim().is_empty()
            || self.name.len() > 128
            || self.name.chars().any(char::is_control)
        {
            return Err("sync_invalid_device".into());
        }
        Ok(())
    }
}
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceView {
    pub device_id: String,
    pub name: String,
    pub local: bool,
    pub events: usize,
}

pub struct Store {
    pub db: Connection,
    compact: bool,
}

// 附加状态留在既有 meta 表，旧客户端仍可打开 schema 1 的存档。
fn save_download_mode(db: &Connection, profile: &str, exclude_self_ready: bool) -> Result<()> {
    let key = format!("download-mode:{profile}");
    if exclude_self_ready {
        db.execute(
            "INSERT INTO meta VALUES (?1,'exclude-self') ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            [&key],
        ).map_err(db_err)?;
    } else {
        db.execute("DELETE FROM meta WHERE key=?1", [&key])
            .map_err(db_err)?;
    }
    Ok(())
}

impl Store {
    pub fn init(mut db: Connection) -> Result<Self> {
        db.busy_timeout(std::time::Duration::from_secs(5))
            .map_err(db_err)?;
        let mut version = compact::version(&db)?;
        if version.is_none() {
            db.execute_batch("PRAGMA journal_mode=WAL")
                .map_err(db_err)?;
            let tx = db
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                .map_err(db_err)?;
            version = compact::version(&tx)?;
            if version.is_none() {
                compact::register(&tx)?;
                compact::create(&tx)?;
                tx.execute("INSERT INTO meta VALUES ('device',?1)", [random_id()?])
                    .map_err(db_err)?;
                version = Some("2".into());
            }
            tx.commit().map_err(db_err)?;
        }
        match version.as_deref() {
            Some("2") => {
                db.execute_batch(
                    "PRAGMA foreign_keys=ON; PRAGMA mmap_size=268435456;
                    PRAGMA journal_size_limit=4194304; PRAGMA wal_autocheckpoint=8192;",
                )
                .map_err(db_err)?;
                compact::ensure_wal(&db)?;
                compact::register(&db)?;
                return Ok(Self { db, compact: true });
            }
            Some("1") => Err("storage_upgrade_required".into()),
            _ => Err("sync_store_version".into()),
        }
    }

    #[cfg(test)]
    pub(crate) fn legacy(db: Connection) -> Result<Self> {
        db.execute_batch("PRAGMA journal_mode=WAL;
            CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS local_sources (path TEXT PRIMARY KEY, session_id TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS local_records (id TEXT PRIMARY KEY, body TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS profiles (id TEXT PRIMARY KEY, space TEXT, epoch TEXT, cursor TEXT, success INTEGER);
            CREATE TABLE IF NOT EXISTS acks (profile TEXT NOT NULL, id TEXT NOT NULL, PRIMARY KEY(profile,id));
            CREATE TABLE IF NOT EXISTS remote_records (profile TEXT NOT NULL, device TEXT NOT NULL, id TEXT NOT NULL, body TEXT NOT NULL, PRIMARY KEY(profile,device,id));
            CREATE TABLE IF NOT EXISTS devices (profile TEXT NOT NULL, id TEXT NOT NULL, name TEXT NOT NULL, PRIMARY KEY(profile,id));").map_err(db_err)?;
        let version: Option<String> = db
            .query_row("SELECT value FROM meta WHERE key='schema'", [], |r| {
                r.get(0)
            })
            .optional()
            .map_err(db_err)?;
        if version.as_deref().is_some_and(|v| v != "1") {
            return Err("sync_store_version".into());
        }
        tiers::init(&db)?;
        performance::init(&db)?;
        db.execute("INSERT OR IGNORE INTO meta VALUES ('schema','1')", [])
            .map_err(db_err)?;
        let id = random_id()?;
        db.execute("INSERT OR IGNORE INTO meta VALUES ('device',?1)", [&id])
            .map_err(db_err)?;
        Ok(Self { db, compact: false })
    }
    pub fn device_id(&self) -> Result<String> {
        self.db
            .query_row("SELECT value FROM meta WHERE key='device'", [], |r| {
                r.get(0)
            })
            .map_err(db_err)
    }
    pub fn ingest(&mut self, files: Vec<(String, ParsedFile)>) -> Result<usize> {
        self.ingest_with_progress(files, |_| {})
    }

    pub fn ingest_with_progress(
        &mut self,
        files: Vec<(String, ParsedFile)>,
        mut report: impl FnMut(crate::codex_sync::StageProgress),
    ) -> Result<usize> {
        use crate::codex_sync::StageProgress;
        let total = files.len();
        let device = self.device_id()?;
        let since = self.reset_time()?;
        let tx = self.db.transaction().map_err(db_err)?;
        let mut added = 0;
        for (index, (path, mut file)) in files.into_iter().enumerate() {
            if let Some(t) = since {
                file.performance.retain(|v| v.sample.timestamp_ms > t);
                file.rows.retain(|r| r.ts.is_some_and(|v| v.timestamp_millis() > t));
            }
            performance::archive(&tx, file.performance)?;
            if since.is_some() && file.rows.is_empty() {
                report(StageProgress::Files { done: index + 1, total });
                continue;
            }
            let id = match file.thread_id {
                Some(id) => id,
                None => {
                    let fresh = format!("legacy:{device}:{}", random_id()?);
                    tx.execute(
                        "INSERT OR IGNORE INTO local_sources VALUES (?1,?2)",
                        params![path, fresh],
                    )
                    .map_err(db_err)?;
                    tx.query_row(
                        "SELECT session_id FROM local_sources WHERE path=?1",
                        [&path],
                        |r| r.get(0),
                    )
                    .map_err(db_err)?
                }
            };
            // 用量行已在文件入口过滤，会话创建时间需单独判断。
            let session = Record::Session {
                session_id: id.clone(),
                forked_from_id: file.forked_from_id,
                created_at: file.created.map(|t| t.timestamp_millis()),
            };
            let mut records = Vec::with_capacity(file.rows.len() + 1);
            if session.after_reset(since) {
                records.push((session, Default::default()));
            }
            let mut occurrences = HashMap::<String, u32>::new();
            for row in file.rows {
                let numbers = [row.row.input, row.row.cache_read, row.row.output];
                if numbers.iter().any(|n| {
                    !n.is_finite() || *n < 0.0 || *n > MAX_TOKEN as f64 || n.fract() != 0.0
                }) {
                    continue;
                }
                let total = row
                    .key
                    .map(|k| [k.input, k.cached, k.output, k.reasoning, k.total]);
                if total.is_some_and(|a| a.iter().any(|n| *n < 0 || *n as u64 > MAX_TOKEN)) {
                    continue;
                }
                let mut record = Record::Usage {
                    session_id: id.clone(),
                    timestamp_ms: row.ts.map(|t| t.timestamp_millis()),
                    model: row.row.model,
                    input_tokens: numbers[0] as u64,
                    cache_read_tokens: numbers[1] as u64,
                    output_tokens: numbers[2] as u64,
                    total_usage: total.map(|a| a.map(|n| n as u64)),
                    occurrence: 0,
                };
                if total.is_none() {
                    let n = occurrences.entry(record.id()).or_default();
                    if let Record::Usage { occurrence, .. } = &mut record {
                        *occurrence = *n;
                    }
                    *n += 1;
                }
                records.push((record, row.attribution.tiers));
            }
            let mut compact_rows = Vec::with_capacity(records.len());
            for (record, tiers) in records {
                if record.validate().is_err() {
                    continue;
                }
                let record_id = record.id();
                tiers::archive(&tx, &record_id, tiers)?;
                let body = serde_json::to_string(&record).map_err(json_err)?;
                if self.compact {
                    compact_rows.push((record_id, body));
                } else {
                    added += tx
                        .prepare_cached("INSERT OR IGNORE INTO local_records VALUES (?1,?2)")
                        .map_err(db_err)?
                        .execute(params![record_id, body])
                        .map_err(db_err)?;
                }
            }
            added += compact::archive_local_records(&tx, &compact_rows)?;
            report(StageProgress::Files { done: index + 1, total });
        }
        report(StageProgress::Saving);
        tx.commit().map_err(db_err)?;
        Ok(added)
    }
    pub fn pending(&self, profile: &str) -> Result<Vec<WireRecord>> {
        let sql = if self.compact {
            format!("WITH pending(pk) AS MATERIALIZED (SELECT r.pk {})
            SELECT lower(hex(r.wire)),r.body FROM pending p CROSS JOIN usage_record r ON r.pk=p.pk ORDER BY r.wire LIMIT 500", compact::PENDING)
        } else {
            "SELECT id,body FROM local_records WHERE NOT EXISTS (SELECT 1 FROM acks WHERE profile=?1 AND acks.id=local_records.id) ORDER BY id LIMIT 500".into()
        };
        let mut stmt = self.db.prepare(&sql).map_err(db_err)?;
        let rows = stmt
            .query_map([profile], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })
            .map_err(db_err)?;
        rows.map(|r| {
            let (record_id, body) = r.map_err(db_err)?;
            Ok(WireRecord {
                record_id,
                record: serde_json::from_str(&body).map_err(json_err)?,
            })
        })
        .collect()
    }
    pub fn pending_count(&self, profile: &str) -> Result<usize> {
        if self.compact {
            return self
                .db
                .query_row(
                    &format!("SELECT count(*) {}", compact::PENDING),
                    [profile],
                    |r| r.get::<_, i64>(0),
                )
                .map(|n| n as usize)
                .map_err(db_err);
        }
        self.db.query_row("SELECT count(*) FROM local_records WHERE NOT EXISTS (SELECT 1 FROM acks WHERE profile=?1 AND acks.id=local_records.id)", [profile], |r| r.get::<_, i64>(0)).map(|n| n as usize).map_err(db_err)
    }
    pub fn prepare_profile(&mut self, profile: &str, space: &str, epoch: &str) -> Result<()> {
        let old: Option<(Option<String>, Option<String>)> = self
            .db
            .query_row(
                "SELECT space,epoch FROM profiles WHERE id=?1",
                [profile],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(db_err)?;
        if old == Some((Some(space.into()), Some(epoch.into()))) {
            return Ok(());
        }
        let tx = self.db.transaction().map_err(db_err)?;
        tx.execute("DELETE FROM acks WHERE profile=?1", [profile])
            .map_err(db_err)?;
        save_download_mode(&tx, profile, false)?;
        tiers::reset(&tx, profile)?;
        performance::reset(&tx, profile)?;
        // 空间身份变化不得把旧空间缓存混入新空间。单纯服务重建则保留历史，重新确认本机记录。
        if old
            .as_ref()
            .is_some_and(|(s, _)| s.as_deref() != Some(space))
        {
            tiers::clear_space(&tx, profile)?;
            performance::clear_space(&tx, profile)?;
            tx.execute("DELETE FROM remote_records WHERE profile=?1", [profile])
                .map_err(db_err)?;
            tx.execute("DELETE FROM devices WHERE profile=?1", [profile])
                .map_err(db_err)?;
        }
        if self.compact && old.is_some() { compact::prune(&tx)?; }
        tx.execute("INSERT INTO profiles VALUES (?1,?2,?3,NULL,NULL) ON CONFLICT(id) DO UPDATE SET space=excluded.space,epoch=excluded.epoch,cursor=NULL,success=NULL", params![profile, space, epoch]).map_err(db_err)?;
        tx.commit().map_err(db_err)
    }
    pub fn acknowledge(&mut self, profile: &str, items: &[WireRecord]) -> Result<()> {
        let tx = self.db.transaction().map_err(db_err)?;
        if self.compact {
            compact::acknowledge(&tx, profile, items)?;
            return tx.commit().map_err(db_err);
        }
        for item in items {
            tx.execute(
                "INSERT OR IGNORE INTO acks VALUES (?1,?2)",
                params![profile, item.record_id],
            )
            .map_err(db_err)?;
        }
        tx.commit().map_err(db_err)
    }
    pub fn cursor(&self, profile: &str) -> Result<Option<String>> {
        self.db
            .query_row("SELECT cursor FROM profiles WHERE id=?1", [profile], |r| {
                r.get(0)
            })
            .optional()
            .map(|v| v.flatten())
            .map_err(db_err)
    }
    pub fn success(&self, profile: &str) -> Result<Option<i64>> {
        self.db
            .query_row("SELECT success FROM profiles WHERE id=?1", [profile], |r| {
                r.get(0)
            })
            .optional()
            .map(|v| v.flatten())
            .map_err(db_err)
    }
    pub fn exclude_self_ready(&self, profile: &str) -> Result<bool> {
        self.db
            .query_row(
                "SELECT value='exclude-self' FROM meta WHERE key=?1",
                [format!("download-mode:{profile}")],
                |r| r.get(0),
            )
            .optional()
            .map(|ready| ready.unwrap_or(false))
            .map_err(db_err)
    }
    /// 能力降级只重置下载，不丢弃已持久化的上传确认。
    pub fn reset_download(&mut self, profile: &str) -> Result<()> {
        let tx = self.db.transaction().map_err(db_err)?;
        save_download_mode(&tx, profile, false)?;
        tx.execute("UPDATE profiles SET cursor=NULL WHERE id=?1", [profile])
            .map_err(db_err)?;
        tx.commit().map_err(db_err)
    }
    pub fn finish(&self, profile: &str) -> Result<()> {
        self.db
            .execute(
                "UPDATE profiles SET success=?2 WHERE id=?1",
                params![profile, Utc::now().timestamp_millis()],
            )
            .map(|_| ())
            .map_err(db_err)
    }
    pub fn reset_sync(&mut self, profile: &str) -> Result<()> {
        let tx = self.db.transaction().map_err(db_err)?;
        tiers::reset(&tx, profile)?;
        performance::reset(&tx, profile)?;
        tx.execute("DELETE FROM acks WHERE profile=?1", [profile])
            .map_err(db_err)?;
        if self.compact { compact::prune(&tx)?; }
        save_download_mode(&tx, profile, false)?;
        tx.execute("UPDATE profiles SET cursor=NULL WHERE id=?1", [profile])
            .map_err(db_err)?;
        tx.commit().map_err(db_err)
    }
    #[cfg(test)]
    pub fn apply_page(
        &mut self,
        profile: &str,
        records: &[RemoteRecord],
        devices: &[Device],
        cursor: &str,
    ) -> Result<usize> {
        self.apply_sync_page(profile, records, devices, cursor, false)
    }
    pub fn apply_sync_page(
        &mut self,
        profile: &str,
        records: &[RemoteRecord],
        devices: &[Device],
        cursor: &str,
        exclude_self_ready: bool,
    ) -> Result<usize> {
        // 先验证整页，再开事务；畸形页不能推进游标或留下半页数据。
        for d in devices {
            d.validate()?;
        }
        for r in records {
            r.item.validate()?;
            Device {
                device_id: r.device_id.clone(),
                name: "device".into(),
            }
            .validate()?;
        }
        // 内容相同也保留每台设备的来源；记录、设备和游标同一事务提交，失败后可重读本页。
        let since = self.reset_time()?;
        let tx = self.db.transaction().map_err(db_err)?;
        // 进度按通过重置时间过滤的接收条数统计。重放旧页仍需提交检查点。
        let mut received = 0;
        let mut by_device = BTreeMap::<&str, Vec<(String, String)>>::new();
        for r in records {
            if !r.item.record.after_reset(since) {
                continue;
            }
            received += 1;
            if self.compact {
                by_device.entry(&r.device_id).or_default().push((
                    r.item.record_id.clone(),
                    serde_json::to_string(&r.item.record).map_err(json_err)?,
                ));
                continue;
            }
            tx.execute(
                "INSERT OR IGNORE INTO remote_records VALUES (?1,?2,?3,?4)",
                params![
                    profile,
                    r.device_id,
                    r.item.record_id,
                    serde_json::to_string(&r.item.record).map_err(json_err)?
                ],
            )
            .map_err(db_err)?;
        }
        if !by_device.is_empty() {
            let pk = compact::intern(&tx, false, profile)?;
            for (device, batch) in by_device {
                let dk = compact::intern(&tx, true, device)?;
                compact::receive_records(&tx, &batch, pk, dk)?;
            }
        }
        for d in devices {
            tx.execute("INSERT INTO devices VALUES (?1,?2,?3) ON CONFLICT(profile,id) DO UPDATE SET name=excluded.name", params![profile,d.device_id,d.name]).map_err(db_err)?;
        }
        tx.execute(
            "UPDATE profiles SET cursor=?2 WHERE id=?1",
            params![profile, cursor],
        )
        .map_err(db_err)?;
        save_download_mode(&tx, profile, exclude_self_ready)?;
        tx.commit().map_err(db_err)?;
        Ok(received)
    }
    pub fn records(&self, profile: &str) -> Result<Vec<(String, WireRecord)>> {
        let own = self.device_id()?;
        let sql = if self.compact {
            compact::VISIBLE
        } else {
            "SELECT ?2,id,body FROM local_records UNION SELECT device,id,body FROM remote_records WHERE profile=?1"
        };
        let mut stmt = self.db.prepare(sql).map_err(db_err)?;
        let rows = stmt
            .query_map(params![profile, own], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })
            .map_err(db_err)?;
        rows.map(|r| {
            let (device, record_id, body) = r.map_err(db_err)?;
            Ok((
                device,
                WireRecord {
                    record_id,
                    record: serde_json::from_str(&body).map_err(json_err)?,
                },
            ))
        })
        .collect()
    }
    pub fn devices(&self, profile: &str, name: &str) -> Result<Vec<DeviceView>> {
        let own = self.device_id()?;
        let mut names = BTreeMap::new();
        let mut stmt = self
            .db
            .prepare("SELECT id,name FROM devices WHERE profile=?1")
            .map_err(db_err)?;
        for r in stmt
            .query_map([profile], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })
            .map_err(db_err)?
        {
            let (id, name) = r.map_err(db_err)?;
            names.insert(id, name);
        }
        names.insert(own.clone(), name.into());
        let mut events: HashMap<String, BTreeSet<String>> = HashMap::new();
        for (d, r) in self.records(profile)? {
            names
                .entry(d.clone())
                .or_insert_with(|| format!("MAA-{}", &d[..8.min(d.len())]));
            if matches!(r.record, Record::Usage { .. }) {
                events.entry(d).or_default().insert(r.record_id);
            }
        }
        Ok(names
            .into_iter()
            .map(|(device_id, name)| DeviceView {
                local: device_id == own,
                events: events.get(&device_id).map_or(0, BTreeSet::len),
                device_id,
                name,
            })
            .collect())
    }
    pub fn clear_device(&mut self, profile: &str, device: &str) -> Result<usize> {
        let own = self.device_id()?;
        let tx = self.db.transaction().map_err(db_err)?;
        let removed = if self.compact {
            let n = compact::clear_device(&tx, profile, device, device == own)?;
            tiers::rewind(&tx, profile)?;
            for stream in crate::codex::performance::Stream::ALL {
                performance::rewind(&tx, profile, stream)?;
            }
            n
        } else {
            let mut removed = tx.execute("DELETE FROM remote_records WHERE profile=?1 AND device=?2 AND json_extract(body,'$.kind')='usage'",params![profile,device]).map_err(db_err)?;
            if device == own {
                removed += tx.execute("DELETE FROM local_records WHERE json_extract(body,'$.kind')='usage' AND id IN (SELECT id FROM acks WHERE profile=?1)",[profile]).map_err(db_err)?;
            }
            tiers::clear_device(&tx, profile, device == own)?;
            performance::clear_device(&tx, profile, device, device == own)?;
            removed
        };
        // 保留会话关系和未上传明细。下次同步从头重放，不能跳过刚被清理的历史。
        save_download_mode(&tx, profile, false)?;
        tx.execute("UPDATE profiles SET cursor=NULL WHERE id=?1", [profile])
            .map_err(db_err)?;
        tx.commit().map_err(db_err)?;
        Ok(removed)
    }
}

fn db_err(e: rusqlite::Error) -> String {
    format!("sync_store_failed: {e}")
}
fn json_err(_: serde_json::Error) -> String {
    "sync_invalid_record".into()
}

/// 全量关系图先确定规范事件与全部来源，再按所选设备划分互斥分项。None 表示多台所选设备共有。
pub fn group_usage_rows(
    records: Vec<(String, WireRecord)>,
    tiers: &HashMap<String, ObservedTiers>,
    selected: &[String],
    range: &TimeRange,
) -> (BTreeMap<Option<String>, Vec<TokenRow>>, usize) {
    let selected: BTreeSet<&String> = selected.iter().collect();
    let mut sessions = BTreeMap::<String, (Option<String>, Option<i64>)>::new();
    for (_, r) in &records {
        if let Record::Session {
            session_id,
            forked_from_id,
            created_at,
        } = &r.record
        {
            let entry = sessions.entry(session_id.clone()).or_default();
            if let Some(parent) = forked_from_id {
                if entry.0.as_ref().is_none_or(|p| parent < p) {
                    entry.0 = Some(parent.clone());
                }
            }
            if let Some(created) = created_at {
                if entry.1.is_none_or(|t| *created < t) {
                    entry.1 = Some(*created);
                }
            }
        }
    }
    // 缓存完整谱系，深分叉不截断；引用环统一使用环内最小 ID，环外子节点仍归于该根。
    let mut lineages = HashMap::<String, (String, usize)>::new();
    for (_, r) in &records {
        let mut current = r.record.session_id().to_string();
        let mut path = Vec::<String>::new();
        let mut positions = HashMap::<String, usize>::new();
        let (root, mut depth) = loop {
            if let Some(known) = lineages.get(&current) {
                break known.clone();
            }
            if let Some(&start) = positions.get(&current) {
                let root = path[start..].iter().min().unwrap().clone();
                for id in path.drain(start..) {
                    lineages.insert(id, (root.clone(), 0));
                }
                break (root, 0);
            }
            let Some(parent) = sessions.get(&current).and_then(|s| s.0.as_ref()) else {
                lineages.insert(current.clone(), (current.clone(), 0));
                break (current, 0);
            };
            positions.insert(current.clone(), path.len());
            path.push(current);
            current = parent.clone();
        };
        for id in path.into_iter().rev() {
            depth += 1;
            lineages.insert(id, (root.clone(), depth));
        }
    }
    let lineage = |id: &str| &lineages[id];
    let mut events: Vec<_> = records
        .into_iter()
        .filter(|(_, r)| matches!(r.record, Record::Usage { .. }))
        .collect();
    events.sort_by_key(|(d, r)| {
        let id = r.record.session_id();
        let time = match &r.record {
            Record::Usage { timestamp_ms, .. } => *timestamp_ms,
            _ => None,
        };
        (
            lineage(id).1,
            sessions.get(id).and_then(|s| s.1).unwrap_or(i64::MAX),
            time.unwrap_or(i64::MAX),
            r.record_id.clone(),
            d.clone(),
        )
    });
    struct CanonicalUsage {
        row: TokenRow,
        devices: BTreeSet<String>,
        session_id: String,
        tiers: ObservedTiers,
    }
    let mut canonical = BTreeMap::<String, CanonicalUsage>::new();
    for (d, r) in events {
        if let Record::Usage {
            session_id,
            timestamp_ms,
            model,
            input_tokens,
            cache_read_tokens,
            output_tokens,
            total_usage,
            ..
        } = r.record
        {
            let observations = tiers.get(&r.record_id);
            let key = total_usage
                .map(|t| format!("{}:{t:?}", lineage(&session_id).0))
                .unwrap_or(r.record_id);
            let event = canonical.entry(key).or_insert_with(|| CanonicalUsage {
                row: TokenRow {
                    model,
                    input: input_tokens as f64,
                    cache_read: cache_read_tokens as f64,
                    output: output_tokens as f64,
                    cache_write: 0.0,
                    actual_cents: 0.0,
                    timestamp_ms,
                },
                devices: BTreeSet::new(),
                session_id,
                tiers: ObservedTiers::default(),
            });
            event.devices.insert(d);
            if let Some(observed) = observations {
                event.tiers.merge(*observed);
            }
        }
    }
    let mut groups = BTreeMap::<Option<String>, Vec<TokenRow>>::new();
    let mut selected_sessions = BTreeSet::new();
    for CanonicalUsage {
        mut row,
        devices,
        session_id,
        tiers,
    } in canonical.into_values()
    {
        if !range.contains(row.timestamp_ms.and_then(DateTime::from_timestamp_millis)) {
            continue;
        }
        let mut matched = devices
            .into_iter()
            .filter(|d| selected.is_empty() || selected.contains(d));
        let Some(first) = matched.next() else {
            continue;
        };
        let device = if matched.next().is_some() {
            None
        } else {
            Some(first)
        };
        row.model = Tier::model(&row.model, tiers.resolved());
        groups.entry(device).or_default().push(row);
        selected_sessions.insert(session_id);
    }
    (groups, selected_sessions.len())
}

#[cfg(test)]
pub fn aggregate_rows(
    records: Vec<(String, WireRecord)>,
    device: Option<&str>,
    range: &TimeRange,
) -> (Vec<TokenRow>, usize) {
    let selected = device.map(str::to_owned);
    let (groups, sessions) = group_usage_rows(records, &HashMap::new(), selected.as_slice(), range);
    (groups.into_values().flatten().collect(), sessions)
}

#[cfg(test)]
#[path = "tests/codex_store.rs"]
mod tests;
