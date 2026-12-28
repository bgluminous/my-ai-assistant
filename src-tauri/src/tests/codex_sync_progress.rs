use super::*;

pub(super) fn observed(
    center: &Center,
    store: &mut store::Store,
    mut apply: impl FnMut(&mut store::Store, DbAction) -> Result<DbReply>,
) -> (Result<()>, Vec<ExchangeProgress>) {
    let mut events = Vec::new();
    let device = Device {
        device_id: store.device_id().unwrap(),
        name: "progress-test".into(),
    };
    let result = tauri::async_runtime::block_on(exchange_recovery_progress(
        center,
        "p",
        device,
        |action| apply(store, action),
        |event| {
            events.push(event);
            Ok(())
        },
    ));
    (result, events)
}
pub(super) fn apply(store: &mut store::Store, action: DbAction) -> Result<DbReply> {
    apply_action(store, "p", action)
}

#[test]
fn batches_report_confirmed_uploads_and_saved_pages_excluding_devices() {
    let center = Center::filtering();
    let mut s = memory();
    add(&s, 1203);
    let (result, events) = observed(&center, &mut s, apply);
    result.unwrap();
    for uploaded in [0, 500, 1000, 1203] {
        assert!(events.contains(&ExchangeProgress::Uploading {
            uploaded,
            total: 1203
        }));
    }
    assert_eq!(
        events.last(),
        Some(&ExchangeProgress::Downloading {
            records: 0,
            pages: 4,
            counts: DownloadProgress {
                received: 0,
                pages: 3,
                processed: 1204,
                total: Some(1204)
            },
        })
    );
    assert_eq!(s.pending_count("p").unwrap(), 0);
    assert!(s.success("p").unwrap().is_some());
}

#[test]
fn escaped_records_split_upload_by_bytes_and_keep_the_unacknowledged_tail() {
    let center = Center::filtering();
    center.info.borrow_mut().capabilities.push(LARGE_DOWNLOAD_PAGES.into());
    let mut store = memory();
    for i in 0..MAX_RECORDS {
        let r = store::Record::Session {
            session_id: format!("{i:04}{}", "\"".repeat(508)),
            forked_from_id: Some("\\".repeat(512)),
            created_at: Some(i as i64),
        };
        store.db.execute(
            "INSERT INTO local_records VALUES (?1,?2)",
            params![r.id(), serde_json::to_string(&r).unwrap()],
        ).unwrap();
    }
    let mut batches = vec![];
    let (result, _) = observed(&center, &mut store, |s, action| {
        if let DbAction::Ack(items) = &action {
            batches.push(items.len());
        }
        apply(s, action)
    });
    result.unwrap();
    assert_eq!(batches.len(), 2);
    assert_eq!(batches.iter().sum::<usize>(), MAX_RECORDS);
    assert_eq!(center.records.borrow().len(), MAX_RECORDS);
    assert_eq!(store.pending_count("p").unwrap(), 0);
}

#[test]
fn large_usage_page_resumes_at_the_last_commit_even_after_downgrade() {
    let center = Center::filtering();
    let mut writer = memory();
    add(&writer, 3200);
    run(&center, &mut writer).unwrap();
    center.info.borrow_mut().capabilities.push(LARGE_DOWNLOAD_PAGES.into());
    let mut reader = memory();
    *center.fail_page.borrow_mut() = true;
    let (result, events) = observed(&center, &mut reader, apply);
    assert_eq!(result.unwrap_err(), "sync_network");
    assert_eq!(reader.cursor("p").unwrap().as_deref(), Some("page:2500:3201"));
    assert!(matches!(events.last(), Some(ExchangeProgress::Downloading {
        records: 2499,
        counts: DownloadProgress { pages: 1, processed: 2500, total: Some(3201), .. }, ..
    })));
    center.info.borrow_mut().capabilities.retain(|c| c != LARGE_DOWNLOAD_PAGES);
    let (result, _) = observed(&center, &mut reader, apply);
    result.unwrap();
    assert_eq!(reader.records("p").unwrap().len(), 3200);
    assert_eq!(reader.pending_count("p").unwrap(), 0);
}

#[test]
fn lost_ack_or_local_ack_failure_never_reports_uploaded_records() {
    for lose_response in [true, false] {
        let center = Center::filtering();
        *center.lose_ack.borrow_mut() = lose_response;
        let mut s = memory();
        add(&s, 503);
        let (result, events) = observed(&center, &mut s, |s, action| {
            if matches!(&action, DbAction::Ack(_)) {
                return Err("sync_store_failed:test".into());
            }
            apply(s, action)
        });
        assert!(result.is_err());
        assert!(!events
            .iter()
            .any(|e| matches!(e, ExchangeProgress::Uploading { uploaded, .. } if *uploaded > 0)));
        assert_eq!(s.pending_count("p").unwrap(), 503);
    }
}

#[test]
fn download_network_or_commit_failure_preserves_only_saved_page_counts() {
    for network_failure in [true, false] {
        let center = Center::filtering();
        let mut other = memory();
        add(&other, 1003);
        run(&center, &mut other).unwrap();
        *center.fail_page.borrow_mut() = network_failure;
        let mut s = memory();
        s.prepare_profile("p", "space", "epoch").unwrap();
        s.apply_sync_page("p", &[], &[], "checkpoint:0", true)
            .unwrap();
        add(&s, 1003);
        let mut page = 0;
        let (result, events) = observed(&center, &mut s, |s, action| {
            if matches!(&action, DbAction::Page(..)) {
                page += 1;
                if page == 2 {
                    return Err("sync_store_failed:test".into());
                }
            }
            apply(s, action)
        });
        assert!(result.is_err());
        assert_eq!(
            events.last(),
            Some(&ExchangeProgress::Downloading {
                records: 499,
                pages: 1,
                counts: DownloadProgress {
                    received: 499,
                    pages: 1,
                    processed: 500,
                    total: Some(2008)
                },
            })
        );
        assert!(events.contains(&ExchangeProgress::Uploading {
            uploaded: 1003,
            total: 1003
        }));
        assert!(s.success("p").unwrap().is_none());
    }
}

#[test]
fn empty_sync_counts_no_device_as_a_record() {
    let (result, events) = observed(&Center::new(), &mut memory(), apply);
    result.unwrap();
    assert!(events.contains(&ExchangeProgress::Uploading {
        uploaded: 0,
        total: 0
    }));
    assert_eq!(
        events.last(),
        Some(&ExchangeProgress::Downloading {
            records: 0,
            pages: 1,
            counts: DownloadProgress {
                received: 0,
                pages: 1,
                processed: 1,
                total: Some(1)
            },
        })
    );
}

#[test]
fn recovery_announces_restart_and_recomputes_upload_total() {
    let center = Center::new();
    let mut s = memory();
    add(&s, 503);
    run(&center, &mut s).unwrap();
    s.db.execute("UPDATE profiles SET cursor='invalid' WHERE id='p'", [])
        .unwrap();
    let (result, events) = observed(&center, &mut s, apply);
    result.unwrap();
    let restart = events
        .iter()
        .position(|e| *e == ExchangeProgress::Recovering)
        .unwrap();
    assert!(events[..restart].contains(&ExchangeProgress::Uploading {
        uploaded: 0,
        total: 0
    }));
    assert!(events[restart..].contains(&ExchangeProgress::Uploading {
        uploaded: 0,
        total: 503
    }));
    assert!(events[restart..].contains(&ExchangeProgress::Uploading {
        uploaded: 503,
        total: 503
    }));
}

#[test]
fn new_local_records_expand_this_rounds_denominator() {
    let center = Center::new();
    let mut s = memory();
    add(&s, 503);
    let (result, events) = observed(&center, &mut s, |s, action| {
        let ack = matches!(&action, DbAction::Ack(_));
        let reply = apply(s, action)?;
        if ack {
            add(s, 605);
        }
        Ok(reply)
    });
    result.unwrap();
    assert!(events.contains(&ExchangeProgress::Uploading {
        uploaded: 500,
        total: 605
    }));
    assert!(events.contains(&ExchangeProgress::Uploading {
        uploaded: 605,
        total: 605
    }));
}

#[test]
fn a_full_batch_of_new_records_does_not_report_an_early_finish() {
    let center = Center::filtering();
    let mut s = memory();
    add(&s, 503);
    let mut expanded = false;
    let (result, events) = observed(&center, &mut s, |s, action| {
        let ack = matches!(&action, DbAction::Ack(_));
        let reply = apply(s, action)?;
        if ack && !expanded {
            add_range(s, 503..1605);
            expanded = true;
        }
        Ok(reply)
    });
    result.unwrap();
    assert!(events.contains(&ExchangeProgress::Uploading { uploaded: 500, total: 1605 }));
    assert!(!events.iter().any(|e| matches!(e,
        ExchangeProgress::Uploading { uploaded, total } if uploaded == total && *uploaded < 1605
    )));
    assert_eq!(center.uploaded_records.get(), 1605);
}

#[test]
fn terminal_counts_survive_and_old_rounds_cannot_overwrite_new_progress() {
    let mut r = Runtime::default();
    let old = r.begin_progress();
    r.update_progress(old, |p| {
        p.exchange(ExchangeProgress::Uploading {
            uploaded: 500,
            total: 503,
        })
    })
    .unwrap();
    r.record_result(&Err("sync_network".into()));
    let failed = r.progress.as_ref().unwrap();
    assert_eq!(failed.phase, SyncPhase::Failed);
    assert_eq!(serde_json::to_value(failed).unwrap()["failedDuring"], "uploading");
    assert_eq!(failed.uploaded_records, 500);
    assert!(failed.finished_at.is_some());
    let sequence = r.sequence;
    r.invalidate();
    assert!(r.progress.is_none());
    let new = r.begin_progress();
    assert!(r.sequence > sequence && new.id > old.id);
    assert_eq!(
        r.update_progress(old, |p| p.phase = SyncPhase::Completed),
        Err("sync_cancelled".into())
    );
    assert_eq!(r.progress.as_ref().unwrap().phase, SyncPhase::Waiting);
    r.update_progress(new, |p| {
        p.exchange(ExchangeProgress::Uploading {
            uploaded: 500,
            total: 503,
        });
        p.exchange(ExchangeProgress::Downloading {
            records: 499,
            pages: 1,
            counts: DownloadProgress::default(),
        });
        p.exchange(ExchangeProgress::Recovering);
        assert_eq!((p.uploaded_records, p.downloaded_records), (500, 499));
        p.exchange(ExchangeProgress::Connecting);
    })
    .unwrap();
    let p = r.progress.as_ref().unwrap();
    assert_eq!(
        (p.uploaded_records, p.downloaded_records, p.downloaded_pages),
        (0, 0, 0)
    );
    assert_eq!(p.upload_total, None);
    r.record_result(&Ok(()));
    assert_eq!(r.progress.as_ref().unwrap().phase, SyncPhase::Completed);
    let json = serde_json::to_value(r.progress.as_ref().unwrap()).unwrap();
    assert!(json.get("roundId").is_some() && json.get("uploadedRecords").is_some());
    assert!(json.get("failedDuring").is_none());
}

/// Synthetic HTTP pages begin at the saved offset, just as the real opaque cursor does.
struct SamplePages;

fn output_sample(i: usize) -> Sample {
    Sample {
        sample_id: format!("{i:064x}"),
        timestamp_ms: i as i64,
        model: "sample-model".into(),
        duration_ms: 1,
        content_tokens: Some(1),
        tier: codex::tier::Tier::Standard,
        sampled: true,
    }
}

impl Transport for SamplePages {
    async fn handshake(&self) -> Result<Handshake> {
        unreachable!()
    }
    async fn push(&self, _: &Push) -> Result<Acknowledged> {
        unreachable!()
    }
    async fn changes(&self, _: &Handshake, _: Option<&str>, _: Option<&str>) -> Result<Page> {
        unreachable!()
    }
    async fn push_performance(
        &self,
        h: &Handshake,
        _: PerformanceStream,
        _: &str,
        samples: &[Sample],
    ) -> Result<PerformanceBatch<Sample>> {
        Ok(PerformanceBatch {
            space_id: h.space_id.clone(),
            epoch: h.epoch.clone(),
            samples: samples.to_vec(),
        })
    }
    async fn performance_changes(
        &self,
        h: &Handshake,
        _: PerformanceStream,
        cursor: Option<&str>,
    ) -> Result<PerformancePage> {
        let start = cursor.unwrap_or("0").parse::<usize>().unwrap();
        let end = (start + h.page_limit(STREAM_PAGE)).min(1203);
        let samples = (start..end)
            .map(|i| SourcedSample {
                device_id: "a".repeat(32),
                sample: output_sample(i),
            })
            .collect();
        Ok(PerformancePage {
            batch: PerformanceBatch {
                space_id: h.space_id.clone(),
                epoch: h.epoch.clone(),
                samples,
            },
            next_cursor: end.to_string(),
            has_more: end < 1203,
            metrics: Some(PageMetrics {
                processed: (end - start) as u64,
                remaining: (1203 - end) as u64,
            }),
        })
    }
}

#[test]
fn large_performance_page_preserves_the_verified_progress_total() {
    let mut h = Center::new().info.into_inner();
    h.capabilities.push(LARGE_DOWNLOAD_PAGES.into());
    let mut store = memory();
    store.prepare_profile("p", &h.space_id, &h.epoch).unwrap();
    let mut events = vec![];
    tauri::async_runtime::block_on(exchange_performance(
        &SamplePages, &h, PerformanceStream::ModelOutput, &"b".repeat(32),
        &mut |action| apply(&mut store, action),
        &mut |event| { events.push(event); Ok(()) },
    )).unwrap();
    assert!(matches!(events.last(), Some(ExchangeProgress::StreamDownload {
        counts: DownloadProgress { received: 1203, pages: 1, processed: 1203, total: Some(1203) }, ..
    })));
}

#[test]
fn sample_upload_ack_and_page_commits_drive_progress_across_retries() {
    let mut store = memory();
    let stream = PerformanceStream::ModelOutput;
    let sample = output_sample(1203);
    store
        .db
        .execute(
            "INSERT INTO local_model_output_speed VALUES (?1,?2,?3)",
            params![
                serde_json::to_string(&sample).unwrap(),
                sample.timestamp_ms,
                sample.sample_id
            ],
        )
        .unwrap();
    let h = Center::new().info.into_inner();
    let mut sync = |fail_ack: bool, fail_page: bool| {
        let mut events = Vec::new();
        let mut page = 0;
        let result = tauri::async_runtime::block_on(exchange_performance(
            &SamplePages,
            &h,
            stream,
            "device",
            &mut |action| {
                if fail_ack && matches!(action, DbAction::AckPerformance(..)) {
                    return Err("ack failed".into());
                }
                if matches!(action, DbAction::PerformancePage(..)) {
                    page += 1;
                    if fail_page && page == 2 {
                        return Err("page failed".into());
                    }
                }
                apply(&mut store, action)
            },
            &mut |event| {
                events.push(event);
                Ok(())
            },
        ));
        (result, events)
    };
    let (result, events) = sync(true, false);
    assert!(result.is_err());
    assert!(matches!(
        events.last(),
        Some(ExchangeProgress::StreamUpload {
            done: 0,
            total: 1,
            ..
        })
    ));
    let (result, events) = sync(false, true);
    assert!(result.is_err());
    assert!(events.iter().any(|event| matches!(
        event,
        ExchangeProgress::StreamUpload {
            done: 1,
            total: 1,
            ..
        }
    )));
    let saved = |events: &[ExchangeProgress]| {
        events
            .iter()
            .filter_map(|event| match event {
                ExchangeProgress::StreamDownload {
                    stream: SyncStream::ModelOutputSpeed,
                    counts,
                } if counts.pages > 0 => Some((counts.processed, counts.total, counts.pages)),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(saved(&events), [(500, Some(1203), 1)]);
    let (result, events) = sync(false, false);
    result.unwrap();
    assert_eq!(saved(&events), [(500, Some(703), 1), (703, Some(703), 2)]);
    assert_eq!(
        store.performance_cursor(stream, "p").unwrap().as_deref(),
        Some("1203")
    );
}

#[test]
fn invalid_or_missing_progress_hints_preserve_records_and_pages() {
    for first in [
        None,
        Some(PageMetrics {
            processed: 499,
            remaining: 1,
        }),
        Some(PageMetrics {
            processed: 500,
            remaining: u64::MAX,
        }),
    ] {
        let mut counts = DownloadProgress::default();
        counts.saved(500, 0, false, true, first, MAX_RECORDS);
        counts.saved(
            1,
            0,
            false,
            false,
            Some(PageMetrics {
                processed: 1,
                remaining: 0,
            }),
            MAX_RECORDS,
        );
        assert_eq!(
            (counts.received, counts.pages, counts.total),
            (501, 2, None)
        );
    }
    let mut counts = DownloadProgress::default();
    counts.saved(
        500,
        0,
        false,
        true,
        Some(PageMetrics {
            processed: 500,
            remaining: 2,
        }),
        MAX_RECORDS,
    );
    counts.saved(
        1,
        0,
        false,
        false,
        Some(PageMetrics {
            processed: 1,
            remaining: 0,
        }),
        MAX_RECORDS,
    );
    assert_eq!(
        (counts.received, counts.pages, counts.total),
        (501, 2, None)
    );
}
