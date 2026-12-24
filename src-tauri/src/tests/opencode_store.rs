use super::*;
use super::log_sync::{completed, plan, sync_pages, Plan, Sweep};

fn full_plan(since: i64, until: i64) -> Plan {
    Plan { since, until, sweep: Sweep::Full }
}

#[test]
fn raw_bill_is_workspace_scoped_inclusive_and_preserves_unknown_costs() {
    let mut db = open_path(Path::new(":memory:")).unwrap();
    let mut first = parse_event(&event("first", 1000), "wrk_a").unwrap().unwrap();
    first.request_id = Some("request-one".into());
    first.model = "gpt-5.4".into();
    first.reported_cost_usd = Some(0.0);
    let mut last = first.clone();
    last.id = "last".into();
    last.time = 2000;
    last.reported_cost_usd = None;
    last.model = "unlisted-test-model".into();
    save_page(&mut db, "wrk_a", &[first.clone(), last]).unwrap();
    save_page(&mut db, "wrk_b", &[first]).unwrap();
    assert_eq!(raw_bill(&db, "wrk_a", None, None).unwrap().coverage.synced_at, 0);
    completed(&mut db, "wrk_a", 1000, 2001, Sweep::Full).unwrap();
    db.pragma_update(None, "query_only", true).unwrap();
    let bill = raw_bill(&db, "wrk_a", Some(1000), Some(2000)).unwrap();
    assert_eq!(bill.total, 2);
    assert_eq!(bill.events.len(), 2);
    let events = serde_json::to_value(&bill.events).unwrap();
    assert_eq!(events[0]["timestampMs"], 2000);
    assert!(events[0]["reportedCostUsd"].is_null());
    assert!(events[0]["equivalentUsd"].is_null());
    let row = &events[1];
    assert_eq!(row["requestId"], "request-one");
    assert_eq!(row["reportedCostUsd"], 0.0);
    assert!(row["equivalentUsd"].as_f64().unwrap() > 0.0);
    assert_eq!(row["totalTokens"], 100.0);
    assert_eq!(row["reasoningTokens"], 15);
    assert_eq!(row["cacheWrite1hTokens"], 12);
    assert!(bill.coverage.coverage_gaps.is_empty());
    let empty = raw_bill(&db, "wrk_a", Some(1001), Some(1999)).unwrap();
    assert!(empty.events.is_empty() && empty.coverage.coverage_gaps.is_empty());
    assert!(!raw_bill(&db, "wrk_a", Some(25), Some(100)).unwrap().coverage.coverage_gaps.is_empty());
    assert_eq!(raw_bill(&db, "wrk_a", Some(999), Some(999)).unwrap().coverage.coverage_gaps,
        [json!({"start":999, "end":999})]);
    assert!(raw_bill(&db, "wrk_a", Some(2), Some(1)).is_err());
}

#[test]
fn opencode_failure_delete_rolls_back_archive_when_settings_or_sql_write_fails() {
    let mut db = open_path(Path::new(":memory:")).unwrap();
    let row = parse_event(&event("kept", 1000), "wrk_a").unwrap().unwrap();
    save_page(&mut db, "wrk_a", &[row]).unwrap();
    completed(&mut db, "wrk_a", 500, 2000, Sweep::Full).unwrap();
    db.execute("INSERT INTO checks VALUES('wrk_a','{}')", []).unwrap();
    let before = export_db(&db).unwrap();

    let result = remove_after_save_db(&mut db, "wrk_a", || Err::<(), _>("settings_write_failed".into()));
    assert_eq!(result.unwrap_err(), "settings_write_failed");
    assert_eq!(export_db(&db).unwrap(), before);
    assert_eq!(db.query_row("SELECT count(*) FROM checks", [], |r| r.get::<_, i64>(0)).unwrap(), 1);

    db.execute_batch("CREATE TRIGGER deny_delete BEFORE DELETE ON coverage BEGIN SELECT RAISE(ABORT, 'fixture'); END;").unwrap();
    let result: Result<(), String> = remove_after_save_db(&mut db, "wrk_a", || panic!("failed archive staging must not delete the account"));
    assert!(result.is_err());
    assert_eq!(export_db(&db).unwrap(), before);
    db.execute_batch("DROP TRIGGER deny_delete;").unwrap();

    assert_eq!(remove_after_save_db(&mut db, "wrk_a", || Ok(42)).unwrap(), 42);
    for table in ["events", "coverage", "sync", "sync_sweeps", "timing_backfill", "checks"] {
        assert_eq!(db.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get::<_, i64>(0)).unwrap(), 0);
    }
}

#[test]
fn opencode_failure_delete_commit_reports_saved_account_and_keeps_archive() {
    let mut db = open_path(Path::new(":memory:")).unwrap();
    save_page(&mut db, "wrk_a", &[parse_event(&event("kept", 1000), "wrk_a").unwrap().unwrap()]).unwrap();
    let before = export_db(&db).unwrap();
    db.execute_batch("PRAGMA foreign_keys=ON;
        CREATE TABLE fixture_ref(workspace TEXT, id TEXT,
        FOREIGN KEY(workspace,id) REFERENCES events(workspace,id) DEFERRABLE INITIALLY DEFERRED);
        INSERT INTO fixture_ref VALUES('wrk_a','kept');").unwrap();
    let persisted = std::cell::Cell::new(false);
    let result = remove_after_save_db(&mut db, "wrk_a", || { persisted.set(true); Ok(()) });
    assert_eq!(result.unwrap_err(), "opencode_archive_cleanup_failed_account_deleted");
    assert!(persisted.get());
    assert_eq!(export_db(&db).unwrap(), before);
}

#[test]
fn opencode_failure_backup_write_rolls_back_all_workspaces_and_can_retry() {
    let mut db = open_path(Path::new(":memory:")).unwrap();
    save_page(&mut db, "wrk_a", &[parse_event(&event("old", 900), "wrk_a").unwrap().unwrap()]).unwrap();
    completed(&mut db, "wrk_a", 800, 950, Sweep::Full).unwrap();
    let before = export_db(&db).unwrap();
    let row = parse_event(&event("new", 1000), "wrk_a").unwrap().unwrap();
    let timed_old = parse_event(&timed_request("old", 900), "wrk_a").unwrap().unwrap();
    let backup = json!({"version":1,"workspaces":[
        {"workspaceId":"wrk_a","events":[timed_old,row],"coverage":[[500,2000]],"syncedAt":2000},
        {"workspaceId":"wrk_b","events":[row],"coverage":[[500,2000]],"syncedAt":2000}
    ]});
    db.execute_batch("CREATE TRIGGER deny_restore BEFORE INSERT ON coverage WHEN NEW.workspace='wrk_b'
        BEGIN SELECT RAISE(ABORT,'fixture'); END;").unwrap();
    assert!(restore_archives(&mut db, parse_archives(&backup).unwrap()).is_err());
    assert_eq!(export_db(&db).unwrap(), before);
    db.execute_batch("DROP TRIGGER deny_restore;").unwrap();
    assert_eq!(restore_archives(&mut db, parse_archives(&backup).unwrap()).unwrap(), 2);
    assert_eq!(restore_archives(&mut db, parse_archives(&backup).unwrap()).unwrap(), 0);
    let stats = query_db(&db, "wrk_a", None, None).unwrap();
    assert_eq!(stats["agg"]["totalTokens"], 200.0);
    assert_eq!(stats["agg"]["modelPerformance"]["fixture-model"]["modelResponses"], 1);
    assert_eq!(query_db(&db, "wrk_b", None, None).unwrap()["agg"]["totalTokens"], 100.0);
}
fn event(id: &str, time: i64) -> Value {
    json!({"id":id,"workspaceID":"wrk_a","category":"inference","provider":"opencode",
    "product":"go","model":"fixture-model","startedAt":time,"inputTokens":10,"outputTokens":20,"reasoningTokens":15,
    "cacheReadTokens":30,"cacheWriteTokens":40,"cacheWrite1hTokens":12,"cost":2.5,
    "requestHeaders":{"Authorization":"secret"},"metadata":{"private":"secret"}})
}
#[test]
fn official_requests_are_minimized_without_double_counting_reasoning_or_cache_subtypes() {
    let row = parse_event(&event("req_a", 1000), "wrk_a")
        .unwrap()
        .unwrap();
    assert_eq!(
        row.input + row.output + row.cache_read + row.cache_write,
        100
    );
    assert_eq!(row.reported_cost_usd, Some(2.5));
    let encoded = serde_json::to_string(&row).unwrap();
    assert!(!encoded.contains("secret"));
    assert!(!encoded.contains("requestHeaders"));
    let mut other = event("req_b", 1000);
    other["provider"] = json!("custom");
    assert!(parse_event(&other, "wrk_a").unwrap().is_none());
    other = event("req_b", 1000);
    other["product"] = json!("byok");
    assert!(parse_event(&other, "wrk_a").unwrap().is_none());
    assert!(parse_event(&event("req_a", 1000), "wrk_other").is_err());
}
#[test]
fn pagination_retries_update_events_but_do_not_advance_checkpoint() {
    let mut db = open_path(Path::new(":memory:")).unwrap();
    let row = parse_event(&event("req_a", 1000), "wrk_a")
        .unwrap()
        .unwrap();
    save_page(&mut db, "wrk_a", &[row.clone(), row.clone()]).unwrap();
    assert_eq!(watermark(&db, "wrk_a").unwrap(), 0);
    let mut updated = row;
    updated.output = 25;
    save_page(&mut db, "wrk_a", &[updated]).unwrap();
    assert_eq!(
        db.query_row("SELECT count(*) FROM events", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        1
    );
    completed(&mut db, "wrk_a", 500, 2000, Sweep::Full).unwrap();
    assert_eq!(watermark(&db, "wrk_a").unwrap(), 2000);
    let result = query_db(&db, "wrk_a", Some(500), Some(2000)).unwrap();
    assert_eq!(result["agg"]["totalTokens"], 105.0);
    assert_eq!(result["agg"]["totalActualUsd"], 0.0);
    assert_eq!(result["agg"]["totalReportedCostUsd"], 2.5);
    assert_eq!(result["agg"]["actualUnavailable"], true);
}
#[test]
fn overlapping_coverage_merges_but_offline_retention_gaps_remain_visible() {
    let mut db = open_path(Path::new(":memory:")).unwrap();
    completed(&mut db, "wrk_a", 100, 200, Sweep::Full).unwrap();
    completed(&mut db, "wrk_a", 150, 300, Sweep::Full).unwrap();
    completed(&mut db, "wrk_a", 400, 500, Sweep::Full).unwrap();
    assert_eq!(
        coverage(&db, "wrk_a").unwrap(),
        vec![(100, 300), (400, 500)]
    );
    let result = query_db(&db, "wrk_a", Some(50), Some(500)).unwrap();
    assert_eq!(result["agg"]["coverageGaps"].as_array().unwrap().len(), 2);
    assert!(query_db(&db, "wrk_a", Some(500), Some(50)).is_err());
}
#[test]
fn range_queries_are_disjoint_and_workspace_isolated() {
    let mut db = open_path(Path::new(":memory:")).unwrap();
    let one = parse_event(&event("req_a", 1000), "wrk_a")
        .unwrap()
        .unwrap();
    let two = parse_event(&event("req_b", 2000), "wrk_a")
        .unwrap()
        .unwrap();
    save_page(&mut db, "wrk_a", &[one, two]).unwrap();
    completed(&mut db, "wrk_a", 1, 3000, Sweep::Full).unwrap();
    assert_eq!(
        query_db(&db, "wrk_a", Some(1000), Some(1999)).unwrap()["agg"]["totalTokens"],
        100.0
    );
    assert_eq!(
        query_db(&db, "wrk_a", Some(2000), Some(3000)).unwrap()["agg"]["totalTokens"],
        100.0
    );
    assert_eq!(
        query_db(&db, "wrk_b", None, None).unwrap()["agg"]["totalTokens"],
        0.0
    );
}

#[tokio::test]
async fn interrupted_pagination_retries_late_records_idempotently_before_committing_watermark() {
    let mut db = open_path(Path::new(":memory:")).unwrap();
    let mut page = 0;
    let result = sync_pages(&mut db, "wrk_a", full_plan(500, 3000), |path| {
        page += 1;
        let result = if page == 1 {
            Ok(json!({"items":[event("first",1000)],"nextCursor":"next","until":3000}))
        } else {
            assert!(path.contains("cursor=next"));
            Err("opencode_network_error".into())
        };
        std::future::ready(result)
    })
    .await;
    assert!(result.is_err());
    assert_eq!(watermark(&db, "wrk_a").unwrap(), 0);
    assert!(coverage(&db, "wrk_a").unwrap().is_empty());
    page = 0;
    sync_pages(&mut db, "wrk_a", full_plan(500, 3000), |_| {
        page += 1;
        std::future::ready(Ok(if page == 1 {
            json!({"items":[event("first",1000)],"nextCursor":"next","until":3000})
        } else {
            json!({"items":[event("first",1000),event("late",1500)],"nextCursor":null,"until":3000})
        }))
    })
    .await
    .unwrap();
    assert_eq!(watermark(&db, "wrk_a").unwrap(), 3000);
    assert_eq!(
        query_db(&db, "wrk_a", None, None).unwrap()["agg"]["totalTokens"],
        200.0
    );
}
#[tokio::test]
async fn cursor_expiry_restarts_once_and_cursor_cycles_never_mark_complete() {
    let mut db = open_path(Path::new(":memory:")).unwrap();
    let mut page = 0;
    sync_pages(&mut db, "wrk_a", full_plan(100, 3000), |_| {
        page += 1;
        std::future::ready(match page {
            1 => Ok(json!({"items":[event("first",1000)],"nextCursor":"next","until":3000})),
            2 => Err("opencode_http_409".into()),
            _ => Ok(json!({"items":[event("first",1000)],"nextCursor":null,"until":3000})),
        })
    })
    .await
    .unwrap();
    assert_eq!(page, 3);
    let result = sync_pages(&mut db, "wrk_a", full_plan(200, 4000), |_| {
        std::future::ready(Ok(json!({"items":[],"nextCursor":"cycle","until":4000})))
    })
    .await;
    assert!(result.is_err());
    assert_eq!(watermark(&db, "wrk_a").unwrap(), 3000);
}
#[test]
fn initial_incremental_resync_and_offline_retention_use_correct_overlap() {
    let until = 100 * DAY;
    let mut db = open_path(Path::new(":memory:")).unwrap();
    assert_eq!(plan(&db, "wrk_a", until, false).unwrap().since, 70 * DAY);
    completed(&mut db, "wrk_a", 90 * DAY, 99 * DAY, Sweep::Full).unwrap();
    assert_eq!(plan(&db, "wrk_a", until, false).unwrap().since, 70 * DAY);
    assert_eq!(plan(&db, "wrk_a", until, true).unwrap().since, 70 * DAY);
    completed(&mut db, "wrk_b", 40 * DAY, 50 * DAY, Sweep::Full).unwrap();
    assert_eq!(plan(&db, "wrk_b", until, false).unwrap().since, 70 * DAY);
}

fn request_window(path: &str) -> (i64, i64, usize) {
    let url = reqwest::Url::parse(&format!("https://example.invalid{path}")).unwrap();
    let query: HashMap<_, _> = url.query_pairs().collect();
    assert_eq!(query["limit"], "100");
    (
        query["since"].parse().unwrap(),
        query["until"].parse().unwrap(),
        query.get("cursor").map_or(0, |s| s.parse().unwrap()),
    )
}

#[tokio::test]
async fn parallel_ranges_keep_boundaries_identical_timestamps_and_uncached_rows() {
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
    let mut db = open_path(Path::new(":memory:")).unwrap();
    // 每个时间点两条。分位点的两条都在相邻两段出现，分段中间另有本机缺失的记录。
    let source: Vec<_> = (0..1000).map(|i| event(&format!("e{i}"), 1000 + i / 2)).collect();
    let cached: Vec<_> = source
        .iter()
        .step_by(2)
        .map(|row| parse_event(row, "wrk_a").unwrap().unwrap())
        .collect();
    save_page(&mut db, "wrk_a", &cached).unwrap();
    let active = AtomicUsize::new(0);
    let peak = AtomicUsize::new(0);
    let mut requests = Vec::new();
    sync_pages(&mut db, "wrk_a", full_plan(1000, 1499), |path| {
        let (since, until, offset) = request_window(&path);
        requests.push((since, until, offset));
        let mut rows = source
            .iter()
            .filter(|r| (since..=until).contains(&r["startedAt"].as_i64().unwrap()))
            .skip(offset);
        let items: Vec<_> = rows.by_ref().take(100).collect();
        let cursor = rows.next().map(|_| (offset + 100).to_string());
        let response = json!({"items":items,"until":until,"nextCursor":cursor});
        let (active, peak) = (&active, &peak);
        async move {
            peak.fetch_max(active.fetch_add(1, SeqCst) + 1, SeqCst);
            tokio::time::sleep(Duration::from_millis(2)).await;
            active.fetch_sub(1, SeqCst);
            Ok(response)
        }
    })
    .await
    .unwrap();
    assert!((2..=4).contains(&peak.load(SeqCst)));
    let mut ranges: Vec<_> = requests.iter().filter(|r| r.2 == 0).map(|r| (r.0, r.1)).collect();
    ranges.sort_unstable();
    assert_eq!(ranges, [(1000, 1125), (1125, 1250), (1250, 1375), (1375, 1499)]);
    assert_eq!(requests.len(), 12);
    let mut ids = HashSet::new();
    visit_events(&db, "wrk_a", None, None, |row| {
        ids.insert(row.id);
    })
    .unwrap();
    assert_eq!(ids, (0..1000).map(|i| format!("e{i}")).collect());
    assert_eq!(coverage(&db, "wrk_a").unwrap(), [(1000, 1499)]);
}

#[tokio::test]
async fn failed_or_short_inner_range_cannot_advance_any_progress() {
    let mut db = open_path(Path::new(":memory:")).unwrap();
    let end = 100 * DAY;
    let full = full_plan(end - 30 * DAY, end);
    for fail in [true, false] {
        let result = sync_pages(&mut db, "wrk_a", full, |path| {
            let (_, until, _) = request_window(&path);
            let inner = until < end;
            std::future::ready(if inner && fail {
                Err("opencode_http_429".into())
            } else {
                Ok(json!({"items":[], "until":until - i64::from(inner), "nextCursor":null}))
            })
        })
        .await;
        assert_eq!(
            result.unwrap_err(),
            if fail {
                "opencode_http_429"
            } else {
                "opencode_cursor_changed"
            }
        );
        assert_eq!(watermark(&db, "wrk_a").unwrap(), 0);
        assert!(coverage(&db, "wrk_a").unwrap().is_empty());
        assert!(needs_timing_backfill(&db, "wrk_a").unwrap());
    }
    // 保留期按本轮终点计算，最后一段只推进到官方实际确认的上界。
    sync_pages(&mut db, "wrk_a", full, |path| {
        let (_, until, _) = request_window(&path);
        let bound = until.min(end - 1000);
        std::future::ready(Ok(
            json!({"items":[],"retentionDays":7,"until":bound,"nextCursor":null}),
        ))
    })
    .await
    .unwrap();
    assert_eq!(coverage(&db, "wrk_a").unwrap(), [(end - 7 * DAY, end - 1000)]);
    assert_eq!(watermark(&db, "wrk_a").unwrap(), end - 1000);
}

#[tokio::test]
async fn short_sync_and_persistent_sweeps_pick_up_late_events_and_retry_without_gaps() {
    const HOUR: i64 = DAY / 24;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("usage.sqlite");
    let mut db = open_path(&path).unwrap();
    let t = 100 * DAY;
    completed(&mut db, "wrk_a", t - 30 * DAY, t, Sweep::Full).unwrap();
    let recent = plan(&db, "wrk_a", t + 5 * HOUR, false).unwrap();
    assert_eq!((recent.sweep, recent.since), (Sweep::Recent, t - HOUR / 2));
    let late = t - 2 * DAY + 1;
    let older = t - 10 * DAY;
    let response = |request: String| {
        let (since, until, _) = request_window(&request);
        let rows: Vec<_> = [event("new", t + HOUR), event("late", late), event("older", older)]
            .into_iter()
            .filter(|row| (since..=until).contains(&row["startedAt"].as_i64().unwrap()))
            .collect();
        std::future::ready(Ok(json!({"items":rows,"until":until,"nextCursor":null})))
    };
    sync_pages(&mut db, "wrk_a", recent, response).await.unwrap();
    assert_eq!(raw_bill(&db, "wrk_a", None, None).unwrap().total, 1);
    drop(db);
    let mut db = open_path(&path).unwrap();
    let replay = plan(&db, "wrk_a", t + 6 * HOUR, false).unwrap();
    assert_eq!((replay.sweep, replay.since), (Sweep::Replay, t - 2 * DAY));
    db.execute_batch(
        "CREATE TRIGGER deny BEFORE UPDATE ON sync_sweeps
        BEGIN SELECT RAISE(ABORT,'fixture'); END;",
    )
    .unwrap();
    assert!(sync_pages(&mut db, "wrk_a", replay, response).await.is_err());
    assert_eq!(watermark(&db, "wrk_a").unwrap(), recent.until);
    assert_eq!(coverage(&db, "wrk_a").unwrap(), [(t - 30 * DAY, recent.until)]);
    db.execute_batch("DROP TRIGGER deny").unwrap();
    let retry = plan(&db, "wrk_a", t + 7 * HOUR, false).unwrap();
    assert_eq!((retry.sweep, retry.since), (Sweep::Replay, replay.since));
    sync_pages(&mut db, "wrk_a", retry, response).await.unwrap();
    assert_eq!(raw_bill(&db, "wrk_a", None, None).unwrap().total, 2);
    let next = plan(&db, "wrk_a", t + 8 * HOUR, false).unwrap();
    assert_eq!((next.sweep, next.since), (Sweep::Recent, retry.until - HOUR / 2));
    let daily = plan(&db, "wrk_a", t + DAY, false).unwrap();
    assert_eq!((daily.sweep, daily.since), (Sweep::Full, t - 29 * DAY));
    sync_pages(&mut db, "wrk_a", daily, response).await.unwrap();
    assert_eq!(raw_bill(&db, "wrk_a", None, None).unwrap().total, 3);
    let backup = parse_archives(&export_db(&db).unwrap()).unwrap();
    restore_archives(&mut db, backup).unwrap();
    assert_eq!(plan(&db, "wrk_a", t + DAY + 1, false).unwrap().sweep, Sweep::Full);
}

fn timed_request(id: &str, started: i64) -> Value {
    let mut row = event(id, started);
    row["outcome"] = json!("succeeded");
    row["stream"] = json!(true);
    row["firstTokenAt"] = json!(started + 4000);
    row["lastTokenAt"] = json!(started + 9000);
    row["finishedAt"] = json!(started + 10_000);
    row["timeToFirstTokenMs"] = json!(4000);
    row["durationMs"] = json!(10_000);
    row["outputTokens"] = json!(600);
    row
}

#[test]
fn streaming_speed_excludes_wait_once_and_latency_has_its_own_samples() {
    let mut db = open_path(Path::new(":memory:")).unwrap();
    let measured = timed_request("measured", 1000);
    let mut estimate = timed_request("estimate", 2000);
    estimate["stream"] = json!(1);
    estimate["lastTokenAt"] = Value::Null;
    estimate["durationMs"] = json!(80_000); // Valid request start/end take precedence.
    let mut zero = timed_request("zero", 3000);
    zero["lastTokenAt"] = zero["firstTokenAt"].clone();
    let mut failed = timed_request("failed", 4000);
    failed["outcome"] = json!("failed");
    let mut non_stream = timed_request("nonstream", 5000);
    non_stream["stream"] = json!(false);
    let mut duration_only = timed_request("duration", 6000);
    for key in ["firstTokenAt", "lastTokenAt", "finishedAt"] {
        duration_only.as_object_mut().unwrap().remove(key);
    }
    let mut no_output = duration_only.clone();
    no_output["id"] = json!("no_output");
    no_output["durationMs"] = json!(3000);
    let rows: Vec<_> = [measured, estimate, zero, failed, non_stream, duration_only, no_output]
        .iter().map(|r| parse_event(r, "wrk_a").unwrap().unwrap()).collect();
    save_page(&mut db, "wrk_a", &rows).unwrap();
    let stats = |start, end| query_db(&db, "wrk_a", start, end).unwrap()
        ["agg"]["modelPerformance"]["fixture-model"].clone();
    let exact = stats(Some(1000), Some(1000));
    assert_eq!(exact["modelOutputTokens"], 600);
    assert_eq!(exact["modelOutputMs"], 5000);
    assert_eq!(exact["estimatedResponses"], 0);
    let fallback = stats(Some(2000), Some(2000));
    assert_eq!(fallback["modelOutputMs"], 6000);
    assert_eq!(fallback["estimatedResponses"], 1);
    let all = stats(None, None);
    assert_eq!(all["modelResponses"], 3);
    assert_eq!(all["estimatedResponses"], 2);
    assert_eq!(all["modelOutputTokens"], 1800);
    assert_eq!(all["modelOutputMs"], 17_000);
    assert_eq!(all["firstTokenCounts"], json!({"4000":5}));
    assert!(stats(Some(4000), Some(5000)).is_null());
}

#[tokio::test]
async fn legacy_archive_retries_full_timing_backfill_then_resumes_incremental_sync() {
    let until = 100 * DAY;
    let last = until - DAY;
    let start = until - 30 * DAY;
    let mut db = open_path(Path::new(":memory:")).unwrap();
    let old = parse_event(&event("same", last), "wrk_a").unwrap().unwrap();
    let expired = parse_event(&event("expired", start - DAY), "wrk_a").unwrap().unwrap();
    let backup = json!({"version":1,"workspaces":[{"workspaceId":"wrk_a","events":[old,expired],
        "coverage":[[start-DAY,last]],"syncedAt":last}]});
    restore_archives(&mut db, parse_archives(&backup).unwrap()).unwrap();
    assert_eq!(plan(&db, "wrk_a", until, false).unwrap().since, start);
    let timed = timed_request("same", last);
    let result = sync_pages(&mut db, "wrk_a", full_plan(start, until), |path| {
        std::future::ready(if path.contains("cursor=more") { Err("interrupted".into()) }
            else { Ok(json!({"items":[timed],"nextCursor":"more","until":until})) })
    }).await;
    assert!(result.is_err());
    assert_eq!(plan(&db, "wrk_a", until, false).unwrap().since, start);
    assert_eq!(watermark(&db, "wrk_a").unwrap(), last);
    for _ in 0..2 {
        sync_pages(&mut db, "wrk_a", full_plan(start, until), |_| {
            std::future::ready(Ok(json!({"items":[timed],"nextCursor":null,"until":until})))
        }).await.unwrap();
    }
    assert_eq!(plan(&db, "wrk_a", until, false).unwrap().since, until - DAY / 48);
    assert_eq!(plan(&db, "wrk_other", until, false).unwrap().since, start);
    assert_eq!(raw_bill(&db, "wrk_a", None, None).unwrap().total, 2);
    assert_eq!(restore_archives(&mut db, parse_archives(&backup).unwrap()).unwrap(), 0);
    let stats = query_db(&db, "wrk_a", None, None).unwrap();
    assert_eq!(stats["agg"]["modelPerformance"]["fixture-model"]["modelResponses"], 1);
    assert_eq!(stats["agg"]["timingBackfillPending"], false);
    let mut restored = open_path(Path::new(":memory:")).unwrap();
    restore_archives(&mut restored, parse_archives(&export_db(&db).unwrap()).unwrap()).unwrap();
    assert_eq!(query_db(&restored, "wrk_a", None, None).unwrap()["agg"]["modelPerformance"],
        stats["agg"]["modelPerformance"]);
    assert_eq!(query_db(&restored, "wrk_a", None, Some(start)).unwrap()["agg"]["modelPerformance"], json!({}));
}

#[test]
fn restore_fills_missing_timing_on_an_expired_request() {
    let started = Utc::now().timestamp_millis() - 31 * DAY;
    let mut request = timed_request("same", started);
    request["lastTokenAt"] = Value::Null; // Backup output time is estimated.
    let backed_up = parse_event(&request, "wrk_a").unwrap().unwrap();
    let backup = json!({"version":1,"workspaces":[{"workspaceId":"wrk_a","events":[backed_up],"coverage":[]}]});

    for (local_timing, first_ms, output_ms, estimated) in [
        (Value::Null, "4000", 6000, 1),
        (json!({"firstTokenMs":0,"estimated":false}), "0", 6000, 1),
        (json!({"outputMs":5000,"estimated":false}), "4000", 5000, 0),
        (json!({"firstTokenMs":17,"outputMs":5000,"estimated":false}), "17", 5000, 0),
    ] {
        let mut db = open_path(Path::new(":memory:")).unwrap();
        let mut local = backed_up.clone();
        local.timing = serde_json::from_value(local_timing).unwrap();
        local.output = 300;
        local.reported_cost_usd = Some(0.5);
        save_page(&mut db, "wrk_a", &[local]).unwrap();
        for _ in 0..2 {
            assert_eq!(restore_archives(&mut db, parse_archives(&backup).unwrap()).unwrap(), 0);
        }
        let bill = raw_bill(&db, "wrk_a", None, None).unwrap();
        assert_eq!(bill.total, 1);
        assert_eq!(bill.events[0].reported_cost_usd, Some(0.5));
        let stats = query_db(&db, "wrk_a", Some(started), Some(started)).unwrap();
        assert_eq!(stats["agg"]["modelPerformance"]["fixture-model"], json!({
            "firstTokenCounts": {(first_ms): 1}, "modelOutputTokens": 300, "modelOutputMs": output_ms,
            "modelResponses": 1, "estimatedResponses": estimated
        }));
    }
}

#[test]
fn restore_combines_duplicate_backup_rows_before_requesting_a_backfill() {
    let now = Utc::now().timestamp_millis();
    let started = now - DAY;
    let legacy = parse_event(&event("same", started), "wrk_a").unwrap().unwrap();
    let timed = parse_event(&timed_request("same", started), "wrk_a").unwrap().unwrap();
    let backup = json!({"version":1,"workspaces":[{"workspaceId":"wrk_a","events":[legacy,timed,legacy],"coverage":[]}]});
    let mut db = open_path(Path::new(":memory:")).unwrap();
    completed(&mut db, "wrk_a", started, now, Sweep::Full).unwrap();
    save_page(&mut db, "wrk_b", &[legacy]).unwrap();
    assert_eq!(restore_archives(&mut db, parse_archives(&backup).unwrap()).unwrap(), 1);
    assert_eq!(restore_archives(&mut db, parse_archives(&backup).unwrap()).unwrap(), 0);
    let stats = query_db(&db, "wrk_a", None, None).unwrap();
    assert_eq!(stats["agg"]["timingBackfillPending"], false);
    let timings = &stats["agg"]["modelPerformance"]["fixture-model"];
    assert_eq!(timings["modelResponses"], 1);
    assert_eq!(timings["modelOutputTokens"], 20);
    assert_eq!(timings["firstTokenCounts"], json!({"4000":1}));
    assert_eq!(query_db(&db, "wrk_b", None, None).unwrap()["agg"]["modelPerformance"], json!({}));
}

#[test]
fn backup_validation_rejects_private_fields_and_invalid_ranges_before_any_write() {
    let row = parse_event(&event("a", 1000), "wrk_a").unwrap().unwrap();
    let mut backup = json!({"version":1,"workspaces":[{"workspaceId":"wrk_a","events":[row],"coverage":[[500,2000]],"syncedAt":2000}]});
    validate_archives(&backup).unwrap();
    backup["workspaces"][0]["events"][0]["requestHeaders"] = json!({"secret":"forbidden"});
    assert!(validate_archives(&backup).is_err());
    backup["workspaces"][0]["events"][0]
        .as_object_mut()
        .unwrap()
        .remove("requestHeaders");
    backup["workspaces"][0]["coverage"] = json!([[2000, 500]]);
    assert!(validate_archives(&backup).is_err());
}
#[test]
fn zero_watermark_is_uncovered_and_reported_cost_follows_model_aliases() {
    let mut db = open_path(Path::new(":memory:")).unwrap();
    assert!(
        !query_db(&db, "wrk_a", Some(500), Some(2000)).unwrap()["agg"]["coverageGaps"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    let mut row = parse_event(&event("a", 1000), "wrk_a").unwrap().unwrap();
    row.model = "gpt-5.5-high".into();
    save_page(&mut db, "wrk_a", &[row]).unwrap();
    let result = query_db(&db, "wrk_a", None, None).unwrap();
    assert_eq!(result["agg"]["models"][0]["reportedCostUsd"], 2.5);
    assert_eq!(result["agg"]["totalActualUsd"], 0.0);
}
#[test]
fn request_timestamps_follow_local_calendar_boundaries() {
    use chrono::{Local, TimeZone};
    let mut db = open_path(Path::new(":memory:")).unwrap();
    let midnight = Local
        .with_ymd_and_hms(2026, 11, 10, 0, 0, 0)
        .single()
        .unwrap()
        .timestamp_millis();
    let rows = [
        parse_event(&event("before", midnight - 1), "wrk_a")
            .unwrap()
            .unwrap(),
        parse_event(&event("after", midnight), "wrk_a")
            .unwrap()
            .unwrap(),
    ];
    save_page(&mut db, "wrk_a", &rows).unwrap();
    let result = query_db(&db, "wrk_a", Some(midnight - 1), Some(midnight)).unwrap();
    let dates: Vec<_> = result["agg"]["daily"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["date"].as_str().unwrap())
        .collect();
    assert_eq!(dates, vec!["2026-11-09", "2026-11-10"]);
    assert_eq!(result["agg"]["totalTokens"], 200.0);
}

#[test]
fn full_archive_backup_round_trip_merges_without_overwriting_newer_local_records() {
    let mut source = open_path(Path::new(":memory:")).unwrap();
    let row = parse_event(&event("a", 1000), "wrk_a").unwrap().unwrap();
    save_page(&mut source, "wrk_a", &[row.clone()]).unwrap();
    completed(&mut source, "wrk_a", 500, 2000, Sweep::Full).unwrap();
    let backup = export_db(&source).unwrap();
    let mut restored = open_path(Path::new(":memory:")).unwrap();
    for (workspace, events, ranges) in parse_archives(&backup).unwrap() {
        assert_eq!(
            restore_workspace(&mut restored, &workspace, events, ranges).unwrap(),
            1
        );
    }
    assert_eq!(export_db(&restored).unwrap(), backup);
    let mut newer = row;
    newer.output = 50;
    save_page(&mut restored, "wrk_a", &[newer]).unwrap();
    for (workspace, events, ranges) in parse_archives(&backup).unwrap() {
        assert_eq!(
            restore_workspace(&mut restored, &workspace, events, ranges).unwrap(),
            0
        );
    }
    assert_eq!(
        query_db(&restored, "wrk_a", None, None).unwrap()["agg"]["totalTokens"],
        130.0
    );
}
#[test]
fn official_summary_combines_disjoint_cache_ttls_without_reasoning_double_count() {
    let body = json!({"totalInputTokens":"10","totalOutputTokens":"20","totalCacheReadTokens":"30",
        "totalCacheWrite5mTokens":"25","totalCacheWrite1hTokens":"15","reasoningTokens":"10"});
    assert_eq!(summary_tokens(&body).unwrap(), 100);
    assert!(summary_tokens(&json!({})).is_err());
}

#[test]
fn absent_cost_stays_unknown_and_reasoning_is_archived_without_double_count() {
    let mut db = open_path(Path::new(":memory:")).unwrap();
    let mut raw = event("a", 1000);
    raw.as_object_mut().unwrap().remove("cost");
    raw["requestID"] = json!("request-a");
    let row = parse_event(&raw, "wrk_a").unwrap().unwrap();
    assert_eq!(row.reasoning, 15);
    assert_eq!(row.cache_write_1h, 12);
    assert_eq!(row.request_id.as_deref(), Some("request-a"));
    save_page(&mut db, "wrk_a", &[row]).unwrap();
    let agg = query_db(&db, "wrk_a", None, None).unwrap()["agg"].clone();
    assert!(agg["totalReportedCostUsd"].is_null());
    assert!(agg["models"][0]["reportedCostUsd"].is_null());
    assert_eq!(agg["totalTokens"], 100.0);
}
