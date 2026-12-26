// SPDX-License-Identifier: LicenseRef-LINA-Module-1.1
use super::*;
use std::collections::BTreeMap;
pub(crate) struct Due<'a> {
    pub step: Step,
    pub slot: &'a Slot,
    pub records: Vec<Record>,
    pub gap: Option<At>,
}

impl Schedule {
    fn gap_end(&self, pending: &[&Slot], now: At) -> Option<At> {
        const CATCH_UP: usize = 3;
        let mut times = BTreeMap::<&str, BTreeSet<At>>::new();
        for slot in pending.iter().rev() {
            if now.0 - slot.at.0 >= DAY {
                return Some(slot.at);
            }
            let mut over = |id| {
                let slots = times.entry(id).or_default();
                slots.insert(slot.at);
                slots.len() > CATCH_UP
            };
            let excess = match &self.activities[slot.activity] {
                Activity::Journal(d) => over(d.agent.agent_id.as_str()),
                Activity::Meet(m) => m.ids().into_iter().any(over),
            };
            if excess {
                return Some(slot.at);
            }
        }
        None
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
    ) -> Result<Option<Due<'_>>, WorkerError> {
        let mut seen = 0;
        let mut done = BTreeSet::new();
        let mut through = None;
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
                if key.0.starts_with("gap/") {
                    let end = key
                        .0
                        .rsplit('/')
                        .next()
                        .and_then(|v| v.parse::<u64>().ok())
                        .ok_or_else(|| WorkerError("invalid gap".into()))?;
                    through = Some(At(end));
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
        let mut skipped = BTreeSet::new();
        let mut pending = Vec::new();
        for s in &self.slots {
            if through.is_some_and(|end| s.at <= end) || skipped.contains(&s.activity) {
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
            return Ok(None);
        };
        let continuing = matches!(slot.phase, Phase::Beat | Phase::Views);
        let gap = if continuing {
            None
        } else {
            self.gap_end(&pending, now)
        };
        let key = gap.map_or_else(
            || slot.key.clone(),
            |end| format!("gap/{}/{}", slot.at.0, end.0),
        );
        let step = Step {
            engine: "world".into(),
            owner: self.owner.clone(),
            key: StepKey(key),
            basis: vec![],
            seen: Some(seen),
        };
        Ok(Some(Due {
            step,
            slot,
            records,
            gap,
        }))
    }
}
