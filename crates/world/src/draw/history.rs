// SPDX-License-Identifier: AGPL-3.0-only
use super::{draft::parse, request::WINDOW};
use psys_outlets::{At, commit::Record, outlets::SourceRef, run::WorkerError};
use serde_json::{Value, json};

pub(super) fn source(record: &Record) -> SourceRef {
    SourceRef {
        id: format!("record:{}", record.seq),
        revision: 1,
    }
}

pub(super) fn is_record(source: &SourceRef) -> bool {
    source.revision == 1
        && source
            .id
            .strip_prefix("record:")
            .is_some_and(|n| n.parse::<u64>().is_ok())
}

fn detail<'a>(r: &Record, body: &'a Value, id: &str) -> Option<&'a str> {
    match r.proposal.kind.as_str() {
        "world_views" => body["participant_views"][id].as_str(),
        "world_day" | "world_day_close" if r.key.0.split('/').nth(1) == Some(id) => {
            body["detail"].as_str()
        }
        _ => None,
    }
}

pub(super) fn day_observation(
    records: &[Record],
    record: &Record,
    id: &str,
) -> Result<Option<(SourceRef, Value)>, WorkerError> {
    let body: Value = parse(&record.proposal.body.0)?;
    let Some(text) = detail(record, &body, id) else {
        return Ok(None);
    };
    let at = record.proposal.at.0;
    let src = source(record);
    let mut item = json!({
        "event_ref":format!("{}@{}", src.id, src.revision),
        "occurred_at":at, "learned_at":at, "how":"witnessed", "detail":text
    });
    if record.proposal.kind == "world_views" {
        // The opening holds shared facts. Only the reader's view comes from the close.
        let opening = record.key.0.strip_suffix("/close").and_then(|prefix| {
            records.iter().rev().find(|r| {
                r.proposal.kind == "world_open" && r.key.0.strip_suffix("/open") == Some(prefix)
            })
        });
        if let Some(opening) = opening {
            let facts: Value = parse(&opening.proposal.body.0)?;
            if let Some(peer) = facts["participants"].as_array().and_then(|pair| {
                pair.iter()
                    .filter_map(Value::as_str)
                    .find(|&other| other != id)
            }) {
                item["peer_agent_id"] = json!(peer);
                item["place"] = facts["place"].clone();
                item["topic"] = facts["topic"].clone();
            }
        }
    }
    Ok(Some((src, item)))
}

pub(super) fn meeting(
    records: &[Record],
    at: At,
    pair: [&str; 2],
    basis: &mut Vec<SourceRef>,
) -> Result<Value, WorkerError> {
    let mut participants = Vec::new();
    for (id, peer) in [(pair[0], pair[1]), (pair[1], pair[0])] {
        let mut events = Vec::new();
        let mut last = None;
        for r in records.iter().rev().filter(|r| r.proposal.at <= at) {
            let body: Value = parse(&r.proposal.body.0)?;
            let Some(text) = detail(r, &body, id) else {
                continue;
            };
            if events.len() < WINDOW {
                events.push(json!({"at":r.proposal.at.0,"detail":text}));
                basis.push(source(r));
            }
            if last.is_none()
                && let Some(updates) = body["peer_updates"].as_array()
                && let Some(update) = updates
                    .iter()
                    .find(|u| u["agent_id"] == id && u["peer_agent_id"] == peer)
            {
                last = Some(update.clone());
                basis.push(source(r));
            }
            if events.len() == WINDOW && last.is_some() {
                break;
            }
        }
        events.reverse();
        participants.push(json!({"agent_id":id,"events":events,"peer_update":last}));
    }
    Ok(Value::Array(participants))
}

pub(super) fn copied(
    body: &Value,
    input: &Value,
    meeting: &crate::Meeting,
) -> Result<bool, WorkerError> {
    let mut shared = vec![meeting.place.as_str(), meeting.topic.as_str()];
    shared.extend(
        input["observations"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|o| o["event"].as_str()),
    );
    let history = input["history"]
        .as_array()
        .ok_or_else(|| WorkerError("missing meeting history".into()))?;
    let [a, b] = history.as_slice() else {
        return Err(WorkerError("expected both meeting histories".into()));
    };
    // New fields default to shared. Only explicitly attributed prose can
    // reuse a passage found in both histories.
    let mut common = body.clone();
    let fields = common
        .as_object_mut()
        .ok_or_else(|| WorkerError("missing meeting answer".into()))?;
    for key in ["participant_views", "peer_updates", "post"] {
        fields.remove(key);
    }
    for (writer, peer) in [(a, b), (b, a)] {
        let notes = passages(peer);
        if notes.is_empty() {
            continue;
        }
        if super::memory::copied(&common, &notes, &shared) {
            return Ok(true);
        }
        let id = writer["agent_id"]
            .as_str()
            .ok_or_else(|| WorkerError("missing history owner".into()))?;
        let mut own = vec![&body["participant_views"][id]];
        if body["post"]["who"] == id {
            own.push(&body["post"]["text"]);
        }
        if let Some(updates) = body["peer_updates"].as_array() {
            own.extend(
                updates
                    .iter()
                    .filter(|u| u["agent_id"] == id)
                    .map(|u| &u["note"]),
            );
        }
        let mut allowed = shared.clone();
        allowed.extend(passages(writer));
        if super::memory::copied(&json!(own), &notes, &allowed) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn passages(person: &Value) -> Vec<&str> {
    person["events"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|event| event["detail"].as_str())
        .chain(person["peer_update"]["note"].as_str())
        .collect()
}
