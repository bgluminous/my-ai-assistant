//! Windows 上的 OpenCode 安装布局。快速探测和全盘搜索共用相同的分类规则。
use super::bundled_cli;
use crate::{client_scan::Program, local_client::same_path};
use std::{
    ffi::OsStr,
    path::{Path, PathBuf},
};

const DESKTOP: &str = "opencode-desktop.exe";
const LEGACY: &str = "OpenCode.exe";
const CLI: &str = "opencode-cli.exe";

pub(super) fn desktop_candidates(
    local: Option<PathBuf>,
    program_files: impl IntoIterator<Item = PathBuf>,
) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(base) = local {
        dirs.extend([
            base.join("Programs").join("ai.opencode.desktop"),
            base.join("Programs").join("OpenCode"),
            base.join("OpenCode"),
        ]);
    }
    for base in program_files {
        dirs.extend([base.join("ai.opencode.desktop"), base.join("OpenCode")]);
    }
    dirs.into_iter()
        .flat_map(|dir| [dir.join(DESKTOP), dir.join(LEGACY)])
        .collect()
}

fn named(path: &Path, name: &str) -> bool {
    path.file_name()
        .is_some_and(|s| s.eq_ignore_ascii_case(name))
}

pub(crate) fn matches_name(name: &OsStr) -> bool {
    [DESKTOP, LEGACY, CLI]
        .iter()
        .any(|target| name.eq_ignore_ascii_case(target))
}

// Windows 文件名不区分大小写。旧版 Desktop 和独立 CLI 都可以叫 opencode.exe。
// 先排除配套程序，即使另一份 Desktop 已经被选中也不能把它的内置 CLI 当成独立安装。
pub(crate) fn classify(path: &Path, known: &[PathBuf]) -> Program {
    if named(path, DESKTOP) {
        return Program::Desktop;
    }
    let dir = path.parent().unwrap_or(Path::new(""));
    if named(dir, "resources")
        && dir
            .parent()
            .is_some_and(|root| root.join(DESKTOP).is_file() || root.join(LEGACY).is_file())
    {
        return Program::Bundled;
    }
    if named(path, CLI) {
        if dir.join(DESKTOP).is_file() || dir.join(LEGACY).is_file() {
            return Program::Bundled;
        }
    } else if named(path, LEGACY) && !dir.join(DESKTOP).is_file() {
        if dir.join("resources/app.asar").is_file() || bundled_cli(path).is_some() {
            return Program::Desktop;
        }
        // 同名程序以实际类型为准，仅在无法读取文件头时用安装目录兜底。
        if let Some(kind) = crate::client_scan::windows::executable_kind(path) {
            return kind;
        }
        if known.iter().any(|p| same_path(p, path)) {
            return Program::Desktop;
        }
    }
    Program::Standalone
}

#[cfg(test)]
#[path = "tests/opencode_windows.rs"]
mod tests;
