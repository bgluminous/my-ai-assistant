//! 本机重置和服务端移除远端来源是两种独立操作。
use super::{compact, db_err, random_id, Record, Result, Store};
use rusqlite::{params, Connection, OptionalExtension};

impl Record {
    pub(super) fn after_reset(&self, since: Option<i64>) -> bool {
        let Some(cutoff) = since else { return true };
        let at = match self {
            Self::Session { created_at, .. } => created_at,
            Self::Usage { timestamp_ms, .. } => timestamp_ms,
        };
        at.is_some_and(|ms| ms > cutoff)
    }
}

// 重置只用于当前格式的存档。历史库在升级完成前不允许执行用量操作。
pub(super) fn has_usage(db: &Connection, profile: &str, id: &str) -> Result<bool> {
    db.prepare_cached(
        "SELECT EXISTS(SELECT 1 FROM usage_record r WHERE r.wire=unhex(?1)
        AND (r.local=1 OR EXISTS(SELECT 1 FROM usage_source s JOIN profile_key p ON p.pk=s.profile
        WHERE s.record=r.pk AND p.token=?2)))",
    )
    .map_err(db_err)?
    .query_row(params![id, profile], |row| row.get(0))
    .map_err(db_err)
}

impl Store {
    pub(super) fn reset_time(&self) -> Result<Option<i64>> {
        self.db
            .query_row(
                "SELECT value FROM meta WHERE key='device-reset-ms'",
                [],
                |r| r.get::<_, String>(0),
            )
            .optional()
            .map_err(db_err)?
            .map(|s| s.parse().map_err(|_| "sync_store_version".into()))
            .transpose()
    }

    // 所有同步配置共用本机设备和采集历史，换号必须同时清掉各配置的确认、下载副本和游标。
    pub fn reset_device(&mut self, expected: &str, now: i64) -> Result<String> {
        if !self.compact {
            return Err("storage_upgrade_required".into());
        }
        let next = random_id()?;
        let tx = self.db.transaction().map_err(db_err)?;
        if tx
            .execute(
                "UPDATE meta SET value=?1 WHERE key='device' AND value=?2",
                params![next, expected],
            )
            .map_err(db_err)?
            != 1
        {
            return Err("sync_cancelled".into());
        }
        for (name, _) in compact::TIER_TABLES {
            tx.execute(&format!("DELETE FROM compact_{name}"), [])
                .map_err(db_err)?;
        }
        tx.execute_batch(
            "DELETE FROM usage_source; DELETE FROM usage_ack; DELETE FROM usage_record;
            DELETE FROM sample_source; DELETE FROM sample_ack; DELETE FROM sample;
            DELETE FROM devices; DELETE FROM profiles; DELETE FROM local_sources;
            DELETE FROM profile_key; DELETE FROM device_key;
            DELETE FROM meta WHERE key LIKE 'download-mode:%' OR key LIKE '%-cursor:%';",
        )
        .map_err(db_err)?;
        tx.execute(
            "INSERT INTO meta VALUES ('device-reset-ms',?1)
            ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            [now.to_string()],
        )
        .map_err(db_err)?;
        tx.commit().map_err(db_err)?;
        Ok(next)
    }

    // 握手返回已删除 ID。只摘除当前账户的远端来源，不能重置同步进度或删除同内容的本机记录。
    pub fn remove_remote_devices(&mut self, profile: &str, ids: &[String]) -> Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        if !self.compact {
            return Err("storage_upgrade_required".into());
        }
        let own = self.device_id()?;
        if ids.contains(&own) {
            return Err("sync_device_deleted".into());
        }
        let tx = self.db.transaction().map_err(db_err)?;
        let mut removed = 0;
        for id in ids {
            tx.execute(
                "DELETE FROM devices WHERE profile=?1 AND id=?2",
                params![profile, id],
            )
            .map_err(db_err)?;
            // 来源还在时才能区分本次失去最后一个来源的记录和用量尚未到达的档位。
            // 逐台处理，多个设备共享的记录只会在最后一个来源被移除时命中。
            for table in ["compact_remote_tiers", "compact_remote_tier_samples"] {
                tx.prepare_cached(&format!(
                    "DELETE FROM {table} WHERE profile=(SELECT pk FROM profile_key WHERE token=?1)
                     AND wire IN (
                        SELECT r.wire FROM usage_source s JOIN usage_record r ON r.pk=s.record
                        WHERE s.profile=(SELECT pk FROM profile_key WHERE token=?1)
                          AND s.device=(SELECT pk FROM device_key WHERE token=?2)
                          AND r.local=0 AND NOT EXISTS (
                            SELECT 1 FROM usage_source other WHERE other.record=s.record
                            AND other.profile=s.profile AND other.device<>s.device))"
                ))
                .map_err(db_err)?
                .execute(params![profile, id])
                .map_err(db_err)?;
            }
            // 直接按联合主键删除来源。两种性能样本共用 sample_source。
            for table in ["usage_source", "sample_source"] {
                removed += tx
                    .prepare_cached(&format!(
                        "DELETE FROM {table} WHERE profile=(SELECT pk FROM profile_key WHERE token=?1)
                         AND device=(SELECT pk FROM device_key WHERE token=?2)"
                    ))
                    .map_err(db_err)?
                    .execute(params![profile, id])
                    .map_err(db_err)?;
            }
        }
        if removed > 0 {
            compact::prune(&tx)?;
        }
        tx.commit().map_err(db_err)
    }
}
