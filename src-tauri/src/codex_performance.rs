//! Numerical measurements persisted by Codex itself. IDs survive copied and forked logs.
use super::tier::{Attribution, ObservedTiers, Tier, TurnState};
use crate::{codex_store, model_match, pricing::PricingTable, session_scan};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};

#[path = "codex_model_output.rs"]
mod model_output;
pub(super) use model_output::ResponseWindow;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Stream {
    Performance,
    ModelOutput,
}

impl Stream {
    pub const ALL: [Self; 2] = [Self::Performance, Self::ModelOutput];

    pub fn endpoint(self) -> &'static str {
        match self {
            Self::Performance => "performance",
            Self::ModelOutput => "model-output-speed",
        }
    }

    pub fn capability(self) -> &'static str {
        match self {
            Self::Performance => "model-performance-v1",
            Self::ModelOutput => "model-output-speed-v1",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Sample {
    pub sample_id: String,
    pub timestamp_ms: i64,
    pub model: String,
    pub duration_ms: u64,
    /// The endpoint defines the token population: final text or all output of one response.
    /// Only the performance endpoint also accepts None for turn time to first token.
    #[serde(deserialize_with = "Option::deserialize")]
    pub content_tokens: Option<u64>,
    pub tier: Tier,
    pub sampled: bool,
}

impl Sample {
    pub fn valid(&self) -> bool {
        const MAX: u64 = 9_007_199_254_740_991;
        self.sample_id.len() == 64
            && self
                .sample_id
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            && self.timestamp_ms >= 0
            && DateTime::<Utc>::from_timestamp_millis(self.timestamp_ms).is_some()
            && !self.model.trim().is_empty()
            && self.model.len() <= 512
            && !self.model.chars().any(char::is_control)
            && self.duration_ms <= MAX
            && self
                .content_tokens
                .is_none_or(|n| n > 0 && n <= MAX && self.duration_ms > 0)
    }
}

#[derive(Clone)]
pub(crate) struct Observation {
    pub stream: Stream,
    pub sample: Sample,
    pub attribution: Attribution,
}

fn turn_sample_id(turn: &str) -> String {
    codex_store::hash(json!(["turn", turn]).to_string().as_bytes())
}

// Prefer the original start event to a start reconstructed from the completion event.
// A replayed envelope can have a new timestamp; check it against the embedded clock.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum TurnStart {
    Millis(u64),
    FromCompletion(u64),
    Coarse(u64),
}

impl TurnStart {
    fn read(payload: &Value, timestamp: Option<&str>, is_start: bool) -> Option<Self> {
        if let Some(ms) = payload["started_at_ms"].as_u64() {
            return Some(Self::Millis(ms));
        }
        let duration = payload["duration_ms"].as_u64();
        let coarse = payload["started_at"]
            .as_u64()
            .and_then(|s| s.checked_mul(1000))
            .or_else(|| {
                payload["completed_at"]
                    .as_u64()?
                    .checked_mul(1000)?
                    .checked_sub(duration?)
            });
        let logged = timestamp
            .and_then(session_scan::parse_ts)
            .and_then(|t| u64::try_from(t.timestamp_millis()).ok());
        let measured = if is_start {
            logged
        } else {
            logged.and_then(|end| end.checked_sub(duration?))
        };
        if let Some(ms) = measured.filter(|&ms| coarse.is_none_or(|lo| ms >= lo && ms - lo < 1000))
        {
            return Some(if is_start {
                Self::Millis(ms)
            } else {
                Self::FromCompletion(ms)
            });
        }
        coarse.map(Self::Coarse)
    }

    fn without_compaction(self, elapsed: u64, intervals: &[(u64, u64)]) -> u64 {
        let (earliest, latest) = match self {
            Self::Millis(start) | Self::FromCompletion(start) => (start, start),
            // Only the common part of all possible wait windows is certain.
            Self::Coarse(start) => (start, start.saturating_add(999)),
        };
        let first_token = earliest.saturating_add(elapsed);
        let mut covered_until = latest;
        let mut net = elapsed;
        for &(start, end) in intervals {
            let left = start.max(covered_until);
            if left >= first_token {
                break;
            }
            let right = end.min(first_token);
            if left < right {
                net -= right - left;
                covered_until = right;
            }
        }
        net
    }
}

#[derive(Default)]
struct TurnIntervals {
    start: Option<TurnStart>,
    compactions: Vec<(u64, u64)>,
}

#[derive(Default)]
pub(super) struct CompactionTimings {
    by_turn: HashMap<String, TurnIntervals>,
}

impl CompactionTimings {
    pub(super) fn record(&mut self, payload: &Value, timestamp: Option<&str>) {
        let Some(turn) = payload["turn_id"].as_str().filter(|id| !id.is_empty()) else {
            return;
        };
        match payload["type"].as_str() {
            Some(kind @ ("task_started" | "task_complete")) => {
                if let Some(start) = TurnStart::read(payload, timestamp, kind == "task_started") {
                    let timing = self.by_turn.entry(turn.to_owned()).or_default();
                    timing.start = Some(timing.start.map_or(start, |old| old.min(start)));
                }
            }
            Some("item_completed") if payload["item"]["type"] == "ContextCompaction" => {
                if let (Some(start), Some(end)) = (
                    payload["started_at_ms"].as_u64(),
                    payload["completed_at_ms"].as_u64(),
                ) {
                    if start < end {
                        self.by_turn
                            .entry(turn.to_owned())
                            .or_default()
                            .compactions
                            .push((start, end));
                    }
                }
            }
            _ => {}
        }
    }

    pub(super) fn apply(self, observations: &mut [Observation]) {
        // Resolve after reading the file so a late completion or a replay works in either order.
        let mut windows = HashMap::new();
        for (turn, mut timing) in self.by_turn {
            if let Some(start) = timing.start.filter(|_| !timing.compactions.is_empty()) {
                timing.compactions.sort_unstable();
                windows.insert(turn_sample_id(&turn), (start, timing.compactions));
            }
        }
        if windows.is_empty() {
            return;
        }
        for observation in observations {
            let sample = &mut observation.sample;
            if let Some((start, intervals)) = windows.get(&sample.sample_id) {
                sample.duration_ms = start.without_compaction(sample.duration_ms, intervals);
            }
        }
    }
}

/// Keep both ends of a turn if a subsequent model request changes its context.
#[derive(Default)]
pub(super) struct TurnModels {
    pub session: Option<String>,
    by_turn: HashMap<String, (String, String)>,
}

impl TurnModels {
    pub(super) fn record(&mut self, turn: &str, model: &str) {
        self.by_turn
            .entry(turn.to_owned())
            .and_modify(|(_, latest)| model.clone_into(latest))
            .or_insert_with(|| (model.to_owned(), model.to_owned()));
    }

    fn model(&self, turn: &str, final_message: bool) -> &str {
        self.by_turn
            .get(turn)
            .map(|(first, latest)| {
                if final_message {
                    latest.as_str()
                } else {
                    first.as_str()
                }
            })
            .or(self.session.as_deref())
            .unwrap_or("unknown")
    }
}

pub(super) fn observation(
    payload: &Value,
    timestamp: Option<&str>,
    context: &TurnState,
    models: &TurnModels,
) -> Option<Observation> {
    let turn = payload["turn_id"].as_str().filter(|id| !id.is_empty())?;
    let (sample_id, timestamp_ms, duration_ms, content_tokens) = match payload["type"].as_str()? {
        "task_complete" => {
            let elapsed = payload["time_to_first_token_ms"].as_u64()?;
            let completed = payload["completed_at"]
                .as_i64()
                .and_then(|s| s.checked_mul(1000))
                .or_else(|| session_scan::parse_ts(timestamp?).map(|ts| ts.timestamp_millis()))?;
            (turn_sample_id(turn), completed, elapsed, None)
        }
        "item_completed" => {
            let item = &payload["item"];
            if item["type"] != "AgentMessage" || item["phase"] != "final_answer" {
                return None;
            }
            let message = item["id"].as_str().filter(|id| !id.is_empty())?;
            let start = payload["started_at_ms"].as_u64()?;
            let end = payload["completed_at_ms"].as_u64()?;
            (
                codex_store::hash(json!(["message", turn, message]).to_string().as_bytes()),
                i64::try_from(end).ok()?,
                end.checked_sub(start)?,
                Some(payload["content_token_count"].as_u64()?),
            )
        }
        _ => return None,
    };
    let model = models.model(turn, content_tokens.is_some());
    let attribution = context.attribution(
        payload["thread_id"].as_str().or(context.thread.as_deref()),
        Some(turn),
        model,
    );
    let sample = Sample {
        sample_id,
        timestamp_ms,
        model: model.to_owned(),
        duration_ms,
        content_tokens,
        tier: Tier::Unknown,
        sampled: false,
    };
    sample.valid().then_some(Observation {
        stream: Stream::Performance,
        sample,
        attribution,
    })
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SourcedSample {
    pub device_id: String,
    pub sample: Sample,
}

#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelPerformance {
    pub first_token_ms: u128,
    pub first_token_median_ms: Option<f64>,
    pub turns: u64,
    pub content_tokens: u128,
    pub output_ms: u128,
    pub messages: u64,
    pub model_output_tokens: u128,
    pub model_output_ms: u128,
    pub model_responses: u64,
}

fn median_ms(durations: &mut [u64]) -> Option<f64> {
    let count = durations.len();
    if count == 0 {
        return None;
    }
    let (lower, middle, _) = durations.select_nth_unstable(count / 2);
    if count % 2 == 1 {
        return Some(*middle as f64);
    }
    let lower_middle = *lower.iter().max()?;
    Some((lower_middle as f64 + *middle as f64) / 2.0)
}

pub(crate) fn aggregate(
    samples: Vec<SourcedSample>,
    model_outputs: Vec<SourcedSample>,
    devices: &[String],
    range: &session_scan::TimeRange,
    prices: &PricingTable,
) -> BTreeMap<String, ModelPerformance> {
    let selected: HashSet<_> = devices.iter().collect();
    // Merge tier evidence from every copy, then apply the device selection to the logical sample.
    let mut unique = HashMap::new();
    for (stream, SourcedSample { device_id, sample }) in [
        (Stream::Performance, samples),
        (Stream::ModelOutput, model_outputs),
    ]
    .into_iter()
    .flat_map(|(stream, samples)| samples.into_iter().map(move |s| (stream, s)))
    {
        let observation = ObservedTiers::new(sample.tier, sample.sampled);
        let included = selected.is_empty() || selected.contains(&device_id);
        let (canonical, tiers, selected_source) = unique
            .entry((stream, sample.sample_id.clone()))
            .or_insert_with(|| (sample.clone(), ObservedTiers::default(), false));
        // A rescan can shorten a turn's wait as more compaction intervals become available.
        // Resolve its time independently from the copy providing its model and completion date.
        let first_token_ms = (sample.content_tokens.is_none()
            && canonical.content_tokens.is_none())
        .then(|| sample.duration_ms.min(canonical.duration_ms));
        // Prefer a known model; use a stable ordering if replayed metadata conflicts.
        if (sample.model == "unknown", &sample) < (canonical.model == "unknown", &*canonical) {
            *canonical = sample;
        }
        if let Some(ms) = first_token_ms {
            canonical.duration_ms = ms;
        }
        tiers.merge(observation);
        *selected_source |= included;
    }
    let mut groups = BTreeMap::<String, (ModelPerformance, Vec<u64>)>::new();
    for ((stream, _), (sample, tiers, included)) in unique {
        if !included || !range.contains(DateTime::from_timestamp_millis(sample.timestamp_ms)) {
            continue;
        }
        let model = Tier::model(&sample.model, tiers.resolved());
        let (row, latencies) = groups
            .entry(model_match::display_key(prices, &model))
            .or_default();
        if stream == Stream::ModelOutput {
            if let Some(tokens) = sample.content_tokens {
                row.model_output_tokens += u128::from(tokens);
                row.model_output_ms += u128::from(sample.duration_ms);
                row.model_responses += 1;
            }
        } else if let Some(tokens) = sample.content_tokens {
            row.content_tokens += u128::from(tokens);
            row.output_ms += u128::from(sample.duration_ms);
            row.messages += 1;
        } else {
            row.first_token_ms += u128::from(sample.duration_ms);
            latencies.push(sample.duration_ms);
        }
    }
    groups
        .into_iter()
        .map(|(model, (mut row, mut latencies))| {
            row.turns = latencies.len() as u64;
            row.first_token_median_ms = median_ms(&mut latencies);
            (model, row)
        })
        .collect()
}

#[cfg(test)]
#[path = "tests/codex_performance.rs"]
pub(crate) mod tests;
