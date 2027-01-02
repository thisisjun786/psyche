// SPDX-License-Identifier: AGPL-3.0-only
//! An exchange between two characters, spoken turn by turn or told in one step.
mod answers;
mod order;
mod requests;
mod schema;
#[cfg(test)]
mod tests;

use super::{Entry, clock, ledger::*};
use crate::voices::Minds;
use psys_outlets::run::{Asked, Runs, WorkerError};

const TURN_MS: Ms = 30_000;

/// Talks end on a whole minute, the finest time a character is told or can name.
fn ends(at: Ms, turns: u32) -> Ms {
    at.saturating_add(
        TURN_MS
            .saturating_mul(turns.into())
            .next_multiple_of(60_000),
    )
}

pub(super) fn apply(life: &mut Life, setting: &Setting, entry: &Entry<'_>) {
    match entry.body {
        Body::Tick(tick) => life
            .waiting
            .extend(tick.encounters.iter().cloned().map(|e| (tick.at, e))),
        Body::Open(o)
            if life.meeting.is_none()
                && (!o.held || o.encounter.why != Meaning::Everyday)
                && pending(life, o.at, &o.encounter, &o.meeting) =>
        {
            life.waiting.remove(0);
            if o.held {
                life.meeting = Some(Running {
                    open: o.clone(),
                    turns: vec![],
                    records: vec![],
                });
            }
        }
        Body::Chat(c)
            if life.meeting.is_none()
                && c.encounter.why == Meaning::Everyday
                && pending(life, c.at, &c.encounter, &c.meeting) =>
        {
            life.waiting.remove(0);
            life.ended = Some(Finished {
                meeting: c.meeting.clone(),
                agents: c.encounter.people().cloned().collect(),
                record: entry.seq,
                what: c.what.clone(),
                spoke: vec![],
                took: vec![],
                held: false,
            });
        }
        Body::Turn(t) => {
            if let Some(Due::Turn { meeting, n, agent }) = due(setting, life)
                && meeting == t.meeting
                && let Some(r) = &mut life.meeting
                && (n == t.n && agent == t.agent
                    // Once a line is taken back, the order of a group could come out another way.
                    || (n < t.n || n == t.n && r.open.encounter.group())
                        && r.open.encounter.people().any(|id| *id == t.agent))
            {
                r.turns.push(t.clone());
                r.records.push(entry.seq);
            }
        }
        Body::Close(c) => {
            let running = life
                .meeting
                .take_if(|r| r.open.meeting == c.meeting && r.open.at == c.at);
            if let Some(running) = running {
                let spoke = |side: &Side| Some((side.agent.clone(), side.spoke.clone()?));
                let took = |side: &Side| Some((side.agent.clone(), side.took.clone()?));
                life.ended = Some(Finished {
                    meeting: c.meeting.clone(),
                    agents: running.open.encounter.people().cloned().collect(),
                    record: entry.seq,
                    what: c.what.clone(),
                    spoke: c.sides.iter().filter_map(spoke).collect(),
                    took: c.sides.iter().filter_map(took).collect(),
                    held: true,
                });
            }
        }
        Body::Open(_)
        | Body::Chat(_)
        | Body::Wake(_)
        | Body::Rethink(_)
        | Body::Sleep(_)
        | Body::In(_)
        | Body::Talked(_)
        | Body::Gap(_) => {}
    }
}

fn pending(life: &Life, at: Ms, encounter: &Encounter, meeting: &str) -> bool {
    // Someone who was to join can be talking elsewhere by the time it opens.
    let same = |e: &Encounter| {
        let joined = e.joined.iter().filter(|id| encounter.joined.contains(id));
        let joined = joined.cloned().collect();
        Encounter {
            joined,
            ..e.clone()
        } == *encounter
    };
    life.waiting
        .first()
        .is_some_and(|(time, e)| *time == at && same(e))
        && meeting_id(at, encounter) == meeting
}

pub(super) fn open(
    _setting: &Setting,
    life: &Life,
    at: Ms,
    encounter: &Encounter,
    talking: &[AgentId],
) -> Open {
    let mut here = encounter.clone();
    here.joined.retain(|id| !talking.contains(id));
    Open {
        meeting: meeting_id(at, encounter),
        at,
        encounter: here,
        held: life.meeting.is_none() && !encounter.agents.iter().any(|a| talking.contains(a)),
    }
}

fn first(life: &Life, o: &Open) -> usize {
    let pair = &o.encounter.agents;
    if let Some(i) = pair
        .iter()
        .position(|a| Some(a) == o.encounter.sought_by.as_ref())
    {
        return i;
    }
    (0..2)
        .find(|&i| {
            life.matters
                .values()
                .any(|m| m.of == pair[i] && m.toward == pair[1 - i] && m.settled.is_none())
        })
        .unwrap_or_default()
}

/// The number of the last line. Lines taken back leave a gap before it.
fn last(r: &Running) -> u32 {
    r.turns.last().map_or(0, |t| t.n)
}

fn ending(setting: &Setting, r: &Running) -> Option<Ending> {
    if r.open.encounter.group() {
        return order::ending(setting, r);
    }
    match r.turns.as_slice() {
        [.., a, b] if a.words.is_none() && b.words.is_none() && b.n == a.n + 1 => {
            Some(Ending::Silent)
        }
        [.., a, _] if a.words.as_ref().is_some_and(|w| w.leaves) => Some(Ending::Left),
        _ if last(r) >= setting.rules.turns => Some(Ending::Limit),
        _ => None,
    }
}

pub(super) fn due(setting: &Setting, life: &Life) -> Option<Due> {
    if let Some(r) = &life.meeting {
        let meeting = r.open.meeting.clone();
        if ending(setting, r).is_some() {
            return Some(Due::Close { meeting });
        }
        let pair = &r.open.encounter.agents;
        if r.open.encounter.group() && !r.turns.is_empty() {
            return Some(Due::Turn {
                n: last(r).checked_add(1)?,
                agent: order::next(setting, r)?,
                meeting,
            });
        }
        let i = r
            .turns
            .last()
            .map_or_else(|| first(life, &r.open), |t| usize::from(t.agent == pair[0]));
        return Some(Due::Turn {
            meeting,
            n: last(r).checked_add(1)?,
            agent: pair[i].clone(),
        });
    }
    let (at, encounter) = life.waiting.first()?.clone();
    Some(match encounter.why {
        Meaning::Everyday => Due::Chat { at, encounter },
        Meaning::Sought | Meaning::First | Meaning::Unsettled => Due::Open { at, encounter },
    })
}

pub(super) fn ask(
    setting: &Setting,
    life: &Life,
    step: &Due,
    minds: &Minds,
) -> Result<Runs, WorkerError> {
    requests::runs(setting, life, step, minds)
}

/// What the two leave with, at the times it can happen.
fn agreed(setting: &Setting, life: &Life, r: &Running, until: Ms) -> Vec<Offer> {
    let mut agreed = answers::agreements(&r.turns);
    for offer in &mut agreed {
        offer.next = offer.next.as_ref().map(|n| soonest(setting, r, until, n));
        // A time at which one of them sleeps is no time yet. The plan stays.
        let pair = &r.open.encounter.agents;
        offer.next.take_if(|n| {
            !pair
                .iter()
                .all(|a| clock::up_for(setting, life, a, until, n))
        });
    }
    agreed.retain(|o| o.plan.is_none() || o.over || o.next.is_some());
    // Agreed on twice, it is still one thing to do.
    let mut once: Vec<Offer> = Vec::new();
    for offer in agreed {
        if !once.contains(&offer) {
            once.push(offer);
        }
    }
    once
}

/// The step as it stands when the talk is over. Nobody can set out before that, so
/// "right now" means as soon as they can be there.
fn soonest(setting: &Setting, r: &Running, until: Ms, next: &Next) -> Next {
    let way = setting.travel(&r.open.encounter.place, &next.place);
    Next {
        at: next.at.max(until.saturating_add(way)),
        ..next.clone()
    }
}

/// What a talk leaves behind, as far as its lines are still there. Each offer comes with its
/// number in the record.
#[derive(Default)]
pub(super) struct Terms {
    pub standing: Vec<(usize, Offer)>,
    pub proposed: Vec<(usize, Offer)>,
}

pub(super) fn terms(setting: &Setting, life: &Life, close: &Close) -> Terms {
    Terms {
        standing: standing(setting, life, close),
        proposed: proposed(life, close),
    }
}

/// What they agreed on in lines that are still there, in the order they agreed on it. Without
/// the last word about a plan the one before it counts.
fn standing(setting: &Setting, life: &Life, close: &Close) -> Vec<(usize, Offer)> {
    let recorded = close.agreed.iter().cloned().enumerate();
    let running = life.meeting.as_ref();
    let Some(r) = running.filter(|r| r.open.meeting == close.meeting) else {
        return recorded.collect();
    };
    let said = answers::agreements(&r.turns);
    let mut kept: Vec<_> = recorded
        .filter_map(|(n, offer)| Some((stands(setting, r, close, &said, &offer)?, n, offer)))
        .collect();
    for offer in agreed(setting, life, r, close.until) {
        if offer.plan.is_some()
            && kept.iter().all(|(_, _, k)| k.plan != offer.plan)
            && let Some(place) = said.iter().position(|o| o.plan == offer.plan)
        {
            kept.push((place, close.agreed.len(), offer));
        }
    }
    kept.sort_by_key(|(place, ..)| *place);
    kept.into_iter().map(|(_, n, offer)| (n, offer)).collect()
}

/// What was put forward to or by a guest in lines that are still there, and not accepted.
fn proposed(life: &Life, close: &Close) -> Vec<(usize, Offer)> {
    let running = life.meeting.as_ref();
    let running = running.filter(|r| r.open.meeting == close.meeting);
    let there = |o: &Offer| match (running, &o.basis) {
        (Some(r), Some(basis)) => rests(r, basis).is_some(),
        _ => true,
    };
    let offers = close.proposed.iter().cloned().enumerate();
    offers.filter(|(_, o)| there(o)).collect()
}

/// Where the line of an offer in a guest's talk is, if it and the yes to it are there.
fn rests(r: &Running, basis: &Basis) -> Option<usize> {
    let place = |n: u32| r.turns.iter().position(|t| t.n == n && t.words.is_some());
    basis.yes.is_none_or(|n| place(n).is_some()).then_some(())?;
    place(basis.line)
}

/// Whether one of the two is spoken for from outside. A guest can only say yes in plain words.
fn with_guest(setting: &Setting, r: &Running) -> bool {
    let mut pair = r.open.encounter.agents.iter();
    pair.any(|id| setting.person(id).is_some_and(|p| p.outside))
}

/// Where in what they said this agreement still is, if its lines are there.
fn stands(
    setting: &Setting,
    r: &Running,
    close: &Close,
    said: &[Offer],
    offer: &Offer,
) -> Option<usize> {
    if let Some(basis) = &offer.basis {
        return rests(r, basis);
    }
    let same = |a: &Offer, b: &Offer| (&a.plan, &a.aim, a.over) == (&b.plan, &b.aim, b.over);
    let dated = |said: &Offer, kept: &Offer| {
        same(said, kept)
            && said.next.as_ref().is_some_and(|n| {
                Some(n) == kept.next.as_ref()
                    || Some(soonest(setting, r, close.until, n)) == kept.next
            })
    };
    // A time that could not be was left out. Those lines are the ones no kept date answers to.
    let undated = |said: &Offer| {
        offer.next.is_none() && same(said, offer) && !close.agreed.iter().any(|k| dated(said, k))
    };
    said.iter().position(|o| dated(o, offer) || undated(o))
}

fn close(setting: &Setting, life: &Life, r: &Running) -> Close {
    let at = r.open.at;
    let until = ends(at, last(r));
    Close {
        meeting: r.open.meeting.clone(),
        at,
        until,
        ending: ending(setting, r).unwrap_or(Ending::Limit),
        what: None,
        agreed: agreed(setting, life, r, until),
        proposed: vec![],
        joined: r.open.encounter.joined.clone(),
        sides: vec![],
    }
}

pub(super) fn give_up(setting: &Setting, life: &Life, step: &Due) -> Body {
    match step {
        Due::Chat { at, encounter } => Body::Chat(Chat {
            meeting: meeting_id(*at, encounter),
            at: *at,
            until: ends(*at, 1),
            encounter: encounter.clone(),
            what: None,
        }),
        Due::Open { at, encounter } => Body::Open(open(setting, life, *at, encounter, &[])),
        Due::Turn { meeting, n, agent } => Body::Turn(Turn {
            meeting: meeting.clone(),
            n: *n,
            agent: agent.clone(),
            words: None,
        }),
        Due::Close { meeting } => life
            .meeting
            .as_ref()
            .filter(|r| r.open.meeting == *meeting)
            .map_or_else(
                || {
                    Body::Close(Close {
                        meeting: meeting.clone(),
                        at: life.now,
                        until: life.now,
                        ending: Ending::Silent,
                        what: None,
                        agreed: vec![],
                        proposed: vec![],
                        joined: vec![],
                        sides: vec![],
                    })
                },
                |r| Body::Close(close(setting, life, r)),
            ),
        _ => Body::Gap(Gap {
            from: life.now,
            to: life.now,
        }),
    }
}

pub(super) fn read(
    setting: &Setting,
    life: &Life,
    step: &Due,
    asked: &[Asked<'_>],
) -> Result<Body, WorkerError> {
    if due(setting, life).as_ref() != Some(step) {
        return Err(WorkerError("stale meeting step".into()));
    }
    let mut body = give_up(setting, life, step);
    match (&mut body, asked, &life.meeting) {
        (Body::Chat(chat), [one], _) => chat.what = Some(answers::what(one)?),
        (Body::Open(_), [], _) => {}
        (Body::Turn(t), [one], Some(r)) => {
            t.words = Some(answers::words(setting, life, r, &t.agent, one)?)
        }
        (Body::Close(_), [], Some(r)) if !spoken(r) => {}
        (Body::Close(c), [witness, sides @ ..], Some(r)) if spoken(r) => {
            let own = |id: &AgentId| setting.person(id).is_some_and(|p| !p.outside);
            let minds: Vec<_> = r.open.encounter.people().filter(|id| own(id)).collect();
            if minds.len() != sides.len() {
                return Err(WorkerError("wrong answers for meeting".into()));
            }
            c.what = Some(answers::what(witness)?);
            if with_guest(setting, r) {
                let (agreed, proposed) = answers::terms(setting, life, r, witness)?;
                c.agreed.extend(agreed);
                c.proposed = proposed;
            }
            c.sides = minds
                .into_iter()
                .zip(sides)
                .map(|(id, side)| answers::side(setting, life, r, id, side))
                .collect::<Result<_, _>>()?;
        }
        _ => return Err(WorkerError("wrong answers for meeting".into())),
    }
    Ok(body)
}

pub(super) fn spoken(r: &Running) -> bool {
    r.turns.iter().any(|t| t.words.is_some())
}
