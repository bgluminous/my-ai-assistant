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

fn rewind(db: &Connection, profile: &str) -> Result<()> {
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
            let tier = Tier::parse(&row.get::<_, String>(1).map_err(db_err)?);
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

    pub fn pending_tiers(&self, profile: &str, stream: TierStream) -> Result<Vec<TierFact>> {
        let (local, _, acks) = stream.tables();
        let mut stmt = self.db.prepare(&format!("SELECT l.id,l.tier FROM {local} l
            JOIN acks u ON u.profile=?1 AND u.id=l.id
            WHERE (l.tier <> 'unknown' OR ?3)
            AND NOT EXISTS (SELECT 1 FROM {acks} a WHERE a.profile=?1 AND a.id=l.id AND a.tier=l.tier)
            ORDER BY l.id,l.tier LIMIT ?2")).map_err(db_err)?;
        let rows = stmt
            .query_map(
                params![profile, MAX_RECORDS as i64, stream == TierStream::Sampling],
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
            tx.execute(&sql, params![profile, fact.record_id, fact.tier.as_str()])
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

    pub fn apply_tiers(
        &mut self,
        profile: &str,
        stream: TierStream,
        facts: &[TierFact],
        cursor: &str,
    ) -> Result<()> {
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
        let tx = self.db.transaction().map_err(db_err)?;
        for fact in facts {
            if stream == TierStream::Legacy && fact.tier == Tier::Unknown {
                continue;
            }
            tx.execute(&sql, params![profile, fact.record_id, fact.tier.as_str()])
                .map_err(db_err)?;
        }
        tx.execute("INSERT INTO meta(key,value) VALUES (?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            params![stream.cursor_key(profile),cursor]).map_err(db_err)?;
        tx.commit().map_err(db_err)
    }
}
