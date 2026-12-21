use super::*;
const A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
fn memory() -> Store {
    Store::init(Connection::open_in_memory().unwrap()).unwrap()
}
fn session(id: &str, parent: Option<&str>, time: i64) -> WireRecord {
    WireRecord::new(Record::Session {
        session_id: id.into(),
        forked_from_id: parent.map(str::to_string),
        created_at: Some(time),
    })
}
fn event(id: &str, time: i64, n: u64) -> WireRecord {
    WireRecord::new(Record::Usage {
        session_id: id.into(),
        timestamp_ms: Some(time),
        model: "gpt-test".into(),
        input_tokens: n,
        cache_read_tokens: 0,
        output_tokens: 1,
        total_usage: Some([n, 0, 1, 0, n + 1]),
        occurrence: 0,
    })
}
fn rows(items: Vec<(&str, WireRecord)>, device: Option<&str>, since: Option<i64>) -> Vec<TokenRow> {
    aggregate_rows(
        items.into_iter().map(|(d, r)| (d.into(), r)).collect(),
        device,
        &TimeRange::new(None, since, None),
    )
    .0
}
#[test]
fn custom_hours_count_only_timestamped_events_within_the_half_open_range() {
    let start = 9 * 3_600_000;
    let until = 11 * 3_600_000;
    let mut undated = event("missing", start, 8).record;
    if let Record::Usage { timestamp_ms, .. } = &mut undated {
        *timestamp_ms = None;
    }
    let records: Vec<_> = [
        event("early", start - 1, 1), event("first", start, 2),
        event("last", until - 1, 4), event("next", until, 16), WireRecord::new(undated),
    ].into_iter().map(|record| (A.to_owned(), record)).collect();
    let sum = |range: TimeRange| {
        aggregate_rows(records.clone(), None, &range).0.iter().map(|r| r.input).sum::<f64>()
    };
    let range = || TimeRange::new(None, Some(start), Some(until));
    assert_eq!(sum(range().with_required_timestamp(true)), 6.0);
    assert_eq!(sum(TimeRange::new(None, Some(until), Some(until + 3_600_000)).with_required_timestamp(true)), 16.0);
    assert_eq!(sum(range()), 14.0);
}
#[test]
fn copied_logs_and_forks_across_devices_count_once_before_filter() {
    let records = vec![
        (A, session("p", None, 0)),
        (A, event("p", 10, 100)),
        (B, session("c", Some("p"), 1000)),
        (B, event("c", 1000, 100)),
        (B, event("c", 2000, 150)),
        (B, event("p", 10, 100)),
    ];
    assert_eq!(rows(records.clone(), None, None).len(), 2);
    assert_eq!(rows(records.clone(), Some(B), Some(500)).len(), 1);
    assert_eq!(rows(records, Some(A), Some(500)).len(), 0);
}
#[test]
fn late_ancestor_corrects_lineage_and_timestamp() {
    let mut records = vec![
        (B, session("c", Some("p"), 1000)),
        (B, event("c", 1000, 100)),
    ];
    assert_eq!(rows(records.clone(), None, Some(500)).len(), 1);
    records.extend([
        (A, session("p", Some("root"), 0)),
        (A, event("p", 10, 100)),
        (A, session("root", None, 0)),
    ]);
    assert!(rows(records, None, Some(500)).is_empty());
}
#[test]
fn unrelated_sessions_and_counterless_occurrences_remain_distinct() {
    let one = WireRecord::new(Record::Usage {
        session_id: "old".into(),
        timestamp_ms: None,
        model: "unknown".into(),
        input_tokens: 1,
        cache_read_tokens: 0,
        output_tokens: 0,
        total_usage: None,
        occurrence: 0,
    });
    let mut two = one.record.clone();
    if let Record::Usage { occurrence, .. } = &mut two {
        *occurrence = 1;
    }
    assert_eq!(
        rows(
            vec![
                (A, event("a", 1, 100)),
                (B, event("b", 1, 100)),
                (A, one.clone()),
                (B, one),
                (A, WireRecord::new(two))
            ],
            None,
            None
        )
        .len(),
        4
    );
}
#[test]
fn page_validation_is_atomic_and_cursor_is_not_advanced() {
    let mut s = memory();
    s.prepare_profile("p", "space", "epoch").unwrap();
    let good = RemoteRecord {
        device_id: B.into(),
        item: event("a", 1, 100),
    };
    let mut bad = good.clone();
    bad.item.record_id = "bad".into();
    assert!(s.apply_page("p", &[good, bad], &[], "next").is_err());
    assert!(s.records("p").unwrap().is_empty());
    assert_eq!(s.cursor("p").unwrap(), None);
}
#[test]
fn sql_failure_rolls_back_records_and_cursor() {
    let mut s = memory();
    s.prepare_profile("p", "s", "e").unwrap();
    s.db.execute_batch("CREATE TRIGGER fail_cursor BEFORE UPDATE OF cursor ON profiles BEGIN SELECT RAISE(ABORT,'test failure'); END;").unwrap();
    assert!(s
        .apply_page(
            "p",
            &[RemoteRecord {
                device_id: B.into(),
                item: event("a", 1, 10)
            }],
            &[],
            "next"
        )
        .is_err());
    assert!(s.records("p").unwrap().is_empty());
    assert_eq!(s.cursor("p").unwrap(), None);
}
#[test]
fn profiles_are_isolated_and_remote_records_never_become_pending() {
    let mut s = memory();
    s.prepare_profile("p", "s", "e").unwrap();
    s.apply_page(
        "p",
        &[RemoteRecord {
            device_id: B.into(),
            item: event("a", 1, 10),
        }],
        &[],
        "c",
    )
    .unwrap();
    assert_eq!(s.records("p").unwrap().len(), 1);
    assert!(s.records("other").unwrap().is_empty());
    assert_eq!(s.pending_count("p").unwrap(), 0);
    assert_eq!(s.pending_count("other").unwrap(), 0);
}
#[test]
fn clear_preserves_unacknowledged_local_usage_and_resets_download() {
    let mut s = memory();
    let own = s.device_id().unwrap();
    s.prepare_profile("p", "s", "e").unwrap();
    let a = event("a", 1, 10);
    let b = event("b", 2, 20);
    for r in [&a, &b] {
        s.db.execute(
            "INSERT INTO local_records VALUES (?1,?2)",
            params![r.record_id, serde_json::to_string(&r.record).unwrap()],
        )
        .unwrap();
    }
    s.acknowledge("p", &[a.clone()]).unwrap();
    s.apply_page(
        "p",
        &[RemoteRecord {
            device_id: own.clone(),
            item: a,
        }],
        &[],
        "c",
    )
    .unwrap();
    s.clear_device("p", &own).unwrap();
    assert_eq!(s.records("p").unwrap().len(), 1);
    assert_eq!(s.pending_count("p").unwrap(), 1);
    assert_eq!(s.cursor("p").unwrap(), None);
    assert_eq!(s.records("p").unwrap()[0].1.record_id, b.record_id);
}
#[test]
fn epoch_reset_requeues_local_history_but_preserves_remote_history() {
    let mut s = memory();
    s.prepare_profile("p", "s", "e").unwrap();
    let a = event("a", 1, 10);
    s.db.execute(
        "INSERT INTO local_records VALUES (?1,?2)",
        params![a.record_id, serde_json::to_string(&a.record).unwrap()],
    )
    .unwrap();
    s.acknowledge("p", &[a.clone()]).unwrap();
    s.apply_page(
        "p",
        &[RemoteRecord {
            device_id: B.into(),
            item: a,
        }],
        &[],
        "c",
    )
    .unwrap();
    s.prepare_profile("p", "s", "new").unwrap();
    assert_eq!(s.pending_count("p").unwrap(), 1);
    assert_eq!(s.records("p").unwrap().len(), 2);
    s.prepare_profile("p", "different-space", "new").unwrap();
    assert_eq!(s.records("p").unwrap().len(), 1);
}
#[test]
fn wire_roundtrip_and_hash_tampering() {
    let r = RemoteRecord {
        device_id: A.into(),
        item: event("session", 100, 42),
    };
    let json = serde_json::to_string(&r).unwrap();
    let read: RemoteRecord = serde_json::from_str(&json).unwrap();
    read.item.validate().unwrap();
    assert!(!json.contains("path"));
    assert!(!json.contains("tokenSecret"));
    let mut bad = read.item;
    if let Record::Usage { input_tokens, .. } = &mut bad.record {
        *input_tokens += 1;
    }
    assert!(bad.validate().is_err());
}

#[test]
fn canonical_hash_matches_protocol_cross_language_vectors() {
    assert_eq!(
        session("thread-1", None, 1791504000000).record_id,
        "fd3127c801e7b05afb5d900c6f091806b8e01e5f64a5b3ce70fe22fba89d5f67"
    );
    let r = Record::Usage {
        session_id: "会话/\"1".into(),
        timestamp_ms: None,
        model: "模型\\A".into(),
        input_tokens: 1,
        cache_read_tokens: 0,
        output_tokens: 0,
        total_usage: None,
        occurrence: 2,
    };
    assert_eq!(
        r.id(),
        "8301484be9dc31c5b241658355f3e68a5efde92ac2e716a158783cf1974dcb22"
    );
}
#[test]
fn malformed_lineage_cycle_is_deterministic() {
    let mut data = vec![
        (A, session("a", Some("b"), 0)),
        (B, session("b", Some("a"), 0)),
        (A, event("a", 1, 1)),
        (B, event("b", 1, 1)),
    ];
    let first = rows(data.clone(), None, None);
    data.reverse();
    let second = rows(data, None, None);
    assert_eq!(first.len(), second.len());
    assert_eq!(first[0].timestamp_ms, second[0].timestamp_ms);
}

#[test]
fn deep_lineages_and_cycle_descendants_share_the_same_root() {
    let mut data = Vec::new();
    for i in 0..150 {
        data.push((
            A.to_string(),
            session(
                &format!("s{i}"),
                (i > 0).then(|| format!("s{}", i - 1)).as_deref(),
                i,
            ),
        ));
        data.push((A.to_string(), event(&format!("s{i}"), i, 1)));
    }
    let range = TimeRange::new(None, None, None);
    assert_eq!(aggregate_rows(data, None, &range).0.len(), 1);
    assert_eq!(
        rows(
            vec![
                (A, session("x", Some("y"), 0)),
                (A, session("y", Some("x"), 0)),
                (B, session("a", Some("x"), 1)),
                (A, event("x", 1, 1)),
                (B, event("a", 2, 1)),
            ],
            None,
            None
        )
        .len(),
        1
    );
}

struct TempDir(std::path::PathBuf);
impl TempDir {
    fn new() -> Self {
        let path =
            std::env::temp_dir().join(format!("maa-codex-store-test-{}", random_id().unwrap()));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn tier_download_is_atomic_scoped_and_never_forwarded() {
    for stream in [TierStream::Legacy, TierStream::Sampling] {
        let mut s = memory();
        s.prepare_profile("p", "space", "epoch").unwrap();
        let fact = TierFact { record_id: "a".repeat(64), tier: Tier::Fast };
        let invalid = TierFact { record_id: "invalid".into(), tier: Tier::Ultrafast };
        assert_eq!(s.apply_tiers("p", stream, &[], "start", false).unwrap(), Some(0));
        assert!(s.apply_tiers("p", stream, &[fact.clone(), invalid], "bad-page", false).is_err());
        assert_eq!(s.tier_cursor("p", stream).unwrap().as_deref(), Some("start"));
        assert!(s.tiers("p").unwrap().is_empty());
        assert_eq!(s.apply_tiers("p", stream, std::slice::from_ref(&fact), "end", false).unwrap(), Some(1));
        assert!(s.pending_tiers("p", stream).unwrap().is_empty());
        assert!(s.tiers("other-profile").unwrap().is_empty());
        s.prepare_profile("p", "space", "new-epoch").unwrap();
        assert!(s.tier_cursor("p", stream).unwrap().is_none());
        assert_eq!(s.tiers("p").unwrap()[&fact.record_id].resolved(), Some(Tier::Fast));
        s.prepare_profile("p", "other-space", "new-epoch").unwrap();
        assert!(s.tiers("p").unwrap().is_empty());
    }
}

#[test]
fn fork_copy_uses_sampled_tier_over_the_other_devices_thread_default() {
    let mut store = memory();
    let original = event("parent", 10, 100);
    let copy = event("fork", 10, 100);
    let default = TierFact { record_id: original.record_id.clone(), tier: Tier::Fast };
    let copy_id = copy.record_id.clone();
    let records = vec![
        (A.to_owned(), session("parent", None, 0)),
        (A.to_owned(), original),
        (B.to_owned(), session("fork", Some("parent"), 1000)),
        (B.to_owned(), copy),
    ];
    assert_eq!(store.apply_tiers("p", TierStream::Legacy, &[default], "default", false).unwrap(), Some(1));
    for (tier, expected_model) in [
        (Tier::Unknown, "gpt-test"),
        (Tier::Ultrafast, "gpt-test-ultrafast"),
    ] {
        let sample = TierFact { record_id: copy_id.clone(), tier };
        assert_eq!(
            store.apply_tiers("p", TierStream::Sampling, &[sample], tier.as_str(), false).unwrap(),
            Some(1)
        );
        let observations = store.tiers("p").unwrap();
        for selected in [vec![], vec![A.to_owned()], vec![B.to_owned()]] {
            let (groups, _) = group_usage_rows(
                records.clone(),
                &observations,
                &selected,
                &TimeRange::new(None, None, None),
            );
            let rows: Vec<_> = groups.into_values().flatten().collect();
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].model, expected_model);
        }
    }
}

#[test]
fn reported_speed_markers_keep_model_names_and_conflicts_use_standard_prices() {
    use crate::model_match::{display_key, resolve};
    let prices = crate::pricing::defaults();
    let fast = Tier::model("GPT-6.2-astra-fast-high", None);
    assert_eq!(display_key(&prices, &fast), "gpt-6.2-astra-fast");
    let conflict = Tier::model("gpt-6.2-astra-ultrafast-2026-11-18", Some(Tier::Fast));
    assert_eq!(conflict, "gpt-6.2-astra-2026-11-18");
    assert_eq!(resolve(&prices, &conflict).unwrap().0, "gpt-6.2-astra");
    let native = Tier::model("grok-code-fast-1", None);
    assert_eq!(resolve(&prices, &native).unwrap().0, "grok-code-fast-1");
    let unpriced = Tier::model("gpt-6.1-terra", Some(Tier::Ultrafast));
    assert!(resolve(&prices, &unpriced).is_none());
}

#[test]
fn unset_sampling_tier_can_be_backfilled_on_both_devices() {
    check_archived_thread_tier_backfill(true);
}

#[test]
fn archived_thread_default_is_replaced_by_late_sampling_on_both_devices() {
    check_archived_thread_tier_backfill(false);
}

fn check_archived_thread_tier_backfill(unset_first: bool) {
    use crate::pricing::{aggregate_and_price_for, defaults};
    use TierStream::{Legacy, Sampling};
    let dir = TempDir::new();
    let logs = dir.0.join("sessions");
    std::fs::create_dir(&logs).unwrap();
    let model = "gpt-6.2-astra";
    let usage = json!({"input_tokens":12, "cached_input_tokens":2, "output_tokens":3});
    let events = [
        json!({"type":"session_meta", "payload":{"id":"thread"}}),
        json!({"type":"turn_context", "payload":{"turn_id":"turn", "model":model}}),
        json!({"type":"event_msg", "payload":{"type":"thread_settings_applied", "thread_id":"thread",
            "thread_settings":{"model":model, "service_tier":"fast"}}}),
        json!({"type":"event_msg", "timestamp":"2026-11-30T11:00:00Z",
            "payload":{"type":"token_count", "info":{"last_token_usage":usage}}}),
    ];
    std::fs::write(
        logs.join("rollout.jsonl"),
        events.map(|e| e.to_string()).join("\n"),
    )
    .unwrap();
    let db = Connection::open(dir.0.join("logs_2.sqlite")).unwrap();
    db.execute_batch("CREATE TABLE logs(thread_id TEXT,target TEXT,feedback_log_body TEXT)")
        .unwrap();
    let sample = |tier: &str| {
        let body = format!("turn_id=turn tags_json={}", json!({"service_tier":tier}));
        db.execute("INSERT INTO logs VALUES ('thread','feedback_tags',?1)", [body]).unwrap();
    };
    let scan = || crate::codex::collect_sessions(Some(dir.0.to_string_lossy().into_owned())).0;
    let open = |name: &str| Store::init(Connection::open(dir.0.join(name)).unwrap()).unwrap();
    let mut local = open("writer.sqlite");
    let mut peer = open("reader.sqlite");
    local.prepare_profile("p", "space", "epoch").unwrap();
    peer.prepare_profile("p", "space", "epoch").unwrap();
    use crate::codex_sync::StageProgress;
    let mut stages = Vec::new();
    let (files, _) = crate::codex::collect_sessions_with_progress(
        Some(dir.0.to_string_lossy().into_owned()), |stage| stages.push(stage));
    assert!(stages.contains(&StageProgress::Discovering { done: 1 }));
    assert!(stages.contains(&StageProgress::Files { done: 1, total: 1 }));
    assert!(stages.contains(&StageProgress::Feedback { done: 1, total: 1 }));
    stages.clear();
    assert_eq!(local.ingest_with_progress(files, |stage| stages.push(stage)).unwrap(), 2);
    assert_eq!(stages, [StageProgress::Files { done: 1, total: 1 }, StageProgress::Saving]);
    let records = local.pending("p").unwrap();
    let id = &records
        .iter()
        .find(|r| matches!(r.record, Record::Usage { .. }))
        .unwrap()
        .record_id;
    local.acknowledge("p", &records).unwrap();
    let device = Device { device_id: local.device_id().unwrap(), name: "Writer".into() };
    let remote: Vec<_> = records.iter().cloned()
        .map(|item| RemoteRecord { device_id: device.device_id.clone(), item }).collect();
    peer.apply_page("p", &remote, &[device], "usage").unwrap();
    let transfer = |from: &mut Store, to: &mut Store, stream, cursor: &str| {
        let facts = from.pending_tiers("p", stream).unwrap();
        assert_eq!(to.apply_tiers("p", stream, &facts, cursor, false).unwrap(), Some(facts.len()));
        from.acknowledge_tiers("p", stream, &facts).unwrap();
        facts
    };
    let table = defaults();
    let cost = |store: &Store, expected: &str| {
        let (groups, _) = group_usage_rows(store.records("p").unwrap(), &store.tiers("p").unwrap(),
            &[], &TimeRange::new(None, None, None));
        let result = aggregate_and_price_for(groups.into_values().flatten().collect(), &table, None);
        assert_eq!(result.models.len(), 1);
        let usage = &result.models[0];
        assert_eq!(usage.priced_as.as_deref(), Some(expected));
        assert_eq!((usage.events, usage.total_tokens), (1, 15.0));
        usage.equivalent_usd
    };
    let hints = transfer(&mut local, &mut peer, Legacy, "thread-default");
    assert_eq!(hints, [TierFact { record_id: id.clone(), tier: Tier::Fast }]);
    assert!(transfer(&mut local, &mut peer, Sampling, "no-sampling-yet").is_empty());
    let fast_cost = cost(&local, "gpt-6.2-astra-fast");
    assert_eq!(fast_cost, cost(&peer, "gpt-6.2-astra-fast"));
    drop((local, peer));
    let mut local = open("writer.sqlite");
    let mut peer = open("reader.sqlite");

    if unset_first {
        sample("unset");
        assert_eq!(local.ingest(scan()).unwrap(), 0);
        let unsets = transfer(&mut local, &mut peer, Sampling, "pending-sample");
        assert_eq!(unsets, [TierFact { record_id: id.clone(), tier: Tier::Unknown }]);
        assert_eq!(cost(&local, model), cost(&peer, model));
    }

    // An older scan may already have stored and uploaded a provisional unknown.
    local.db.execute("INSERT INTO local_tiers VALUES (?1,'unknown')", [id]).unwrap();
    peer.db.execute("INSERT INTO remote_tiers VALUES ('p',?1,'unknown')", [id]).unwrap();
    let legacy = TierFact { record_id: id.clone(), tier: Tier::Unknown };
    assert_eq!(peer.apply_tiers("p", Legacy, std::slice::from_ref(&legacy), "old", false).unwrap(), Some(0));
    assert!(local.pending_tiers("p", Legacy).unwrap().is_empty());

    sample("ultrafast");
    assert_eq!(local.ingest(scan()).unwrap(), 0);
    let facts = transfer(&mut local, &mut peer, Sampling, "backfill");
    assert_eq!(facts, [TierFact { record_id: id.clone(), tier: Tier::Ultrafast }]);
    assert_eq!(peer.apply_tiers("p", Legacy, &hints, "replayed-default", false).unwrap(), Some(hints.len()));
    assert_eq!(peer.apply_tiers("p", Legacy, &[legacy], "replayed-unknown", false).unwrap(), Some(0));
    transfer(&mut local, &mut peer, Legacy, "legacy-backfill");
    let ultra_cost = cost(&local, "gpt-6.2-astra-ultrafast");
    assert_eq!(ultra_cost, cost(&peer, "gpt-6.2-astra-ultrafast"));
    assert!(ultra_cost > fast_cost);
    assert!(local.pending("p").unwrap().is_empty());

    // Fast was acknowledged as a default, but has never been acknowledged as a sample.
    sample("fast");
    assert_eq!(local.ingest(scan()).unwrap(), 0);
    let conflict = transfer(&mut local, &mut peer, Sampling, "conflict");
    assert_eq!(conflict, [TierFact { record_id: id.clone(), tier: Tier::Fast }]);
    for store in [&local, &peer] {
        assert_eq!(store.tiers("p").unwrap()[id].resolved(), Some(Tier::Unknown));
    }
    assert_eq!(cost(&local, model), cost(&peer, model));
    let mut fresh = memory();
    fresh.ingest(scan()).unwrap();
    fresh.acknowledge("p", &records).unwrap();
    let sent: Vec<_> = fresh.pending_tiers("p", Sampling).unwrap().into_iter().map(|f| f.tier).collect();
    assert_eq!(sent, [Tier::Fast, Tier::Ultrafast]);
}

#[test]
fn backfills_tiers_without_changing_usage_identity_or_token_totals() {
    use crate::pricing::{aggregate_and_price_for, defaults};
    let dir = TempDir::new();
    let logs = dir.0.join("sessions");
    std::fs::create_dir(&logs).unwrap();
    let scan = || crate::codex::collect_sessions(Some(dir.0.to_string_lossy().into_owned())).0;
    let model = "gpt-6.2-astra";
    let mut events = vec![json!({"type":"session_meta","payload":{"id":"thread"}})];
    let mut settings = Vec::new();
    for turn in 0..20 {
        let id = format!("turn-{turn}");
        let usage =
            json!({"input_tokens":12,"cached_input_tokens":2,"output_tokens":3,"total_tokens":15});
        let total = json!({"input_tokens":12*(turn+1),"cached_input_tokens":2*(turn+1),
            "output_tokens":3*(turn+1),"total_tokens":15*(turn+1)});
        events.push(json!({"type":"turn_context","payload":{"turn_id":id,"model":model}}));
        settings.push(events.len());
        events.push(json!({"type":"token_usage_record","payload":{"thread_id":"thread","turn_id":id,"usage":usage}}));
        events.push(
            json!({"type":"event_msg","timestamp":"2026-11-30T11:00:00Z","payload":{
            "type":"token_count","info":{"last_token_usage":usage,"total_token_usage":total}}}),
        );
    }
    let path = logs.join("rollout.jsonl");
    let write = |events: &[serde_json::Value]| {
        std::fs::write(
            &path,
            events
                .iter()
                .map(serde_json::Value::to_string)
                .collect::<Vec<_>>()
                .join("\n"),
        )
        .unwrap()
    };
    write(&events);
    let mut s = memory();
    assert_eq!(s.ingest(scan()).unwrap(), 21);
    let original: Vec<_> = s
        .pending("p")
        .unwrap()
        .into_iter()
        .map(|r| r.record_id)
        .collect();
    let db = Connection::open(dir.0.join("logs_2.sqlite")).unwrap();
    db.execute_batch("CREATE TABLE logs(thread_id TEXT,target TEXT,feedback_log_body TEXT)")
        .unwrap();
    let tag = |thread, turn, tier| {
        let body = format!("turn_input{{turn.id=\"turn-{turn}\"}}:run_sampling_request{{turn_id=turn-{turn}}} tags_json={}",
            json!({"service_tier":tier,"feature.fast_mode":true}));
        db.execute(
            "INSERT INTO logs VALUES (?1,'feedback_tags',?2)",
            params![thread, body],
        )
        .unwrap();
    };
    for t in 0..16 {
        tag("thread", t, if t < 6 { "default" } else { "priority" });
    }
    tag("thread", 17, "unset");
    tag("thread", 18, "priority");
    tag("thread", 18, "default");
    tag("other-thread", 19, "priority");
    // Late SQLite evidence must enrich even a cached JSONL. Then add one JSONL-only Ultrafast turn.
    assert_eq!(s.ingest(scan()).unwrap(), 0);
    events.insert(
        settings[16],
        json!({"type":"event_msg","payload":{"type":"thread_settings_applied",
        "thread_id":"thread","thread_settings":{"model":model,"service_tier":"ultrafast"}}}),
    );
    events.insert(
        settings[17] + 1,
        json!({"type":"event_msg","payload":{"type":"thread_settings_applied",
        "thread_id":"thread","thread_settings":{"model":model,"service_tier":"unset"}}}),
    );
    write(&events);
    assert_eq!(s.ingest(scan()).unwrap(), 0);
    assert_eq!(
        s.pending("p")
            .unwrap()
            .into_iter()
            .map(|r| r.record_id)
            .collect::<Vec<_>>(),
        original
    );
    std::fs::remove_file(path).unwrap();
    assert!(scan().is_empty());
    let (groups, _) = group_usage_rows(
        s.records("p").unwrap(),
        &s.tiers("p").unwrap(),
        &[],
        &TimeRange::new(None, None, None),
    );
    let agg = aggregate_and_price_for(groups.into_values().flatten().collect(), &defaults(), None);
    assert_eq!(agg.total_tokens, 300.0);
    assert_eq!(agg.models.len(), 3);
    assert_eq!(agg.daily[0].models.len(), 3);
    for (name, count, price) in [
        (model, 9, model), // Six explicit Standard turns plus three without a clear tier.
        ("gpt-6.2-astra-fast", 10, "gpt-6.2-astra-fast"),
        ("gpt-6.2-astra-ultrafast", 1, "gpt-6.2-astra-ultrafast"),
    ] {
        let m = agg.models.iter().find(|m| m.model == name).unwrap();
        assert_eq!(m.events, count);
        assert_eq!(m.total_tokens, count as f64 * 15.0);
        assert_eq!(m.priced_as.as_deref(), Some(price));
        let daily = agg.daily[0].models.iter().find(|m| m.model == name).unwrap();
        assert_eq!(daily.tokens, m.total_tokens);
    }
    assert_eq!(agg.daily[0].tokens, agg.total_tokens);
}

#[test]
fn real_logs_are_private_idempotent_and_survive_deletion_and_restart() {
    let temp = TempDir::new();
    let logs = temp.0.join("sessions");
    std::fs::create_dir(&logs).unwrap();
    let event = json!({"timestamp":"2026-01-01T01:00:00Z", "type":"event_msg", "payload":{
        "type":"token_count", "info":{"last_token_usage":{"input_tokens":12,"cached_input_tokens":2,"output_tokens":3}}
    }}).to_string();
    let text = [
        json!({"type":"session_meta","timestamp":"2026-01-01T00:00:00Z","payload":{"id":"shared-session","cwd":"PRIVATE_PATH"}}).to_string(),
        json!({"type":"turn_context","payload":{"model":"original-model-alias"}}).to_string(),
        json!({"type":"response_item","payload":{"content":"PRIVATE_BODY","token":"PRIVATE_CREDENTIAL"}}).to_string(),
        event.clone(), event,
    ].join("\n");
    std::fs::write(logs.join("original.jsonl"), &text).unwrap();
    std::fs::write(logs.join("copy.jsonl"), &text).unwrap();
    let db_path = temp.0.join("usage.sqlite3");
    let mut s = Store::init(Connection::open(&db_path).unwrap()).unwrap();
    let device = s.device_id().unwrap();
    let collect = || crate::codex::collect_sessions(Some(temp.0.to_string_lossy().into_owned())).0;
    assert_eq!(s.ingest(collect()).unwrap(), 3); // 一个会话，两条无累计值的重复明细。
    assert_eq!(s.ingest(collect()).unwrap(), 0);
    let records = s.pending("p").unwrap();
    let wire = serde_json::to_string(&records).unwrap();
    assert!(!wire.contains("PRIVATE_"));
    assert!(wire.contains("original-model-alias"));
    s.prepare_profile("p", "space", "epoch").unwrap();
    s.acknowledge("p", &records).unwrap();
    s.apply_page("p", &[], &[], "opaque-checkpoint").unwrap();
    std::fs::remove_dir_all(&logs).unwrap();
    assert!(collect().is_empty());
    drop(s);
    let mut reopened = Store::init(Connection::open(&db_path).unwrap()).unwrap();
    assert_eq!(reopened.device_id().unwrap(), device);
    assert_eq!(reopened.pending_count("p").unwrap(), 0);
    assert_eq!(
        reopened.cursor("p").unwrap().as_deref(),
        Some("opaque-checkpoint")
    );
    let (rows, _) = aggregate_rows(
        reopened.records("p").unwrap(),
        None,
        &TimeRange::new(None, None, None),
    );
    assert_eq!(rows.len(), 2);
    assert_eq!(rows.iter().map(|r| r.input).sum::<f64>(), 20.0);
    reopened.reset_sync("p").unwrap();
    assert_eq!(reopened.pending_count("p").unwrap(), 3);
    assert_eq!(reopened.cursor("p").unwrap(), None);
}

#[test]
fn new_id_ignores_local_and_remote_history_across_reopen_and_sync_reset() {
    use crate::codex::performance::{Sample, SourcedSample, Stream};
    let temp = TempDir::new();
    let path = temp.0.join("reset.sqlite3");
    let open = || Store::init(Connection::open(&path).unwrap()).unwrap();
    let mut s = open();
    let old = s.device_id().unwrap();
    let logs = temp.0.join("sessions");
    std::fs::create_dir_all(&logs).unwrap();
    let line = |ts: &str| json!({"timestamp":ts, "type":"event_msg", "payload":{
        "type":"token_count","info":{"last_token_usage":{"input_tokens":12,"cached_input_tokens":2,"output_tokens":3}}
    }}).to_string();
    let file = logs.join("usage.jsonl");
    let history = format!("{}\n{}", json!({"type":"session_meta", "payload":{"id":"reset-test"}}),
        line("2025-01-01T00:00:00Z"));
    std::fs::write(&file, &history).unwrap();
    let collect = || crate::codex::collect_sessions(Some(temp.0.to_string_lossy().into_owned())).0;
    s.ingest(collect()).unwrap();
    assert_eq!(s.pending_count("p").unwrap(), 2);
    s.prepare_profile("p", "s", "e").unwrap();
    let a = RemoteRecord { device_id: A.into(), item: event("old", 1, 2) };
    s.apply_page("p", std::slice::from_ref(&a), &[], "before").unwrap();
    let cutoff = 1_750_000_000_000;
    let next = s.reset_device(&old, cutoff).unwrap();
    assert_ne!(old, next);
    assert_eq!(next.len(), 32);
    assert!(s.reset_device(&old, cutoff).is_err());
    drop(s);
    let mut s = open();
    assert_eq!(s.device_id().unwrap(), next);
    assert_eq!(s.cursor("p").unwrap(), None);
    assert_eq!(s.ingest(collect()).unwrap(), 0);
    assert!(s.records("p").unwrap().is_empty());
    s.prepare_profile("p", "s", "e").unwrap();
    s.reset_sync("p").unwrap();
    s.apply_page("p", &[a.clone()], &[], "after").unwrap();
    assert_eq!(s.cursor("p").unwrap().as_deref(), Some("after"));
    assert!(s.records("p").unwrap().is_empty());
    let fresh = RemoteRecord { device_id: B.into(), item: event("new", cutoff + 1, 3) };
    s.apply_page("p", std::slice::from_ref(&fresh), &[], "new").unwrap();
    let facts = [fresh.item.record_id, a.item.record_id].map(|record_id| TierFact { record_id, tier: Tier::Standard });
    assert_eq!(s.apply_tiers("p", TierStream::Legacy, &facts, "t", false).unwrap(), None);
    assert!(s.tier_cursor("p", TierStream::Legacy).unwrap().is_none());
    assert!(s.tiers("p").unwrap().is_empty());
    assert_eq!(s.apply_tiers("p", TierStream::Legacy, &facts, "t", true).unwrap(), Some(1));
    assert_eq!(s.tiers("p").unwrap().len(), 1);
    let samples = [cutoff, cutoff + 1].map(|timestamp_ms| SourcedSample {
        device_id: A.into(),
        sample: Sample { sample_id: "a".repeat(64), timestamp_ms, model: "test".into(),
            duration_ms: 10, content_tokens: Some(1), tier: Tier::Standard, sampled: true }
    });
    for stream in Stream::ALL {
        s.apply_performance(stream, "p", &samples, "sample").unwrap();
        assert_eq!(s.performance_samples(stream, "p", &TimeRange::new(None, None, None)).unwrap().len(), 1);
    }
    std::fs::write(&file, format!("{history}\n{}",line("2026-01-01T00:00:00Z"))).unwrap();
    s.ingest(collect()).unwrap();
    assert_eq!(s.pending_count("p").unwrap(), 1);
    assert_eq!(s.records("p").unwrap().len(), 2);
}

#[test]
fn failed_device_reset_rolls_back_the_id_and_pending_usage() {
    let mut s = memory();
    let own = s.device_id().unwrap();
    let r = event("old", 1, 1);
    s.db.execute("INSERT INTO local_records VALUES (?1,?2)",
        params![r.record_id, serde_json::to_string(&r.record).unwrap()]).unwrap();
    s.db.execute_batch("CREATE TRIGGER stop_reset BEFORE INSERT ON meta WHEN NEW.key='device-reset-ms'
        BEGIN SELECT RAISE(ABORT,'test'); END;").unwrap();
    assert!(s.reset_device(&own, 5).is_err());
    assert_eq!(s.device_id().unwrap(), own);
    assert_eq!(s.pending_count("p").unwrap(), 1);
    assert_eq!(s.reset_time().unwrap(), None);
}

#[test]
fn remote_device_deletion_keeps_shared_sources_and_does_not_rewind() {
    use crate::codex::performance::{Sample, SourcedSample, Stream};
    use crate::session_scan::TimeRange;
    let mut s = memory();
    s.prepare_profile("p", "s", "e").unwrap();
    let devices = [A, B].map(|d| Device { device_id: d.into(), name: "test".into() });
    let remote = |id: &str, name: &str| RemoteRecord { device_id: id.into(), item: event(name, 1, 1) };
    s.apply_page("p", &[remote(A, "one"), remote(A, "shared"), remote(B, "shared")], &devices, "cp").unwrap();
    s.apply_page("q", &[remote(A, "one")], &devices, "other").unwrap();
    let facts = ["one", "shared"].map(|name| TierFact {
        record_id: remote(A, name).item.record_id,
        tier: Tier::Standard,
    });
    assert_eq!(s.apply_tiers("p", TierStream::Legacy, &facts, "tiers", false).unwrap(), Some(facts.len()));
    let samples = [A, B].map(|id| SourcedSample {
        device_id: id.into(),
        sample: Sample {
            sample_id: id.repeat(2), timestamp_ms: 1, model: "test".into(),
            duration_ms: 5, content_tokens: Some(2), tier: Tier::Standard, sampled: true,
        },
    });
    for stream in Stream::ALL {
        s.apply_performance(stream, "p", &samples, "samples").unwrap();
    }
    for _ in 0..2 {
        s.remove_remote_devices("p", &[A.to_string()]).unwrap();
        assert_eq!(s.tiers("p").unwrap().len(), 1);
        for stream in Stream::ALL {
            let remaining = s.performance_samples(stream, "p", &TimeRange::new(None, None, None)).unwrap();
            assert_eq!(remaining.len(), 1);
            assert_eq!(remaining[0].device_id, B);
        }
        assert_eq!(s.records("p").unwrap().len(), 1);
        assert_eq!(s.records("p").unwrap()[0].0, B);
        assert_eq!(s.records("q").unwrap().len(), 1);
        assert_eq!(s.cursor("p").unwrap().as_deref(), Some("cp"));
        assert!(!s.devices("p", "local").unwrap().iter().any(|d| d.device_id == A));
    }
}

#[test]
fn deleting_devices_only_removes_tiers_that_lose_their_last_source() {
    for stream in [TierStream::Legacy, TierStream::Sampling] {
        let mut s = memory();
        s.prepare_profile("p", "space", "epoch").unwrap();
        let remote = |id: &str, name: &str| RemoteRecord {
            device_id: id.into(),
            item: event(name, 1, 1),
        };
        let a = remote(A, "removed");
        let shared = remote(A, "shared");
        let later = remote(B, "in-flight");
        let local = remote(A, "local");
        s.db.execute(
            "INSERT INTO local_records VALUES (?1,?2)",
            params![local.item.record_id, serde_json::to_string(&local.item.record).unwrap()],
        ).unwrap();
        s.apply_page("p", &[a.clone(), shared.clone(), remote(B, "shared"), local.clone()], &[], "u1").unwrap();
        // 同一记录在另一个配置中存在，不应影响当前配置对来源的判断。
        s.apply_page("q", &[a.clone(), later.clone()], &[], "other").unwrap();
        let facts = [&a, &shared, &later, &local].map(|r| TierFact {
            record_id: r.item.record_id.clone(),
            tier: Tier::Fast,
        });
        assert_eq!(s.apply_tiers("p", stream, &facts, "t1", false).unwrap(), Some(facts.len()));
        assert_eq!(s.apply_tiers("q", stream, &facts[..1], "other-tier", false).unwrap(), Some(1));
        s.remove_remote_devices("p", &[A.into()]).unwrap();
        assert_eq!(s.tier_cursor("p", stream).unwrap().as_deref(), Some("t1"));
        assert_eq!(s.cursor("p").unwrap().as_deref(), Some("u1"));
        s.apply_page("p", std::slice::from_ref(&later), &[], "u2").unwrap();
        let tiers = s.tiers("p").unwrap();
        assert!(!tiers.contains_key(&a.item.record_id));
        for r in [&shared, &later, &local] {
            assert_eq!(tiers.get(&r.item.record_id).and_then(|t| t.resolved()), Some(Tier::Fast));
        }
        assert!(s.tiers("q").unwrap().contains_key(&a.item.record_id));
        s.remove_remote_devices("p", &[A.into(), B.into()]).unwrap();
        let remaining = s.tiers("p").unwrap();
        assert_eq!(remaining.len(), 1);
        assert!(remaining.contains_key(&local.item.record_id));
    }
}

#[test]
fn legacy_file_identity_persists_but_is_not_shared_between_devices() {
    let legacy = ParsedFile {
        rows: vec![crate::codex::CachedRow {
            ts: None,
            key: None,
            attribution: Default::default(),
            row: TokenRow {
                model: "unknown".into(),
                input: 1.0,
                output: 0.0,
                cache_read: 0.0,
                cache_write: 0.0,
                actual_cents: 0.0,
                timestamp_ms: None,
            },
        }],
        ..Default::default()
    };
    let mut a = memory();
    let mut b = memory();
    let files = || vec![("local-only-path".into(), legacy.clone())];
    assert_eq!(a.ingest(files()).unwrap(), 2);
    assert_eq!(a.ingest(files()).unwrap(), 0);
    b.ingest(files()).unwrap();
    assert_ne!(
        a.pending("p").unwrap()[0].record_id,
        b.pending("p").unwrap()[0].record_id
    );
}
