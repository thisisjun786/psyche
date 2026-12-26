// SPDX-License-Identifier: LicenseRef-LINA-Module-1.1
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

pub(super) fn detail<'a>(r: &Record, body: &'a Value, id: &str) -> Option<&'a str> {
    match r.proposal.kind.as_str() {
        "world_views" => body["participant_views"][id].as_str(),
        "world_day" | "world_day_close" if r.key.0.split('/').nth(1) == Some(id) => {
            body["detail"].as_str()
        }
        _ => None,
    }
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
