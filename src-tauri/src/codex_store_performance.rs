//! Performance samples use an independent append-only stream. The canonical serialized sample
//! is also its local acknowledgement key, so late tier evidence is uploaded exactly once.
use super::{db_err, json_err, Result, Store, MAX_RECORDS};
use crate::codex::performance::{Observation, Sample, SourcedSample, Stream};
use crate::codex::tier::Tier;
use rusqlite::{params, Connection, OptionalExtension};

impl Stream {
    // Keep the original tables readable by v1 clients. SQL identifiers come only from this enum.
    fn sql(self, template: &str) -> String {
        template.replace(
            "{stream}",
            match self {
                Self::Performance => "performance",
                Self::ModelOutput => "model_output_speed",
            },
        )
    }
    fn cursor_key(self, profile: &str) -> String {
        format!("{}-cursor:{profile}", self.endpoint())
    }
}
pub(super) fn init(db: &Connection) -> Result<()> {
    for stream in Stream::ALL {
        db.execute_batch(&stream.sql("CREATE TABLE IF NOT EXISTS local_{stream}(body TEXT PRIMARY KEY, at INTEGER NOT NULL, sample_id TEXT NOT NULL);
        CREATE INDEX IF NOT EXISTS local_{stream}_id ON local_{stream}(sample_id);
        CREATE INDEX IF NOT EXISTS local_{stream}_time ON local_{stream}(at);
        CREATE TABLE IF NOT EXISTS {stream}_acks(profile TEXT NOT NULL, body TEXT NOT NULL, PRIMARY KEY(profile,body));
        CREATE TABLE IF NOT EXISTS remote_{stream}(profile TEXT NOT NULL, device TEXT NOT NULL, body TEXT NOT NULL,
            at INTEGER NOT NULL, sample_id TEXT NOT NULL, PRIMARY KEY(profile,device,body));
        CREATE INDEX IF NOT EXISTS remote_{stream}_id ON remote_{stream}(profile,sample_id);
        CREATE INDEX IF NOT EXISTS remote_{stream}_time ON remote_{stream}(profile,at);")).map_err(db_err)?;
    }
    Ok(())
}

pub(super) fn archive(db: &Connection, observations: Vec<Observation>) -> Result<()> {
    let query = "INSERT OR IGNORE INTO local_{stream}(body,at,sample_id) VALUES (?1,?2,?3)";
    let mut performance = db
        .prepare_cached(&Stream::Performance.sql(query))
        .map_err(db_err)?;
    let mut model_output = db
        .prepare_cached(&Stream::ModelOutput.sql(query))
        .map_err(db_err)?;
    for observation in observations {
        let insert = match observation.stream {
            Stream::Performance => &mut performance,
            Stream::ModelOutput => &mut model_output,
        };
        let mut sample = observation.sample;
        let evidence = observation.attribution.tiers;
        sample.sampled = evidence.sampled;
        let fallback = evidence.iter().next().is_none().then_some(Tier::Unknown);
        for tier in evidence.iter().chain(fallback) {
            sample.tier = tier;
            insert
                .execute(params![
                    serde_json::to_string(&sample).map_err(json_err)?,
                    sample.timestamp_ms,
                    sample.sample_id
                ])
                .map_err(db_err)?;
        }
    }
    Ok(())
}

pub(super) fn reset(db: &Connection, profile: &str) -> Result<()> {
    for stream in Stream::ALL {
        db.execute(
            &stream.sql("DELETE FROM {stream}_acks WHERE profile=?1"),
            [profile],
        )
        .map_err(db_err)?;
        rewind(db, profile, stream)?;
    }
    Ok(())
}
fn rewind(db: &Connection, profile: &str, stream: Stream) -> Result<()> {
    db.execute(
        "DELETE FROM meta WHERE key=?1",
        [stream.cursor_key(profile)],
    )
    .map_err(db_err)?;
    Ok(())
}
pub(super) fn clear_space(db: &Connection, profile: &str) -> Result<()> {
    for stream in Stream::ALL {
        db.execute(
            &stream.sql("DELETE FROM remote_{stream} WHERE profile=?1"),
            [profile],
        )
        .map_err(db_err)?;
    }
    Ok(())
}
pub(super) fn clear_device(db: &Connection, profile: &str, device: &str, own: bool) -> Result<()> {
    for stream in Stream::ALL {
        db.execute(
            &stream.sql("DELETE FROM remote_{stream} WHERE profile=?1 AND device=?2"),
            params![profile, device],
        )
        .map_err(db_err)?;
        if own {
            db.execute(&stream.sql("DELETE FROM local_{stream} WHERE body IN (SELECT body FROM {stream}_acks WHERE profile=?1)"), [profile]).map_err(db_err)?;
        }
        rewind(db, profile, stream)?;
    }
    Ok(())
}

impl Store {
    pub fn pending_performance(&self, stream: Stream, profile: &str) -> Result<Vec<Sample>> {
        let mut stmt = self.db.prepare(&stream.sql("SELECT body FROM local_{stream} l WHERE NOT EXISTS
            (SELECT 1 FROM {stream}_acks a WHERE a.profile=?1 AND a.body=l.body) ORDER BY body LIMIT ?2")).map_err(db_err)?;
        let rows = stmt
            .query_map(params![profile, MAX_RECORDS as i64], |r| {
                r.get::<_, String>(0)
            })
            .map_err(db_err)?;
        rows.map(|r| serde_json::from_str(&r.map_err(db_err)?).map_err(json_err))
            .collect()
    }
    pub fn acknowledge_performance(
        &mut self,
        stream: Stream,
        profile: &str,
        sent: &[Sample],
    ) -> Result<()> {
        let tx = self.db.transaction().map_err(db_err)?;
        {
            let mut insert = tx
                .prepare_cached(&stream.sql("INSERT OR IGNORE INTO {stream}_acks VALUES (?1,?2)"))
                .map_err(db_err)?;
            for sample in sent {
                insert
                    .execute(params![
                        profile,
                        serde_json::to_string(sample).map_err(json_err)?
                    ])
                    .map_err(db_err)?;
            }
        }
        tx.commit().map_err(db_err)
    }
    pub fn performance_cursor(&self, stream: Stream, profile: &str) -> Result<Option<String>> {
        self.db
            .query_row(
                "SELECT value FROM meta WHERE key=?1",
                [stream.cursor_key(profile)],
                |r| r.get(0),
            )
            .optional()
            .map_err(db_err)
    }
    pub fn apply_performance(
        &mut self,
        stream: Stream,
        profile: &str,
        samples: &[SourcedSample],
        cursor: &str,
    ) -> Result<()> {
        let tx = self.db.transaction().map_err(db_err)?;
        let insert_sql =
            stream.sql("INSERT OR IGNORE INTO remote_{stream} VALUES (?1,?2,?3,?4,?5)");
        for record in samples {
            if !record.sample.valid()
                || (stream == Stream::ModelOutput && record.sample.content_tokens.is_none())
                || record.device_id.len() != 32
                || !record
                    .device_id
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            {
                return Err("sync_invalid_record".into());
            }
            tx.prepare_cached(&insert_sql)
                .map_err(db_err)?
                .execute(params![
                    profile,
                    record.device_id,
                    serde_json::to_string(&record.sample).map_err(json_err)?,
                    record.sample.timestamp_ms,
                    record.sample.sample_id
                ])
                .map_err(db_err)?;
        }
        tx.execute(
            "INSERT INTO meta VALUES (?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            params![stream.cursor_key(profile), cursor],
        )
        .map_err(db_err)?;
        tx.commit().map_err(db_err)
    }
    pub fn performance_samples(
        &self,
        stream: Stream,
        profile: &str,
        range: &crate::session_scan::TimeRange,
    ) -> Result<Vec<SourcedSample>> {
        let (start, end) = range.bounds_ms();
        // A replay may only carry its envelope timestamp. Fetch all copies of in-range IDs so
        // canonical time, tier and device membership are resolved before the final date filter.
        let mut stmt = self
            .db
            .prepare(&stream.sql(
                "WITH candidates(id) AS (
                SELECT sample_id FROM local_{stream} WHERE at>=?3 AND at<?4
                UNION SELECT sample_id FROM remote_{stream} WHERE profile=?2 AND at>=?3 AND at<?4
            ) SELECT ?1,body FROM local_{stream} WHERE sample_id IN (SELECT id FROM candidates)
            UNION ALL SELECT device,body FROM remote_{stream}
            WHERE profile=?2 AND sample_id IN (SELECT id FROM candidates)",
            ))
            .map_err(db_err)?;
        let rows = stmt
            .query_map(params![self.device_id()?, profile, start, end], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })
            .map_err(db_err)?;
        rows.map(|row| {
            let (device_id, body) = row.map_err(db_err)?;
            Ok(SourcedSample {
                device_id,
                sample: serde_json::from_str(&body).map_err(json_err)?,
            })
        })
        .collect()
    }
}
