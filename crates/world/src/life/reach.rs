// SPDX-License-Identifier: MIT
//! What a character has to tell the person who comes back.
use super::{ask, judge, known, ledger::*};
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

fn note(setting: &Setting, life: &Life, text: &str, records: BTreeSet<Seq>) -> Note {
    Note {
        text: ask::as_told(setting, text, life.now),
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
    /// The record that made it news.
    seq: Seq,
    records: BTreeSet<Seq>,
    text: String,
}

/// What to call someone, for a note in the mind of `agent`.
fn called<'a>(setting: &'a Setting, life: &Life, agent: &str, other: &str) -> &'a str {
    setting
        .person(other)
        .filter(|_| known::knows_name(setting, life, agent, other))
        .map_or("someone whose name you do not know", |p| &p.name)
}

/// An aim as a sentence of its own.
fn sentence(aim: &str) -> String {
    let stop = if aim.ends_with(char::is_alphanumeric) {
        "."
    } else {
        ""
    };
    format!("{aim}{stop}")
}

/// How weighty it is that a plan came to this, and how to say it. An open one that goes well is no news.
fn status(plan: &Plan) -> Option<(u8, &'static str)> {
    match plan.state {
        PlanState::Open if plan.unanswered.is_some() => Some((1, "Missed step")),
        PlanState::Open => None,
        PlanState::Held => Some((1, "On hold during a gap")),
        PlanState::Done => Some((2, "Completed")),
        PlanState::Failed => Some((2, "Lapsed")),
        PlanState::Dropped => Some((2, "Dropped")),
    }
}

fn ended(setting: &Setting, plan: &Plan) -> String {
    let aim = sentence(&plan.told(setting));
    match (plan.state, &plan.ended) {
        (PlanState::Dropped, Some(why)) => format!("{aim} {why}"),
        _ => aim,
    }
}

/// The records a plan's aim and its present state come from.
fn sources(plan: &Plan) -> impl Iterator<Item = Seq> {
    let ends = [plan.trail.first(), plan.trail.last(), plan.kept.last()];
    ends.into_iter().flatten().copied()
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
            called(setting, life, agent, &bond.toward),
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
            seq: bond.seq,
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
        let Some((weight, status)) = status(plan) else {
            continue;
        };
        news.push(News {
            at: plan.changed,
            weight,
            seq,
            records: sources(plan).collect(),
            text: format!("{status}: {}", ended(setting, plan)),
        });
    }
    if news.is_empty() {
        return None;
    }
    news.sort_by_key(|n| std::cmp::Reverse((setting.day(n.at), n.weight, n.at)));
    let mut text = frame(&person.name);
    let mut records = BTreeSet::new();
    let mut rest: Vec<_> = news.into_iter().enumerate().collect();
    // A record given here counts as told, so everything new it brought is given with it.
    while let Some(i) = rest
        .iter()
        .position(|(n, item)| *n < MAX_ITEMS || records.contains(&item.seq))
    {
        let (_, item) = rest.remove(i);
        let day = date(setting.day(item.at));
        text.push_str(&format!("\n{day} — {}", item.text));
        records.extend(item.records);
    }
    Some(note(setting, life, &text, records))
}

/// Whether the hour of a dated step has passed. The date stays on the plan until bedtime.
fn over_by_now(life: &Life, at: Ms) -> bool {
    at < life.now || life.judged == Some(at)
}

/// The day they are in, what of it still lies ahead and nothing cut short.
pub(crate) fn today(setting: &Setting, life: &Life, agent: &str) -> Option<Note> {
    let person = setting.person(agent)?;
    let stay = life.stays.get(agent)?;
    let place = &setting.place(&stay.place)?.name;
    let way = judge::departed(setting, life, agent, life.now);
    let place = match way.and_then(|w| setting.place(&w.to)) {
        _ if stay.back_at > life.now => format!("on your way back to {place}"),
        Some(to) => format!("on your way from {place} to {}", to.name),
        None => format!("at {place}"),
    };
    let own = |k: &&Known| {
        k.how == How::TookPart
            && !k.what.is_empty()
            && (k.place.is_some() || !k.with.iter().any(|who| who == "person"))
    };
    let mut lived: Vec<_> = life.known.get(agent)?.iter().filter(own).collect();
    lived.sort_by_key(|k| (k.occurred, k.seq));
    // From the last waking after which something happened, however late the night got.
    let last = lived.last()?.occurred;
    let wakings = life.woke.get(agent).map_or(&[][..], Vec::as_slice);
    let woke = wakings.iter().rev().find(|t| **t <= last).copied();
    let since = lived.partition_point(|k| k.occurred < woke.unwrap_or(0));
    let day = setting.day(lived[since].occurred);
    let mut records = BTreeSet::new();
    let mut events = BTreeSet::new();
    let mut left = DAY;
    let mut done = vec![];
    // What they wrote of something later replaces what they had set out to do.
    for k in lived[since..].iter().rev() {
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

    let mine = |p: &&Plan| p.agents.iter().any(|a| a == agent);
    let mut plans: Vec<_> = life.plans.values().filter(mine).collect();
    plans.sort_by_key(|p| p.next.as_ref().map_or(Ms::MAX, |n| n.at));
    let live = |p: &Plan| matches!(p.state, PlanState::Open | PlanState::Held);
    let (mut ahead, mut over): (Vec<_>, Vec<_>) = (vec![], vec![]);
    // A record given here counts as told, so whatever it did to other plans is given with it.
    while let Some(i) = plans.iter().position(|p| {
        let new = status(p).is_some() && p.trail.last().is_some_and(|s| records.contains(s));
        new || (live(p) && ahead.len() < MAX_ITEMS)
    }) {
        let plan = plans.remove(i);
        records.extend(sources(plan));
        if live(plan) {
            ahead.push(plan);
        } else {
            over.push(plan);
        }
    }
    let mut open = String::new();
    for plan in ahead {
        open.push_str(&format!("\n- {}", sentence(&plan.told(setting))));
        for other in plan.agents.iter().filter(|a| *a != agent) {
            let name = called(setting, life, agent, other);
            open.push_str(&format!(" Together with {name}."));
        }
        let kept = plan.kept.last().and_then(|seq| {
            let step = lived.iter().find(|k| k.seq == *seq)?;
            Some(setting.stamp(step.occurred))
        });
        if let Some(when) = kept {
            open.push_str(&format!(" A step of it was done on {when}."));
        }
        if plan.unanswered.is_some() {
            open.push_str(" Its last step did not happen.");
        }
        if plan.state == PlanState::Held {
            open.push_str(" On hold since a gap.");
        }
        match &plan.coming(setting, life.now) {
            Some(next) => {
                let (lead, end) = if over_by_now(life, next.at) {
                    ("It was set for", " That hour is over.")
                } else {
                    ("Next,", "")
                };
                open.push_str(&format!(
                    " {lead} {} at {}: {}{end}",
                    setting.stamp(next.at),
                    setting.place(&next.place).map_or("", |p| &p.name),
                    if end.is_empty() {
                        next.what.clone()
                    } else {
                        sentence(&next.what)
                    }
                ));
            }
            None => open.push_str(" No time is set."),
        }
    }
    let felt: String = life
        .bonds
        .iter()
        .filter(|b| b.from == agent && records.contains(&b.seq))
        .map(|b| {
            format!(
                "\n- {}: You felt {} {}: {}",
                setting.stamp(b.at),
                change(b.way),
                called(setting, life, agent, &b.toward),
                b.note
            )
        })
        .collect();
    let mut text = format!(
        "{}\nNow it is {} there and you are {}.\nYour day, {}:{}{felt}",
        frame(&person.name),
        setting.stamp(life.now),
        place,
        date(day),
        done.concat()
    );
    if !open.is_empty() {
        text.push_str("\nStill open:");
        text.push_str(&open);
    }
    if !over.is_empty() {
        text.push_str("\nNo longer open:");
    }
    for plan in over {
        let how = status(plan).map_or("", |(_, how)| how);
        text.push_str(&format!("\n- {how}: {}", ended(setting, plan)));
    }
    Some(note(setting, life, &text, records))
}
