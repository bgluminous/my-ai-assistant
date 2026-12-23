//! 设置页的公共客户端扫描。扫描只返回候选路径，点击「完成」才由各自的设置命令保存。
use serde::{Deserialize, Serialize};
use std::{
    collections::VecDeque,
    fs,
    path::PathBuf,
    sync::{
        atomic::{AtomicU32, Ordering},
        Mutex,
    },
    time::{Duration, Instant},
};
use tauri::{AppHandle, Emitter};

#[cfg(windows)]
#[path = "client_scan_windows.rs"]
pub(crate) mod windows;

#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Client {
    Cursor,
    Codex,
    Claude,
    Opencode,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Program {
    Desktop,
    #[cfg(windows)]
    Bundled,
    #[cfg(windows)]
    Standalone,
}

#[derive(Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScanProgress {
    scan_id: u32,
    drive: String,
    depth: usize,
    scanned: usize,
    desktop_exe_path: Option<PathBuf>,
    cli_exe_path: Option<PathBuf>,
    cancelled: bool,
    can_continue: bool,
}

struct Walk {
    pending: VecDeque<(PathBuf, usize)>,
    scanned: usize,
    seen: Vec<PathBuf>,
}

impl Walk {
    fn new(roots: Vec<PathBuf>) -> Self {
        Self {
            pending: roots.into_iter().map(|path| (path, 0)).collect(),
            scanned: 0,
            seen: Vec::new(),
        }
    }

    fn record(
        &mut self,
        state: &mut ScanProgress,
        client: Client,
        path: PathBuf,
        kind: Program,
    ) -> bool {
        let slot = match kind {
            Program::Desktop => &mut state.desktop_exe_path,
            #[cfg(windows)]
            Program::Standalone => &mut state.cli_exe_path,
            #[cfg(windows)]
            Program::Bundled => return false,
        };
        if slot.is_some() {
            return false;
        }
        if client == Client::Cursor {
            if self
                .seen
                .iter()
                .any(|p| crate::local_client::same_path(p, &path))
            {
                return false;
            }
            self.seen.push(path.clone());
        }
        *slot = Some(path);
        true
    }

    fn scan(
        &mut self,
        scan_id: u32,
        client: Client,
        cancelled: impl Fn() -> bool,
        mut report: impl FnMut(&ScanProgress),
    ) -> ScanProgress {
        const INTERVAL: Duration = Duration::from_millis(180);
        #[cfg(windows)]
        let known = if client == Client::Opencode {
            crate::opencode_local::desktop_candidates()
        } else {
            vec![]
        };
        let mut status = ScanProgress {
            scan_id,
            scanned: self.scanned,
            ..Default::default()
        };
        let mut last_report = Instant::now();
        // 所有磁盘的根目录先入队。子目录始终追加到队尾，保证跨盘逐层推进。
        'folders: while let Some((dir, depth)) = self.pending.pop_front() {
            if cancelled() {
                status.cancelled = true;
                break;
            }
            status.depth = depth;
            #[cfg(windows)]
            let location = dir
                .components()
                .next()
                .map(|prefix| prefix.as_os_str().to_string_lossy())
                .unwrap_or_default();
            #[cfg(not(windows))]
            let location = dir.to_string_lossy();
            let changed_drive = cfg!(windows) && status.drive != location;
            if changed_drive || !cfg!(windows) {
                status.drive.clear();
                status.drive.push_str(&location);
            }
            if changed_drive || last_report.elapsed() >= INTERVAL {
                report(&status);
                last_report = Instant::now();
            }
            let Ok(entries) = fs::read_dir(&dir) else {
                continue;
            };
            self.scanned += 1;
            status.scanned = self.scanned;
            for entry in entries.flatten() {
                if cancelled() {
                    status.cancelled = true;
                    break 'folders;
                }
                if last_report.elapsed() >= INTERVAL {
                    report(&status);
                    last_report = Instant::now();
                }
                let Ok(meta) = entry.metadata() else { continue };
                #[cfg(windows)]
                if windows::skip_entry(&meta) {
                    continue;
                }
                if meta.is_dir() {
                    #[cfg(target_os = "macos")]
                    if entry.file_name().eq_ignore_ascii_case("Cursor.app") {
                        self.record(&mut status, client, entry.path(), Program::Desktop);
                        continue;
                    }
                    #[cfg(not(windows))]
                    if depth >= 8
                        || crate::cursor_local::skip_scan_dir(&entry.file_name().to_string_lossy())
                    {
                        continue;
                    }
                    self.pending.push_back((entry.path(), depth + 1));
                    continue;
                }
                #[cfg(windows)]
                let kind = {
                    if !meta.is_file() || !windows::matches_name(client, &entry.file_name()) {
                        continue;
                    }
                    windows::classify(client, &entry.path(), &known)
                };
                #[cfg(not(windows))]
                let kind = {
                    if !crate::cursor_local::scan_candidate(
                        &entry.path(),
                        &entry.file_name().to_string_lossy(),
                    ) {
                        continue;
                    }
                    Program::Desktop
                };
                if self.record(&mut status, client, entry.path(), kind) {
                    report(&status);
                    last_report = Instant::now();
                }
                if status.desktop_exe_path.is_some() && status.cli_exe_path.is_some() {
                    break 'folders;
                }
            }
            // Cursor 只有一个路径。读完命中目录的子目录后暂停，供「搜索下一个」续查。
            if client == Client::Cursor && status.desktop_exe_path.is_some() {
                status.can_continue = !self.pending.is_empty();
                break;
            }
        }
        status.cancelled |= cancelled();
        status
    }
}

// 每次搜索分配新编号。即使取消先于工作线程到达，也不会被启动逻辑重置。
static GENERATION: AtomicU32 = AtomicU32::new(0);
static PAUSED_CURSOR: Mutex<Option<(u32, Walk)>> = Mutex::new(None);

#[tauri::command]
pub fn client_scan_targets() -> Vec<Client> {
    if cfg!(windows) {
        vec![
            Client::Cursor,
            Client::Codex,
            Client::Claude,
            Client::Opencode,
        ]
    } else {
        vec![]
    }
}

#[tauri::command]
pub fn client_scan_prepare() -> u32 {
    GENERATION.fetch_add(1, Ordering::SeqCst).wrapping_add(1)
}

#[tauri::command]
pub fn client_scan_cancel(scan_id: u32) {
    let _ = GENERATION.compare_exchange(
        scan_id,
        scan_id.wrapping_add(1),
        Ordering::SeqCst,
        Ordering::SeqCst,
    );
    let mut paused = PAUSED_CURSOR.lock().unwrap_or_else(|e| e.into_inner());
    if paused.as_ref().is_some_and(|(id, _)| *id == scan_id) {
        *paused = None;
    }
}

#[tauri::command]
pub async fn client_scan_run(
    app: AppHandle,
    client: Client,
    scan_id: u32,
    resume_id: Option<u32>,
) -> Result<ScanProgress, String> {
    if !cfg!(windows) && client != Client::Cursor {
        return Err("unsupported_platform".into());
    }
    let operation = crate::operations::begin()?;
    tauri::async_runtime::spawn_blocking(move || {
        let _operation = operation;
        let stopped = || GENERATION.load(Ordering::SeqCst) != scan_id;
        let previous = {
            let mut paused = PAUSED_CURSOR.lock().unwrap_or_else(|e| e.into_inner());
            if stopped() {
                return Ok(ScanProgress {
                    scan_id,
                    cancelled: true,
                    ..Default::default()
                });
            }
            paused
                .take()
                .filter(|(id, _)| client == Client::Cursor && Some(*id) == resume_id)
        };
        let mut walk = match previous {
            Some((_, walk)) => walk,
            None => {
                #[cfg(windows)]
                let roots = windows::roots();
                #[cfg(not(windows))]
                let roots = crate::cursor_local::scan_roots();
                Walk::new(roots)
            }
        };
        let result = walk.scan(scan_id, client, stopped, |p| {
            if app.emit("client-scan-progress", p).is_err() {
                client_scan_cancel(scan_id);
            }
        });
        if result.scanned == 0 && !result.cancelled {
            return Err("client_scan_no_roots".to_owned());
        }
        if result.can_continue {
            let mut paused = PAUSED_CURSOR.lock().unwrap_or_else(|e| e.into_inner());
            if !stopped() {
                *paused = Some((scan_id, walk));
            }
        }
        Ok(result)
    })
    .await
    .map_err(|_| "client_scan_failed".to_owned())?
}

#[cfg(all(test, windows))]
#[path = "tests/client_scan.rs"]
mod tests;
