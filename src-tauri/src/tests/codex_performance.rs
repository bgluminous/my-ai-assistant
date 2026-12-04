use super::*;
use crate::{codex, codex_store::Store, pricing, session_scan::TimeRange};
use rusqlite::Connection;
use std::path::{Path, PathBuf};

pub(crate) fn fixture_log(thread: &str, parent: Option<&str>) -> String {
    let mut events = vec![
        json!({"type":"session_meta","payload":{"id":thread,"forked_from_id":parent}}),
        json!({"type":"event_msg","payload":{"type":"thread_settings_applied","thread_id":thread,
            "thread_settings":{"model":"gpt-6.2-astra","service_tier":"standard"}}}),
    ];
    for (turn, ttft, tokens, ms, end) in [
        ("first", 1000, 80, 1000, 86_399_000),
        ("second", 3000, 120, 3000, 86_401_000),
    ] {
        events.push(
            json!({"type":"turn_context","payload":{"turn_id":turn,"model":"gpt-6.2-astra"}}),
        );
        // Keep the same net latency in the two-device fixture while exercising real compaction.
        let compact_ms = if turn == "second" { 800 } else { 0 };
        let start = end - 80_000;
        if compact_ms > 0 {
            let timestamp = DateTime::<Utc>::from_timestamp_millis(start)
                .unwrap()
                .to_rfc3339();
            events.push(json!({"type":"event_msg","timestamp":timestamp,
                "payload":{"type":"task_started","turn_id":turn,"started_at":start/1000}}));
            events.push(json!({"type":"event_msg","payload":{"type":"item_completed","turn_id":turn,
                "item":{"type":"ContextCompaction"},"started_at_ms":start+500,"completed_at_ms":start+500+compact_ms}}));
        }
        for (phase, count, length) in [
            ("commentary", 9999, 40_000),
            ("final_answer", tokens, ms),
            ("final_answer", 60, 0),
        ] {
            events.push(json!({"type":"event_msg","payload":{"type":"item_completed","turn_id":turn,"thread_id":thread,
                "item":{"id":format!("{turn}-{length}"),"type":"AgentMessage","phase":phase,"content":"private-answer"},
                "started_at_ms":end-length,"completed_at_ms":end,"content_token_count":count}}));
        }
        events.push(json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":turn,
            "completed_at":end/1000,"duration_ms":80_000,"time_to_first_token_ms":ttft+compact_ms,"last_agent_message":"private-answer"}}));
    }
    events
        .into_iter()
        .map(|v| v.to_string())
        .collect::<Vec<_>>()
        .join("\n")
}
// One response emits reasoning and tool arguments, then another emits the final answer.
pub(crate) fn output_fixture(thread: &str, parent: Option<&str>, tool_ms: i64) -> String {
    let turn = "generation-turn";
    let origin = parent.unwrap_or(thread);
    let base = 86_395_000;
    let tool_end = base + 2000 + tool_ms;
    let final_end = tool_end + 1000;
    let logged = |ts| {
        DateTime::<Utc>::from_timestamp_millis(ts)
            .unwrap()
            .to_rfc3339()
    };
    let events = [
        json!({"type":"session_meta","payload":{"id":thread,"forked_from_id":parent}}),
        json!({"type":"turn_context","payload":{"turn_id":turn,"model":"speed-fixture"}}),
        json!({"type":"event_msg","payload":{"type":"item_completed","turn_id":turn,
            "item":{"id":"r","type":"Reasoning"},"started_at_ms":base,"completed_at_ms":base+1200}}),
        json!({"type":"response_item","timestamp":logged(base+1200),"payload":{"type":"reasoning","id":"r"}}),
        json!({"type":"response_item","timestamp":logged(base+2000),"payload":{
            "type":"function_call","id":"tool","call_id":"call","arguments":"private parameters"}}),
        json!({"type":"event_msg","payload":{"type":"item_completed","turn_id":turn,
            "item":{"id":"call","type":"CommandExecution"},"started_at_ms":base+2000,"completed_at_ms":tool_end}}),
        json!({"type":"response_item","timestamp":logged(tool_end),"payload":{"type":"function_call_output","call_id":"call"}}),
        json!({"type":"token_usage_record","timestamp":logged(tool_end),"payload":{"thread_id":origin,"turn_id":turn,
            "response_id":"response-one","usage":{"output_tokens":160,"reasoning_output_tokens":100}}}),
        json!({"type":"event_msg","payload":{"type":"item_completed","turn_id":turn,
            "item":{"id":"m","type":"AgentMessage","phase":"final_answer"},"started_at_ms":tool_end,
            "completed_at_ms":final_end,"content_token_count":45}}),
        json!({"type":"response_item","timestamp":logged(final_end),"payload":{"type":"message","role":"assistant","id":"m"}}),
        json!({"type":"token_usage_record","payload":{"thread_id":origin,"turn_id":turn,
            "response_id":"response-two","usage":{"output_tokens":60},"turn_token_usage":{"output_tokens":220}}}),
    ];
    events
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n")
}

struct Temp(PathBuf);
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn stats(
    store: &Store,
    devices: &[String],
    from: Option<i64>,
    until: Option<i64>,
) -> BTreeMap<String, ModelPerformance> {
    let range = TimeRange::new(None, from, until);
    let data = store
        .performance_samples(Stream::Performance, "profile", &range)
        .unwrap();
    let outputs = store
        .performance_samples(Stream::ModelOutput, "profile", &range)
        .unwrap();
    aggregate(data, outputs, devices, &range, &pricing::defaults())
}
fn scan(store: &mut Store, root: &Path) {
    store
        .ingest(codex::collect_sessions(Some(root.to_string_lossy().into_owned())).0)
        .unwrap();
}

#[test]
fn model_output_excludes_tool_waits_and_uses_response_counts_and_dates() {
    let root = Temp(std::env::temp_dir().join(format!(
        "maa-model-rate-{}",
        codex_store::random_id().unwrap()
    )));
    for wait in [5000, 35000] {
        let source = root.0.join(wait.to_string());
        let dir = source.join("sessions");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("source.jsonl"),
            output_fixture("source", None, wait),
        )
        .unwrap();
        std::fs::write(
            dir.join("fork.jsonl"),
            output_fixture("fork", Some("source"), wait),
        )
        .unwrap();
        let mut store = Store::init(Connection::open_in_memory().unwrap()).unwrap();
        scan(&mut store, &source);
        scan(&mut store, &source);
        let all = stats(&store, &[], None, None);
        let row = &all["speed-fixture"];
        assert_eq!(
            (
                row.model_responses,
                row.model_output_tokens,
                row.model_output_ms
            ),
            (2, 220, 3000)
        );
        assert_eq!(
            (row.messages, row.content_tokens, row.output_ms),
            (1, 45, 1000)
        );
        let day = &stats(&store, &[], None, Some(86_400_000))["speed-fixture"];
        assert_eq!(
            (
                day.model_responses,
                day.model_output_tokens,
                day.model_output_ms,
                day.messages
            ),
            (1, 160, 2000, 0)
        );
        let sent = store
            .pending_performance(Stream::ModelOutput, "profile")
            .unwrap();
        assert_eq!(sent.len(), 2);
        assert!(!serde_json::to_string(&sent).unwrap().contains("private"));
    }
}

#[test]
fn native_item_clocks_can_arrive_after_the_mirror_and_late_tool_logging_is_skipped() {
    let root = Temp(std::env::temp_dir().join(format!(
        "maa-item-clocks-{}",
        codex_store::random_id().unwrap()
    )));
    std::fs::create_dir_all(&root.0).unwrap();
    let path = root.0.join("events.jsonl");
    let tokens = |events: &[Value]| {
        std::fs::write(
            &path,
            events
                .iter()
                .map(Value::to_string)
                .collect::<Vec<_>>()
                .join("\n"),
        )
        .unwrap();
        codex::parse_file(&path)
            .performance
            .into_iter()
            .filter(|o| o.stream == Stream::ModelOutput)
            .map(|o| (o.sample.content_tokens.unwrap(), o.sample.duration_ms))
            .collect::<Vec<_>>()
    };
    let mut events: Vec<Value> = output_fixture("source", None, 5000)
        .lines()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect();
    events.swap(2, 3);
    events.swap(8, 9);
    assert_eq!(tokens(&events), vec![(160, 2000), (60, 1000)]);
    // The argument envelope is written during execution. Its true end cannot be recovered,
    // even when the identifying tool clock arrives after the usage counter.
    events[4]["timestamp"] = json!("1970-01-02T00:00:01Z");
    let execution = events.remove(5);
    events.insert(7, execution);
    assert_eq!(tokens(&events), vec![(60, 1000)]);
}

#[test]
fn incomplete_or_ambiguous_model_responses_do_not_create_an_estimate() {
    let root = Temp(std::env::temp_dir().join(format!(
        "maa-missing-rate-{}",
        codex_store::random_id().unwrap()
    )));
    let dir = root.0.join("sessions");
    std::fs::create_dir_all(&dir).unwrap();
    let fixture = output_fixture("source", None, 5000);
    let mut events: Vec<Value> = fixture
        .lines()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect();
    events[2]["payload"]
        .as_object_mut()
        .unwrap()
        .remove("started_at_ms");
    events[8]["payload"]["response_id"] = json!("different-response");
    std::fs::write(
        dir.join("partial.jsonl"),
        events
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n"),
    )
    .unwrap();
    let mut store = Store::init(Connection::open_in_memory().unwrap()).unwrap();
    scan(&mut store, &root.0);
    let row = &stats(&store, &[], None, None)["speed-fixture"];
    assert_eq!((row.model_responses, row.messages), (0, 1));
}

#[test]
fn model_and_visible_output_follow_the_tier_of_each_response() {
    let root = Temp(std::env::temp_dir().join(format!(
        "maa-output-tier-{}",
        codex_store::random_id().unwrap()
    )));
    let dir = root.0.join("sessions");
    std::fs::create_dir_all(&dir).unwrap();
    let mut events: Vec<_> = output_fixture("source", None, 5000)
        .lines()
        .map(str::to_owned)
        .collect();
    events.insert(
        8,
        json!({"type":"event_msg","payload":{"type":"thread_settings_applied","thread_id":"source",
        "thread_settings":{"model":"speed-fixture","service_tier":"fast"}}})
        .to_string(),
    );
    std::fs::write(dir.join("rerouted.jsonl"), events.join("\n")).unwrap();
    let mut store = Store::init(Connection::open_in_memory().unwrap()).unwrap();
    scan(&mut store, &root.0);
    let groups = stats(&store, &[], None, None);
    let base = &groups["speed-fixture"];
    let fast = &groups["speed-fixture-fast"];
    assert_eq!((base.model_output_tokens, base.content_tokens), (160, 0));
    assert_eq!((fast.model_output_tokens, fast.content_tokens), (60, 45));
}

#[test]
fn median_uses_individual_selected_turns_including_measured_zero() {
    let model = "gpt-6.2-astra";
    let sample = |device: &str, id: &str, ms, tier, tokens| SourcedSample {
        device_id: device.into(),
        sample: Sample {
            sample_id: turn_sample_id(id),
            timestamp_ms: 1000,
            model: model.into(),
            duration_ms: ms,
            content_tokens: tokens,
            tier,
            sampled: true,
        },
    };
    let samples = vec![
        sample("a", "slow", 9000, Tier::Standard, None),
        sample("a", "fast", 1000, Tier::Standard, None),
        sample("a", "middle", 2001, Tier::Standard, None),
        sample("b", "zero", 0, Tier::Standard, None),
        sample("b", "slow", 9000, Tier::Standard, None),
        sample("b", "answer", 500, Tier::Fast, Some(10)),
    ];
    let range = TimeRange::new(None, None, None);
    let prices = pricing::defaults();
    let one = aggregate(samples.clone(), vec![], &["a".into()], &range, &prices);
    assert_eq!(one[model].first_token_median_ms, Some(2001.0));
    let all = aggregate(samples, vec![], &[], &range, &prices);
    let row = &all[model];
    assert_eq!((row.turns, row.first_token_ms), (4, 12001));
    assert_eq!(row.first_token_median_ms, Some(1500.5));
    let output_only = &all["gpt-6.2-astra-fast"];
    assert_eq!((output_only.turns, output_only.messages), (0, 1));
    assert_eq!(output_only.first_token_median_ms, None);
}

#[test]
fn weighted_output_and_turn_latency_follow_dates_sources_and_late_evidence() {
    let root = Temp(std::env::temp_dir().join(format!(
        "maa-performance-{}",
        codex_store::random_id().unwrap()
    )));
    let dir = root.0.join("sessions");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("original.jsonl"), fixture_log("original", None)).unwrap();
    std::fs::write(
        dir.join("fork.jsonl"),
        fixture_log("fork", Some("original")),
    )
    .unwrap();
    let mut writer = Store::init(Connection::open_in_memory().unwrap()).unwrap();
    scan(&mut writer, &root.0);
    scan(&mut writer, &root.0);
    let all = stats(&writer, &[], None, None);
    let base = "gpt-6.2-astra";
    let totals = &all[base];
    assert_eq!(
        (
            totals.first_token_ms,
            totals.turns,
            totals.content_tokens,
            totals.output_ms,
            totals.messages
        ),
        (4000, 2, 200, 4000, 2)
    );
    assert_eq!(totals.first_token_median_ms, Some(2000.0));
    let first_day = &stats(&writer, &[], None, Some(86_400_000))[base];
    assert_eq!(
        (first_day.content_tokens, first_day.first_token_median_ms),
        (80, Some(1000.0))
    );
    let second_day = &stats(&writer, &[], Some(86_400_000), None)[base];
    assert_eq!(
        (second_day.content_tokens, second_day.first_token_median_ms),
        (120, Some(3000.0))
    );
    let facts = writer
        .pending_performance(Stream::Performance, "profile")
        .unwrap();
    assert_eq!(facts.len(), 4);
    assert!(!serde_json::to_string(&facts)
        .unwrap()
        .contains("private-answer"));
    writer
        .acknowledge_performance(Stream::Performance, "profile", &facts)
        .unwrap();
    let peer = "b".repeat(32);
    let own = writer.device_id().unwrap();
    let sourced = |facts: Vec<Sample>| {
        facts
            .into_iter()
            .map(|sample| SourcedSample {
                device_id: peer.clone(),
                sample,
            })
            .collect::<Vec<_>>()
    };
    let copies = sourced(facts.clone());
    writer
        .apply_performance(Stream::Performance, "profile", &copies, "1")
        .unwrap();
    assert!(writer
        .pending_performance(Stream::Performance, "profile")
        .unwrap()
        .is_empty());
    for devices in [
        vec![own.clone()],
        vec![peer.clone()],
        vec![own, peer.clone()],
    ] {
        assert_eq!(stats(&writer, &devices, None, None)[base].turns, 2);
    }
    let db = Connection::open(root.0.join("logs_2.sqlite")).unwrap();
    db.execute_batch("CREATE TABLE logs(thread_id TEXT,target TEXT,feedback_log_body TEXT);
        INSERT INTO logs VALUES ('original','feedback_tags','turn_id=first tags_json={\"service_tier\":\"fast\"}')").unwrap();
    scan(&mut writer, &root.0);
    let tiers = stats(&writer, &[peer], None, None);
    assert_eq!(
        (
            tiers[base].content_tokens,
            tiers[base].first_token_median_ms
        ),
        (120, Some(3000.0))
    );
    let fast = &tiers["gpt-6.2-astra-fast"];
    assert_eq!(
        (fast.content_tokens, fast.first_token_median_ms),
        (80, Some(1000.0))
    );
    assert_eq!(
        writer
            .pending_performance(Stream::Performance, "profile")
            .unwrap()
            .len(),
        2
    );
    let mut replay = copies
        .iter()
        .find(|r| r.sample.content_tokens.is_none() && r.sample.duration_ms == 1000)
        .unwrap()
        .clone();
    replay.sample.timestamp_ms += 86_400_000;
    writer
        .apply_performance(Stream::Performance, "profile", &[replay], "replay")
        .unwrap();
    assert!(stats(&writer, &[], Some(172_000_000), None).is_empty());
    let mut invalid = copies.clone();
    invalid[1].sample.sample_id = "bad".into();
    assert!(writer
        .apply_performance(Stream::Performance, "new", &invalid, "bad")
        .is_err());
    assert!(writer
        .performance_cursor(Stream::Performance, "new")
        .unwrap()
        .is_none());
    assert!(writer
        .performance_samples(
            Stream::Performance,
            "new",
            &TimeRange::new(None, None, None)
        )
        .unwrap()
        .iter()
        .all(|s| s.device_id == writer.device_id().unwrap()));
}

#[test]
fn model_assignment_uses_the_turn_start_for_latency_and_latest_context_for_text() {
    let mut models = TurnModels {
        session: Some("legacy-model".into()),
        ..Default::default()
    };
    models.record("turn", "initial");
    models.record("turn", "rerouted");
    assert_eq!(models.model("turn", false), "initial");
    assert_eq!(models.model("turn", true), "rerouted");
    assert_eq!(models.model("legacy-turn", true), "legacy-model");
}

#[test]
fn absent_counts_and_partial_events_do_not_create_measurements() {
    let c = TurnState::default();
    let models = TurnModels::default();
    let read = |b: &Value| observation(b, Some("2026-12-04T00:00:00Z"), &c, &models);
    let mut payload = json!({"type":"task_complete","turn_id":"t","duration_ms":100});
    assert!(read(&payload).is_none());
    payload["time_to_first_token_ms"] = json!(0);
    let first = read(&payload).unwrap().sample;
    assert_eq!(first.duration_ms, 0);
    let mut wire = serde_json::to_value(first).unwrap();
    wire.as_object_mut().unwrap().remove("contentTokens");
    assert!(serde_json::from_value::<Sample>(wire).is_err());
    let mut msg = json!({"type":"item_completed","turn_id":"t","item":{"id":"i","type":"AgentMessage","phase":"final_answer"},
        "started_at_ms":100,"completed_at_ms":150});
    assert!(read(&msg).is_none());
    msg["content_token_count"] = json!(2);
    assert_eq!(read(&msg).unwrap().sample.duration_ms, 50);
    msg["completed_at_ms"] = json!(99);
    assert!(read(&msg).is_none());
}

#[test]
fn late_compactions_backfill_once_across_scans_devices_and_replays() {
    let root = Temp(std::env::temp_dir().join(format!(
        "maa-compaction-{}",
        codex_store::random_id().unwrap()
    )));
    let dir = root.0.join("sessions");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("turn.jsonl");
    let mut events = vec![
        json!({"type":"session_meta","payload":{"id":"thread"}}),
        json!({"type":"turn_context","payload":{"turn_id":"t","model":"gpt-6.2-astra"}}),
        json!({"type":"event_msg","timestamp":"1970-01-01T00:01:40.125Z","payload":{
            "type":"task_started","turn_id":"t","started_at":100}}),
        json!({"type":"event_msg","payload":{"type":"item_completed","turn_id":"t",
            "item":{"type":"AgentMessage","phase":"final_answer","id":"message"},
            "started_at_ms":106000,"completed_at_ms":108000,"content_token_count":80}}),
        json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":"t","completed_at":110,
            "started_at":100,"time_to_first_token_ms":5000}}),
    ];
    let write = |entries: &[Value]| {
        std::fs::write(
            &path,
            entries
                .iter()
                .map(Value::to_string)
                .collect::<Vec<_>>()
                .join("\n"),
        )
        .unwrap()
    };
    write(&events);
    let mut local = Store::init(Connection::open_in_memory().unwrap()).unwrap();
    scan(&mut local, &root.0);
    let old = local
        .pending_performance(Stream::Performance, "profile")
        .unwrap();
    assert_eq!(old.len(), 2);
    let original = old.iter().find(|s| s.content_tokens.is_none()).unwrap();
    assert_eq!(original.duration_ms, 5000);
    local
        .acknowledge_performance(Stream::Performance, "profile", &old)
        .unwrap();

    let compact = |turn: &str, start: u64, end: u64| {
        json!({"type":"event_msg","payload":{
        "type":"item_completed","turn_id":turn,"item":{"type":"ContextCompaction"},
        "started_at_ms":start,"completed_at_ms":end}})
    };
    events.extend([
        compact("t", 104875, 109000),
        compact("t", 100375, 101125),
        compact("t", 99000, 100625),
        compact("t", 102125, 102625),
        compact("t", 102125, 102625),
        compact("t", 106000, 107000),
        compact("t", 103500, 103000),
        compact("other", 100000, 110000),
    ]);
    write(&events);
    scan(&mut local, &root.0);
    scan(&mut local, &root.0);
    let update = local
        .pending_performance(Stream::Performance, "profile")
        .unwrap();
    assert_eq!(update.len(), 1);
    assert_eq!(update[0].sample_id, original.sample_id);
    // Inside [100125,105125): 1000 + 500 + 250 ms. Output duration stays 2000 ms.
    assert_eq!(update[0].duration_ms, 3250);
    let row = &stats(&local, &[], None, None)["gpt-6.2-astra"];
    assert_eq!(
        (
            row.turns,
            row.first_token_ms,
            row.messages,
            row.content_tokens,
            row.output_ms
        ),
        (1, 3250, 1, 80, 2000)
    );

    let old_device = "a".repeat(32);
    let new_device = "b".repeat(32);
    let mut raw = original.clone();
    raw.timestamp_ms -= 1000; // A replay can supply the canonical date, independently of the correction.
    let raw = SourcedSample {
        device_id: old_device.clone(),
        sample: raw,
    };
    let net = SourcedSample {
        device_id: new_device.clone(),
        sample: update[0].clone(),
    };
    for versions in [[raw.clone(), net.clone()], [net, raw]] {
        let mut viewer = Store::init(Connection::open_in_memory().unwrap()).unwrap();
        viewer
            .apply_performance(Stream::Performance, "profile", &versions, "page")
            .unwrap();
        viewer
            .apply_performance(Stream::Performance, "profile", &versions, "page")
            .unwrap();
        for devices in [vec![], vec![old_device.clone()], vec![new_device.clone()]] {
            let groups = stats(&viewer, &devices, None, Some(110000));
            let row = &groups["gpt-6.2-astra"];
            assert_eq!(
                (row.turns, row.first_token_ms, row.first_token_median_ms),
                (1, 3250, Some(3250.0))
            );
        }
    }
}

#[test]
fn compaction_windows_handle_partial_timing_and_late_envelopes() {
    let complete =
        json!({"type":"task_complete","started_at":100,"completed_at":110,"duration_ms":10000});
    // With no start event, the completion and duration place the start at 100250 ms.
    let start = TurnStart::read(&complete, Some("1970-01-01T00:01:50.250Z"), false).unwrap();
    assert_eq!(start.without_compaction(500, &[(0, 200000)]), 0);
    assert_eq!(start.without_compaction(500, &[(100500, 101000)]), 250);
    assert_eq!(start.without_compaction(500, &[(100750, 101000)]), 500);
    // A copied envelope years later must not move the original wait window.
    let coarse = TurnStart::read(&complete, Some("2026-12-04T00:00:00Z"), false).unwrap();
    assert_eq!(
        coarse.without_compaction(5000, &[(101000, 102000), (105000, 106000)]),
        4000
    );
    assert!(TurnStart::read(&json!({"type":"task_complete"}), None, false).is_none());
    assert_eq!(start.without_compaction(0, &[(100000, 102000)]), 0);
}
