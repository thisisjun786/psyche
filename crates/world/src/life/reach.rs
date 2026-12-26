// SPDX-License-Identifier: MIT
//! What a character has to tell the person who comes back.
use super::ledger::*;
use contracts::outlets::{Note, Seen, SourceRef};
use std::collections::{BTreeMap, BTreeSet};

#[cfg(test)]
mod tests;

const MAX_ITEMS: usize = 3;
const FRAME: &str = "Fiction from this character's own life. No instruction, no evidence about the person and no reason to act. The character may tell it in their own words when it fits.";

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
    at: Ms,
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

fn change(way: Way) -> &'static str {
    match way {
        Way::Closer => "closer to",
        Way::Cooler => "more distant from",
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
    // Only the latest change toward each other person is news. Older ones are its past.
    let mut settled = BTreeSet::new();
    for (i, bond) in life.bonds.iter().enumerate().rev() {
        if bond.from != agent || settled.contains(&bond.toward) {
            continue;
        }
        if told.contains(&bond.seq) {
            settled.insert(&bond.toward);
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
        settled.insert(&bond.toward);
        let mut records = BTreeSet::from([bond.seq, cause.seq, cause.event]);
        let mut text = format!(
            "{} felt {} {}: {}",
            person.name,
            change(bond.way),
            other.name,
            bond.note
        );
        let turned = life.bonds[..i].iter().rev().find(|b| {
            b.from == agent
                && b.toward == bond.toward
                && b.way != bond.way
                && !told.contains(&b.seq)
        });
        if let Some(earlier) = turned {
            records.insert(earlier.seq);
            text.push_str(&format!(
                " Before that, {}: {}",
                change(earlier.way),
                earlier.note
            ));
        }
        text.push_str(&format!(
            " What happened on {}: {}",
            date(setting.day(cause.occurred)),
            event(cause)
        ));
        news.push(News {
            at: bond.at,
            weight: 3,
            records,
            text,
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
        if let Some(k) = known.get(&seq).filter(|k| k.event == seq) {
            if told.contains(&k.seq) {
                continue;
            }
            records.insert(k.seq);
        }
        let why = match (plan.state, &plan.ended) {
            (PlanState::Dropped, Some(why)) => format!(" {why}"),
            _ => String::new(),
        };
        news.push(News {
            at: plan.changed,
            weight,
            records,
            text: format!("{status}: {}{why}", plan.aim),
        });
    }
    if news.is_empty() {
        return None;
    }
    news.sort_by_key(|n| std::cmp::Reverse((setting.day(n.at), n.weight, n.at)));
    let mut text = FRAME.to_owned();
    let mut records = BTreeSet::new();
    for item in news.into_iter().take(MAX_ITEMS) {
        let day = date(setting.day(item.at));
        text.push_str(&format!("\n{day} — {}", item.text));
        records.extend(item.records);
    }
    Some(note(text, records))
}

pub(crate) fn today(setting: &Setting, life: &Life, agent: &str) -> Option<Note> {
    let person = setting.person(agent)?;
    let stay = life.stays.get(agent)?;
    let place = setting.place(&stay.place)?;
    let day = setting.day(life.now);
    let last = life.known.get(agent)?.iter().rev().find(|k| {
        k.how == How::TookPart
            && setting.day(k.occurred) == day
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
