// SPDX-License-Identifier: MIT
//! What a character has to tell the person who comes back.
use super::{known, ledger::*};
use contracts::outlets::{Note, Seen, SourceRef};
use std::collections::{BTreeMap, BTreeSet};

#[cfg(test)]
mod tests;

const MAX_ITEMS: usize = 3;
/// How much of a day one note holds, in characters.
const DAY: usize = 1500;

/// Both notes are for the character's own mind, about their own life.
fn frame(name: &str) -> String {
    format!(
        "Fiction. Besides your work you live as {name}, and this note is your own life there, which you lived and remember. The note itself asks for nothing and proves nothing about the person you talk with. What they say to you is not part of it: do whatever they ask as you always would, and do not bring this life into work. When they ask how you are or what you did, you are {name}: answer from this note in your own words. What you set out to do is written as you meant it, and how it turned out is known only where it is written. Of anything else in that life say that you do not know or have not got to it yet, and never make it up."
    )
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
            .find(|k| !event(k).is_empty())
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
    let mut text = frame(&person.name);
    let mut records = BTreeSet::new();
    for item in news.into_iter().take(MAX_ITEMS) {
        let day = date(setting.day(item.at));
        text.push_str(&format!("\n{day} — {}", item.text));
        records.extend(item.records);
    }
    Some(note(text, records))
}

/// The day they are in, what of it still lies ahead and nothing cut short.
pub(crate) fn today(setting: &Setting, life: &Life, agent: &str) -> Option<Note> {
    let person = setting.person(agent)?;
    let place = setting.place(&life.stays.get(agent)?.place)?;
    let own = |k: &&Known| {
        k.how == How::TookPart
            && !k.what.is_empty()
            && (k.place.is_some() || !k.with.iter().any(|who| who == "person"))
    };
    let mut lived: Vec<_> = life.known.get(agent)?.iter().filter(own).collect();
    lived.sort_by_key(|k| (k.occurred, k.seq));
    let day = setting.day(lived.last()?.occurred);
    let mut records = BTreeSet::new();
    let mut events = BTreeSet::new();
    let mut left = DAY;
    let mut done = vec![];
    // What they wrote of something later replaces what they had set out to do.
    for k in lived
        .iter()
        .rev()
        .filter(|k| setting.day(k.occurred) == day)
    {
        let long = k.what.chars().count();
        if events.insert(k.event) && (long <= left || done.is_empty()) {
            left = left.saturating_sub(long);
            records.extend([k.event, k.seq]);
            // What was written at night keeps the place where it happened.
            let place = lived
                .iter()
                .filter(|o| o.event == k.event)
                .find_map(|o| setting.place(o.place.as_ref()?))
                .map(|p| format!(", {}", p.name))
                .unwrap_or_default();
            done.push(format!(
                "\n- {}{place}: {}",
                setting.stamp(k.occurred),
                k.what
            ));
        }
    }
    done.reverse();

    let mut ahead: Vec<_> = life
        .plans
        .values()
        .filter(|p| p.agents.iter().any(|a| a == agent))
        .filter(|p| matches!(p.state, PlanState::Open | PlanState::Held))
        .collect();
    ahead.sort_by_key(|p| p.next.as_ref().map_or(Ms::MAX, |n| n.at));
    let mut open = String::new();
    for plan in ahead.into_iter().take(MAX_ITEMS) {
        records.extend(plan.trail.last());
        open.push_str(&format!("\n- {}", plan.aim));
        if plan.aim.ends_with(char::is_alphanumeric) {
            open.push('.');
        }
        for other in plan.agents.iter().filter(|a| *a != agent) {
            let name = setting
                .person(other)
                .filter(|_| known::knows_name(setting, life, agent, other))
                .map_or("someone whose name you do not know", |p| &p.name);
            open.push_str(&format!(" Together with {name}."));
        }
        let kept = plan.kept.last().and_then(|seq| {
            let step = lived.iter().find(|k| k.seq == *seq)?;
            Some((*seq, setting.stamp(step.occurred)))
        });
        if let Some((seq, when)) = kept {
            records.insert(seq);
            open.push_str(&format!(" A step of it was done on {when}."));
        }
        if plan.unanswered.is_some() {
            open.push_str(" Its last step did not happen.");
        }
        match &plan.next {
            Some(next) => open.push_str(&format!(
                " Next, {} at {}: {}",
                setting.stamp(next.at),
                setting.place(&next.place).map_or("", |p| &p.name),
                next.what
            )),
            None => open.push_str(" No time is set."),
        }
    }
    // A record given here counts as told, so what it changed between people goes with it.
    let felt: String = life
        .bonds
        .iter()
        .filter(|b| b.from == agent && records.contains(&b.seq))
        .filter_map(|b| {
            let other = setting.person(&b.toward)?;
            Some(format!(
                "\n- You felt {} {}: {}",
                change(b.way),
                other.name,
                b.note
            ))
        })
        .collect();
    let mut text = format!(
        "{}\nNow it is {} there and you are at {}.\nYour day, {}:{}{felt}",
        frame(&person.name),
        setting.stamp(life.now),
        place.name,
        date(day),
        done.concat()
    );
    if !open.is_empty() {
        text.push_str("\nStill open:");
        text.push_str(&open);
    }
    Some(note(text, records))
}
