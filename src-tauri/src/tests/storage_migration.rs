use super::*;
use crate::codex_store::{Record, Store, WireRecord};
use rusqlite::params;
use std::process::Command;
#[path = "storage_benchmark.rs"]
mod benchmark;

fn event(n: usize) -> WireRecord {
    WireRecord::new(Record::Usage {
        session_id: format!("thread-{}", n / 7),
        timestamp_ms: Some(1_700_000_000_000 + n as i64),
        model: "gpt-example".into(),
        input_tokens: n as u64,
        cache_read_tokens: 11,
        output_tokens: 17,
        total_usage: None,
        occurrence: 0,
    })
}
fn fixture(dir: &Path, count: usize) -> Result<()> {
    fs::create_dir_all(dir.join("usage-archive/empty")).map_err(io)?;
    fs::write(dir.join("settings.json"), br#"{"synthetic":true}"#).map_err(io)?;
    fs::write(dir.join("usage-archive/account.json"), b"[]").map_err(io)?;
    fs::write(dir.join("audit.jsonl"), b"{}\n").map_err(io)?;
    let mut old = Store::legacy(Connection::open(dir.join(compact::DATABASE)).map_err(sql)?)?;
    old.prepare_profile("p", "space", "epoch")?;
    let own = old.device_id()?;
    let tx = old.db.transaction().map_err(sql)?;
    for n in 0..count {
        let r = event(n);
        let b = serde_json::to_string(&r.record).unwrap();
        tx.execute(
            "INSERT INTO local_records VALUES(?1,?2)",
            params![r.record_id, b],
        )
        .map_err(sql)?;
        if n % 4 != 0 {
            tx.execute(
                "INSERT INTO remote_records VALUES('p',?1,?2,?3)",
                params![own, r.record_id, b],
            )
            .map_err(sql)?;
            tx.execute("INSERT INTO acks VALUES('p',?1)", [&r.record_id])
                .map_err(sql)?;
        }
        if n % 7 == 0 {
            tx.execute(
                "INSERT INTO remote_records VALUES('p',?1,?2,?3)",
                params!["b".repeat(32), r.record_id, b],
            )
            .map_err(sql)?;
            tx.execute("INSERT INTO local_tiers VALUES(?1,'fast')", [&r.record_id])
                .map_err(sql)?;
        }
    }
    let orphan = "c".repeat(64);
    tx.execute("INSERT INTO acks VALUES('p',?1)", [&orphan])
        .map_err(sql)?;
    tx.execute(
        "INSERT INTO remote_tier_samples VALUES('p',?1,'fast')",
        [&orphan],
    )
    .map_err(sql)?;
    let sample_id = "1".repeat(64);
    for name in ["performance", "model_output_speed"] {
        for tier in ["fast", "standard"] {
            let body=serde_json::json!({"sampleId":sample_id,"timestampMs":1000,"model":"m","durationMs":20,
                "contentTokens":1,"tier":tier,"sampled":true}).to_string();
            tx.execute(
                &format!("INSERT INTO local_{name} VALUES(?1,1000,?2)"),
                params![body, sample_id],
            )
            .map_err(sql)?;
            tx.execute(
                &format!("INSERT INTO remote_{name} VALUES('p',?1,?2,1000,?3)"),
                params![own, body, sample_id],
            )
            .map_err(sql)?;
            tx.execute(&format!("INSERT INTO {name}_acks VALUES('p',?1)"), [body])
                .map_err(sql)?;
        }
    }
    tx.execute(
        "INSERT INTO local_sources VALUES('legacy/file','legacy-id')",
        [],
    )
    .map_err(sql)?;
    tx.execute("INSERT INTO meta VALUES('cursor-extra','checkpoint')", [])
        .map_err(sql)?;
    tx.commit().map_err(sql)
}

#[test]
fn archive_migrates_all_logical_rows_and_restores_a_working_legacy_directory() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("data");
    fixture(&root, 800).unwrap();
    // A reader pins the OpenCode WAL. Its committed row must still be present in the ZIP.
    let oc = Connection::open(root.join("opencode-usage.sqlite")).unwrap();
    oc.execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE history(n);")
        .unwrap();
    let reader = Connection::open(root.join("opencode-usage.sqlite")).unwrap();
    reader
        .execute_batch("BEGIN;SELECT * FROM history;")
        .unwrap();
    oc.execute("INSERT INTO history VALUES(7)", []).unwrap();
    let zip = tmp.path().join("history.zip");
    let mut stages = Vec::new();
    let result = run(&root, Some(&zip), |p| {
        if stages.last() != Some(&p.stage) {
            stages.push(p.stage);
        }
    })
    .unwrap();
    assert!(result.new_bytes < result.old_bytes);
    assert_eq!(
        Some(fs::metadata(&zip).unwrap().len()),
        result.archive_bytes
    );
    assert!(
        stages.contains(&"archiveCheck")
            && stages.contains(&"verify")
            && stages.contains(&"install")
    );
    assert_eq!(pending(&root).unwrap(), None);
    let restored = tmp.path().join("restored");
    let mut arc = zip::ZipArchive::new(fs::File::open(zip).unwrap()).unwrap();
    arc.extract(&restored).unwrap();
    assert!(restored.join("usage-archive/empty").is_dir());
    assert_eq!(
        fs::read(root.join("settings.json")).unwrap(),
        fs::read(restored.join("settings.json")).unwrap()
    );
    assert!(pending(&restored).unwrap().is_some());
    assert_eq!(
        Connection::open(restored.join("opencode-usage.sqlite"))
            .unwrap()
            .query_row("SELECT n FROM history", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        7
    );
    let old = Store::legacy(Connection::open(restored.join(compact::DATABASE)).unwrap()).unwrap();
    let new = Store::init(Connection::open(root.join(compact::DATABASE)).unwrap()).unwrap();
    assert_eq!(new.device_id().unwrap(), old.device_id().unwrap());
    assert_eq!(
        new.pending_count("p").unwrap(),
        old.pending_count("p").unwrap()
    );
    assert_eq!(
        new.records("p").unwrap().len(),
        old.records("p").unwrap().len()
    );
    assert!(run(&root, None, |_| {}).is_err());
}

#[test]
fn lock_invalid_archive_and_unrepresentable_history_leave_legacy_usable() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fixture(root, 40).unwrap();
    assert_eq!(
        run(root, Some(&root.join("bad.zip")), |_| {}).unwrap_err(),
        "storage_archive_location"
    );
    let db = Connection::open(root.join(compact::DATABASE)).unwrap();
    db.execute_batch("BEGIN IMMEDIATE").unwrap();
    assert_eq!(run(root, None, |_| {}).unwrap_err(), "storage_busy");
    db.execute_batch("ROLLBACK; CREATE TABLE future_data(x);")
        .unwrap();
    assert_eq!(
        run(root, None, |_| {}).unwrap_err(),
        "storage_unknown_tables"
    );
    db.execute_batch("DROP TABLE future_data; UPDATE remote_records SET body='{}' WHERE rowid=(SELECT min(rowid) FROM remote_records);").unwrap();
    assert_eq!(run(root, None, |_| {}).unwrap_err(), "storage_verify");
    assert_eq!(compact::version(&db).unwrap().as_deref(), Some("1"));
}

#[test]
fn older_optional_streams_missing_can_upgrade_without_an_archive() {
    let tmp = tempfile::tempdir().unwrap();
    fixture(tmp.path(), 40).unwrap();
    let db = Connection::open(tmp.path().join(compact::DATABASE)).unwrap();
    db.execute_batch("DROP TABLE remote_model_output_speed; DROP TABLE model_output_speed_acks; DROP TABLE local_model_output_speed;").unwrap();
    drop(db);
    run(tmp.path(), None, |_| {}).unwrap();
    assert_eq!(pending(tmp.path()).unwrap(), None);
}

#[test]
fn mandatory_gate_and_full_staging_disk_leave_old_data_intact() {
    let tmp = tempfile::tempdir().unwrap();
    fixture(tmp.path(), 1000).unwrap();
    let path = tmp.path().join(compact::DATABASE);
    assert_eq!(
        Store::init(Connection::open(&path).unwrap())
            .err()
            .as_deref(),
        Some("storage_upgrade_required")
    );
    let old = Connection::open(&path).unwrap();
    let stage = Connection::open("").unwrap();
    stage.execute_batch("PRAGMA max_page_count=75").unwrap();
    assert_eq!(
        build(&old, stage, &inventory(&old).unwrap(), &mut |_| {})
            .err()
            .as_deref(),
        Some("storage_full")
    );
    assert_eq!(compact::version(&old).unwrap().as_deref(), Some("1"));
    assert_eq!(
        old.query_row("SELECT count(*) FROM local_records", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        1000
    );
}

#[test]
fn idle_checkpoint_releases_wal_space_and_preserves_commits() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join(compact::DATABASE);
    let wal = tmp.path().join(format!("{}-wal", compact::DATABASE));
    let mut cache = crate::codex_store::StoreCache::default();
    cache
        .with_path(&path, |s| {
            s.db.execute(
                "INSERT INTO meta VALUES('checkpoint-test',?1)",
                ["x".repeat(3 * 1024 * 1024)],
            )
            .map_err(sql)?;
            Ok(())
        })
        .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while fs::metadata(&wal).is_ok_and(|m| m.len() > 0) {
        assert!(
            std::time::Instant::now() < deadline,
            "idle WAL was not truncated"
        );
        std::thread::sleep(Duration::from_millis(40));
    }
    drop(cache);
    let db = Connection::open(&path).unwrap();
    assert_eq!(
        db.query_row(
            "SELECT length(value) FROM meta WHERE key='checkpoint-test'",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        3 * 1024 * 1024
    );
}

#[test]
fn interrupt_worker() {
    let Ok(dir) = std::env::var("MAA_TEST_INTERRUPT_ROOT") else {
        return;
    };
    let stage = std::env::var("MAA_TEST_INTERRUPT_STAGE").unwrap();
    let root = Path::new(&dir).join("data");
    if stage == "legacyWal" {
        let db = Connection::open(root.join(compact::DATABASE)).unwrap();
        db.execute_batch(
            "PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;
            INSERT INTO meta VALUES('commit-in-wal','preserved');",
        )
        .unwrap();
        std::process::exit(74);
    }
    let zip = Path::new(&dir).join("history.zip");
    run(&root, Some(&zip), |p| {
        if p.stage == stage && (p.total.is_none() || p.done > 0) {
            std::process::exit(73);
        }
    })
    .unwrap();
}

#[test]
fn forced_exit_at_each_stage_recovers_an_atomic_database() {
    for phase in [
        "waiting",
        "snapshot",
        "archive",
        "archiveCheck",
        "convert",
        "compact",
        "verify",
        "integrity",
        "install",
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("data");
        fixture(&root, 3000).unwrap();
        let scratch = tmp.path().join("scratch");
        fs::create_dir(&scratch).unwrap();
        let status = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "codex_store::migration::tests::interrupt_worker",
                "--quiet",
            ])
            .env("MAA_TEST_INTERRUPT_ROOT", tmp.path())
            .env("MAA_TEST_INTERRUPT_STAGE", phase)
            .env("TMPDIR", &scratch)
            .env("TEMP", &scratch)
            .env("TMP", &scratch)
            .stdout(std::process::Stdio::null())
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(73), "{phase}");
        let db = Connection::open(root.join(compact::DATABASE)).unwrap();
        assert_eq!(
            db.query_row("PRAGMA integrity_check", [], |r| r.get::<_, String>(0))
                .unwrap(),
            "ok"
        );
        assert_eq!(
            db.query_row("SELECT count(*) FROM local_records", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            3000
        );
        drop(db);
        if pending(&root).unwrap().is_some() {
            run(&root, None, |_| {}).unwrap();
        }
        assert_eq!(pending(&root).unwrap(), None);
        assert!(!fs::read_dir(&root).unwrap().flatten().any(|p| p
            .file_name()
            .to_string_lossy()
            .starts_with(".maa-history-work-")));
        assert!(!fs::read_dir(tmp.path())
            .unwrap()
            .flatten()
            .any(|p| p.path().extension().is_some_and(|e| e == "partial")));
    }
}

#[test]
fn committed_wal_survives_in_both_history_and_new_database() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("data");
    fixture(&root, 50).unwrap();
    let status = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "codex_store::migration::tests::interrupt_worker",
            "--quiet",
        ])
        .env("MAA_TEST_INTERRUPT_ROOT", tmp.path())
        .env("MAA_TEST_INTERRUPT_STAGE", "legacyWal")
        .stdout(std::process::Stdio::null())
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(74));
    assert!(
        root.join(format!("{}-wal", compact::DATABASE))
            .metadata()
            .unwrap()
            .len()
            > 0
    );
    assert!(pending(&root).unwrap().is_some());
    let zip = tmp.path().join("wal.zip");
    run(&root, Some(&zip), |_| {}).unwrap();
    let restore = tmp.path().join("old");
    zip::ZipArchive::new(fs::File::open(zip).unwrap())
        .unwrap()
        .extract(&restore)
        .unwrap();
    for dir in [root, restore] {
        let db = Connection::open(dir.join(compact::DATABASE)).unwrap();
        assert_eq!(
            db.query_row(
                "SELECT value FROM meta WHERE key='commit-in-wal'",
                [],
                |r| r.get::<_, String>(0)
            )
            .unwrap(),
            "preserved"
        );
    }
}
