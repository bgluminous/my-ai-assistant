//! Build and verify a second database before replacing the live contents in a SQLite transaction.
use super::{compact, Result};
use rusqlite::{
    backup::{Backup, StepResult},
    params_from_iter, Connection, OpenFlags,
};
use serde::Serialize;
use std::{fs, path::Path, time::Duration};

#[cfg(test)]
#[path = "../tests/storage_migration.rs"]
mod tests;

#[path = "history.rs"]
mod history;

#[derive(Clone, Copy, Serialize, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Progress {
    pub stage: &'static str,
    pub done: u64,
    pub total: Option<u64>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Outcome {
    pub old_bytes: u64,
    pub new_bytes: u64,
    pub archive_path: Option<String>,
    pub archive_bytes: Option<u64>,
}

pub(super) fn progress(stage: &'static str, done: u64, total: Option<u64>) -> Progress {
    Progress { stage, done, total }
}

fn sql(error: rusqlite::Error) -> String {
    use rusqlite::ErrorCode::*;
    match error.sqlite_error_code() {
        Some(DatabaseBusy | DatabaseLocked) => "storage_busy",
        Some(DiskFull) => "storage_full",
        Some(DatabaseCorrupt | NotADatabase) => "storage_invalid",
        _ => "storage_database",
    }
    .into()
}
pub(super) fn io(error: std::io::Error) -> String {
    if error.kind() == std::io::ErrorKind::StorageFull {
        "storage_full"
    } else {
        "storage_io"
    }
    .into()
}

pub(crate) fn pending(root: &Path) -> Result<Option<u64>> {
    let path = root.join(compact::DATABASE);
    let size = match fs::metadata(&path) {
        Ok(m) => m.len(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(io(e)),
    };
    let sidecar_present = ["-wal", "-journal"].into_iter().any(|suffix| {
        let mut sidecar = path.as_os_str().to_owned();
        sidecar.push(suffix);
        match fs::metadata(sidecar) {
            Ok(m) => m.len() > 0,
            Err(e) => e.kind() != std::io::ErrorKind::NotFound,
        }
    });
    if size == 0 && !sidecar_present {
        return Ok(None);
    }
    if !sidecar_present && compact::file_header(&path).is_some_and(|h| compact::compact_header(&h))
    {
        return Ok(None);
    }
    let db = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(sql)?;
    match compact::version(&db)?.as_deref() {
        Some("1") if sidecar_present => db
            .query_row(
                "SELECT page_count*page_size FROM pragma_page_count,pragma_page_size",
                [],
                |row| row.get::<_, i64>(0),
            )
            .map(|n| Some(n as u64))
            .map_err(sql),
        Some("1") => Ok(Some(size)),
        Some("2") | None => Ok(None),
        _ => Err("sync_store_version".into()),
    }
}

pub(super) fn copy_pages(
    from: &Connection,
    to: &mut Connection,
    mut report: impl FnMut(u64, u64),
) -> Result<()> {
    let backup = Backup::new(from, to).map_err(sql)?;
    loop {
        let step = backup.step(256).map_err(sql)?;
        let p = backup.progress();
        report(
            (p.pagecount - p.remaining).max(0) as u64,
            p.pagecount.max(0) as u64,
        );
        match step {
            StepResult::Done => return Ok(()),
            StepResult::More => (),
            StepResult::Busy | StepResult::Locked => return Err("storage_busy".into()),
            _ => return Err("storage_database".into()),
        }
    }
}

struct Table {
    name: &'static str,
    columns: usize,
    rows: u64,
    present: bool,
}

fn inventory(old: &Connection) -> Result<Vec<Table>> {
    let mut stmt = old
        .prepare("SELECT name FROM sqlite_schema WHERE type='table' AND name NOT LIKE 'sqlite_%'")
        .map_err(sql)?;
    let names = stmt
        .query_map([], |r| r.get::<_, String>(0))
        .map_err(sql)?
        .collect::<rusqlite::Result<std::collections::HashSet<_>>>()
        .map_err(sql)?;
    if names
        .iter()
        .any(|name| !compact::logical_tables().any(|(known, _)| known == name))
    {
        return Err("storage_unknown_tables".into());
    }
    compact::logical_tables()
        .map(|(name, columns)| {
            let present = names.contains(name);
            if !present && compact::CORE_TABLES.iter().any(|&(core, _)| core == name) {
                return Err("storage_invalid".into());
            }
            let rows = if present {
                old.query_row(
                    &format!("SELECT count(*) FROM {name} {}", filter(name)),
                    [],
                    |r| r.get::<_, i64>(0),
                )
                .map_err(sql)? as u64
            } else {
                0
            };
            Ok(Table {
                name,
                columns,
                rows,
                present,
            })
        })
        .collect()
}
fn filter(table: &str) -> &'static str {
    if table == "meta" {
        "WHERE key<>'schema'"
    } else {
        ""
    }
}

fn build(
    old: &Connection,
    mut new: Connection,
    tables: &[Table],
    emit: &mut impl FnMut(Progress),
) -> Result<Connection> {
    // An unnamed SQLite temporary database can spill to disk and its VFS owns cleanup on process exit.
    compact::register(&new)?;
    new.execute_batch("PRAGMA foreign_keys=ON;").map_err(sql)?;
    let tx = new.transaction().map_err(sql)?;
    compact::create(&tx)?;
    let total = tables.iter().map(|t| t.rows).sum();
    let mut done = 0;
    emit(progress("convert", 0, Some(total)));
    for table in tables.iter().filter(|t| t.present) {
        let name = table.name;
        let mut select = old
            .prepare(&format!("SELECT * FROM {name} {}", filter(name)))
            .map_err(sql)?;
        if select.column_count() != table.columns {
            return Err("storage_invalid".into());
        }
        let marks = vec!["?"; table.columns].join(",");
        let mut insert = tx
            .prepare(&format!("INSERT INTO {name} VALUES ({marks})"))
            .map_err(sql)?;
        let mut rows = select.query([]).map_err(sql)?;
        while let Some(row) = rows.next().map_err(sql)? {
            insert
                .execute(params_from_iter((0..table.columns).map(|i| {
                    rusqlite::types::ToSqlOutput::Borrowed(row.get_ref_unwrap(i))
                })))
                .map_err(sql)?;
            done += 1;
            if done % 512 == 0 {
                emit(progress("convert", done, Some(total)));
            }
        }
    }
    tx.commit().map_err(sql)?;
    emit(progress("convert", done, Some(total)));
    emit(progress("compact", 0, None));
    // This database was built from live logical rows only. Preserve normal insertion headroom
    // in its hash indexes instead of packing every leaf and forcing page splits on the next sync.
    new.execute_batch("PRAGMA optimize").map_err(sql)?;
    Ok(new)
}

fn verify(
    old: &Connection,
    new: &Connection,
    tables: &[Table],
    emit: &mut impl FnMut(Progress),
) -> Result<()> {
    let total = tables.iter().map(|t| t.rows).sum();
    let mut done = 0;
    emit(progress("verify", 0, Some(total)));
    for table in tables {
        let name = table.name;
        if !table.present {
            let empty: bool = new
                .query_row(
                    &format!("SELECT NOT EXISTS(SELECT 1 FROM {name})"),
                    [],
                    |r| r.get(0),
                )
                .map_err(sql)?;
            if !empty {
                return Err("storage_verify".into());
            }
            continue;
        }
        let order = (1..=table.columns)
            .map(|n| n.to_string())
            .collect::<Vec<_>>()
            .join(",");
        let query = format!("SELECT * FROM {name} {} ORDER BY {order}", filter(name));
        let mut a = old.prepare(&query).map_err(sql)?;
        let mut b = new.prepare(&query).map_err(sql)?;
        let mut left = a.query([]).map_err(sql)?;
        let mut right = b.query([]).map_err(sql)?;
        while let Some(row) = left.next().map_err(sql)? {
            let other = right.next().map_err(sql)?.ok_or("storage_verify")?;
            if (0..table.columns).any(|i| row.get_ref_unwrap(i) != other.get_ref_unwrap(i)) {
                return Err("storage_verify".into());
            }
            done += 1;
            if done % 512 == 0 {
                emit(progress("verify", done, Some(total)));
            }
        }
        if right.next().map_err(sql)?.is_some() {
            return Err("storage_verify".into());
        }
    }
    emit(progress("verify", done, Some(total)));
    emit(progress("integrity", 0, None));
    let valid: String = new
        .query_row("PRAGMA integrity_check", [], |r| r.get(0))
        .map_err(sql)?;
    if valid != "ok"
        || new
            .prepare("PRAGMA foreign_key_check")
            .map_err(sql)?
            .exists([])
            .map_err(sql)?
    {
        return Err("storage_verify".into());
    }
    Ok(())
}

pub(crate) fn run(
    root: &Path,
    archive: Option<&Path>,
    mut emit: impl FnMut(Progress),
) -> Result<Outcome> {
    let path = root.join(compact::DATABASE);
    emit(progress("waiting", 0, None));
    let mut old =
        Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_WRITE).map_err(sql)?;
    old.busy_timeout(Duration::from_secs(3)).map_err(sql)?;
    if compact::version(&old)?.as_deref() != Some("1") {
        return Err("storage_changed".into());
    }
    // Retain the SQLite file lock across snapshot, comparison and replacement (also covers other processes).
    let mode: String = old
        .query_row("PRAGMA journal_mode=DELETE", [], |r| r.get(0))
        .map_err(sql)?;
    if !mode.eq_ignore_ascii_case("delete") {
        return Err("storage_busy".into());
    }
    old.execute_batch(
        "PRAGMA main.locking_mode=EXCLUSIVE; PRAGMA synchronous=FULL; BEGIN EXCLUSIVE; COMMIT;",
    )
    .map_err(sql)?;
    if compact::version(&old)?.as_deref() != Some("1") {
        return Err("storage_changed".into());
    }
    let old_bytes = fs::metadata(&path).map_err(io)?.len();
    history::recover(root)?;
    let tables = inventory(&old)?;
    let archive_bytes = archive
        .map(|dest| history::export(root, dest, &old, &mut emit))
        .transpose()?;
    let new = build(&old, Connection::open("").map_err(sql)?, &tables, &mut emit)?;
    verify(&old, &new, &tables, &mut emit)?;
    emit(progress("install", 0, None));
    copy_pages(&new, &mut old, |d, t| emit(progress("install", d, Some(t))))?;
    old.execute_batch("PRAGMA journal_mode=WAL").map_err(sql)?;
    drop(old);
    let new_bytes = fs::metadata(&path).map_err(io)?.len();
    Ok(Outcome {
        old_bytes,
        new_bytes,
        archive_path: archive.map(|p| p.to_string_lossy().into_owned()),
        archive_bytes,
    })
}
