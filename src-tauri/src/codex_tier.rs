//! Normalize Codex thread defaults and request samples for archiving and sync.
use super::ParsedFile;
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Tier {
    Standard,
    Fast,
    Ultrafast,
    Unknown,
}

impl Tier {
    pub fn parse(value: &str) -> Self {
        match value {
            "default" | "standard" => Self::Standard,
            "priority" | "fast" => Self::Fast,
            "ultrafast" => Self::Ultrafast,
            _ => Self::Unknown,
        }
    }

    fn from_log(value: &str) -> Option<Self> {
        let tier = Self::parse(value);
        (tier != Self::Unknown).then_some(tier)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Standard => "standard",
            Self::Fast => "fast",
            Self::Ultrafast => "ultrafast",
            Self::Unknown => "unknown",
        }
    }

    pub fn model(raw: &str, evidence: Option<Self>) -> String {
        let reported = crate::model_match::reported_codex_speed(raw);
        let base = reported.as_ref().map_or(raw, |(name, _)| name.as_str());
        let tier = reconcile(
            evidence,
            reported.as_ref().map(|(_, speed)| Self::parse(speed)),
        )
        .unwrap_or(Self::Unknown);
        match tier {
            Self::Standard | Self::Unknown => base.to_owned(),
            Self::Fast => format!("{base}-fast"),
            Self::Ultrafast => format!("{base}-ultrafast"),
        }
    }
}

/// An absent source carries no evidence. Explicit disagreement stays unknown, regardless of arrival order.
pub fn reconcile(a: Option<Tier>, b: Option<Tier>) -> Option<Tier> {
    match (a, b) {
        (Some(x), Some(y)) if x != y => Some(Tier::Unknown),
        _ => a.or(b),
    }
}

/// Keep concrete observations separate so disagreements survive archiving and sync.
#[derive(Clone, Copy, Default)]
pub struct ObservedTiers {
    pub sampled: bool,
    standard: bool,
    fast: bool,
    ultrafast: bool,
}

impl ObservedTiers {
    pub fn new(tier: Tier, sampled: bool) -> Self {
        Self {
            sampled,
            standard: tier == Tier::Standard,
            fast: tier == Tier::Fast,
            ultrafast: tier == Tier::Ultrafast,
        }
    }

    pub fn merge(&mut self, other: Self) {
        if self.sampled == other.sampled {
            self.standard |= other.standard;
            self.fast |= other.fast;
            self.ultrafast |= other.ultrafast;
        } else if other.sampled {
            // Even an unset request sample supersedes the thread defaults.
            *self = other;
        }
    }

    pub fn iter(self) -> impl Iterator<Item = Tier> {
        [
            self.standard.then_some(Tier::Standard),
            self.fast.then_some(Tier::Fast),
            self.ultrafast.then_some(Tier::Ultrafast),
            (self.sampled && !self.standard && !self.fast && !self.ultrafast)
                .then_some(Tier::Unknown),
        ]
        .into_iter()
        .flatten()
    }

    pub fn resolved(self) -> Option<Tier> {
        // iter emits each concrete tier once. Two distinct observations conflict.
        self.iter()
            .filter(|tier| *tier != Tier::Unknown)
            .reduce(|_, _| Tier::Unknown)
    }
}

#[derive(Clone, Default)]
pub struct Attribution {
    pub turn: Option<(String, String)>,
    pub tiers: ObservedTiers,
}

#[derive(Default)]
pub(super) struct TurnState {
    pub thread: Option<String>,
    pub turn: Option<String>,
    settings: HashMap<String, (String, Tier)>,
}

impl TurnState {
    pub fn apply(&mut self, payload: &Value) {
        let Some(thread) = payload["thread_id"].as_str() else {
            return;
        };
        let settings = &payload["thread_settings"];
        self.settings.remove(thread);
        if let (Some(model), Some(tier)) = (
            settings["model"].as_str(),
            settings["service_tier"].as_str().and_then(Tier::from_log),
        ) {
            self.settings
                .insert(thread.to_owned(), (model.to_owned(), tier));
        }
    }

    pub fn attribution(
        &self,
        thread: Option<&str>,
        turn: Option<&str>,
        model: &str,
    ) -> Attribution {
        let tier = thread
            .and_then(|id| self.settings.get(id))
            .filter(|(m, _)| m == model)
            .map(|(_, t)| *t);
        Attribution {
            turn: thread.zip(turn).map(|(s, t)| (s.to_owned(), t.to_owned())),
            tiers: turn
                .and(tier)
                .map(|t| ObservedTiers::new(t, false))
                .unwrap_or_default(),
        }
    }
}

fn feedback_tag(body: &str) -> Option<(&str, Option<Tier>)> {
    let (spans, json) = body.split_once("tags_json=")?;
    let mut turn = None;
    for field in spans.split(|c: char| c.is_ascii_whitespace() || c == '{' || c == '}') {
        if let Some(id) = field
            .strip_prefix("turn_id=")
            .or_else(|| field.strip_prefix("turn.id="))
        {
            let id = id.trim_matches('"');
            if id.is_empty() || turn.is_some_and(|previous| previous != id) {
                return None;
            }
            turn = Some(id);
        }
    }
    #[derive(Deserialize)]
    struct SamplingTags<'a> {
        service_tier: &'a str,
    }
    let tags = serde_json::Deserializer::from_str(json)
        .into_iter::<SamplingTags>()
        .next()?
        .ok()?;
    Some((turn?, Tier::from_log(tags.service_tier)))
}

// The file cache covers JSONL only. Read the relevant threads again so a late SQLite tag can
// enrich a cached file. Never open a user database in create/write mode.
pub(super) fn feedback_threads(files: &[(String, ParsedFile)]) -> Vec<String> {
    files
        .iter()
        .flat_map(|(_, file)| {
            file.rows
                .iter()
                .map(|row| &row.attribution)
                .chain(file.performance.iter().map(|sample| &sample.attribution))
        })
        .filter_map(|a| a.turn.as_ref().map(|t| t.0.as_str()))
        .collect::<HashSet<_>>()
        .into_iter()
        .map(str::to_owned)
        .collect()
}

pub(super) fn apply_feedback(
    root: &Path,
    files: &mut [(String, ParsedFile)],
    threads: Vec<String>,
    mut checked_thread: impl FnMut(),
) -> rusqlite::Result<()> {
    if threads.is_empty() {
        return Ok(());
    }
    let db =
        Connection::open_with_flags(root.join("logs_2.sqlite"), OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    db.busy_timeout(std::time::Duration::from_millis(200))?;
    let mut stmt = db.prepare(
        "SELECT feedback_log_body FROM logs WHERE thread_id=?1
        AND target='feedback_tags' AND instr(feedback_log_body,'tags_json=')>0",
    )?;
    let mut tags = HashMap::<_, ObservedTiers>::new();
    for thread in threads {
        let mut rows = stmt.query([&thread])?;
        while let Some(row) = rows.next()? {
            let value = row.get_ref(0)?;
            if let Some((turn, tier)) = value.as_str().ok().and_then(feedback_tag) {
                tags.entry((thread.to_owned(), turn.to_owned()))
                    .or_default()
                    .merge(ObservedTiers::new(tier.unwrap_or(Tier::Unknown), true));
            }
        }
        checked_thread();
    }
    for (_, file) in files {
        let attributions = file.rows.iter_mut().map(|row| &mut row.attribution)
            .chain(file.performance.iter_mut().map(|sample| &mut sample.attribution));
        for attribution in attributions {
            if let Some(tag) = attribution.turn.as_ref().and_then(|id| tags.get(id)) {
                // The request's sampling tags supersede its thread default, including an explicit unset.
                attribution.tiers = *tag;
            }
        }
    }
    Ok(())
}
