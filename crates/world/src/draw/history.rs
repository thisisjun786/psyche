// SPDX-License-Identifier: MIT
use super::{draft::parse, request::WINDOW};
use contracts::{At, commit::Record, outlets::SourceRef, run::WorkerError};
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
    for person in history {
        let id = &person["agent_id"];
        let mut notes: Vec<_> = person["events"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|event| event["detail"].as_str())
            .collect();
        if let Some(note) = person["peer_update"]["note"].as_str() {
            notes.push(note);
        }
        if notes.is_empty() {
            continue;
        }
        // Remove only the writer's own prose. All shared fields stay in scope.
        let mut other = body.clone();
        if let Some(views) = other
            .get_mut("participant_views")
            .and_then(Value::as_object_mut)
        {
            views.retain(|agent, _| id != agent);
        }
        if let Some(updates) = other.get_mut("peer_updates").and_then(Value::as_array_mut) {
            updates.retain(|update| update["agent_id"] != *id);
        }
        if other["post"]["who"] == *id {
            other["post"] = Value::Null;
        }
        if super::memory::copied(&other, &notes, &shared) {
            return Ok(true);
        }
    }
    Ok(false)
}
