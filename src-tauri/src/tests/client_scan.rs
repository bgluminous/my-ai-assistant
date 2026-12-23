use super::*;
use std::cell::Cell;
use windows::fixed_roots;

#[test]
fn only_fixed_drives_enter_the_first_level() {
    let roots = fixed_roots(0b111100, |path| {
        assert_eq!(&path[1..], &[b':' as u16, b'\\' as u16, 0]);
        match path[0] as u8 {
            b'C' | b'F' => 3,
            b'D' => 2, // 可移动
            b'E' => 4, // 网络映射
            _ => panic!("unexpected drive"),
        }
    });
    assert_eq!(roots, [PathBuf::from("C:\\"), PathBuf::from("F:\\")]);
}

fn file(path: PathBuf) -> PathBuf {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, b"fixture, never execute").unwrap();
    path
}

fn scan(
    id: u32,
    roots: Vec<PathBuf>,
    client: Client,
    cancelled: impl Fn() -> bool,
    report: impl FnMut(&ScanProgress),
) -> ScanProgress {
    Walk::new(roots).scan(id, client, cancelled, report)
}

#[test]
fn shallow_match_on_second_drive_wins_and_deep_cli_ends_the_scan() {
    let tmp = tempfile::tempdir().unwrap();
    let first = tmp.path().join("C");
    let second = tmp.path().join("D");
    file(first.join("old/ignored/later").join("opencode-desktop.exe"));
    let desktop = file(second.join("应用/新 版").join("opencode-desktop.exe"));
    file(desktop.parent().unwrap().join("opencode-cli.exe"));
    let cli = file(first.join("a/b/c/d/e/f/node_modules/pkg/bin/OPENCODE.EXE"));
    file(first.join("a/b/c/d/e/f/node_modules/pkg/bin/extra/deeper/opencode.exe"));
    let mut events = Vec::new();
    let result = scan(
        42,
        vec![first, second],
        Client::Opencode,
        || false,
        |p| events.push(p.clone()),
    );
    let partial = events
        .iter()
        .find(|p| p.desktop_exe_path.is_some())
        .unwrap();
    assert_eq!(partial.depth, 2);
    assert!(partial.cli_exe_path.is_none());
    assert_eq!(result.depth, 9);
    assert_eq!(result.cli_exe_path, Some(cli));
    assert_eq!(result.desktop_exe_path, Some(desktop));
    assert!(!result.cancelled);
    let wire = serde_json::to_value(result).unwrap();
    assert_eq!(wire["scanId"], 42);
    assert!(wire["desktopExePath"].is_string() && wire["cliExePath"].is_string());
}

#[test]
fn both_programs_in_one_folder_are_reported_separately() {
    let root = tempfile::tempdir().unwrap();
    let desktop = file(root.path().join("opencode-desktop.exe"));
    file(root.path().join("opencode-cli.exe"));
    let standalone = file(root.path().join("opencode.exe"));
    let result = scan(
        1,
        vec![root.path().into()],
        Client::Opencode,
        || false,
        |_| {},
    );
    assert_eq!(result.desktop_exe_path, Some(desktop));
    assert_eq!(result.cli_exe_path, Some(standalone));
}

#[test]
fn cancelling_keeps_partial_results_and_does_not_stop_newer_searches() {
    let root = tempfile::tempdir().unwrap();
    let desktop = file(root.path().join("opencode-desktop.exe"));
    file(root.path().join("deeper/opencode.exe"));
    let id = client_scan_prepare();
    client_scan_cancel(id);
    let stopped = || GENERATION.load(Ordering::SeqCst) != id;
    assert!(
        scan(
            id,
            vec![root.path().into()],
            Client::Opencode,
            stopped,
            |_| panic!()
        )
        .cancelled
    );

    let current = client_scan_prepare();
    client_scan_cancel(id);
    let progress = scan(
        current,
        vec![root.path().into()],
        Client::Opencode,
        || GENERATION.load(Ordering::SeqCst) != current,
        |p| {
            if p.desktop_exe_path.is_some() {
                client_scan_cancel(current);
            }
        },
    );
    assert!(progress.cancelled);
    assert_eq!(progress.desktop_exe_path, Some(desktop));
    assert!(progress.cli_exe_path.is_none());
}

#[test]
fn cancellation_is_checked_within_a_directory_and_missing_roots_are_skipped() {
    let root = tempfile::tempdir().unwrap();
    for i in 0..16 {
        file(root.path().join(format!("file-{i}")));
    }
    let checks = Cell::new(0);
    let result = scan(
        1,
        vec![root.path().join("absent"), root.path().into()],
        Client::Opencode,
        || {
            checks.set(checks.get() + 1);
            checks.get() >= 5
        },
        |_| {},
    );
    assert!(result.cancelled);
    assert_eq!(result.scanned, 1);
    let empty = scan(
        2,
        vec![root.path().into()],
        Client::Opencode,
        || false,
        |_| {},
    );
    assert!(!empty.cancelled);
    assert!(empty.desktop_exe_path.is_none() && empty.cli_exe_path.is_none());
}

#[test]
fn each_client_only_fills_its_own_fields_and_skips_desktop_resources() {
    for (client, gui, cli, bundled) in [
        (
            Client::Codex,
            "WindowsApps/OpenAI.Codex_1/app/Codex.exe",
            "bin/codex.exe",
            "resources/codex.exe",
        ),
        (
            Client::Codex,
            "apps/ChatGPT.exe",
            "npm/codex.cmd",
            "resources/tools/codex.exe",
        ),
        (
            Client::Claude,
            "AnthropicClaude/app-1.0/Claude.exe",
            "bin/claude.exe",
            "resources/claude.exe",
        ),
        (
            Client::Claude,
            "WindowsApps/Anthropic.Claude_2/app/claude.exe",
            "npm/claude.cmd",
            "resources/claude.cmd",
        ),
        (
            Client::Opencode,
            "tools/opencode-desktop.exe",
            "bin/opencode.exe",
            "tools/opencode-cli.exe",
        ),
    ] {
        let root = tempfile::tempdir().unwrap();
        let folder = root.path();
        file(folder.join("Cursor.exe"));
        file(folder.join(bundled));
        let desktop = file(folder.join(gui));
        let standalone = file(folder.join("deeper").join(cli));
        let result = scan(30, vec![folder.into()], client, || false, |_| {});
        assert_eq!(result.desktop_exe_path, Some(desktop), "{client:?}");
        assert_eq!(result.cli_exe_path, Some(standalone), "{client:?}");
        assert!(!result.can_continue);
    }
}

#[test]
fn cursor_continues_from_the_previous_folder_without_rescanning() {
    let root = tempfile::tempdir().unwrap();
    let first = file(root.path().join("Cursor.exe"));
    let next = file(root.path().join("one/two/Cursor.exe"));
    let mut walk = Walk::new(vec![root.path().into()]);
    let step = walk.scan(1, Client::Cursor, || false, |_| {});
    assert_eq!(step.desktop_exe_path, Some(first));
    assert!(step.can_continue);
    let step = walk.scan(2, Client::Cursor, || false, |_| {});
    assert_eq!(step.desktop_exe_path, Some(next));
    assert_eq!(step.scanned, 3);
    assert!(!step.can_continue);
    assert!(step.cli_exe_path.is_none());
}

#[test]
fn custom_install_names_are_distinguished_without_executing_the_files() {
    for (client, name) in [
        (Client::Codex, "codex.exe"),
        (Client::Claude, "claude.exe"),
        (Client::Opencode, "opencode.exe"),
    ] {
        let root = tempfile::tempdir().unwrap();
        for (kind, expected) in [(2, Program::Desktop), (3, Program::Standalone)] {
            let path = file(root.path().join(name));
            let mut pe = [0u8; 64 + 94];
            pe[..2].copy_from_slice(b"MZ");
            pe[60] = 64;
            pe[64..68].copy_from_slice(b"PE\0\0");
            pe[64 + 20] = 240;
            pe[64 + 24..64 + 26].copy_from_slice(&0x20bu16.to_le_bytes());
            pe[64 + 92] = kind;
            fs::write(&path, pe).unwrap();
            assert_eq!(windows::classify(client, &path, &[]), expected);
            if client == Client::Opencode {
                let known = std::slice::from_ref(&path);
                assert_eq!(windows::classify(client, &path, known), expected);
            }
        }
        let folder = root.path().join("custom");
        file(folder.join("resources/app.asar"));
        let exe = file(folder.join(name));
        assert_eq!(windows::classify(client, &exe, &[]), Program::Desktop);
    }
}

#[test]
fn quick_search_separates_same_named_installations_and_ignores_stale_config() {
    let root = tempfile::tempdir().unwrap();
    for (client, folder, file_name) in [
        (Client::Codex, "OpenAI/Codex", "codex.exe"),
        (Client::Claude, "AnthropicClaude/app-1", "claude.exe"),
    ] {
        let desktop = file(root.path().join(folder).join(file_name));
        let cli = file(root.path().join("bin").join(file_name));
        let bundled = file(root.path().join(folder).join("resources").join(file_name));
        let missing = root.path().join("missing.exe");
        let found = windows::detect_pair(
            client,
            &missing.to_string_lossy(),
            &bundled.to_string_lossy(),
            || vec![bundled.clone(), cli.clone(), desktop.clone()],
        );
        assert_eq!(found["exePath"], desktop.to_string_lossy().as_ref());
        assert_eq!(found["cliExePath"], cli.to_string_lossy().as_ref());
        let configured = windows::detect_pair(
            client,
            &desktop.to_string_lossy(),
            &cli.to_string_lossy(),
            || panic!("valid settings should not need a package lookup"),
        );
        assert_eq!(configured, found);
    }
}
