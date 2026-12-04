//! Recover only this application's unfinished archive files. The SQLite source lock serializes
//! cleanup with exports. Names and ownership markers must agree before an external partial is removed.
use super::{io, Result};
use std::{
    fs::{self, File, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
};

const PREFIX: &str = ".maa-history-work-";
const OWNER: &str = "owner.json";
#[derive(serde::Serialize, serde::Deserialize)]
struct Owner {
    token: String,
    destination_directory: PathBuf,
    partial_created: bool,
}

pub(super) struct Scratch {
    dir: PathBuf,
    owner: Owner,
}
impl Scratch {
    pub(super) fn create(root: &Path, parent: &Path) -> Result<Self> {
        let token = crate::codex_store::random_id()?;
        let dir = root.join(format!("{PREFIX}{token}"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            fs::DirBuilder::new().mode(0o700).create(&dir).map_err(io)?;
        }
        #[cfg(not(unix))]
        fs::create_dir(&dir).map_err(io)?;
        let work = Self {
            dir,
            owner: Owner {
                token,
                destination_directory: parent.to_owned(),
                partial_created: false,
            },
        };
        work.save_owner()?;
        Ok(work)
    }
    fn save_owner(&self) -> Result<()> {
        let bytes = serde_json::to_vec(&self.owner).map_err(|_| "storage_path")?;
        let staging = self.dir.join("owner.new");
        let mut marker = File::create_new(&staging).map_err(io)?;
        marker
            .write_all(&bytes)
            .and_then(|_| marker.sync_all())
            .map_err(io)?;
        drop(marker);
        fs::rename(staging, self.dir.join(OWNER)).map_err(io)
    }
    pub(super) fn directory(&self) -> &Path {
        &self.dir
    }
    pub(super) fn snapshot(&self) -> PathBuf {
        self.dir.join("database.sqlite")
    }
    pub(super) fn partial(&self) -> PathBuf {
        self.owner
            .destination_directory
            .join(format!(".maa-history-{}.partial", self.owner.token))
    }
    pub(super) fn output(&mut self) -> Result<File> {
        let mut options = OpenOptions::new();
        options.read(true).write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let file = options.open(self.partial()).map_err(io)?;
        self.owner.partial_created = true;
        self.save_owner()?;
        Ok(file)
    }
    fn load(dir: &Path) -> Option<Self> {
        let token = dir.file_name()?.to_str()?.strip_prefix(PREFIX)?;
        if token.len() != 32
            || !token.bytes().all(|b| b.is_ascii_hexdigit())
            || !fs::symlink_metadata(dir).ok()?.is_dir()
        {
            return None;
        }
        let marker = dir.join(OWNER);
        let meta = fs::symlink_metadata(&marker).ok()?;
        if !meta.is_file() || meta.len() > 65536 {
            return None;
        }
        let owner: Owner = serde_json::from_slice(&fs::read(marker).ok()?).ok()?;
        if owner.token != token || !owner.destination_directory.is_absolute() {
            return None;
        }
        Some(Self {
            dir: dir.to_owned(),
            owner,
        })
    }
    fn cleanup(&self) {
        for file in [
            "database.sqlite",
            "database.sqlite-journal",
            "database.sqlite-wal",
            "database.sqlite-shm",
            "owner.new",
        ] {
            let _ = fs::remove_file(self.dir.join(file));
        }
        if self.owner.partial_created {
            match fs::remove_file(self.partial()) {
                Ok(()) => (),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
                Err(_) => return,
            }
        }
        let _ = fs::remove_file(self.dir.join(OWNER));
        let _ = fs::remove_dir(&self.dir);
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        self.cleanup();
    }
}

pub(super) fn recover(root: &Path) -> Result<()> {
    for entry in fs::read_dir(root).map_err(io)? {
        let entry = entry.map_err(io)?;
        if entry.file_name().to_string_lossy().starts_with(PREFIX) {
            drop(Scratch::load(&entry.path()));
        }
    }
    Ok(())
}
