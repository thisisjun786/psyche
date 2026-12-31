// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use crate::{
    draw::draft::parse,
    life::VILLAGE,
    space::Reality,
    voices::{Ended, Scene, Spoke},
};
use serde_json::Value;
use std::collections::BTreeMap;

/// The scene a slot belongs to: a whole meeting, or one entry of a day.
pub(crate) fn scene(slot: &Slot, activity: &Activity) -> Scene {
    let (id, agents) = match activity {
        Activity::Meet(m) => (
            slot.key.rsplit_once('/').map_or(&*slot.key, |(id, _)| id),
            m.ids().map(str::to_owned).to_vec(),
        ),
        Activity::Journal(d) => (&*slot.key, vec![d.agent.agent_id.clone()]),
    };
    Scene {
        id: id.into(),
        space: VILLAGE.into(),
        reality: Reality::Fiction,
        agents,
    }
}

/// The end of a planned meeting as its record has it, or `None` for any other record.
pub(crate) fn ended(record: &Record) -> Result<Option<Ended>, WorkerError> {
    if record.proposal.kind != "world_views" {
        return Ok(None);
    }
    let body: Value = parse(&record.proposal.body.0)?;
    let text = |value: &Value| value.as_str().map(str::to_owned);
    let items = |value: &Value| value.as_array().cloned().unwrap_or_default();
    let id = record.key.0.rsplit_once('/');
    Ok(Some(Ended {
        scene: Scene {
            id: id.map_or(&*record.key.0, |(id, _)| id).into(),
            space: VILLAGE.into(),
            reality: Reality::Fiction,
            agents: items(&body["witnesses"]).iter().filter_map(text).collect(),
        },
        record: SourceRef {
            id: format!("record:{}", record.seq),
            revision: 1,
        },
        what: text(&body["summary"]),
        spoke: items(&body["peer_updates"])
            .iter()
            .filter_map(|update| {
                Some(Spoke {
                    from: text(&update["agent_id"])?,
                    toward: text(&update["peer_agent_id"])?,
                    how: text(&update["note"])?,
                })
            })
            .collect(),
    }))
}

pub(crate) struct Due<'a> {
    pub step: Step,
    pub slot: &'a Slot,
    pub records: Vec<Record>,
    pub gap: Option<(&'a str, At)>,
}

impl Schedule {
    fn participants(&self, slot: &Slot) -> impl Iterator<Item = &str> {
        let ids = match &self.activities[slot.activity] {
            Activity::Journal(d) => [Some(d.agent.agent_id.as_str()), None],
            Activity::Meet(m) => m.ids().map(Some),
        };
        ids.into_iter().flatten()
    }

    fn gap(&self, first: &Slot, pending: &[&Slot], now: At) -> Option<(&str, At)> {
        const CATCH_UP: usize = 3;
        // Only a participant in the earliest slot can close it. Prefer the
        // longer interval when both can cover the same meeting.
        self.participants(first)
            .filter_map(|id| {
                let mut times = BTreeSet::new();
                pending.iter().rev().find_map(|s| {
                    if !self.participants(s).any(|agent| agent == id) {
                        return None;
                    }
                    times.insert(s.at);
                    (times.len() > CATCH_UP || now.0 - s.at.0 >= DAY).then_some((id, s.at))
                })
            })
            .max_by_key(|&(_, end)| end)
    }

    pub(crate) fn occupied(&self, meeting: &Meeting, records: &[Record]) -> bool {
        let cast = meeting.ids();
        self.slots
            .iter()
            .filter(|slot| slot.at == meeting.at && slot.phase == Phase::Open)
            .any(|slot| {
                let Activity::Meet(other) = &self.activities[slot.activity] else {
                    return false;
                };
                other.ids().iter().any(|id| cast.contains(id))
                    && records
                        .iter()
                        .any(|r| r.key.0 == slot.key && r.proposal.kind == "world_open")
            })
    }

    pub(crate) async fn due(
        &self,
        seat: &dyn Commit,
        now: At,
    ) -> Result<(Option<Due<'_>>, Option<Ended>), WorkerError> {
        let mut seen = 0;
        let mut done = BTreeSet::new();
        let mut through = BTreeMap::new();
        loop {
            let page = seat
                .done("world", &self.owner, seen, 128)
                .await
                .map_err(|e| WorkerError(e.0))?;
            if page.is_empty() {
                break;
            }
            for (n, key) in page {
                if n <= seen {
                    return Err(WorkerError("unordered world progress".into()));
                }
                seen = n;
                if let Some(gap) = key.0.strip_prefix("gap/") {
                    let mut fields = gap.split('/');
                    let invalid = || WorkerError("invalid gap".into());
                    let id = fields
                        .next()
                        .filter(|id| valid_id(id))
                        .ok_or_else(invalid)?;
                    let from = fields
                        .next()
                        .and_then(|v| v.parse::<u64>().ok())
                        .ok_or_else(invalid)?;
                    let end = fields
                        .next()
                        .and_then(|v| v.parse::<u64>().ok())
                        .ok_or_else(invalid)?;
                    if from > end || fields.next().is_some() {
                        return Err(invalid());
                    }
                    through.insert(id.to_owned(), At(end));
                }
                done.insert(key.0);
            }
        }
        let mut records = Vec::new();
        let mut after = 0;
        while after < seen {
            let page = seat
                .read("world", &self.owner, after, 128)
                .await
                .map_err(|e| WorkerError(e.0))?;
            if page.is_empty() {
                break;
            }
            for r in page {
                if r.seq <= after {
                    return Err(WorkerError("unordered world records".into()));
                }
                after = r.seq;
                if after <= seen {
                    records.push(r);
                }
            }
        }
        let mut last = None;
        for record in records.iter().rev() {
            last = ended(record)?;
            if last.is_some() {
                break;
            }
        }
        let ended = last;
        let mut skipped = BTreeSet::new();
        let mut pending = Vec::new();
        for s in &self.slots {
            if skipped.contains(&s.activity)
                || self
                    .participants(s)
                    .any(|id| through.get(id).is_some_and(|end| s.at <= *end))
            {
                continue;
            }
            if done.contains(&s.key) {
                if matches!(s.phase, Phase::Open | Phase::Beat)
                    && !records.iter().any(|r| {
                        r.key.0 == s.key
                            && matches!(r.proposal.kind.as_str(), "world_open" | "world_event")
                    })
                {
                    skipped.insert(s.activity);
                }
            } else if s.at <= now {
                pending.push(s);
            }
        }
        let Some(&slot) = pending.first() else {
            return Ok((None, ended));
        };
        let continuing = matches!(slot.phase, Phase::Beat | Phase::Views);
        let gap = if continuing {
            None
        } else {
            self.gap(slot, &pending, now)
        };
        let key = gap.map_or_else(
            || slot.key.clone(),
            |(id, end)| format!("gap/{id}/{}/{}", slot.at.0, end.0),
        );
        let step = Step {
            engine: "world".into(),
            owner: self.owner.clone(),
            key: StepKey(key),
            basis: vec![],
            seen: Some(seen),
        };
        let due = Due {
            step,
            slot,
            records,
            gap,
        };
        Ok((Some(due), ended))
    }
}
