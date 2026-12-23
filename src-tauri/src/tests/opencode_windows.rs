use super::*;
use crate::opencode_local::{
    desktop_engine, detect_paths, find_cli, find_desktop, OpenCodeClientConfig,
};
use std::fs;

fn file(path: PathBuf) -> PathBuf {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, b"fixture, never execute").unwrap();
    path
}

#[test]
fn desktop_with_sibling_or_legacy_engine_is_not_a_standalone_cli() {
    let root = tempfile::tempdir().unwrap();
    let dirs = desktop_candidates(Some(root.path().to_owned()), []);
    let base = root.path().join("Programs").join("ai.opencode.desktop");
    let app = file(base.join(DESKTOP));
    let engine = file(base.join(CLI));
    assert_eq!(dirs.iter().find(|p| p.is_file()), Some(&app));
    let mut cfg = OpenCodeClientConfig::default();
    let quick = detect_paths(&cfg, &dirs);
    assert_eq!(quick["desktopExePath"], app.to_string_lossy().as_ref());
    cfg.desktop_exe_path = base.join("removed.exe").to_string_lossy().into_owned();
    assert!(find_desktop(&cfg, &dirs).is_err());
    assert_eq!(
        detect_paths(&cfg, &dirs)["desktopExePath"],
        quick["desktopExePath"]
    );
    assert_eq!(desktop_engine(&app).unwrap(), engine);
    assert_eq!(classify(&app, &dirs), Program::Desktop);
    assert_eq!(classify(&engine, &dirs), Program::Bundled);
    assert!(find_cli(&engine.to_string_lossy(), Some(&app), &dirs).is_err());

    let old = file(root.path().join("Programs/OpenCode/OpenCode.exe"));
    let previous = file(old.parent().unwrap().join("resources/opencode.exe"));
    assert_eq!(desktop_engine(&old).unwrap(), previous);
    assert_eq!(classify(&old, &[]), Program::Desktop);
    assert_eq!(classify(&previous, &[]), Program::Bundled);
}

#[test]
fn quick_search_replaces_a_bundled_cli_saved_as_the_desktop() {
    let root = tempfile::tempdir().unwrap();
    let candidates = desktop_candidates(Some(root.path().to_owned()), []);
    let dir = root.path().join("Programs").join("ai.opencode.desktop");
    let app = file(dir.join(DESKTOP));
    for engine in [
        file(dir.join(CLI)),
        file(dir.join("resources/opencode.exe")),
    ] {
        let cfg = OpenCodeClientConfig {
            desktop_exe_path: engine.to_string_lossy().into_owned(),
            ..Default::default()
        };
        let found = detect_paths(&cfg, &candidates);
        assert_eq!(found["desktopExePath"], app.to_string_lossy().as_ref());
        assert_ne!(found["exePath"], engine.to_string_lossy().as_ref());
    }
}
