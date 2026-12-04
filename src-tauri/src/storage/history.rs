//! Ordinary, portable ZIP of the pre-upgrade data tree. Database sidecars are folded into
//! standalone SQLite snapshots. Publish the destination only after reading every member back.
use super::{copy_pages, io, progress, sql, Progress, Result};
use crate::codex_store::compact::DATABASE;
use rusqlite::{Connection, OpenFlags};
use std::{
    collections::HashSet,
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
};
use walkdir::WalkDir;
use zip::{write::SimpleFileOptions, CompressionMethod, ZipArchive, ZipWriter};
#[path = "history_scratch.rs"]
mod scratch;
pub(super) fn recover(root: &Path) -> Result<()> {
    scratch::recover(root)
}

struct Entry {
    path: PathBuf,
    name: String,
    kind: Kind,
    size: u64,
    permissions: u32,
    modified: Option<std::time::SystemTime>,
}
#[derive(PartialEq)]
enum Kind {
    Directory,
    File,
    Database,
    Link,
}

fn sqlite_file(path: &Path, size: u64) -> Result<bool> {
    if size < 16 {
        return Ok(false);
    }
    let mut header = [0; 16];
    File::open(path)
        .map_err(io)?
        .read_exact(&mut header)
        .map_err(io)?;
    Ok(&header == b"SQLite format 3\0")
}

fn entries(root: &Path, skip: Option<&Path>) -> Result<Vec<Entry>> {
    let mut entries = Vec::new();
    for item in WalkDir::new(root)
        .min_depth(1)
        .follow_links(false)
        .sort_by_file_name()
        .into_iter()
        .filter_entry(|entry| Some(entry.path()) != skip)
    {
        let item = item.map_err(|_| "storage_io")?;
        let path = item.path();
        let relative = path.strip_prefix(root).map_err(|_| "storage_path")?;
        let parts = relative
            .iter()
            .map(|s| s.to_str().ok_or("storage_path"))
            .collect::<std::result::Result<Vec<_>, _>>()?;
        if parts.iter().any(|s| s.contains(['\\', ':'])) {
            return Err("storage_path".into());
        }
        let name = parts.join("/");
        let meta = fs::symlink_metadata(path).map_err(io)?;
        let ft = meta.file_type();
        let kind = if ft.is_symlink() {
            Kind::Link
        } else if ft.is_dir() {
            Kind::Directory
        } else if ft.is_file() && sqlite_file(path, meta.len())? {
            Kind::Database
        } else if ft.is_file() {
            Kind::File
        } else {
            return Err("storage_path".into());
        };
        #[cfg(unix)]
        let permissions = {
            use std::os::unix::fs::PermissionsExt;
            meta.permissions().mode() & 0o777
        };
        #[cfg(not(unix))]
        let permissions = if kind == Kind::Directory {
            0o700
        } else {
            0o600
        };
        entries.push(Entry {
            path: path.to_owned(),
            name,
            kind,
            size: meta.len(),
            permissions,
            modified: meta.modified().ok(),
        });
    }
    let db_names: HashSet<_> = entries
        .iter()
        .filter(|e| e.kind == Kind::Database)
        .map(|e| e.name.clone())
        .collect();
    entries.retain(|e| {
        !["-wal", "-shm", "-journal"].iter().any(|suffix| {
            e.name
                .strip_suffix(suffix)
                .is_some_and(|base| db_names.contains(base))
        })
    });
    Ok(entries)
}
fn native_zip_error(error: zip::result::ZipError) -> String {
    match error {
        zip::result::ZipError::Io(e) => io(e),
        _ => "storage_archive".into(),
    }
}

pub(super) fn export(
    root: &Path,
    dest: &Path,
    old: &Connection,
    emit: &mut impl FnMut(Progress),
) -> Result<u64> {
    let root = root.canonicalize().map_err(io)?;
    let parent = dest
        .parent()
        .ok_or("storage_path")?
        .canonicalize()
        .map_err(io)?;
    if parent.starts_with(&root)
        || dest.is_dir()
        || (dest.exists() && dest.canonicalize().map_err(io)?.starts_with(&root))
    {
        return Err("storage_archive_location".into());
    }
    emit(progress("archive", 0, None));
    let files = entries(&root, None)?;
    let mut total: u64 = files
        .iter()
        .filter(|e| matches!(e.kind, Kind::File | Kind::Database))
        .map(|e| e.size)
        .sum();
    let mut done = 0;
    let mut work = scratch::Scratch::create(&root, &parent)?;
    let mut writer = ZipWriter::new(work.output()?);
    let mut buffer = vec![0; 128 * 1024];
    let mut manifest = Vec::with_capacity(files.len());
    for e in &files {
        let options = SimpleFileOptions::default()
            .compression_method(CompressionMethod::Deflated)
            .compression_level(Some(1))
            .unix_permissions(e.permissions)
            .large_file(true);
        if e.kind == Kind::Directory {
            let name = format!("{}/", e.name);
            writer
                .add_directory(&name, options)
                .map_err(native_zip_error)?;
            manifest.push((name, 0));
            continue;
        }
        if e.kind == Kind::Link {
            let target = fs::read_link(&e.path).map_err(io)?;
            // Store a relative link as a link; never traverse it or publish an escaping archive member.
            if target.is_absolute() || !e.path.canonicalize().map_err(io)?.starts_with(&root) {
                return Err("storage_path".into());
            }
            let target = target.to_str().ok_or("storage_path")?.replace('\\', "/");
            writer
                .add_symlink(&e.name, &target, options)
                .map_err(native_zip_error)?;
            manifest.push((e.name.clone(), target.len() as u64));
            continue;
        }
        let mut input = if e.kind == Kind::Database {
            let snapshot = work.snapshot();
            let mut db = Connection::open(&snapshot).map_err(sql)?;
            let other;
            let source = if e.name == DATABASE {
                old
            } else {
                other = Connection::open_with_flags(&e.path, OpenFlags::SQLITE_OPEN_READ_ONLY)
                    .map_err(sql)?;
                &other
            };
            copy_pages(source, &mut db, |d, t| {
                emit(progress("snapshot", d, Some(t)))
            })?;
            drop(db);
            let snap = File::open(&snapshot).map_err(io)?;
            total = total.saturating_sub(e.size) + snap.metadata().map_err(io)?.len();
            snap
        } else {
            File::open(&e.path).map_err(io)?
        };
        writer
            .start_file(&e.name, options)
            .map_err(native_zip_error)?;
        let mut count = 0u64;
        loop {
            let n = input.read(&mut buffer).map_err(io)?;
            if n == 0 {
                break;
            }
            writer.write_all(&buffer[..n]).map_err(io)?;
            count += n as u64;
            done += n as u64;
            emit(progress("archive", done, Some(total)));
        }
        if e.kind == Kind::File {
            let meta = fs::metadata(&e.path).map_err(io)?;
            if count != e.size || meta.modified().ok() != e.modified {
                return Err("storage_changed".into());
            }
        }
        manifest.push((e.name.clone(), count));
    }
    writer
        .finish()
        .map_err(native_zip_error)?
        .sync_all()
        .map_err(io)?;
    let mut archive =
        ZipArchive::new(File::open(work.partial()).map_err(io)?).map_err(native_zip_error)?;
    if manifest.len() != archive.len() {
        return Err("storage_archive".into());
    }
    let verify_total = manifest.iter().map(|(_, n)| n).sum();
    let mut checked = 0;
    emit(progress("archiveCheck", 0, Some(verify_total)));
    for (index, (name, size)) in manifest.iter().enumerate() {
        let mut member = archive.by_index(index).map_err(native_zip_error)?;
        if member.name() != name || member.size() != *size {
            return Err("storage_archive".into());
        }
        let mut read = 0u64;
        loop {
            let n = member.read(&mut buffer).map_err(io)?;
            if n == 0 {
                break;
            }
            read += n as u64;
            checked += n as u64;
            emit(progress("archiveCheck", checked, Some(verify_total)));
        }
        if read != *size {
            return Err("storage_archive".into());
        }
    }
    drop(archive);
    let after = entries(&root, Some(work.directory()))?;
    if files.len() != after.len()
        || files.iter().zip(&after).any(|(a, b)| {
            a.name != b.name
                || a.kind != b.kind
                || (matches!(a.kind, Kind::File | Kind::Link)
                    && (a.size != b.size || a.modified != b.modified))
        })
    {
        return Err("storage_changed".into());
    }
    let len = fs::metadata(work.partial()).map_err(io)?.len();
    fs::rename(work.partial(), dest).map_err(io)?;
    #[cfg(unix)]
    File::open(&parent)
        .and_then(|dir| dir.sync_all())
        .map_err(io)?;
    Ok(len)
}
