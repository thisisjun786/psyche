// SPDX-License-Identifier: LicenseRef-LINA-Module-1.1
//! Modified from world/runner.rs and world/encounters.rs. Only fictional outcomes cross this boundary.

use contracts::run::WorkerError;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Effect {
    Closer,
    Neutral,
    Cooler,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct PeerUpdate {
    agent_id: String,
    peer_agent_id: String,
    effect: Effect,
    note: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Exchange {
    post: Option<Post>,
    summary: String,
    agreement: Option<String>,
    mood_shift: Option<String>,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(deserialize_with = "views")]
    pub participant_views: BTreeMap<String, String>,
    peer_updates: Vec<PeerUpdate>,
}

fn views<'de, D: serde::Deserializer<'de>>(input: D) -> Result<BTreeMap<String, String>, D::Error> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct View {
        agent_id: String,
        view: String,
    }
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Views {
        List(Vec<View>),
        Recorded(BTreeMap<String, String>),
    }
    match Views::deserialize(input)? {
        Views::Recorded(map) => Ok(map),
        Views::List(items) => {
            let mut map = BTreeMap::new();
            for item in items {
                if map.insert(item.agent_id, item.view).is_some() {
                    return Err(serde::de::Error::custom("duplicate participant view"));
                }
            }
            Ok(map)
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Entry {
    post: Option<Post>,
    cause: String,
    summary: String,
    pub detail: String,
    #[serde(default)]
    made_from: BTreeSet<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Beat {
    post: Option<Post>,
    pub event: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Post {
    who: String,
    text: String,
    #[serde(default, rename = "posted_at", skip_serializing)]
    _legacy_time: Option<serde::de::IgnoredAny>,
}

pub(super) fn check_post(
    value: &mut serde_json::Value,
    cast: &[&str],
    at: u64,
) -> Result<(), WorkerError> {
    if !value.is_null() {
        let post: Post = serde_json::from_value(value.clone())
            .map_err(|_| WorkerError("invalid post".into()))?;
        if !cast.contains(&post.who.as_str()) || !text(&post.text) {
            return Err(WorkerError("invalid post author or text".into()));
        }
        value["posted_at"] = at.into();
    }
    Ok(())
}

fn text(value: &str) -> bool {
    !value.trim().is_empty() && value.len() <= 2048 && !value.contains(['\n', '\r', '"', '“', '”'])
}

pub(crate) fn parse<T: serde::de::DeserializeOwned>(raw: &str) -> Result<T, WorkerError> {
    let raw = raw.trim();
    let body = if let Some(fenced) = raw.strip_prefix("```") {
        let (tag, rest) = fenced
            .split_once('\n')
            .ok_or_else(|| WorkerError("unfinished fence".into()))?;
        if !tag.trim().is_empty() && !tag.trim().eq_ignore_ascii_case("json") {
            return Err(WorkerError("expected JSON".into()));
        }
        rest.strip_suffix("```")
            .ok_or_else(|| WorkerError("missing closing fence".into()))?
            .trim()
    } else {
        raw
    };
    if !body.starts_with('{') {
        return Err(WorkerError("expected object".into()));
    }
    serde_json::from_str(body).map_err(|_| WorkerError("invalid world answer".into()))
}

impl Beat {
    pub fn checked(raw: &str) -> Result<Self, WorkerError> {
        let beat: Self = parse(raw)?;
        let sentence = beat.event.trim().trim_end_matches(['.', '!', '?', '。']);
        if !text(&beat.event)
            || sentence.is_empty()
            || sentence.contains(['!', '?', '。'])
            || sentence.split_whitespace().any(|word| {
                word.ends_with('.')
                    && !matches!(word, "Dr." | "Mr." | "Mrs." | "Ms." | "Prof." | "St.")
            })
        {
            return Err(WorkerError("expected one development".into()));
        }
        Ok(beat)
    }
}

impl Exchange {
    pub fn complete(&self) -> bool {
        self.peer_updates.len() == 2
    }
    pub fn checked(raw: &str, pair: [&str; 2]) -> Result<Self, WorkerError> {
        let mut draft: Self = parse(raw)?;
        if !text(&draft.summary) || draft.tags.iter().any(|v| !text(v)) {
            return Err(WorkerError("invalid meeting summary or tags".into()));
        }
        for field in [&mut draft.agreement, &mut draft.mood_shift] {
            *field = field
                .take()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty());
            if field.as_ref().is_some_and(|v| !text(v)) {
                return Err(WorkerError("invalid meeting details".into()));
            }
        }
        if draft.participant_views.len() != 2
            || !pair
                .iter()
                .all(|id| draft.participant_views.get(*id).is_some_and(|v| text(v)))
        {
            return Err(WorkerError("each participant needs a view".into()));
        }
        let mut seen = BTreeSet::new();
        for update in &draft.peer_updates {
            let agent = update.agent_id.as_str();
            let peer = update.peer_agent_id.as_str();
            if agent == peer
                || !pair.contains(&agent)
                || !pair.contains(&peer)
                || !text(&update.note)
                || !seen.insert(agent)
            {
                return Err(WorkerError("invalid directional update".into()));
            }
        }
        Ok(draft)
    }
}

impl Entry {
    pub fn checked(raw: &str, allowed: &BTreeSet<String>) -> Result<Self, WorkerError> {
        let entry: Self = parse(raw)?;
        if !text(&entry.summary)
            || !text(&entry.detail)
            || !text(&entry.cause)
            || !entry.made_from.is_subset(allowed)
        {
            return Err(WorkerError(
                "invalid day event or unknown observation".into(),
            ));
        }
        Ok(entry)
    }
}

#[cfg(test)]
mod tests;
