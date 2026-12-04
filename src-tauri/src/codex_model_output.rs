//! Associate one response's usage counter with its model-emitted items in rollout order.
use super::{codex_store, session_scan, Observation, Sample, Stream, Tier, TurnModels, TurnState};
use serde_json::{json, Value};
use std::collections::HashMap;

#[derive(Default)]
struct ItemTiming {
    start: Option<i64>,
    end: Option<i64>,
    logged_end: Option<i64>,
    call_id: Option<String>,
}

struct MeasuredResponse {
    observation: Observation,
    turn: String,
    inherited_end: bool,
    logged_calls: Vec<(String, i64)>,
}

#[derive(Default)]
struct Window {
    turn: Option<String>,
    response: Option<String>,
    positions: HashMap<String, usize>,
    items: Vec<ItemTiming>,
    external_result: bool,
    incomplete: bool,
}

fn bind(stored: &mut Option<String>, observed: Option<&str>) -> bool {
    let Some(id) = observed.filter(|s| !s.is_empty()) else {
        return true;
    };
    if let Some(previous) = stored {
        previous == id
    } else {
        *stored = Some(id.to_owned());
        true
    }
}

impl Window {
    fn item(&mut self, payload: &Value, item: &Value, turn: Option<&str>, envelope: Option<i64>) {
        if !bind(&mut self.turn, turn) || !bind(&mut self.response, payload["response_id"].as_str())
        {
            self.incomplete = true;
        }
        let Some(id) = item["id"]
            .as_str()
            .or_else(|| item["call_id"].as_str())
            .filter(|s| !s.is_empty())
        else {
            self.incomplete = true;
            return;
        };
        // A rollout can carry both a timed event and a response_item for the same item,
        // in either order. Native bounds take precedence over a log envelope.
        let idx = *self.positions.entry(id.to_owned()).or_insert_with(|| {
            self.incomplete |= self.external_result;
            self.items.push(ItemTiming::default());
            self.items.len() - 1
        });
        let timing = &mut self.items[idx];
        if matches!(
            item["type"].as_str(),
            Some("function_call" | "custom_tool_call")
        ) {
            timing.call_id = Some(item["call_id"].as_str().unwrap_or(id).to_owned());
        }
        if let Some(start) = payload["started_at_ms"].as_i64() {
            timing.start = Some(timing.start.map_or(start, |old| old.min(start)));
        }
        if let Some(end) = payload["completed_at_ms"].as_i64() {
            timing.end = Some(timing.end.map_or(end, |old| old.max(end)));
        }
        if let Some(end) = envelope {
            timing.logged_end = Some(timing.logged_end.map_or(end, |old| old.min(end)));
        }
    }

    fn finish(
        self,
        usage: &Value,
        context: &TurnState,
        models: &TurnModels,
        source: Option<&str>,
    ) -> Option<MeasuredResponse> {
        let turn = usage["turn_id"].as_str().filter(|s| !s.is_empty())?;
        let response = usage["response_id"].as_str().filter(|s| !s.is_empty())?;
        if self.incomplete
            || self.turn.as_deref()? != turn
            || self.response.as_deref().is_some_and(|id| id != response)
        {
            return None;
        }
        // Without a known start for the first item, the full response token count has
        // no matching duration (notably for some tool-only responses).
        let mut start = self.items.first()?.start?;
        let mut last = None;
        let mut logged_calls = Vec::new();
        for timing in self.items {
            let end = timing.end.or(timing.logged_end)?;
            if let (None, Some(call)) = (timing.end, timing.call_id) {
                logged_calls.push((call, end));
            }
            if let Some(s) = timing.start {
                if s < 0 || s > end {
                    return None;
                }
                start = start.min(s);
            }
            // Prefer a native end when both clocks record the same millisecond.
            let candidate = (end, timing.end.is_some());
            last = Some(last.map_or(candidate, |old: (i64, bool)| old.max(candidate)));
        }
        let (end, native_end) = last?;
        let duration = end.checked_sub(start)?;
        let model = usage["model"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| models.model(turn, true));
        let sample = Sample {
            sample_id: codex_store::hash(
                json!(["model-output", turn, response])
                    .to_string()
                    .as_bytes(),
            ),
            timestamp_ms: end,
            duration_ms: u64::try_from(duration).ok()?,
            model: model.to_owned(),
            content_tokens: Some(usage.pointer("/usage/output_tokens")?.as_u64()?),
            tier: Tier::Unknown,
            sampled: false,
        };
        sample.valid().then(|| MeasuredResponse {
            observation: Observation {
                stream: Stream::ModelOutput,
                sample,
                attribution: context.attribution(
                    usage["thread_id"].as_str().or(context.thread.as_deref()),
                    Some(turn),
                    model,
                ),
            },
            turn: turn.to_owned(),
            inherited_end: !native_end && usage["thread_id"].as_str() != source,
            logged_calls,
        })
    }
}

#[derive(Default)]
pub(crate) struct ResponseWindow {
    current: Window,
    // Forks can rewrite envelope timestamps. An inherited envelope end needs an original
    // clock from the same turn at or after that end, even if that clock arrives later.
    turn_ends: HashMap<String, i64>,
    tool_starts: HashMap<String, HashMap<String, i64>>,
    responses: Vec<MeasuredResponse>,
}

impl ResponseWindow {
    pub(crate) fn record(
        &mut self,
        kind: &str,
        entry: &Value,
        context: &TurnState,
        models: &TurnModels,
        source: Option<&str>,
    ) {
        let body = &entry["payload"];
        let turn = body["turn_id"]
            .as_str()
            .or_else(|| {
                body.pointer("/internal_chat_message_metadata_passthrough/turn_id")?
                    .as_str()
            })
            .or(context.turn.as_deref());
        match kind {
            "session_meta" | "turn_context" | "compacted" => self.current = Window::default(),
            "event_msg" => {
                let event = body["type"].as_str();
                let item = &body["item"];
                if let (Some(turn), Some(end)) = (
                    turn,
                    body["completed_at_ms"].as_i64().or_else(|| {
                        body["completed_at"]
                            .as_i64()?
                            .checked_mul(1000)?
                            .checked_add(999)
                    }),
                ) {
                    let upper = self.turn_ends.entry(turn.to_owned()).or_default();
                    *upper = (*upper).max(end);
                }
                match event {
                    Some("item_started" | "item_completed") => match item["type"].as_str() {
                        Some("Reasoning" | "AgentMessage") => {
                            self.current.item(body, item, turn, None)
                        }
                        Some("ContextCompaction") => self.current = Window::default(),
                        Some(
                            "CommandExecution" | "McpToolCall" | "FileChange" | "DynamicToolCall",
                        ) => {
                            if let (Some(turn), Some(id), Some(start)) =
                                (turn, item["id"].as_str(), body["started_at_ms"].as_i64())
                            {
                                self.tool_starts
                                    .entry(turn.to_owned())
                                    .or_default()
                                    .entry(id.to_owned())
                                    .and_modify(|old| *old = (*old).min(start))
                                    .or_insert(start);
                            }
                            if event == Some("item_completed") {
                                self.current.external_result = !self.current.items.is_empty();
                            }
                        }
                        _ => {}
                    },
                    // A counter without a response ID can be replayed mid-stream. Never
                    // pair just the remaining items with the full response's token count.
                    Some("token_count") if !self.current.items.is_empty() => {
                        self.current.incomplete = true
                    }
                    Some("task_started" | "task_complete" | "turn_aborted" | "token_count") => {
                        self.current = Window::default()
                    }
                    _ => {}
                }
            }
            "response_item" => match body["type"].as_str() {
                Some("message") if body["role"] != "assistant" => {
                    self.current.external_result = !self.current.items.is_empty();
                }
                Some("reasoning" | "message" | "function_call" | "custom_tool_call") => {
                    let logged = entry["timestamp"]
                        .as_str()
                        .and_then(session_scan::parse_ts)
                        .map(|t| t.timestamp_millis());
                    self.current.item(body, body, turn, logged);
                }
                Some("compaction") => self.current = Window::default(),
                Some(name) if name.ends_with("_output") => {
                    self.current.external_result = !self.current.items.is_empty()
                }
                // An unknown model output could contain the actual first or last token.
                Some(name) if name.ends_with("_call") => self.current.incomplete = true,
                _ => {}
            },
            "token_usage_record" => {
                let frame = std::mem::take(&mut self.current);
                if let Some(response) = frame.finish(body, context, models, source) {
                    self.responses.push(response);
                }
            }
            _ => {}
        }
    }

    pub(crate) fn finish(self, samples: &mut Vec<Observation>) {
        samples.extend(self.responses.into_iter().filter_map(|response| {
            let end = response.observation.sample.timestamp_ms;
            if response.inherited_end
                && self
                    .turn_ends
                    .get(&response.turn)
                    .is_none_or(|&upper| end > upper)
            {
                return None;
            }
            // A call recorded after its own tool had already started has no reliable
            // argument-completion timestamp. The execution clock is only a validity check.
            let starts = self.tool_starts.get(&response.turn);
            let late = response.logged_calls.iter().any(|(id, end)| {
                starts
                    .and_then(|calls| calls.get(id))
                    .is_some_and(|start| end > start)
            });
            (!late).then_some(response.observation)
        }));
    }
}
