use super::{db_err, Result, Store, MAX_RECORDS};
use crate::codex::tier::{ObservedTiers, Tier};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TierFact {
    pub record_id: String,
    pub tier: Tier,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TierStream {
    Legacy,
    Sampling,
}

impl TierStream {
    const ALL: [Self; 2] = [Self::Legacy, Self::Sampling];

    fn tables(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Self::Legacy => ("local_tiers", "remote_tiers", "tier_acks"),
            Self::Sampling => (
                "local_tier_samples",
                "remote_tier_samples",
                "tier_sample_acks",
            ),
        }
    }

    fn cursor_key(self, profile: &str) -> String {
        let key = match self {
            Self::Legacy => "tier-cursor",
            Self::Sampling => "tier-sample-cursor",
        };
        format!("{key}:{profile}")
    }
}

#[cfg(test)]
pub(super) fn init(db: &Connection) -> Result<()> {
    for stream in TierStream::ALL {
        let (local, remote, acks) = stream.tables();
        db.execute_batch(&format!("CREATE TABLE IF NOT EXISTS {local}(id TEXT NOT NULL,tier TEXT NOT NULL,PRIMARY KEY(id,tier));
            CREATE TABLE IF NOT EXISTS {acks}(profile TEXT NOT NULL,id TEXT NOT NULL,tier TEXT NOT NULL,PRIMARY KEY(profile,id,tier));
            CREATE TABLE IF NOT EXISTS {remote}(profile TEXT NOT NULL,id TEXT NOT NULL,tier TEXT NOT NULL,PRIMARY KEY(profile,id,tier));")).map_err(db_err)?;
    }
    Ok(())
}

pub(super) fn archive(db: &Connection, id: &str, observed: ObservedTiers) -> Result<()> {
    for tier in observed.iter() {
        // The original stream carries concrete values for readers without sampling support.
        if tier != Tier::Unknown {
            db.execute(
                "INSERT OR IGNORE INTO local_tiers(id,tier) VALUES (?1,?2)",
                params![id, tier.as_str()],
            )
            .map_err(db_err)?;
        }
        if observed.sampled {
            db.execute(
                "INSERT OR IGNORE INTO local_tier_samples(id,tier) VALUES (?1,?2)",
                params![id, tier.as_str()],
            )
            .map_err(db_err)?;
        }
    }
    Ok(())
}

pub(super) fn rewind(db: &Connection, profile: &str) -> Result<()> {
    for stream in TierStream::ALL {
        db.execute(
            "DELETE FROM meta WHERE key=?1",
            [stream.cursor_key(profile)],
        )
        .map_err(db_err)?;
    }
    Ok(())
}

pub(super) fn reset(db: &Connection, profile: &str) -> Result<()> {
    for stream in TierStream::ALL {
        let (_, _, acks) = stream.tables();
        db.execute(&format!("DELETE FROM {acks} WHERE profile=?1"), [profile])
            .map_err(db_err)?;
    }
    rewind(db, profile)
}

pub(super) fn clear_space(db: &Connection, profile: &str) -> Result<()> {
    for stream in TierStream::ALL {
        let (_, remote, _) = stream.tables();
        db.execute(&format!("DELETE FROM {remote} WHERE profile=?1"), [profile])
            .map_err(db_err)?;
    }
    Ok(())
}

pub(super) fn clear_device(db: &Connection, profile: &str, own: bool) -> Result<()> {
    for stream in TierStream::ALL {
        let (local, remote, acks) = stream.tables();
        db.execute(
            &format!(
                "DELETE FROM {remote} WHERE profile=?1 AND id NOT IN
            (SELECT id FROM remote_records WHERE profile=?1)"
            ),
            [profile],
        )
        .map_err(db_err)?;
        if own {
            db.execute(&format!("DELETE FROM {local} WHERE NOT EXISTS (SELECT 1 FROM local_records r WHERE r.id={local}.id)
                AND EXISTS (SELECT 1 FROM {acks} a WHERE a.profile=?1 AND a.id={local}.id AND a.tier={local}.tier)"),
                [profile]).map_err(db_err)?;
        }
    }
    rewind(db, profile)
}

impl Store {
    pub fn tiers(&self, profile: &str) -> Result<HashMap<String, ObservedTiers>> {
        if self.compact {
            return self.compact_tiers(profile);
        }
        let mut stmt = self
            .db
            .prepare(
                "SELECT id,tier,0 FROM local_tiers UNION ALL
                 SELECT id,tier,0 FROM remote_tiers WHERE profile=?1 UNION ALL
                 SELECT id,tier,1 FROM local_tier_samples UNION ALL
                 SELECT id,tier,1 FROM remote_tier_samples WHERE profile=?1",
            )
            .map_err(db_err)?;
        let mut rows = stmt.query([profile]).map_err(db_err)?;
        let mut tiers = HashMap::<String, ObservedTiers>::new();
        while let Some(row) = rows.next().map_err(db_err)? {
            let id = row.get::<_, String>(0).map_err(db_err)?;
            let tier = Tier::parse(row.get_ref(1).map_err(db_err)?.as_str().map_err(|_| "sync_invalid_record")?);
            let sampled: bool = row.get(2).map_err(db_err)?;
            if sampled || tier != Tier::Unknown {
                tiers
                    .entry(id)
                    .or_default()
                    .merge(ObservedTiers::new(tier, sampled));
            }
        }
        Ok(tiers)
    }

    fn compact_tiers(&self, profile: &str) -> Result<HashMap<String, ObservedTiers>> {
        let mut stmt=self.db.prepare("WITH facts(wire,tier,sampled) AS (
            SELECT wire,tier,0 FROM compact_local_tiers UNION ALL
            SELECT wire,tier,0 FROM compact_remote_tiers WHERE profile=(SELECT pk FROM profile_key WHERE token=?1) UNION ALL
            SELECT wire,tier,1 FROM compact_local_tier_samples UNION ALL
            SELECT wire,tier,1 FROM compact_remote_tier_samples WHERE profile=(SELECT pk FROM profile_key WHERE token=?1)
        ) SELECT wire,tier,sampled FROM facts ORDER BY wire").map_err(db_err)?;
        let mut rows = stmt.query([profile]).map_err(db_err)?;
        let mut result = HashMap::new();
        let mut group: Option<([u8; 32], ObservedTiers)> = None;
        while let Some(row) = rows.next().map_err(db_err)? {
            let tier = Tier::parse(
                row.get_ref(1)
                    .map_err(db_err)?
                    .as_str()
                    .map_err(|_| "sync_invalid_record")?,
            );
            let sampled: bool = row.get(2).map_err(db_err)?;
            if tier == Tier::Unknown && !sampled {
                continue;
            }
            let wire: [u8; 32] = row.get(0).map_err(db_err)?;
            if let Some((last, facts)) = &mut group {
                if *last == wire {
                    facts.merge(ObservedTiers::new(tier, sampled));
                    continue;
                }
                result.insert(super::compact::wire_text(last), *facts);
            }
            group = Some((wire, ObservedTiers::new(tier, sampled)));
        }
        if let Some((wire, facts)) = group {
            result.insert(super::compact::wire_text(&wire), facts);
        }
        Ok(result)
    }

    fn pending_tier_source(&self, stream: TierStream) -> String {
        let (local, _, acks) = stream.tables();
        if self.compact {
            return format!("FROM compact_{local} l JOIN usage_record r ON r.wire=l.wire
                JOIN usage_ack u ON u.profile=(SELECT pk FROM profile_key WHERE token=?1)
                AND u.record=r.pk WHERE (l.tier<>'unknown' OR ?2) AND NOT EXISTS
                (SELECT 1 FROM compact_{acks} a WHERE a.profile=u.profile AND a.wire=l.wire AND a.tier=l.tier)");
        }
        format!("FROM {local} l JOIN acks u ON u.profile=?1 AND u.id=l.id
            WHERE (l.tier <> 'unknown' OR ?2)
            AND NOT EXISTS (SELECT 1 FROM {acks} a WHERE a.profile=?1 AND a.id=l.id AND a.tier=l.tier)")
    }

    pub fn pending_tier_count(&self, profile: &str, stream: TierStream) -> Result<usize> {
        let sql = format!("SELECT count(*) {}", self.pending_tier_source(stream));
        self.db
            .query_row(
                &sql,
                params![profile, stream == TierStream::Sampling],
                |r| r.get::<_, i64>(0),
            )
            .map(|count| count as usize)
            .map_err(db_err)
    }

    pub fn pending_tiers(&self, profile: &str, stream: TierStream) -> Result<Vec<TierFact>> {
        let (id, order) = if self.compact {
            ("lower(hex(l.wire))", "l.wire")
        } else {
            ("l.id", "l.id")
        };
        let sql = format!(
            "SELECT {id},l.tier {} ORDER BY {order},l.tier LIMIT ?3",
            self.pending_tier_source(stream)
        );
        let mut stmt = self.db.prepare(&sql).map_err(db_err)?;
        let rows = stmt
            .query_map(
                params![profile, stream == TierStream::Sampling, MAX_RECORDS as i64],
                |r| {
                    Ok(TierFact {
                        record_id: r.get(0)?,
                        tier: Tier::parse(&r.get::<_, String>(1)?),
                    })
                },
            )
            .map_err(db_err)?;
        rows.collect::<rusqlite::Result<Vec<_>>>().map_err(db_err)
    }

    pub fn acknowledge_tiers(
        &mut self,
        profile: &str,
        stream: TierStream,
        facts: &[TierFact],
    ) -> Result<()> {
        let (_, _, acks) = stream.tables();
        let sql = format!("INSERT OR IGNORE INTO {acks}(profile,id,tier) VALUES (?1,?2,?3)");
        let tx = self.db.transaction().map_err(db_err)?;
        for fact in facts {
            tx.prepare_cached(&sql).map_err(db_err)?
                .execute(params![profile, fact.record_id, fact.tier.as_str()])
                .map_err(db_err)?;
        }
        tx.commit().map_err(db_err)
    }

    pub fn tier_cursor(&self, profile: &str, stream: TierStream) -> Result<Option<String>> {
        self.db
            .query_row(
                "SELECT value FROM meta WHERE key=?1",
                [stream.cursor_key(profile)],
                |r| r.get(0),
            )
            .optional()
            .map_err(db_err)
    }

    /// None 表示用量快照可能比本页旧。本页和游标都不提交，补读用量后再处理。
    pub fn apply_tiers(
        &mut self,
        profile: &str,
        stream: TierStream,
        facts: &[TierFact],
        cursor: &str,
        usage_caught_up: bool,
    ) -> Result<Option<usize>> {
        if facts.iter().any(|f| {
            f.record_id.len() != 64
                || !f
                    .record_id
                    .bytes()
                    .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
        }) {
            return Err("sync_invalid_record".into());
        }
        let (_, remote, _) = stream.tables();
        let sql = format!("INSERT OR IGNORE INTO {remote}(profile,id,tier) VALUES (?1,?2,?3)");
        let reset = self.reset_time()?.is_some();
        let mut received = 0;
        let tx = self.db.transaction().map_err(db_err)?;
        for fact in facts {
            if stream == TierStream::Legacy && fact.tier == Tier::Unknown {
                continue;
            }
            // 档位没有时间戳。补读后仍找不到对应的用量，才按重置前的历史跳过。
            if reset && !super::device::has_usage(&tx, profile, &fact.record_id)? {
                if !usage_caught_up {
                    tx.rollback().map_err(db_err)?;
                    return Ok(None);
                }
                continue;
            }
            received += 1;
            tx.prepare_cached(&sql).map_err(db_err)?
                .execute(params![profile, fact.record_id, fact.tier.as_str()])
                .map_err(db_err)?;
        }
        tx.execute("INSERT INTO meta(key,value) VALUES (?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            params![stream.cursor_key(profile),cursor]).map_err(db_err)?;
        tx.commit().map_err(db_err)?;
        Ok(Some(received))
    }
}
