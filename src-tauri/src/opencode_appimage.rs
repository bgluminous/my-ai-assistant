//! The GUI's transient AppImage mount disappears when switching closes it.
//! Extract only its packaged standalone engine on demand and keep it through OAuth.
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Mutex, OnceLock},
    time::{Duration, Instant, SystemTime},
};

struct Engine {
    source: PathBuf,
    modified: SystemTime,
    size: u64,
    directory: tempfile::TempDir,
}
const CLI: &str = "squashfs-root/resources/opencode-cli";
const ERROR: &str = "opencode_desktop_cli_not_found";
fn engines() -> &'static Mutex<Vec<Engine>> {
    static CACHE: OnceLock<Mutex<Vec<Engine>>> = OnceLock::new();
    CACHE.get_or_init(Default::default)
}
pub fn resolve(app: &Path) -> Result<PathBuf, String> {
    let source = app.canonicalize().map_err(|_| ERROR)?;
    let metadata = source.metadata().map_err(|_| ERROR)?;
    let modified = metadata.modified().map_err(|_| ERROR)?;
    let mut cache = engines().lock().map_err(|_| ERROR)?;
    if let Some(engine) = cache
        .iter()
        .find(|e| e.source == source && e.size == metadata.len() && e.modified == modified)
    {
        return Ok(engine.directory.path().join(CLI));
    }
    let directory = tempfile::tempdir().map_err(|_| ERROR)?;
    let mut child = Command::new(&source)
        .args(["--appimage-extract", "resources/opencode-cli"])
        .current_dir(directory.path())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| ERROR)?;
    let deadline = Instant::now() + Duration::from_secs(45);
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => break,
            Ok(Some(_)) => return Err(ERROR.into()),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(100)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(ERROR.into());
            }
        }
    }
    let cli = directory.path().join(CLI);
    if !fs::canonicalize(&cli).is_ok_and(|p| p.starts_with(directory.path()))
        || !crate::local_client::linux::executable(&cli)
    {
        return Err(ERROR.into());
    }
    cache.push(Engine {
        source,
        modified,
        size: metadata.len(),
        directory,
    });
    Ok(cli)
}
pub fn clear() {
    if let Ok(mut cache) = engines().lock() {
        cache.clear();
    }
}
