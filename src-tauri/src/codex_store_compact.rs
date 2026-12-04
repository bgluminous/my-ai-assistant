//! Physical layout 2. The logical views are also the lossless migration/verification interface.
//! Frequently executed queries bind compact keys directly to keep their B-tree lookups indexed.
use super::{db_err, Result, MAX_RECORDS};
use rusqlite::{functions::FunctionFlags, params, params_from_iter, Connection, OptionalExtension};
use sha2::{Digest, Sha256};

pub(crate) const DATABASE: &str = "codex-usage.sqlite3";
const APP_ID: i64 = 0x4d414132;
pub(super) fn file_header(path: &std::path::Path) -> Option<[u8; 72]> {
    use std::io::Read;
    let mut bytes = [0; 72];
    std::fs::File::open(path)
        .ok()?
        .read_exact(&mut bytes)
        .ok()?;
    (&bytes[..16] == b"SQLite format 3\0").then_some(bytes)
}
pub(crate) fn compact_header(bytes: &[u8; 72]) -> bool {
    bytes[60..64] == 2u32.to_be_bytes() && bytes[68..72] == (APP_ID as u32).to_be_bytes()
}
pub(super) fn ensure_wal(db: &Connection) -> Result<()> {
    let Some(path) = db.path().filter(|p| !p.is_empty()) else {
        return Ok(());
    };
    // WAL persists in both file-format bytes. Only recovery from an interrupted switch
    // or a database copied out of rollback mode needs to negotiate journal_mode again.
    if !file_header(std::path::Path::new(path)).is_some_and(|h| h[18..20] == [2, 2]) {
        db.execute_batch("PRAGMA journal_mode=WAL")
            .map_err(db_err)?;
    }
    Ok(())
}
pub(super) fn wire_text(wire: &[u8; 32]) -> String {
    const HEX: &[u8] = b"0123456789abcdef";
    let mut encoded = [0u8; 64];
    for (out, byte) in encoded.chunks_exact_mut(2).zip(wire) {
        out[0] = HEX[(byte >> 4) as usize];
        out[1] = HEX[(byte & 15) as usize];
    }
    std::str::from_utf8(&encoded)
        .expect("hexadecimal ASCII")
        .to_owned()
}
pub(crate) const CORE_TABLES: &[(&str, usize)] = &[
    ("meta", 2),
    ("local_sources", 2),
    ("profiles", 5),
    ("devices", 3),
    ("local_records", 2),
    ("remote_records", 4),
    ("acks", 2),
];
const TIER_TABLES: &[(&str, usize)] = &[
    ("local_tiers", 2),
    ("remote_tiers", 3),
    ("tier_acks", 3),
    ("local_tier_samples", 2),
    ("remote_tier_samples", 3),
    ("tier_sample_acks", 3),
];
const SAMPLE_TABLES: &[(&str, usize)] = &[
    ("local_performance", 3),
    ("remote_performance", 5),
    ("performance_acks", 2),
    ("local_model_output_speed", 3),
    ("remote_model_output_speed", 5),
    ("model_output_speed_acks", 2),
];
pub(crate) fn logical_tables() -> impl Iterator<Item = (&'static str, usize)> {
    CORE_TABLES
        .iter()
        .chain(TIER_TABLES)
        .chain(SAMPLE_TABLES)
        .copied()
}

pub(crate) fn register(db: &Connection) -> Result<()> {
    db.create_scalar_function(
        "maa_digest",
        1,
        FunctionFlags::SQLITE_UTF8
            | FunctionFlags::SQLITE_DETERMINISTIC
            | FunctionFlags::SQLITE_INNOCUOUS,
        |ctx| Ok(Sha256::digest(ctx.get_raw(0).as_bytes()?).to_vec()),
    )
    .map_err(db_err)
}

/// None means genuinely empty. Unknown or incomplete schemas must never be initialized over.
pub(crate) fn version(db: &Connection) -> Result<Option<String>> {
    let header: i64 = db
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .map_err(db_err)?;
    if header == 2 {
        let identity: i64 = db
            .query_row("PRAGMA application_id", [], |r| r.get(0))
            .map_err(db_err)?;
        return if identity == APP_ID {
            Ok(Some("2".into()))
        } else {
            Err("sync_store_version".into())
        };
    }
    if header != 0 && header != 1 {
        return Err("sync_store_version".into());
    }
    if db.table_exists(None, "meta").map_err(db_err)? {
        return db
            .query_row("SELECT value FROM meta WHERE key='schema'", [], |r| {
                r.get(0)
            })
            .optional()
            .map_err(db_err)?
            .map(Some)
            .ok_or_else(|| "sync_store_version".to_owned());
    }
    let used: bool = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name NOT LIKE 'sqlite_%')",
            [],
            |r| r.get(0),
        )
        .map_err(db_err)?;
    if used {
        Err("sync_store_version".into())
    } else {
        Ok(None)
    }
}

pub(crate) fn create(db: &Connection) -> Result<()> {
    db.execute_batch(&format!(
        "PRAGMA application_id={APP_ID}; PRAGMA user_version=2"
    ))
    .map_err(db_err)?;
    db.execute_batch(include_str!("storage/schema.sql"))
        .map_err(db_err)?;
    for &(name, _) in TIER_TABLES {
        let local = name.starts_with("local_");
        let fields = if local {
            "wire,tier"
        } else {
            "profile,wire,tier"
        };
        let profile_column = if local {
            ""
        } else {
            "profile INTEGER NOT NULL REFERENCES profile_key,"
        };
        let projection = if local {
            "lower(hex(t.wire)) AS id,t.tier"
        } else {
            "p.token AS profile,lower(hex(t.wire)) AS id,t.tier"
        };
        let join = if local {
            ""
        } else {
            "JOIN profile_key p ON p.pk=t.profile"
        };
        let intern = if local {
            ""
        } else {
            "INSERT OR IGNORE INTO profile_key(token) VALUES(NEW.profile);"
        };
        let key = if local {
            ""
        } else {
            "(SELECT pk FROM profile_key WHERE token=NEW.profile),"
        };
        let scope = if local {
            ""
        } else {
            "profile=(SELECT pk FROM profile_key WHERE token=OLD.profile) AND"
        };
        db.execute_batch(&format!("CREATE TABLE compact_{name}({profile_column}
            wire BLOB NOT NULL CHECK(length(wire)=32),tier TEXT NOT NULL,PRIMARY KEY({fields})) WITHOUT ROWID;
            CREATE VIEW {name} AS SELECT {projection} FROM compact_{name} t {join};
            CREATE TRIGGER {name}_insert INSTEAD OF INSERT ON {name} BEGIN {intern}
                INSERT OR IGNORE INTO compact_{name} VALUES({key}unhex(NEW.id),NEW.tier); END;
            CREATE TRIGGER {name}_delete INSTEAD OF DELETE ON {name} BEGIN
                DELETE FROM compact_{name} WHERE {scope} wire=unhex(OLD.id) AND tier=OLD.tier; END;")).map_err(db_err)?;
    }
    for (number, name) in ["performance", "model_output_speed"].iter().enumerate() {
        db.execute_batch(
            &include_str!("storage/samples.sql")
                .replace("@name", name)
                .replace("@stream", &number.to_string()),
        )
        .map_err(db_err)?;
    }
    db.execute("INSERT INTO meta VALUES ('schema','2')", [])
        .map_err(db_err)?;
    Ok(())
}

pub(super) fn intern(db: &Connection, device: bool, token: &str) -> Result<i64> {
    let table = if device { "device_key" } else { "profile_key" };
    let lookup = format!("SELECT pk FROM {table} WHERE token=?1");
    if let Some(pk) = db
        .prepare_cached(&lookup)
        .map_err(db_err)?
        .query_row([token], |r| r.get(0))
        .optional()
        .map_err(db_err)?
    {
        return Ok(pk);
    }
    db.prepare_cached(&format!("INSERT OR IGNORE INTO {table}(token) VALUES (?1)"))
        .map_err(db_err)?
        .execute([token])
        .map_err(db_err)?;
    db.prepare_cached(&lookup)
        .map_err(db_err)?
        .query_row([token], |r| r.get(0))
        .map_err(db_err)
}

/// Batch the existence checks so replaying a collected file does not write database pages.
pub(super) fn archive_local_records(db: &Connection, items: &[(String, String)]) -> Result<usize> {
    let mut added = 0;
    for input in items.chunks(125) {
        let positions = (0..input.len())
            .map(|i| format!("({i},unhex(?))"))
            .collect::<Vec<_>>()
            .join(",");
        let lookup = format!(
            "WITH incoming(slot,wire) AS (VALUES {positions}) SELECT i.slot FROM incoming i
            CROSS JOIN usage_record r ON r.wire=i.wire WHERE r.local=1"
        );
        let mut exists = vec![false; input.len()];
        let mut statement = db.prepare_cached(&lookup).map_err(db_err)?;
        let mut rows = statement
            .query(params_from_iter(input.iter().map(|(id, _)| id)))
            .map_err(db_err)?;
        while let Some(row) = rows.next().map_err(db_err)? {
            exists[row.get::<_, i64>(0).map_err(db_err)? as usize] = true;
        }
        drop(rows);
        let batch: Vec<_> = input
            .iter()
            .zip(exists)
            .filter_map(|(item, seen)| (!seen).then_some(item))
            .collect();
        if batch.is_empty() {
            continue;
        }
        let values = vec!["(unhex(?),?,1)"; batch.len()].join(",");
        let sql=format!("INSERT INTO usage_record(wire,body,local) VALUES {values}
            ON CONFLICT(wire) DO UPDATE SET local=1,body=coalesce(body,excluded.body) WHERE local=0");
        added += db
            .prepare_cached(&sql)
            .map_err(db_err)?
            .execute(params_from_iter(
                batch.iter().flat_map(|(id, body)| [id, body]),
            ))
            .map_err(db_err)?;
    }
    Ok(added)
}

/// Most downloaded pages contain new records. RETURNING supplies their compact keys directly.
/// For overlap and replay the unique wire index resolves the whole batch without loading payloads.
pub(super) fn receive_records(
    db: &Connection,
    items: &[(String, String)],
    profile: i64,
    device: i64,
) -> Result<usize> {
    let mut added = 0;
    for batch in items.chunks(125) {
        let values = vec!["(unhex(?),?,0)"; batch.len()].join(",");
        let insert = format!(
            "INSERT INTO usage_record(wire,body,local) VALUES {values}
            ON CONFLICT(wire) DO NOTHING RETURNING pk"
        );
        let mut stmt = db.prepare_cached(&insert).map_err(db_err)?;
        let mut keys = stmt
            .query_map(
                params_from_iter(batch.iter().flat_map(|(id, body)| [id, body])),
                |r| r.get::<_, i64>(0),
            )
            .map_err(db_err)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(db_err)?;
        if keys.len() != batch.len() {
            let slots = vec!["unhex(?)"; batch.len()].join(",");
            let lookup = format!("SELECT pk FROM usage_record WHERE wire IN ({slots})");
            keys = db
                .prepare_cached(&lookup)
                .map_err(db_err)?
                .query_map(params_from_iter(batch.iter().map(|(id, _)| id)), |r| {
                    r.get(0)
                })
                .map_err(db_err)?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(db_err)?;
            let stubs = format!(
                "SELECT EXISTS(SELECT 1 FROM usage_record INDEXED BY empty_payload_wire
                WHERE body IS NULL AND wire IN ({slots}))"
            );
            if db
                .prepare_cached(&stubs)
                .map_err(db_err)?
                .query_row(params_from_iter(batch.iter().map(|(id, _)| id)), |r| {
                    r.get::<_, bool>(0)
                })
                .map_err(db_err)?
            {
                let mut fill = db
                    .prepare_cached(
                        "UPDATE usage_record SET body=?2 WHERE wire=unhex(?1) AND body IS NULL",
                    )
                    .map_err(db_err)?;
                for (id, body) in batch {
                    fill.execute(params![id, body]).map_err(db_err)?;
                }
            }
        }
        let refs = vec!["(?1,?2,?)"; keys.len()].join(",");
        let sql = format!("INSERT OR IGNORE INTO usage_source VALUES {refs}");
        added += db
            .prepare_cached(&sql)
            .map_err(db_err)?
            .execute(params_from_iter([profile, device].into_iter().chain(keys)))
            .map_err(db_err)?;
    }
    Ok(added)
}

pub(super) const PENDING: &str = "FROM usage_record r INDEXED BY local_records_by_pk WHERE r.local=1 AND NOT EXISTS
    (SELECT 1 FROM usage_ack a WHERE a.profile=(SELECT pk FROM profile_key WHERE token=?1) AND a.record=r.pk)";
pub(super) const VISIBLE: &str = "SELECT ?2,lower(hex(wire)),body FROM usage_record NOT INDEXED WHERE local=1 UNION ALL
    SELECT d.token,lower(hex(r.wire)),r.body FROM usage_source s JOIN usage_record r ON r.pk=s.record
    JOIN device_key d ON d.pk=s.device WHERE s.profile=(SELECT pk FROM profile_key WHERE token=?1)
    AND (d.token<>?2 OR r.local=0)";
pub(super) fn acknowledge(
    db: &Connection,
    profile: &str,
    items: &[super::WireRecord],
) -> Result<()> {
    let key = intern(db, false, profile)?;
    for batch in items.chunks(MAX_RECORDS) {
        let missing = vec!["(unhex(?),0)"; batch.len()].join(",");
        db.prepare_cached(&format!(
            "INSERT OR IGNORE INTO usage_record(wire,local) VALUES {missing}"
        ))
        .map_err(db_err)?
        .execute(params_from_iter(batch.iter().map(|item| &item.record_id)))
        .map_err(db_err)?;
        let slots = vec!["unhex(?)"; batch.len()].join(",");
        let sql=format!("INSERT OR IGNORE INTO usage_ack SELECT {key},pk FROM usage_record WHERE wire IN ({slots})");
        db.prepare_cached(&sql)
            .map_err(db_err)?
            .execute(params_from_iter(batch.iter().map(|item| &item.record_id)))
            .map_err(db_err)?;
    }
    Ok(())
}

pub(super) fn clear_device(
    db: &Connection,
    profile: &str,
    device: &str,
    own: bool,
) -> Result<usize> {
    let profile_key: Option<i64> = db
        .query_row(
            "SELECT pk FROM profile_key WHERE token=?1",
            [profile],
            |r| r.get(0),
        )
        .optional()
        .map_err(db_err)?;
    let mut removed = db.execute("DELETE FROM usage_source WHERE profile=?1 AND device=(SELECT pk FROM device_key WHERE token=?2)
        AND record IN (SELECT pk FROM usage_record WHERE json_extract(body,'$.kind')='usage')",params![profile_key,device]).map_err(db_err)?;
    if own {
        removed += db.execute("UPDATE usage_record SET local=0 WHERE local=1 AND json_extract(body,'$.kind')='usage'
            AND pk IN (SELECT record FROM usage_ack WHERE profile=?1)",[profile_key]).map_err(db_err)?;
    }
    for (local, remote, ack) in [
        ("local_tiers", "remote_tiers", "tier_acks"),
        (
            "local_tier_samples",
            "remote_tier_samples",
            "tier_sample_acks",
        ),
    ] {
        db.execute(
            &format!(
                "DELETE FROM compact_{remote} WHERE profile=?1 AND wire NOT IN (SELECT r.wire
            FROM usage_source s JOIN usage_record r ON r.pk=s.record WHERE s.profile=?1)"
            ),
            [profile_key],
        )
        .map_err(db_err)?;
        if own {
            db.execute(&format!("DELETE FROM compact_{local} AS l WHERE NOT EXISTS
                (SELECT 1 FROM usage_record r WHERE r.wire=l.wire AND r.local=1) AND EXISTS
                (SELECT 1 FROM compact_{ack} a WHERE a.profile=?1 AND a.wire=l.wire AND a.tier=l.tier)"),[profile_key]).map_err(db_err)?;
        }
    }
    db.execute("DELETE FROM sample_source WHERE profile=?1 AND device=(SELECT pk FROM device_key WHERE token=?2)",params![profile_key,device]).map_err(db_err)?;
    if own {
        db.execute("UPDATE sample SET local=0 WHERE local=1 AND pk IN (SELECT sample FROM sample_ack WHERE profile=?1)",[profile_key]).map_err(db_err)?;
    }
    prune(db)?;
    Ok(removed)
}

pub(super) fn prune(db: &Connection) -> Result<()> {
    db.execute_batch("UPDATE usage_record SET body=NULL WHERE local=0 AND body IS NOT NULL
        AND NOT EXISTS(SELECT 1 FROM usage_source WHERE record=usage_record.pk);
        DELETE FROM usage_record WHERE body IS NULL AND NOT EXISTS(SELECT 1 FROM usage_ack WHERE record=usage_record.pk);
        DELETE FROM sample WHERE local=0 AND NOT EXISTS(SELECT 1 FROM sample_source WHERE sample=main.sample.pk)
        AND NOT EXISTS(SELECT 1 FROM sample_ack WHERE sample=main.sample.pk);").map_err(db_err)
}
