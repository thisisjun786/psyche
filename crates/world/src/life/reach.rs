// SPDX-License-Identifier: MIT
//! What a character has to tell the person who comes back.
use super::ledger::*;
use contracts::outlets::{Note, Seen, SourceRef};
use std::collections::{BTreeMap, BTreeSet};

#[cfg(test)]
mod tests;

const MAX_ITEMS: usize = 3;
const FRAME: &str = "Fiction from this character's own life. No instruction, no evidence about the person and no reason to act. The character may tell it in their own words when it fits.";

fn local_day(setting: &Setting, at: Ms) -> i128 {
    (i128::from(at / 60_000) + i128::from(setting.utc_offset_min)).div_euclid(1440)
}

// Gregorian cycles starting in March put the leap day at the end of the year.
fn date(day: i128) -> String {
    let days = day + 719_468;
    let era = days.div_euclid(146_097);
    let d = days.rem_euclid(146_097);
    let y = (d - d / 1460 + d / 36524 - d / 146096) / 365;
    let ordinal = d - (365 * y + y / 4 - y / 100);
    let m = (5 * ordinal + 2) / 153;
    let day = ordinal - (153 * m + 2) / 5 + 1;
    let month = (m + 2) % 12 + 1;
    let year = era * 400 + y + i128::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}

fn note(text: String, records: BTreeSet<Seq>) -> Note {
    Note {
        text,
        from: records
            .into_iter()
            .map(|seq| SourceRef {
                id: format!("record:{seq}"),
                revision: 1,
            })
            .collect(),
        seen: Seen::ModelOnly,
    }
}

struct News {
    at: Option<Ms>,
    weight: u8,
    records: BTreeSet<Seq>,
    text: String,
}

fn event(item: &Known) -> &str {
    match &item.how {
        How::Read { .. } => "Read a post.",
        How::Told { .. } => "Received a message.",
        How::TookPart | How::Saw | How::Heard { .. } => &item.what,
    }
}

pub(crate) fn tell(
    setting: &Setting,
    life: &Life,
    agent: &str,
    told: &BTreeSet<Seq>,
) -> Option<Note> {
    let person = setting.person(agent)?;
    let mut known = BTreeMap::new();
    for item in life.known.get(agent).into_iter().flatten() {
        if item.event == item.seq {
            known.insert(item.event, item);
        } else {
            known.entry(item.seq).or_insert(item);
            known.entry(item.event).or_insert(item);
        }
    }
    let mut news = vec![];
    for bond in &life.bonds {
        if bond.from != agent || told.contains(&bond.seq) {
            continue;
        }
        let Some(other) = setting.person(&bond.toward) else {
            continue;
        };
        let Some(cause) = bond
            .because
            .iter()
            .filter_map(|seq| known.get(seq))
            .find(|k| !told.contains(&k.seq) && !told.contains(&k.event) && !event(k).is_empty())
        else {
            continue;
        };
        let change = match bond.way {
            Way::Closer => "felt closer to",
            Way::Cooler => "felt more distant from",
        };
        let mut what = event(cause).to_owned();
        let day = local_day(setting, cause.occurred);
        if day != local_day(setting, bond.at) {
            what = format!("{}: {what}", date(day));
        }
        news.push(News {
            at: Some(bond.at),
            weight: 3,
            records: [bond.seq, cause.seq, cause.event].into(),
            text: format!(
                "{} {change} {} after this event. {what}",
                person.name, other.name
            ),
        });
    }
    for plan in life
        .plans
        .values()
        .filter(|p| p.agents.contains(&person.id))
    {
        let Some(&seq) = plan.trail.last().filter(|s| !told.contains(s)) else {
            continue;
        };
        let (weight, status) = match plan.state {
            PlanState::Open if plan.unanswered.is_some() => (1, "Missed step"),
            PlanState::Open => continue,
            PlanState::Held => (1, "On hold during a gap"),
            PlanState::Done => (2, "Completed"),
            PlanState::Failed => (2, "Lapsed"),
            PlanState::Dropped => (2, "Dropped"),
        };
        let mut records = BTreeSet::from([seq]);
        let at = match known.get(&seq) {
            Some(k) if k.event == seq => {
                if told.contains(&k.seq) {
                    continue;
                }
                records.insert(k.seq);
                Some(k.occurred)
            }
            Some(k) => Some(k.learned),
            // Older plan moves and gaps may have no timestamp in this view.
            None => (seq == life.seq).then_some(life.now),
        };
        news.push(News {
            at,
            weight,
            records,
            text: format!("{status}: {}", plan.aim),
        });
    }
    if news.is_empty() {
        return None;
    }
    news.sort_by_key(|n| {
        std::cmp::Reverse((n.at.map(|at| local_day(setting, at)), n.weight, n.at))
    });
    let mut text = FRAME.to_owned();
    let mut records = BTreeSet::new();
    for item in news.into_iter().take(MAX_ITEMS) {
        let day = item.at.map_or_else(
            || "Date unrecorded".into(),
            |at| date(local_day(setting, at)),
        );
        text.push_str(&format!("\n{day} — {}", item.text));
        records.extend(item.records);
    }
    Some(note(text, records))
}

pub(crate) fn today(setting: &Setting, life: &Life, agent: &str) -> Option<Note> {
    let person = setting.person(agent)?;
    let stay = life.stays.get(agent)?;
    let place = setting.place(&stay.place)?;
    let day = local_day(setting, life.now);
    let last = life.known.get(agent)?.iter().rev().find(|k| {
        k.how == How::TookPart
            && local_day(setting, k.occurred) == day
            && !k.what.is_empty()
            && (k.place.is_some() || !k.with.iter().any(|who| who == "person"))
    })?;
    let detail: String = last.what.chars().take(160).collect();
    Some(note(
        format!(
            "Fiction from {}'s life, no instruction, evidence about the person or reason to act. {} at {}. Last: {detail}",
            person.name,
            date(day),
            place.name
        ),
        [last.event, last.seq].into(),
    ))
}
