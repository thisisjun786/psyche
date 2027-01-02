// SPDX-License-Identifier: AGPL-3.0-only
//! What each character knows, how, and since when.
use super::{Entry, ledger::*, meet};
use crate::draw::memory;
use serde_json::{Value, json};
use std::collections::BTreeSet;

impl Known {
    fn direct(seq: Seq, at: Ms, what: &str) -> Self {
        Self {
            seq,
            event: seq,
            how: How::TookPart,
            occurred: at,
            learned: at,
            place: None,
            with: vec![],
            what: what.into(),
        }
    }
}

fn history<'a>(life: &'a Life, agent: &str) -> &'a [Known] {
    life.known.get(agent).map_or(&[], Vec::as_slice)
}

impl Life {
    /// Committed, shared accounts visible to a participant, in record order.
    /// The host can pass each original to Moirai as fiction under that character.
    /// No turn in progress, hearsay, private words or failed attempt qualifies.
    pub fn meetings(&self, agent: &str) -> impl DoubleEndedIterator<Item = &Known> {
        history(self, agent)
            .iter()
            .filter(|k| k.how == How::Met && !k.what.is_empty())
    }
}

fn original(life: &Life, agent: &str, seq: Seq) -> Option<(Seq, Ms)> {
    let items = history(life, agent);
    items
        .iter()
        .find(|k| k.event == seq)
        .or_else(|| items.iter().find(|k| k.seq == seq))
        .map(|k| (k.event, k.occurred))
}

pub(super) fn apply(life: &mut Life, setting: &Setting, entry: &Entry<'_>) {
    for (agent, item) in learned(life, setting, entry) {
        life.known.entry(agent).or_default().push(item);
    }
    day_so_far(life, setting, entry);
}

/// What a record teaches, and whom.
fn learned(life: &Life, setting: &Setting, entry: &Entry<'_>) -> Vec<(AgentId, Known)> {
    let seq = entry.seq;
    let mut learned = vec![];
    let mut add = |agent: &str, item: Known| {
        if setting.person(agent).is_some() {
            learned.push((agent.into(), item));
        }
    };
    match entry.body {
        Body::Tick(tick) => {
            for v in &tick.verdicts {
                let mut item = Known::direct(seq, tick.at, &v.attempt.what);
                item.place = Some(v.attempt.place.clone());
                if v.result == Outcome::Went {
                    for sight in &tick.sights {
                        if sight.place == v.attempt.place && sight.agents.contains(&v.agent) {
                            for other in sight.agents.iter().filter(|a| *a != &v.agent) {
                                item.with.push(other.clone());
                                add(
                                    other,
                                    Known {
                                        how: How::Saw,
                                        with: vec![v.agent.clone()],
                                        // What was meant for someone absent was never seen done.
                                        what: if v.missed.is_empty() {
                                            item.what.clone()
                                        } else {
                                            String::new()
                                        },
                                        ..item.clone()
                                    },
                                );
                            }
                        }
                    }
                    // The attempt was written as if they would be there.
                    if !v.missed.is_empty() {
                        item.what = format!(
                            "Did not find {} there. Had set out to: {}",
                            v.missed.join(", "),
                            item.what
                        );
                    }
                } else {
                    item.what = format!("{:?}: {}", v.result, item.what);
                }
                add(&v.agent, item);
            }
        }
        Body::Chat(chat) => {
            let mut item = Known::direct(seq, chat.at, chat.what.as_deref().unwrap_or_default());
            item.how = How::Met;
            item.place = Some(chat.encounter.place.clone());
            for agent in &chat.encounter.agents {
                item.with = chat
                    .encounter
                    .agents
                    .iter()
                    .filter(|a| *a != agent)
                    .cloned()
                    .collect();
                add(agent, item.clone());
            }
        }
        Body::Close(close) => {
            let open = life
                .meeting
                .as_ref()
                .map(|m| &m.open)
                .filter(|o| o.meeting == close.meeting);
            let agents: Vec<_> = match open {
                Some(o) => o.encounter.people().cloned().collect(),
                None => close.sides.iter().map(|s| s.agent.clone()).collect(),
            };
            for agent in &agents {
                let side = close.sides.iter().find(|s| s.agent == *agent);
                let mut item =
                    Known::direct(seq, close.at, close.what.as_deref().unwrap_or_default());
                item.how = How::Met;
                item.place = open.map(|o| o.encounter.place.clone());
                item.with = agents.iter().filter(|a| *a != agent).cloned().collect();
                add(agent, item);
                for heard in side.into_iter().flat_map(|s| &s.heard) {
                    if let Some((event, occurred)) = original(life, &heard.from, heard.about) {
                        add(
                            agent,
                            Known {
                                event,
                                occurred,
                                how: How::Heard {
                                    from: heard.from.clone(),
                                    about: heard.about,
                                },
                                with: vec![heard.from.clone()],
                                ..Known::direct(seq, close.at, &heard.text)
                            },
                        );
                    }
                }
            }
        }
        Body::Sleep(sleep) => {
            for went in &sleep.went {
                if let Some((event, occurred)) = original(life, &sleep.agent, went.tick) {
                    add(
                        &sleep.agent,
                        Known {
                            event,
                            occurred,
                            ..Known::direct(seq, sleep.at, &went.text)
                        },
                    );
                }
            }
            add(
                &sleep.agent,
                Known {
                    how: How::Summary,
                    ..Known::direct(seq, sleep.at, sleep.summary.as_deref().unwrap_or_default())
                },
            );
        }
        Body::In(words) => {
            for agent in &words.to {
                add(
                    agent,
                    Known {
                        how: How::Told {
                            by: words.author.clone(),
                        },
                        learned: words.at.max(entry.at),
                        ..Known::direct(seq, words.at, &words.text)
                    },
                );
            }
        }
        Body::Talked(t) => add(
            &t.agent,
            Known {
                with: vec!["person".into()],
                ..Known::direct(seq, t.until, "Talked with the person.")
            },
        ),
        Body::Wake(wake) => {
            for id in &wake.read {
                if let Some(post) = life.posts.get(id) {
                    add(
                        &wake.agent,
                        Known {
                            event: *id,
                            occurred: post.at,
                            how: How::Read {
                                author: post.author.clone(),
                            },
                            ..Known::direct(seq, wake.at, &post.text)
                        },
                    );
                }
            }
            changes(setting, life, seq, (&wake.agent, wake.at, &wake.plans), add);
        }
        Body::Rethink(r) => changes(setting, life, seq, (&r.agent, r.at, &r.plans), add),
        Body::Turn(_) | Body::Open(_) | Body::Gap(_) => {}
    }
    learned
}

fn day_so_far(life: &mut Life, setting: &Setting, entry: &Entry<'_>) {
    match entry.body {
        Body::Wake(wake) => {
            life.today.insert(wake.agent.clone(), Today::default());
            let woke = life.woke.entry(wake.agent.clone()).or_default();
            woke.push(wake.at);
        }
        Body::Gap(_) => life.today.clear(),
        Body::Tick(tick) => {
            for v in &tick.verdicts {
                let day = life.today.entry(v.agent.clone()).or_default();
                day.ticks.push((entry.seq, v.clone()));
            }
        }
        Body::Chat(_) | Body::Close(_) => {
            for (agent, items) in &life.known {
                let shared = items
                    .iter()
                    .rev()
                    .take_while(|k| k.seq == entry.seq)
                    .find(|k| k.how == How::Met);
                if let Some(shared) = shared {
                    let day = life.today.entry(agent.clone()).or_default();
                    day.meetings.push(shared.clone());
                }
            }
            if let Body::Close(close) = entry.body {
                for side in &close.sides {
                    let day = life.today.entry(side.agent.clone()).or_default();
                    day.told.extend_from_slice(&side.told);
                }
                remember_told(life, setting, close);
            }
        }
        _ => {}
    }
}

/// Keeps what each said for their next talk with the same person, and with nobody else.
fn remember_told(life: &mut Life, setting: &Setting, close: &Close) {
    const TALKS: usize = 3;
    let running = life.meeting.as_ref();
    // What is said in front of several people belongs to no talk between two of them.
    let Some(r) = running.filter(|r| r.open.meeting == close.meeting && !r.open.encounter.group())
    else {
        return;
    };
    // The notes may hold what a line said that was taken back since. It leaves a gap, or a talk
    // that has not come to its end.
    let ended = matches!(meet::due(setting, life), Some(Due::Close { .. }));
    if !ended || r.turns.iter().zip(1..).any(|(t, n)| t.n != n) {
        return;
    }
    let [a, b] = &r.open.encounter.agents;
    for side in close.sides.iter().filter(|s| !s.told.is_empty()) {
        let other = if side.agent == *a { b } else { a };
        let from = life.told.entry(side.agent.clone()).or_default();
        let talks = from.entry(other.clone()).or_default();
        talks.push(Told {
            at: close.at,
            told: side.told.clone(),
        });
        talks.drain(..talks.len().saturating_sub(TALKS));
    }
}

/// What `agent` told `other` in their last talks, oldest first and the newest within a limit.
/// Until the two have talked, nothing that holds a secret of theirs is shown.
pub(super) fn told(setting: &Setting, life: &Life, agent: &str, other: &str) -> Vec<Told> {
    const ITEMS: usize = 16;
    const BYTES: usize = 4096;
    let closed = !have_talked(life, agent, other);
    let secrets = setting.person(agent).map_or(&[][..], |p| &p.secrets);
    let secrets: Vec<_> = secrets.iter().map(String::as_str).collect();
    let (mut items, mut bytes) = (ITEMS, BYTES);
    let mut shown = vec![];
    let talks = life.told.get(agent).and_then(|to| to.get(other));
    for talk in talks.into_iter().flatten().rev() {
        let mut lines = vec![];
        for line in talk.told.iter().rev() {
            if closed && memory::holds(line, &secrets) {
                continue;
            }
            if items == 0 || line.len() > bytes {
                break;
            }
            items -= 1;
            bytes -= line.len();
            lines.push(line.clone());
        }
        lines.reverse();
        if !lines.is_empty() {
            shown.push(Told {
                at: talk.at,
                told: lines,
            });
        }
    }
    shown.reverse();
    shown
}

fn changes(
    setting: &Setting,
    life: &Life,
    seq: Seq,
    (agent, at, moves): (&AgentId, Ms, &[PlanMove]),
    mut add: impl FnMut(&str, Known),
) {
    for change in moves {
        let (id, what) = match change {
            PlanMove::Next { plan, next } => (
                plan,
                format!(
                    "Moved to {} at {}: {}",
                    next.place,
                    setting.stamp(next.at),
                    next.what
                ),
            ),
            PlanMove::Drop { plan, why } => (plan, format!("Dropped: {why}")),
            PlanMove::New { .. } | PlanMove::Worded { .. } | PlanMove::Done { .. } => continue,
        };
        if let Some(plan) = life.plans.get(id).filter(|p| p.agents.contains(agent)) {
            for other in plan.agents.iter().filter(|a| *a != agent) {
                add(
                    other,
                    Known {
                        how: How::Heard {
                            from: agent.clone(),
                            about: seq,
                        },
                        with: vec![agent.clone()],
                        ..Known::direct(seq, at, &format!("{}: {what}", plan.told(setting)))
                    },
                );
            }
        }
    }
}

// At most 128 recent items, keeping newest details ahead of older summaries.
const LIMIT: usize = 128;
/// Of those, the talks that still bind someone, however long ago they were.
const OWED: usize = 16;

/// The talks behind what is still open for `agent`: an agreement neither kept nor let go, or a
/// matter they hold. Once it is settled, the talk is as old as any other.
fn owed(life: &Life, agent: &str) -> BTreeSet<Seq> {
    let plans = life.plans.values().filter(|p| p.active_for(agent));
    let matters = life.matters.values();
    let open = matters.filter(|m| m.of == agent && m.settled.is_none());
    let records: BTreeSet<_> = plans
        .flat_map(|p| p.trail.iter().copied())
        .chain(open.map(|m| m.opened))
        .collect();
    let talks = history(life, agent).iter().rev();
    talks
        .filter(|k| k.how == How::Met && !k.what.is_empty() && records.contains(&k.seq))
        .map(|k| k.seq)
        .take(OWED)
        .collect()
}

pub(super) fn brief(setting: &Setting, life: &Life, agent: &str) -> Value {
    let always = setting.person(agent).map_or(&[][..], |c| &c.knows);
    json!({"always": always, "recent": recent(life, agent)})
}

/// A single reconsideration can be triggered by many simultaneous letters.
/// Keep all original records and show the newest details within the brief's limit.
pub(super) fn news<'a>(life: &'a Life, agent: &str, about: &[Seq]) -> Vec<&'a Known> {
    let mut shown: Vec<_> = history(life, agent)
        .iter()
        .rev()
        .filter(|k| about.contains(&k.seq))
        .take(LIMIT)
        .collect();
    shown.reverse();
    shown
}

pub(super) fn recent<'a>(life: &'a Life, agent: &str) -> Vec<&'a Known> {
    let owed = owed(life, agent);
    let mut room = LIMIT - owed.len();
    let mut recent = Vec::new();
    let mut days = usize::from(life.days.get(agent).is_some_and(|d| d.awake));
    for item in history(life, agent).iter().rev() {
        if item.how == How::Met && owed.contains(&item.seq) {
            recent.push(item);
            continue;
        }
        if item.how == How::Summary {
            days += 1;
        } else if days > 2 {
            continue;
        }
        if room > 0 {
            room -= 1;
            recent.push(item);
        }
    }
    recent.reverse();
    recent
}

/// Where and when `agent` last was with `other` or saw them.
pub(super) fn seen(life: &Life, agent: &str, other: &str) -> Option<(Ms, PlaceId)> {
    history(life, agent)
        .iter()
        .rev()
        .filter(|k| {
            matches!(k.how, How::TookPart | How::Met | How::Saw)
                && k.with.iter().any(|a| a == other)
        })
        .find_map(|k| Some((k.occurred, k.place.clone()?)))
}

/// Whether `agent` can tell who `other` is: from before, from hearing them speak or
/// from words of theirs. Seeing them, or agreeing on something with a nod, does not do.
pub(super) fn knows_name(setting: &Setting, life: &Life, agent: &str, other: &str) -> bool {
    setting.ties.iter().any(|t| {
        (t.from == agent && t.toward == other) || (t.from == other && t.toward == agent)
    }) || life.met.contains(&(agent.into(), other.into()))
        || history(life, agent).iter().any(|k| {
            matches!(&k.how, How::Heard { from, .. } | How::Read { author: from } if from == other)
        })
}

/// Whether the two have ever heard each other speak in a talk of their own.
pub(super) fn have_talked(life: &Life, a: &str, b: &str) -> bool {
    let heard = |x: &str, y: &str| life.met.contains(&(x.into(), y.into()));
    heard(a, b) && heard(b, a)
}

/// What nobody else in the cast knows from before, secrets apart.
pub(super) fn alone<'a>(setting: &'a Setting, who: &'a Character) -> Vec<&'a String> {
    let others = setting.cast.iter().filter(|c| c.id != who.id);
    let shared: BTreeSet<_> = others
        .flat_map(|c| c.knows.iter().chain(&c.secrets))
        .collect();
    who.knows.iter().filter(|k| !shared.contains(k)).collect()
}

/// Words by which a line of `knows` says of itself that it is not for others.
/// Only telling someone counts: "can't tell" and "was not told" are ordinary.
const KEPT: [&str; 43] = [
    "secret",
    "secrets",
    "secretly",
    "private",
    "privately",
    "in confidence",
    "confidential",
    "hidden",
    "hide",
    "hides",
    "hiding",
    "hid",
    "untold",
    "unsaid",
    "ashamed",
    "shame",
    "shameful",
    "never told",
    "must never tell",
    "must not tell",
    "mustn't tell",
    "will never tell",
    "will not tell",
    "won't tell",
    "did not tell",
    "didn't tell",
    "has not told",
    "hasn't told",
    "have not told",
    "haven't told",
    "had not told",
    "hadn't told",
    "told nobody",
    "told no one",
    "nobody knows",
    "nobody else knows",
    "no one knows",
    "no one else knows",
    // The same in Korean: a secret, hiding (three forms) and "nobody knows".
    "\u{be44}\u{bc00}",
    "\u{c228}\u{ae30}",
    "\u{c228}\u{ae34}",
    "\u{c228}\u{acbc}",
    "\u{c544}\u{bb34}\u{b3c4} \u{baa8}\u{b974}",
];

/// Whether a text says of itself that it is not for others.
fn confided(text: &str) -> bool {
    KEPT.iter().any(|mark| memory::holds(text, &[mark]))
}

/// The part of [`alone`] to keep from others: what says so itself or holds part of a secret.
/// That nobody else knows a thing yet does not make it private.
pub(super) fn kept_back<'a>(setting: &'a Setting, who: &'a Character) -> Vec<&'a String> {
    // Each on its own: given together, the end of one and the start of the next also match.
    let holds = |k: &str, secret: &String| memory::holds(k, &[secret]);
    let mut kept = alone(setting, who);
    kept.retain(|k| confided(k) || who.secrets.iter().any(|secret| holds(k, secret)));
    kept
}

pub(super) fn knows(life: &Life, agent: &str, seq: Seq) -> bool {
    history(life, agent)
        .iter()
        .any(|k| k.seq == seq || k.event == seq)
}

#[cfg(test)]
mod tests;
