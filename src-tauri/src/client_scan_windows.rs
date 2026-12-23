//! Windows 固定盘和各客户端的文件识别。先匹配文件名，再按安装结构区分同名的 GUI 与 CLI。
use super::{Client, Program};
use crate::opencode_local::windows as opencode;
use std::{
    ffi::OsStr,
    fs::{self, File},
    io::{Read, Seek, SeekFrom},
    os::windows::fs::MetadataExt,
    path::{Path, PathBuf},
};

pub(super) fn roots() -> Vec<PathBuf> {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetLogicalDrives() -> u32;
        fn GetDriveTypeW(root: *const u16) -> u32;
    }
    // 先过滤盘符类型，避免对断开的网络映射执行文件系统探测。
    let mask = unsafe { GetLogicalDrives() };
    fixed_roots(mask, |root| unsafe { GetDriveTypeW(root.as_ptr()) })
}

pub(super) fn fixed_roots(mask: u32, drive_type: impl Fn(&[u16; 4]) -> u32) -> Vec<PathBuf> {
    const DRIVE_FIXED: u32 = 3;
    (b'A'..=b'Z')
        .filter(|&letter| mask & (1 << (letter - b'A')) != 0)
        .filter(|&letter| {
            let root = [letter as u16, b':' as u16, b'\\' as u16, 0];
            drive_type(&root) == DRIVE_FIXED
        })
        .map(|letter| PathBuf::from(format!("{}:\\", letter as char)))
        .collect()
}

pub(super) fn skip_entry(meta: &fs::Metadata) -> bool {
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

pub(super) fn matches_name(client: Client, name: &OsStr) -> bool {
    let names: &[&str] = match client {
        Client::Cursor => &["Cursor.exe"],
        Client::Codex => &["ChatGPT.exe", "codex.exe", "codex.cmd", "codex.bat"],
        Client::Claude => &["claude.exe", "claude.cmd", "claude.bat"],
        Client::Opencode => return opencode::matches_name(name),
    };
    names.iter().any(|n| name.eq_ignore_ascii_case(n))
}

// 自定义安装目录里 Codex.exe / Claude.exe 也可能是独立 CLI。
// 仅读取 PE 文件头中的 Subsystem，不加载、执行文件或运行命令脚本。
pub(crate) fn executable_kind(path: &Path) -> Option<Program> {
    let mut file = File::open(path).ok()?;
    let mut dos = [0u8; 64];
    file.read_exact(&mut dos).ok()?;
    if &dos[..2] != b"MZ" {
        return None;
    }
    let offset = u32::from_le_bytes(dos[60..64].try_into().ok()?);
    file.seek(SeekFrom::Start(offset.into())).ok()?;
    // PE 签名 + COFF 文件头共 24 字节。PE32 和 PE32+ 的 Subsystem 偏移均为 68。
    let mut header = [0u8; 24 + 70];
    file.read_exact(&mut header).ok()?;
    if &header[..4] != b"PE\0\0"
        || u16::from_le_bytes([header[20], header[21]]) < 70
        || !matches!(u16::from_le_bytes([header[24], header[25]]), 0x10b | 0x20b)
    {
        return None;
    }
    match u16::from_le_bytes([header[92], header[93]]) {
        2 => Some(Program::Desktop),
        3 => Some(Program::Standalone),
        _ => None,
    }
}

pub(crate) fn classify(client: Client, path: &Path, known: &[PathBuf]) -> Program {
    match client {
        Client::Opencode => return opencode::classify(path, known),
        Client::Cursor => return Program::Desktop,
        _ => {}
    }
    let dir = path.parent().unwrap_or(Path::new(""));
    let name = path.file_name().unwrap_or_default();
    if dir.ancestors().any(|p| {
        p.file_name()
            .is_some_and(|n| n.eq_ignore_ascii_case("resources"))
    }) {
        return Program::Bundled;
    }
    if !path
        .extension()
        .is_some_and(|s| s.eq_ignore_ascii_case("exe"))
    {
        return Program::Standalone;
    }
    if name.eq_ignore_ascii_case("ChatGPT.exe") {
        return Program::Desktop;
    }
    let folder = dir.file_name().unwrap_or_default();
    let store_or_app = dir.ancestors().take(3).any(|p| {
        let Some(base) = p.file_name() else {
            return false;
        };
        let base = base.to_string_lossy().to_ascii_lowercase();
        match client {
            Client::Codex => {
                base.starts_with("openai.codex_") || base.starts_with("openai.chatgpt_")
            }
            Client::Claude => {
                base == "anthropicclaude"
                    || base.starts_with("anthropicclaude_")
                    || base.starts_with("anthropic.claude_")
                    || base.starts_with("claude_")
            }
            _ => false,
        }
    });
    if store_or_app
        || dir.join("resources/app.asar").is_file()
        || dir.join("chrome_elf.dll").is_file()
    {
        return Program::Desktop;
    }
    if let Some(kind) = executable_kind(path) {
        return kind;
    }
    if (client == Client::Codex && folder.eq_ignore_ascii_case("Codex"))
        || (client == Client::Claude
            && (folder.eq_ignore_ascii_case("Claude")
                || folder.eq_ignore_ascii_case("Claude Desktop")))
    {
        Program::Desktop
    } else {
        Program::Standalone
    }
}

/// Codex 和 Claude 的安装目录、商店包来源各异，快捷探测与全盘扫描共用分类规则。
pub(crate) fn detect_pair(
    client: Client,
    desktop: &str,
    cli: &str,
    installed: impl FnOnce() -> Vec<PathBuf>,
) -> serde_json::Value {
    let command = match client {
        Client::Codex => "codex",
        Client::Claude => "claude",
        _ => unreachable!("only Codex and Claude have paired Windows launchers"),
    };
    use crate::local_client::{cli_candidates, same_path, valid_desktop_path};
    // 对已知名称也检查旧配置，避免把上次误选的内置 CLI 当作独立安装。保留自定义启动器。
    let compatible = |path: &Path, kind: Program| {
        !matches_name(client, path.file_name().unwrap_or_default())
            || classify(client, path, &[]) == kind
    };
    let mut desktop = Some(PathBuf::from(desktop.trim()))
        .filter(|p| valid_desktop_path(p) && compatible(p, Program::Desktop));
    let mut cli = Some(PathBuf::from(cli.trim())).filter(|p| {
        p.is_file()
            && compatible(p, Program::Standalone)
            && desktop.as_ref().is_none_or(|app| !same_path(app, p))
    });

    // 用户指定的有效路径优先。安装目录也可能只装了命令行版，PATH 中也可能是桌面版。
    let candidates = if desktop.is_none() {
        installed()
    } else {
        vec![]
    };
    let commands = if cli.is_none() {
        cli_candidates(command, "")
    } else {
        vec![]
    };
    for path in candidates.into_iter().chain(commands) {
        if !path.is_file() {
            continue;
        }
        match classify(client, &path, &[]) {
            Program::Desktop
                if desktop.is_none() && cli.as_ref().is_none_or(|p| !same_path(p, &path)) =>
            {
                desktop = Some(path)
            }
            Program::Standalone
                if cli.is_none() && desktop.as_ref().is_none_or(|p| !same_path(p, &path)) =>
            {
                cli = Some(path)
            }
            _ => {}
        }
        if desktop.is_some() && cli.is_some() {
            break;
        }
    }
    serde_json::json!({ "exePath": desktop, "cliExePath": cli })
}
