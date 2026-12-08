//! Request timings from the OpenCode gateway, in milliseconds.
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

const MAX_SAFE_INTEGER: u64 = 9_007_199_254_740_991;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct RequestTiming {
    first_token_ms: Option<u64>,
    output_ms: Option<u64>,
    estimated: bool,
}

impl RequestTiming {
    pub(super) fn from_request(row: &Value, started: u64, output: u64) -> Option<Self> {
        let stream = &row["stream"];
        if row["outcome"] != "succeeded"
            || !(stream.as_bool() == Some(true) || stream.as_u64() == Some(1))
        {
            return None;
        }
        let millis = |key: &str| row[key].as_u64().filter(|n| *n <= MAX_SAFE_INTEGER);
        let finished = millis("finishedAt").filter(|end| *end >= started);
        let first = millis("firstTokenAt");
        let first_offset = first
            .filter(|&t| finished.is_none_or(|end| t <= end))
            .and_then(|t| t.checked_sub(started));
        let first_token_ms = millis("timeToFirstTokenMs").or(first_offset);
        let (span, estimated) = match (first, millis("lastTokenAt")) {
            (Some(first), Some(last)) => {
                // This span already starts at the first token. Subtracting TTFT again loses output time.
                let valid = first >= started && finished.is_none_or(|end| last <= end);
                (last.checked_sub(first).filter(|_| valid), false)
            }
            _ => {
                let total = finished
                    .map(|end| end - started)
                    .or_else(|| millis("durationMs"));
                (
                    total
                        .zip(first_token_ms)
                        .and_then(|(ms, wait)| ms.checked_sub(wait)),
                    true,
                )
            }
        };
        let output_ms = span.filter(|&ms| ms > 0 && output > 0);
        (first_token_ms.is_some() || output_ms.is_some()).then_some(Self {
            first_token_ms,
            output_ms,
            estimated: estimated && output_ms.is_some(),
        })
    }

    pub(super) fn restore_into(self, local: &mut Option<Self>) -> bool {
        let Some(current) = local else {
            *local = Some(self);
            return true;
        };
        let add_first = current.first_token_ms.is_none() && self.first_token_ms.is_some();
        let add_output = current.output_ms.is_none() && self.output_ms.is_some();
        if add_first {
            current.first_token_ms = self.first_token_ms;
        }
        if add_output {
            current.output_ms = self.output_ms;
            current.estimated = self.estimated;
        }
        add_first || add_output
    }

    pub(super) fn valid(&self) -> bool {
        self.first_token_ms.is_none_or(|ms| ms <= MAX_SAFE_INTEGER)
            && self
                .output_ms
                .is_none_or(|ms| (1..=MAX_SAFE_INTEGER).contains(&ms))
            && (self.first_token_ms.is_some() || self.output_ms.is_some())
            && (!self.estimated || self.first_token_ms.is_some() && self.output_ms.is_some())
    }
}

#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ModelPerformance {
    // Exact frequencies let selected workspaces pool their samples before taking the median.
    first_token_counts: BTreeMap<u64, u64>,
    model_output_tokens: u128,
    model_output_ms: u128,
    model_responses: u64,
    estimated_responses: u64,
}

impl ModelPerformance {
    pub(super) fn add(&mut self, timing: &RequestTiming, output: u64) {
        if let Some(ms) = timing.first_token_ms {
            *self.first_token_counts.entry(ms).or_default() += 1;
        }
        if let Some(ms) = timing.output_ms.filter(|_| output > 0) {
            self.model_output_tokens += u128::from(output);
            self.model_output_ms += u128::from(ms);
            self.model_responses += 1;
            self.estimated_responses += u64::from(timing.estimated);
        }
    }
}
