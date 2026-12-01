//! User-installed Linux desktop clients. Only match the selected installation.
use std::{
    fs,
    io::{BufRead, BufReader, Read},
    os::unix::{ffi::OsStrExt, fs::PermissionsExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

pub fn executable(path: &Path) -> bool {
    path.is_absolute()
        && fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

pub fn candidates(system: &[&str], command: &str, product: &str) -> Vec<PathBuf> {
    let mut paths: Vec<_> = system.iter().map(PathBuf::from).collect();
    let mut data_dirs = Vec::new();
    if let Some(user) = crate::paths::env_nonempty("XDG_DATA_HOME")
        .filter(|p| p.is_absolute())
        .or_else(|| crate::paths::home_dir().map(|p| p.join(".local/share")))
    {
        data_dirs.push(user);
    }
    let search = std::env::var_os("XDG_DATA_DIRS")
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    data_dirs.extend(std::env::split_paths(&search).filter(|d| d.is_absolute()));
    let ids: &[&str] = match product {
        "OpenCode" => &["ai.opencode.desktop", "opencode-desktop.desktop"],
        "Cursor" => &["cursor.desktop"],
        "Claude" => &["claude-desktop.desktop", "Claude.desktop"],
        "ChatGPT" => &[
            "chatgpt.desktop",
            "com.openai.chat.desktop",
            "chatgpt-desktop.desktop",
        ],
        _ => &[],
    };
    for dir in data_dirs {
        for id in ids {
            let Ok(entry) = fs::read_to_string(dir.join("applications").join(id)) else {
                continue;
            };
            if let Some(path) = entry_executable(&entry) {
                if path.is_absolute()
                    && (system
                        .iter()
                        .any(|s| Path::new(s).file_name() == path.file_name())
                        || appimage_named(&path, product))
                {
                    paths.push(path);
                }
            }
        }
    }
    if let Some(path) = std::env::var_os("PATH") {
        paths.extend(
            std::env::split_paths(&path)
                .filter(|p| p.is_absolute())
                .map(|p| p.join(command)),
        );
    }
    if let Some(home) = crate::paths::home_dir() {
        for dir in [home.join("Applications"), home.join(".local/bin")] {
            paths.push(dir.join(command));
            if let Ok(entries) = fs::read_dir(dir) {
                let mut images: Vec<_> = entries
                    .flatten()
                    .map(|e| e.path())
                    .filter(|p| appimage_named(p, product))
                    .collect();
                images.sort();
                paths.extend(images);
            }
        }
    }
    paths
}

fn entry_executable(entry: &str) -> Option<PathBuf> {
    let mut main = false;
    for line in entry.lines().map(str::trim) {
        if line.starts_with('[') {
            main = line == "[Desktop Entry]";
            continue;
        }
        if !main {
            continue;
        }
        if let Some(value) = line.strip_prefix("Exec=") {
            let value = value.trim_start();
            let program = match value.strip_prefix('"') {
                Some(quoted) => quoted.split_once('"')?.0,
                None => value.split_ascii_whitespace().next()?,
            };
            return Some(program.into());
        }
    }
    None
}

pub fn appimage_named(path: &Path, product: &str) -> bool {
    let stem = path
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .to_ascii_lowercase();
    let product = product.to_ascii_lowercase();
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("appimage"))
        && (stem == product
            || stem
                .strip_prefix(&product)
                .is_some_and(|s| s.starts_with(['-', '_', '.'])))
}

pub fn is_appimage(path: &Path) -> bool {
    let mut header = [0u8; 11];
    fs::File::open(path)
        .and_then(|mut file| file.read_exact(&mut header))
        .is_ok()
        && header.starts_with(b"\x7fELF")
        && &header[8..] == b"AI\x02"
}

// The AppImage runtime exports the original file path to its mounted GUI. Only
// inspect this one field on a matching, same-user GUI inside an AppImage mount.
fn image_matches(pid: u32, original: &Path) -> bool {
    let Ok(file) = fs::File::open(format!("/proc/{pid}/environ")) else {
        return false;
    };
    BufReader::new(file.take(2 * 1024 * 1024))
        .split(0)
        .map_while(Result::ok)
        .filter_map(|field| field.strip_prefix(b"APPIMAGE=").map(Vec::from))
        .any(|value| super::same_path(Path::new(std::ffi::OsStr::from_bytes(&value)), original))
}

pub fn desktop_pids(app: &Path, binary_names: &[&str]) -> Vec<u32> {
    desktops(app, binary_names)
        .into_iter()
        .map(|(pid, _)| pid)
        .collect()
}

fn command_profile(args: &[u8]) -> Option<Option<PathBuf>> {
    let mut args = args.split(|&b| b == 0).skip(1);
    let mut profile = None;
    while let Some(arg) = args.next() {
        if arg.starts_with(b"--type=") || arg.ends_with(b"/resources/app/out/cli.js") {
            return None;
        }
        let dir = if arg == b"--user-data-dir" {
            args.next()
        } else {
            arg.strip_prefix(b"--user-data-dir=")
        };
        if let Some(dir) = dir {
            profile = Some(PathBuf::from(std::ffi::OsStr::from_bytes(dir)));
        }
    }
    Some(profile)
}

fn desktops(app: &Path, binary_names: &[&str]) -> Vec<(u32, Option<PathBuf>)> {
    let selected = app.canonicalize().unwrap_or_else(|_| app.to_owned());
    let image = is_appimage(&selected);
    // Packages such as Cursor expose a shell launcher in <installation>/bin.
    let package = selected
        .parent()
        .and_then(|parent| {
            if parent.file_name().is_some_and(|n| n == "bin") {
                parent.parent()
            } else {
                Some(parent)
            }
        })
        .filter(|dir| {
            dir.join("resources/app.asar").is_file()
                || dir.join("resources/app/product.json").is_file()
        });
    crate::process::list_processes()
        .into_iter()
        .filter_map(|p| {
            let exe = p.exe.as_ref()?;
            let matched = if image {
                let is_gui = exe
                    .file_name()
                    .is_some_and(|n| binary_names.iter().any(|name| n == *name));
                is_gui
                    && exe.ancestors().any(|a| {
                        a.file_name()
                            .is_some_and(|n| n.as_bytes().starts_with(b".mount_"))
                    })
                    && image_matches(p.pid, &selected)
            } else {
                exe == &selected
                    || package.is_some_and(|dir| {
                        exe.parent() == Some(dir)
                            && exe
                                .file_name()
                                .is_some_and(|n| binary_names.iter().any(|name| n == *name))
                    })
            };
            if !matched {
                return None;
            }
            let args = fs::read(format!("/proc/{}/cmdline", p.pid)).ok()?;
            command_profile(&args).map(|dir| (p.pid, dir))
        })
        .collect()
}

// First Option distinguishes a closed client from its running default profile.
pub fn current_profile(app: &Path, names: &[&str]) -> Result<Option<Option<PathBuf>>, String> {
    let mut profiles: Vec<_> = desktops(app, names)
        .into_iter()
        .map(|(_, dir)| dir)
        .collect();
    profiles.sort();
    profiles.dedup();
    if profiles.len() > 1 || profiles.iter().flatten().any(|p| !p.is_absolute()) {
        return Err("clients_close_other_profiles".into());
    }
    Ok(profiles.pop())
}

pub fn valid_gui(path: &Path, cli: &str, configured_cli: &str) -> bool {
    if !executable(path) {
        return false;
    }
    if !configured_cli.is_empty() && super::same_path(path, Path::new(configured_cli)) {
        return false;
    }
    let real = path.canonicalize().unwrap_or_else(|_| path.to_owned());
    is_appimage(&real)
        || real
            .parent()
            .is_some_and(|p| p.join("resources/app.asar").is_file())
        || !super::cli_candidates(cli, "")
            .iter()
            .any(|p| super::same_path(p, &real))
}

pub fn launch(app: &Path, profile: Option<&Path>) -> bool {
    if !executable(app) {
        return false;
    }
    let mut command = Command::new(app);
    if let Some(dir) = profile {
        let mut arg = std::ffi::OsString::from("--user-data-dir=");
        arg.push(dir);
        command.arg(arg);
    }
    if std::env::var_os("APPIMAGE").is_some() {
        for name in ["APPIMAGE", "APPDIR", "OWD", "LD_LIBRARY_PATH"] {
            command.env_remove(name);
        }
    }
    match command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(mut child) => {
            std::thread::spawn(move || {
                let _ = child.wait();
            });
            true
        }
        Err(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn linux_resolves_desktop_entries_and_skips_helpers() {
        let entry = "[Desktop Entry]\nExec=\"/opt/My App/client\" %U\n[Desktop Action New]\nExec=/bin/other";
        assert_eq!(
            entry_executable(entry).unwrap(),
            Path::new("/opt/My App/client")
        );
        assert_eq!(
            command_profile(b"gui\0--user-data-dir=/home/test/my profile\0"),
            Some(Some("/home/test/my profile".into()))
        );
        assert_eq!(command_profile(b"gui\0--type=renderer\0"), None);
        assert_eq!(
            command_profile(b"gui\0/opt/client/resources/app/out/cli.js\0"),
            None
        );
        assert!(appimage_named(
            Path::new("OpenCode-2.3.0.AppImage"),
            "OpenCode"
        ));
        assert!(!appimage_named(
            Path::new("OpenCodeOther.AppImage"),
            "OpenCode"
        ));
    }
}
