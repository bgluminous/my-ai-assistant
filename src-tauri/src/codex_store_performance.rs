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
#[cfg(test)]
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
pub(super) fn rewind(db: &Connection, profile: &str, stream: Stream) -> Result<()> {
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

const PENDING: &str = "FROM local_{stream} l WHERE NOT EXISTS
    (SELECT 1 FROM {stream}_acks a WHERE a.profile=?1 AND a.body=l.body)";

impl Store {
    fn pending_sample_source(&self, stream: Stream) -> String {
        if !self.compact {
            return stream.sql(PENDING);
        }
        let code = if stream == Stream::Performance { 0 } else { 1 };
        format!("FROM sample l WHERE stream={code} AND local=1 AND NOT EXISTS
            (SELECT 1 FROM sample_ack a WHERE a.profile=(SELECT pk FROM profile_key WHERE token=?1) AND a.sample=l.pk)")
    }
    pub fn pending_performance_count(&self, stream: Stream, profile: &str) -> Result<usize> {
        let sql = format!("SELECT count(*) {}", self.pending_sample_source(stream));
        self.db.query_row(&sql, [profile], |row| row.get::<_, i64>(0))
            .map(|count| count as usize).map_err(db_err)
    }

    pub fn pending_performance(&self, stream: Stream, profile: &str) -> Result<Vec<Sample>> {
        let sql = format!("SELECT body {} ORDER BY body LIMIT ?2", self.pending_sample_source(stream));
        let mut stmt = self.db.prepare(&sql).map_err(db_err)?;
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
    ) -> Result<usize> {
        let since = self.reset_time()?;
        let mut received = 0;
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
            if since.is_some_and(|t| record.sample.timestamp_ms <= t) {
                continue;
            }
            received += 1;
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
        tx.commit().map_err(db_err)?;
        Ok(received)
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
        let sql = if self.compact && start == i64::MIN && end == i64::MAX {
            let code = if stream == Stream::Performance { 0 } else { 1 };
            // All visible variants are already in range. Avoid materializing every sample twice.
            format!("SELECT ?1,body FROM sample NOT INDEXED WHERE stream={code} AND local=1 AND at>=?3 AND at<?4
            UNION ALL SELECT d.token,v.body FROM sample_source s JOIN device_key d ON d.pk=s.device
            JOIN sample v ON v.pk=s.sample WHERE s.profile=(SELECT pk FROM profile_key WHERE token=?2) AND v.stream={code}")
        } else if self.compact {
            let code = if stream == Stream::Performance { 0 } else { 1 };
            format!("WITH candidates(id) AS MATERIALIZED (
            SELECT DISTINCT v.logical FROM sample v WHERE v.stream={code} AND v.at>=?3 AND v.at<?4
            AND (v.local=1 OR EXISTS(SELECT 1 FROM sample_source s WHERE s.sample=v.pk
                AND s.profile=(SELECT pk FROM profile_key WHERE token=?2)))),
            variants AS MATERIALIZED (SELECT v.pk,v.local,v.body FROM candidates c
                JOIN sample v ON v.stream={code} AND v.logical=c.id)
            SELECT ?1,body FROM variants WHERE local=1 UNION ALL
            SELECT d.token,v.body FROM variants v CROSS JOIN sample_source s ON s.sample=v.pk
            JOIN device_key d ON d.pk=s.device WHERE s.profile=(SELECT pk FROM profile_key WHERE token=?2)")
        } else {
            stream.sql(
                "WITH candidates(id) AS (
            SELECT sample_id FROM local_{stream} WHERE at>=?3 AND at<?4
            UNION SELECT sample_id FROM remote_{stream} WHERE profile=?2 AND at>=?3 AND at<?4
        ) SELECT ?1,body FROM local_{stream} WHERE sample_id IN (SELECT id FROM candidates)
        UNION ALL SELECT device,body FROM remote_{stream}
        WHERE profile=?2 AND sample_id IN (SELECT id FROM candidates)",
            )
        };
        let mut stmt = self.db.prepare(&sql).map_err(db_err)?;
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
