// SPDX-License-Identifier: MIT
//! Why one character stands closer to or further from another, and what is unsettled.
use super::{Entry, known, ledger::*};
use serde_json::{Value, json};
use std::collections::BTreeSet;

#[cfg(test)]
mod tests;

/// Asked wherever a character looks back. A model that may choose only reports
/// what is over as one more matter, so it answers for each held one.
pub(super) const MATTERS: &str = "A matter is only something unresolved between two people, like a hurt, a debt or a question left unanswered. Something to do is a plan, never a matter. In matters.held list every matter you hold, by id, and say whether it is over: what was asked has been answered, what was owed has been given back, or it no longer troubles you. In matters.new add one only if something else now stands between you, never what is over or already held. If what troubles you has changed, end the old one and add the new. Both lists can be empty.";

/// The shape of an answer to [`MATTERS`].
pub(super) fn matters_schema() -> Value {
    let list = |fields: Value, required: [&str; 2]| {
        json!({"type":"array","maxItems":24,"items":{"type":"object","properties":fields,
            "required":required,"additionalProperties":false}})
    };
    let held = list(
        json!({"matter":{"type":"string"},"over":{"type":"boolean"}}),
        ["matter", "over"],
    );
    let new = list(
        json!({"toward":{"type":"string"},"text":{"type":"string"}}),
        ["toward", "text"],
    );
    json!({"type":"object","properties":{"held":held,"new":new},
        "required":["held","new"],"additionalProperties":false})
}

/// Reads such an answer. [`admit`] decides what of it stands.
pub(super) fn moves(matters: &Value) -> Vec<MatterMove> {
    let items = |key: &str| matters[key].as_array().into_iter().flatten();
    let string = |v: &Value| v.as_str().map(str::to_owned);
    let over = items("held").filter(|v| v["over"] == true).filter_map(|v| {
        Some(MatterMove::Settle {
            matter: string(&v["matter"])?,
        })
    });
    let new = items("new").filter_map(|v| {
        Some(MatterMove::Open {
            toward: string(&v["toward"])?,
            text: string(&v["text"])?,
        })
    });
    over.chain(new).collect()
}

pub(super) fn start(life: &mut Life, setting: &Setting) {
    for tie in &setting.ties {
        if let Some(text) = &tie.unsettled {
            life.matters.insert(
                format!("tie/{}+{}", tie.from, tie.toward),
                Matter {
                    of: tie.from.clone(),
                    toward: tie.toward.clone(),
                    text: text.clone(),
                    opened: 0,
                    settled: None,
                },
            );
        }
    }
}

fn can_settle(matter: &Matter, agent: &str) -> bool {
    matter.of == agent && matter.settled.is_none()
}

pub(super) fn apply(life: &mut Life, before: &Life, setting: &Setting, entry: &Entry<'_>) {
    let mut record = |agent: &str, at: Ms, shifts: &[Shift], matters: &[MatterMove]| {
        let real = |to: &str| to != agent && setting.person(to).is_some();
        for shift in shifts {
            if real(&shift.toward) && !shift.because.is_empty() {
                life.bonds.push(Bond {
                    seq: entry.seq,
                    at,
                    from: agent.into(),
                    toward: shift.toward.clone(),
                    way: shift.way,
                    note: shift.note.clone(),
                    because: shift
                        .because
                        .iter()
                        .map(|cause| match cause {
                            Cause::This => entry.seq,
                            Cause::Record(seq) => *seq,
                        })
                        .collect(),
                });
            }
        }
        let mut n = 0;
        for change in matters {
            match change {
                MatterMove::Open { toward, text } => {
                    if real(toward) {
                        life.matters.insert(
                            format!("{}#{agent}#{n}", entry.key),
                            Matter {
                                of: agent.into(),
                                toward: toward.clone(),
                                text: text.clone(),
                                opened: entry.seq,
                                settled: None,
                            },
                        );
                    }
                    n += 1;
                }
                MatterMove::Settle { matter } => {
                    if let Some(item) = life
                        .matters
                        .get_mut(matter)
                        .filter(|m| can_settle(m, agent))
                    {
                        item.settled = Some(entry.seq);
                    }
                }
            }
        }
    };
    match entry.body {
        Body::Sleep(s) => record(&s.agent, s.at, &s.shifts, &s.matters),
        Body::Close(close) => {
            for side in &close.sides {
                record(&side.agent, close.at, &side.shifts, &side.matters);
            }
            let Some(running) = before
                .meeting
                .as_ref()
                .filter(|r| r.open.meeting == close.meeting)
            else {
                return;
            };
            let [a, b] = &running.open.encounter.agents;
            for side in &close.sides {
                if let Some(manner) = &side.manner {
                    let other = if side.agent == *a { b } else { a };
                    life.manners
                        .entry(side.agent.clone())
                        .or_default()
                        .insert(other.clone(), manner.clone());
                }
            }
        }
        Body::Wake(_)
        | Body::Rethink(_)
        | Body::Tick(_)
        | Body::Chat(_)
        | Body::Open(_)
        | Body::Turn(_)
        | Body::In(_)
        | Body::Talked(_)
        | Body::Gap(_) => {}
    }
}

pub(super) fn text_ok(text: &str) -> bool {
    text.len() <= 2048
        && !text.trim().is_empty()
        && !text.contains(['\r', '\n', '\u{85}', '\u{2028}', '\u{2029}'])
}

pub(super) fn admit(
    life: &Life,
    agent: &str,
    others: &[AgentId],
    mut shifts: Vec<Shift>,
    mut matters: Vec<MatterMove>,
) -> (Vec<Shift>, Vec<MatterMove>) {
    let real = |to: &AgentId| {
        to != agent
            && (others.contains(to)
                || life.days.contains_key(to)
                || life.stays.contains_key(to)
                || life.known.contains_key(to)
                || life
                    .known
                    .get(agent)
                    .is_some_and(|items| items.iter().any(|k| k.with.contains(to)))
                || life
                    .matters
                    .values()
                    .any(|m| m.of == agent && &m.toward == to))
    };
    shifts.retain(|s| {
        real(&s.toward)
            && text_ok(&s.note)
            && !s.because.is_empty()
            && s.because.iter().all(|cause| match cause {
                Cause::This => others.contains(&s.toward),
                Cause::Record(seq) => known::knows(life, agent, *seq),
            })
    });
    let mut settling = BTreeSet::new();
    let mut opening = BTreeSet::new();
    matters.retain(|change| match change {
        MatterMove::Open { toward, text } => {
            let same = |m: &Matter| {
                m.settled.is_none()
                    && m.of == agent
                    && m.toward == *toward
                    && m.text.trim() == text.trim()
            };
            real(toward)
                && text_ok(text)
                && !life.matters.values().any(same)
                && opening.insert((toward.clone(), text.trim().to_owned()))
        }
        MatterMove::Settle { matter } => {
            life.matters
                .get(matter)
                .is_some_and(|m| can_settle(m, agent))
                && settling.insert(matter.clone())
        }
    });
    (shifts, matters)
}

pub(super) fn toward(setting: &Setting, life: &Life, from: &str, to: &str) -> Value {
    const LIMIT: usize = 8;
    let stance = setting
        .ties
        .iter()
        .find(|t| t.from == from && t.toward == to)
        .map(|t| &t.stance);
    let mut shifts: Vec<_> = life
        .bonds
        .iter()
        .rev()
        .filter(|b| b.from == from && b.toward == to)
        .take(LIMIT)
        .collect();
    shifts.reverse();
    let mut matters: Vec<_> = life
        .matters
        .iter()
        .filter(|(_, m)| can_settle(m, from) && m.toward == to)
        .collect();
    matters.sort_by_key(|(_, m)| m.opened);
    let open: Vec<_> = matters
        .iter()
        .rev()
        .take(LIMIT)
        .map(|(id, m)| json!({"id": id, "text": m.text, "opened": m.opened}))
        .collect();
    // It may say what they call the other, so it is only for who still knows the name.
    let manner = life.manners.get(from).and_then(|m| m.get(to));
    let manner = manner.filter(|_| known::knows_name(setting, life, from, to));
    json!({"stance": stance, "manner": manner, "shifts": shifts, "matters": open})
}

pub(super) fn trace(life: &Life, from: &str, to: &str) -> Vec<Seq> {
    let mut records = BTreeSet::new();
    for bond in &life.bonds {
        if bond.from == from && bond.toward == to {
            records.insert(bond.seq);
            records.extend(&bond.because);
        }
    }
    for matter in life.matters.values() {
        if matter.of == from && matter.toward == to {
            if matter.opened != 0 {
                records.insert(matter.opened);
            }
            records.extend(matter.settled);
        }
    }
    records.into_iter().collect()
}
