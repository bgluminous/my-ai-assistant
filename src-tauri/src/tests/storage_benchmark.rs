//! File-backed A/B run. An explicitly supplied snapshot is opened read-only and used only
//! to seed two disposable databases. Output is limited to sizes, timings, and counts.
use super::*;
use crate::{
    codex::{performance::Stream, CachedRow, ParsedFile},
    pricing::TokenRow,
    session_scan::TimeRange,
};
use std::{collections::BTreeMap, hint::black_box, time::Instant};

pub(crate) fn summarize(name: &str, mut times: [Vec<f64>; 2]) {
    for t in &mut times {
        t.sort_by(f64::total_cmp);
    }
    let n = times[0].len();
    let p95 = (n * 95).div_ceil(100) - 1;
    println!(
        "{name}: old/new median {:.3}/{:.3} ms, p95 {:.3}/{:.3} ms, n={n}",
        times[0][n / 2],
        times[1][n / 2],
        times[0][p95],
        times[1][p95]
    );
}

#[test]
#[ignore = "Requires an explicit disposable v1 data snapshot"]
fn file_backed_layout_benchmark() {
    let input =
        std::env::var("MAA_STORAGE_BENCH_SNAPSHOT").expect("set MAA_STORAGE_BENCH_SNAPSHOT");
    let original = Connection::open_with_flags(input, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let dirs = [tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap()];
    let files = dirs.each_ref().map(|d| d.path().join(compact::DATABASE));
    for path in &files {
        let mut db = Connection::open(path).unwrap();
        copy_pages(&original, &mut db, |_, _| {}).unwrap();
    }
    let size = run(dirs[1].path(), None, |_| {}).unwrap();
    println!("database bytes {} -> {}", size.old_bytes, size.new_bytes);
    assert!(
        u128::from(size.new_bytes) * 100 <= u128::from(size.old_bytes) * 45,
        "reference usage fixture must save at least 55 percent"
    );
    let open = |i: usize| {
        let db = Connection::open(&files[i]).unwrap();
        if i == 0 {
            Store::legacy(db).unwrap()
        } else {
            Store::init(db).unwrap()
        }
    };
    let mut connections = [
        crate::codex_store::StoreCache::default(),
        crate::codex_store::StoreCache::default(),
    ];
    let profile: String = open(0)
        .db
        .query_row("SELECT id FROM profiles LIMIT 1", [], |r| r.get(0))
        .unwrap();
    let range = TimeRange::new(None, None, None);
    let rounds = std::env::var("MAA_STORAGE_BENCH_ROUNDS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(21usize);
    assert!(rounds >= 5);
    let mut stats = BTreeMap::<&str, [Vec<f64>; 2]>::new();
    // Cold connection initialization is measured with no other handle to the file.
    // The normal callback measurements below include each version's actual connection lifetime.
    for round in 0..=rounds {
        for layout in [round % 2, 1 - round % 2] {
            let start = Instant::now();
            drop(open(layout));
            if round > 0 {
                stats.entry("cold open").or_default()[layout]
                    .push(start.elapsed().as_secs_f64() * 1000.);
            }
        }
    }
    for round in 0..=rounds {
        let thread = format!("storage-benchmark-{round}");
        let parsed = ParsedFile {
            thread_id: Some(thread.clone()),
            had_meta: true,
            rows: (0..499)
                .map(|i| CachedRow {
                    ts: None,
                    key: None,
                    attribution: Default::default(),
                    row: TokenRow {
                        model: "gpt-example".into(),
                        input: i as f64,
                        cache_read: 2.,
                        cache_write: 0.,
                        output: 17.,
                        actual_cents: 0.,
                        timestamp_ms: None,
                    },
                })
                .collect(),
            ..Default::default()
        };
        let remote: Vec<_> = (0..500)
            .map(|i| crate::codex_store::RemoteRecord {
                device_id: "b".repeat(32),
                item: event(1_000_000 + round * 500 + i),
            })
            .collect();
        for layout in [round % 2, 1 - round % 2] {
            macro_rules! op {
                ($f:expr) => {
                    connections[layout]
                        .benchmark_operation(&files[layout], layout == 1, $f)
                        .unwrap()
                };
            }
            macro_rules! measure {
                ($name:literal,$action:expr) => {{
                    let since = Instant::now();
                    black_box($action);
                    if round > 0 {
                        stats.entry($name).or_default()[layout]
                            .push(since.elapsed().as_secs_f64() * 1000.);
                    }
                }};
            }
            measure!("pending count", op!(|s| s.pending_count(&profile)));
            measure!("records", op!(|s| s.records(&profile)));
            measure!("tiers", op!(|s| s.tiers(&profile)));
            measure!(
                "performance",
                op!(|s| s.performance_samples(Stream::Performance, &profile, &range))
            );
            measure!(
                "model output",
                op!(|s| s.performance_samples(Stream::ModelOutput, &profile, &range))
            );
            measure!(
                "ingest 500",
                op!(|s| s.ingest(vec![(thread.clone(), parsed.clone())]))
            );
            measure!(
                "replay 500",
                op!(|s| s.ingest(vec![(thread.clone(), parsed.clone())]))
            );
            measure!(
                "receive 500",
                op!(|s| s.apply_page(&profile, &remote, &[], "benchmark"))
            );
            measure!(
                "receive replay 500",
                op!(|s| s.apply_page(&profile, &remote, &[], "benchmark"))
            );
            let pending = op!(|s| s.pending(&profile));
            measure!(
                "acknowledge 500",
                op!(|s| s.acknowledge(&profile, &pending))
            );
        }
    }
    for (name, times) in stats {
        summarize(name, times);
    }
}
