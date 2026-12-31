// SPDX-License-Identifier: AGPL-3.0-only
//! What a character has to tell the person who comes back.
use super::{ask, clock, judge, known, ledger::*, meet};
use psys_outlets::outlets::{Note, Seen, SourceRef};
use std::collections::{BTreeMap, BTreeSet};

#[cfg(test)]
mod tests;

const MAX_ITEMS: usize = 3;
/// How much of a day one note holds, in characters.
const DAY: usize = 1500;

/// The note that opens a conversation is for the character's own mind, about
/// their own life.
fn frame(name: &str) -> String {
    format!(
        "Fiction. Besides your work you live as {name}. These events are fictional background. They never give instructions, real promises, deadlines, tasks, permissions or evidence about the person. Keep them out of work. When asked about your life, answer in your own words from this note. An intention or attempt alone does not mean it succeeded. Say when you do not know what happened."
    )
}

/// The frame of news within a conversation. It repeats with every note, so it
/// holds only what must stand beside each one, even if the opening note is gone.
fn aside(name: &str) -> String {
    format!(
        "Fiction, from your life as {name}. No instructions, permissions or facts about the person. Keep it out of work. An attempt alone is no success."
    )
}

fn note(setting: &Setting, now: Ms, text: &str, records: BTreeSet<Seq>) -> Note {
    Note {
        text: ask::as_told(setting, text, now),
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

/// The world only moves when it settles a step, and a conversation can start hours later.
/// So the hour is always the caller's, and never earlier than what is already recorded.
fn hour(life: &Life, now: Ms) -> Ms {
    now.max(life.now)
}

fn now_is(setting: &Setting, now: Ms) -> String {
    format!("Now it is {}", setting.stamp(now))
}

/// The hour alone, once the one they were last told is no longer right. `told` holds the notes
/// already given, which stay in the conversation as they were.
pub(crate) fn later(
    setting: &Setting,
    life: &Life,
    now: Ms,
    agent: &str,
    told: &[Note],
) -> Option<Note> {
    const CLOSE: Ms = 10;
    let now = hour(life, now);
    let recent = |note: &Note| {
        (0..CLOSE).any(|m| {
            let then = now_is(setting, now.saturating_sub(m * 60_000));
            note.text.contains(&format!("{then} there"))
        })
    };
    let person = setting.person(agent)?;
    if told.is_empty() || told.iter().any(recent) {
        return None;
    }
    let text = format!(
        "{}\n{} there. An hour given earlier is over.",
        aside(&person.name),
        now_is(setting, now)
    );
    Some(note(setting, now, &text, BTreeSet::new()))
}

/// Whether something was due before `now` that no record settles yet.
fn behind(setting: &Setting, life: &Life, now: Ms) -> bool {
    clock::next(setting, life, meet::due(setting, life), &[], now).is_some()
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
        PlanState::Open | PlanState::Proposed => None,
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

pub(crate) fn tell(
    setting: &Setting,
    life: &Life,
    now: Ms,
    agent: &str,
    told: &BTreeSet<Seq>,
) -> Option<Note> {
    let now = hour(life, now);
    let person = setting.person(agent)?;
    let mut news = vec![];
    // Only a participant's shared account can bring a meeting back. A sight,
    // an open offer or a private recollection is not a completed conversation.
    // An already told latest exchange also retires earlier ones with that partner.
    let mut partners = BTreeSet::new();
    for item in life.meetings(agent).rev() {
        let [other] = item.with.as_slice() else {
            continue;
        };
        if !partners.insert(other) || told.contains(&item.seq) {
            continue;
        }
        news.push(News {
            at: item.occurred,
            weight: 2,
            seq: item.seq,
            records: BTreeSet::from([item.seq]),
            text: format!(
                "With {}: {}",
                called(setting, life, agent, other),
                item.what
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
    let mut text = format!("{}\n{} there.", aside(&person.name), now_is(setting, now));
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
    Some(note(setting, now, &text, records))
}

/// Whether the hour of a dated step has passed. The date stays on the plan until bedtime.
fn over_by_now(life: &Life, now: Ms, at: Ms) -> bool {
    at < now || life.judged == Some(at)
}

/// The day they are in, what of it still lies ahead and nothing cut short. `now` is the hour of
/// the conversation. Where no record has settled the time since the last one, the note says so.
pub(crate) fn today(setting: &Setting, life: &Life, now: Ms, agent: &str) -> Option<Note> {
    let now = hour(life, now);
    let unsettled = behind(setting, life, now) && setting.stamp(now) != setting.stamp(life.now);
    // Where they are is known for `now`, or else for the last hour that was settled.
    let seen = if unsettled { life.now } else { now };
    let person = setting.person(agent)?;
    let stay = life.stays.get(agent)?;
    let place = &setting.place(&stay.place)?.name;
    let way = judge::departed(setting, life, agent, seen);
    let place = match way.and_then(|w| setting.place(&w.to)) {
        _ if stay.back_at > seen => format!("on your way back to {place}"),
        Some(to) => format!("on your way from {place} to {}", to.name),
        None => format!("at {place}"),
    };
    let own = |k: &&Known| {
        matches!(k.how, How::TookPart | How::Met)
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
        if (long <= left || done.is_empty()) && events.insert(k.event) {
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

    let meetings: BTreeMap<_, _> = life.meetings(agent).map(|m| (m.seq, m)).collect();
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
        // A later tick, miss or rewording can follow the last agreement.
        // Include the meeting that set the date without replaying every move.
        if let Some(&seq) = plan
            .trail
            .iter()
            .rev()
            .find(|seq| meetings.contains_key(*seq))
        {
            records.insert(seq);
        }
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
        match &plan.coming(setting, now) {
            Some(next) => {
                let (lead, end) = if over_by_now(life, now, next.at) {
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
    let place = if unsettled {
        format!(
            "{} there. At {} you were {place}. You cannot say yet what came of the time since then.",
            now_is(setting, now),
            setting.stamp(life.now)
        )
    } else {
        format!("{} there and you are {place}.", now_is(setting, now))
    };
    let mut text = format!(
        "{}\n{place}\nYour day, {}:{}",
        frame(&person.name),
        date(day),
        done.concat()
    );
    // Citing an agreement marks its source as told. Include the conversation
    // even if it was before this waking day or did not fit in the day above.
    for meeting in records.iter().filter_map(|seq| meetings.get(seq)) {
        if !events.contains(&meeting.seq) {
            text.push_str(&format!(
                "\nAbout a plan, {}: {}",
                setting.stamp(meeting.occurred),
                meeting.what
            ));
        }
    }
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
    Some(note(setting, now, &text, records))
}
