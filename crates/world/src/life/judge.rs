// SPDX-License-Identifier: AGPL-3.0-only
//! Where an attempt ends up. Code decides time, place and presence.
use super::{Entry, ledger::*};
use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Range,
};

fn pairs(agents: &[AgentId]) -> impl Iterator<Item = (&AgentId, &AgentId)> {
    agents
        .iter()
        .enumerate()
        .flat_map(|(i, a)| agents[i + 1..].iter().map(move |b| (a.min(b), a.max(b))))
}

fn home(life: &mut Life, person: &Character, from: Ms) {
    life.stays.insert(
        person.id.clone(),
        Stay {
            place: person.home.clone(),
            what: None,
            from,
            busy_until: from,
            talk_until: from,
            back_at: 0,
            heading: None,
            plan: None,
        },
    );
}

fn together(life: &mut Life, encounter: &Encounter, at: Ms, until: Ms) {
    for agent in encounter.people() {
        let stay = life.stays.entry(agent.clone()).or_insert_with(|| Stay {
            place: encounter.place.clone(),
            what: None,
            from: at,
            busy_until: until,
            talk_until: until,
            back_at: 0,
            heading: None,
            plan: None,
        });
        if stay.place != encounter.place {
            stay.place.clone_from(&encounter.place);
            stay.what = None;
            stay.plan = None;
            stay.from = at;
        }
        stay.busy_until = stay.busy_until.max(until);
        stay.talk_until = stay.talk_until.max(until);
    }
}

pub(super) fn apply(life: &mut Life, setting: &Setting, entry: &Entry<'_>) {
    match entry.body {
        Body::Wake(wake) => {
            if let Some(person) = setting.person(&wake.agent) {
                home(life, person, wake.at);
            }
        }
        Body::Sleep(sleep) => {
            if let Some(person) = setting.person(&sleep.agent) {
                home(life, person, sleep.at);
            }
        }
        Body::Gap(gap) => {
            for person in setting.cast.iter().filter(|p| !p.outside) {
                home(life, person, gap.to);
            }
        }
        Body::Tick(tick) => {
            for v in &tick.verdicts {
                if v.result == Outcome::Went {
                    life.stays.insert(
                        v.agent.clone(),
                        Stay {
                            place: v.attempt.place.clone(),
                            what: v.missed.is_empty().then(|| v.attempt.what.clone()),
                            from: tick.at,
                            busy_until: v.attempt.until,
                            talk_until: tick.at,
                            back_at: 0,
                            heading: None,
                            plan: v.attempt.plan.clone(),
                        },
                    );
                }
            }
        }
        Body::Chat(chat) => {
            let [a, b] = &chat.encounter.agents;
            life.chatted.insert(format!("{a}+{b}"), chat.at);
            together(life, &chat.encounter, chat.at, chat.until);
        }
        Body::Open(open) => {
            if open.held {
                let people: Vec<_> = open.encounter.people().cloned().collect();
                for (a, b) in pairs(&people) {
                    life.chatted.insert(format!("{a}+{b}"), open.at);
                }
                together(life, &open.encounter, open.at, open.at);
            }
        }
        Body::Close(close) => {
            if let Some(running) = &life.meeting
                && running.open.held
                && running.open.meeting == close.meeting
            {
                let Open { at, encounter, .. } = running.open.clone();
                // Whoever hears the other speak knows them from then on.
                for t in &running.turns {
                    if t.words.as_ref().is_some_and(|w| !w.say.trim().is_empty()) {
                        for other in encounter.others(&t.agent) {
                            life.met.insert((other.clone(), t.agent.clone()));
                        }
                    }
                }
                together(life, &encounter, at, close.until);
            }
        }
        // Whoever thinks again may drop what they are in the middle of, but not a talk.
        Body::Rethink(r) => {
            if let Some(stay) = life.stays.get_mut(&r.agent) {
                stay.busy_until = stay.busy_until.min(r.at).max(stay.talk_until);
            }
        }
        Body::Turn(_) | Body::In(_) | Body::Talked(_) => {}
    }
}

/// The first minute in the interval at which the doors are closed.
fn closed_at(setting: &Setting, place: &Place, at: Ms, until: Ms) -> Option<Ms> {
    if until <= at || place.open.is_empty() {
        return None;
    }
    // Check every touched local minute, at most one complete repeating day.
    let start = at / 60_000;
    let last = (until - 1) / 60_000 - start;
    (0..=last.min(1439))
        .map(|offset| (start + offset) * 60_000)
        .find(|&at| {
            let minute = setting.minute(at);
            !place.open.iter().any(|&(from, to)| {
                if from > to {
                    minute >= from || minute < to
                } else {
                    (from..to).contains(&minute)
                }
            })
        })
}

/// Closing can cut time added by the clock. A visit originally written across
/// closed hours, or one that starts at a closed door, still gets its verdict.
pub(super) fn trim_at_closing(
    setting: &Setting,
    attempt: &mut Attempt,
    requested: Option<Range<Ms>>,
) {
    if let Some(place) = setting.place(&attempt.place)
        && let Some(end) = closed_at(setting, place, attempt.at, attempt.until)
        && end > attempt.at
        && requested.is_none_or(|r| closed_at(setting, place, r.start, r.end).is_none())
    {
        attempt.until = end;
    }
}

/// The hour of a dated step is ours, not the character's: closing time ends it.
fn clipped(setting: &Setting, attempt: &Attempt) -> Attempt {
    let mut attempt = attempt.clone();
    if attempt.plan.is_some() {
        trim_at_closing(setting, &mut attempt, None);
    }
    attempt
}

fn outcome(setting: &Setting, (origin, free): (&str, Ms), attempt: &Attempt) -> Outcome {
    if attempt.at < free || attempt.until <= attempt.at {
        return Outcome::NotFree;
    }
    let Some(place) = setting.place(&attempt.place) else {
        return Outcome::UnknownPlace;
    };
    if closed_at(setting, place, attempt.at, attempt.until).is_some() {
        Outcome::Closed
    } else if attempt.at - free < setting.travel(origin, &place.id) {
        Outcome::TooFar
    } else {
        Outcome::Went
    }
}

/// When they can leave where they are for this. A promise ends an own activity early, but not
/// before it was made.
fn leaves(life: &Life, agent: &str, attempt: &Attempt, available: Ms) -> Ms {
    let heading = life.stays.get(agent).and_then(|s| s.heading.as_ref());
    if let Some((_, left)) = heading.filter(|(to, _)| *to == attempt.place) {
        return *left;
    }
    attempt.plan.as_ref().map_or(available, |id| {
        let talk = life.stays.get(agent).map_or(available, |s| s.talk_until);
        let set = life.plans.get(id).map_or(0, |p| p.set);
        available.min(talk).max(set)
    })
}

/// A journey under way.
pub(super) struct Way {
    pub to: PlaceId,
    pub left: Ms,
    pub there: Ms,
    /// When they would be where they set out from again, if they turned round now.
    pub back: Ms,
}

/// The journey they are on at `at`, if any, up to the minute they get there. Whoever would find
/// closed doors or can no longer make it never sets out.
pub(super) fn departed(setting: &Setting, life: &Life, agent: &str, at: Ms) -> Option<Way> {
    let day = life.days.get(agent).filter(|d| d.awake)?;
    let stay = life.stays.get(agent)?;
    let mut talks = life.meeting.iter().map(|m| &m.open);
    if talks.any(|o| o.held && o.encounter.people().any(|a| a == agent)) {
        return None;
    }
    let next = upcoming(day, at)?;
    let free = leaves(life, agent, next, stay.busy_until);
    let from = (&*stay.place, free);
    let makes_it = outcome(setting, from, &clipped(setting, next)) == Outcome::Went;
    let travel = setting.travel(&stay.place, &next.place);
    let heading = stay.heading.as_ref().filter(|(to, _)| *to == next.place);
    let left = heading.map_or(next.at.saturating_sub(travel), |(_, left)| *left);
    (next.place != stay.place && makes_it && left <= at).then(|| Way {
        to: next.place.clone(),
        left,
        there: next.at,
        back: at.saturating_add((at - left).min(travel)),
    })
}

fn upcoming(day: &DayState, at: Ms) -> Option<&Attempt> {
    day.tries.iter().filter(|t| t.at >= at).min_by_key(|t| t.at)
}

/// Where someone was before a record, and the journey they were on.
pub(super) struct Stood {
    agent: AgentId,
    from: Ms,
    place: PlaceId,
    way: Option<Way>,
}

pub(super) fn stood(setting: &Setting, life: &Life, at: Ms) -> Vec<Stood> {
    let stays = life.stays.iter();
    stays
        .map(|(agent, stay)| Stood {
            agent: agent.clone(),
            from: stay.from,
            place: stay.place.clone(),
            way: departed(setting, life, agent, at),
        })
        .collect()
}

/// Whoever was on the way and is not going there any more turns round, and needs as long to come
/// back. Whoever goes there a little later takes their time, unless they could be back before.
pub(super) fn turn_back(life: &mut Life, setting: &Setting, stood: Vec<Stood>, at: Ms) {
    for old in stood {
        let (agent, way) = (&old.agent, old.way);
        let Some(stay) = life.stays.get_mut(agent) else {
            continue;
        };
        if (stay.from, &stay.place) != (old.from, &old.place) {
            continue;
        }
        stay.heading = way.as_ref().map(|w| (w.to.clone(), w.left));
        let Some(way) = way else {
            continue;
        };
        let travel = setting.travel(&old.place, &way.to);
        let goes_on = departed(setting, life, agent, at)
            .is_some_and(|w| w.to == way.to && w.there.saturating_sub(travel) < way.back);
        if !goes_on && let Some(stay) = life.stays.get_mut(agent) {
            (stay.what, stay.plan, stay.heading) = (None, None, None);
            (stay.busy_until, stay.talk_until, stay.back_at) = (way.back, way.back, way.back);
        }
    }
}

pub(super) fn tick(setting: &Setting, life: &Life, at: Ms) -> Tick {
    let mut verdicts = Vec::new();
    let mut present = BTreeMap::new();
    let mut arrivals = BTreeSet::new();
    let mut sought = BTreeMap::new();
    for (agent, day) in &life.days {
        let Some(person) = setting.person(agent) else {
            continue;
        };
        let running = life
            .meeting
            .as_ref()
            .map(|m| &m.open)
            .filter(|o| o.held && o.encounter.people().any(|a| a == agent));
        let (mut place, available) = life
            .stays
            .get(agent)
            .map_or((&person.home, life.now), |s| (&s.place, s.busy_until));
        if let Some(open) = running {
            place = &open.encounter.place;
        }
        let mut free = day.awake && running.is_none() && at >= life.now;
        for attempt in day.tries.iter().filter(|t| t.at == at) {
            let step = clipped(setting, attempt);
            let result = if free {
                outcome(
                    setting,
                    (place, leaves(life, agent, attempt, available)),
                    &step,
                )
            } else {
                Outcome::NotFree
            };
            if result == Outcome::Went {
                free = false;
                place = &attempt.place;
                arrivals.insert(place);
                for other in &attempt.with {
                    // Days are ordered by id, so the first visitor wins a mutual visit.
                    sought
                        .entry((agent.min(other), agent.max(other)))
                        .or_insert(agent);
                }
            }
            verdicts.push(Verdict {
                agent: agent.clone(),
                attempt: step,
                result,
                missed: vec![],
            });
        }
        let gone = life.stays.get(agent).is_some_and(|s| s.back_at > at)
            || departed(setting, life, agent, at).is_some_and(|w| w.there > at);
        if day.awake && !gone {
            present.insert(agent, place);
        }
    }

    for v in &mut verdicts {
        if v.result == Outcome::Went {
            v.missed = v
                .attempt
                .with
                .iter()
                .filter(|other| present.get(*other).copied() != Some(&v.attempt.place))
                .cloned()
                .collect();
        }
    }
    let mut groups = BTreeMap::<_, Vec<_>>::new();
    for (agent, place) in present {
        if arrivals.contains(place) {
            groups.entry(place).or_default().push(agent.clone());
        }
    }
    let sights: Vec<_> = groups
        .into_iter()
        .filter(|(_, agents)| agents.len() > 1)
        .map(|(place, agents)| Sight {
            place: place.clone(),
            agents,
        })
        .collect();

    // Pairs who both came for the step of a plan they share.
    let went = |v: &&Verdict| v.result == Outcome::Went && v.attempt.plan.is_some();
    let mut promised = BTreeSet::new();
    for v in verdicts.iter().filter(went) {
        for other in verdicts.iter().filter(went) {
            if v.attempt.plan == other.attempt.plan && v.attempt.with.contains(&other.agent) {
                promised.insert(((&v.agent).min(&other.agent), (&v.agent).max(&other.agent)));
            }
        }
    }
    let encounters = encounters(setting, life, at, &sights, &sought, &promised);
    Tick {
        at,
        verdicts,
        sights,
        encounters,
    }
}

fn encounters(
    setting: &Setting,
    life: &Life,
    at: Ms,
    sights: &[Sight],
    sought: &BTreeMap<(&AgentId, &AgentId), &AgentId>,
    promised: &BTreeSet<(&AgentId, &AgentId)>,
) -> Vec<Encounter> {
    // A step fixed on the spot carries on the talk that has just ended.
    const APART: Ms = 30 * 60_000;
    let mut candidates = Vec::new();
    for sight in sights {
        // A passing exchange takes a whole minute. With less time they only see each other.
        let closing = setting
            .place(&sight.place)
            .and_then(|place| closed_at(setting, place, at, at.saturating_add(2 * 60_000)));
        if closing.is_some_and(|end| end < at.saturating_add(60_000)) {
            continue;
        }
        for (a, b) in pairs(&sight.agents) {
            // World time stands at the start of a talk until it is over for the two in it.
            if [a, b]
                .into_iter()
                .any(|id| life.stays.get(id).is_some_and(|s| s.talk_until > at))
            {
                continue;
            }
            let known = setting.ties.iter().any(|tie| {
                (&tie.from == a && &tie.toward == b) || (&tie.from == b && &tie.toward == a)
            });
            // Within one local day only a deliberate visit starts another talk, and nobody
            // visits a person they are already beside. A promise made earlier still counts,
            // and whatever else one brings to the other gets a light exchange.
            let last = life.chatted.get(&format!("{a}+{b}")).copied();
            let talked = last.is_some_and(|last| setting.day(last) == setting.day(at));
            let kept = promised.contains(&(a, b))
                && last.is_some_and(|last| at.saturating_sub(last) >= APART);
            let beside = [a, b].into_iter().all(|id| {
                life.stays
                    .get(id)
                    .is_some_and(|stay| stay.place == sight.place)
            });
            let (priority, why) = if !known && last.is_none() {
                (0, Meaning::First)
            } else if !talked
                && life.matters.values().any(|m| {
                    m.settled.is_none()
                        && ((&m.of == a && &m.toward == b) || (&m.of == b && &m.toward == a))
                })
            {
                (1, Meaning::Unsettled)
            } else if sought.contains_key(&(a, b)) && (kept || !(talked && beside)) {
                (2, Meaning::Sought)
            } else if talked && !sought.contains_key(&(a, b)) {
                continue;
            } else {
                (3, Meaning::Everyday)
            };
            let why = if closing.is_some() {
                Meaning::Everyday
            } else {
                why
            };
            candidates.push((priority, a, b, &sight.place, why));
        }
    }
    candidates.sort_unstable();
    // Whoever came to see someone takes part in one talk with them and with whoever else came to
    // see one of them. Just being there does not do, so nobody is overheard by chance.
    let came = |(_, a, b, _, why): &(_, _, _, _, Meaning)| {
        *why != Meaning::Everyday && sought.contains_key(&(*a, *b))
    };
    let mut links = BTreeMap::<_, BTreeSet<_>>::new();
    for &(_, a, b, _, _) in candidates.iter().filter(|one| came(one)) {
        links.entry(a).or_default().insert(b);
        links.entry(b).or_default().insert(a);
    }
    // Three or more who are linked. No chance pair takes one of them out of their talk.
    let several = |id: &AgentId| links.get(id).is_some_and(|others| others.len() > 1);
    let grouped = |id: &AgentId| {
        let others = links.get(id).into_iter().flatten();
        several(id) || others.into_iter().any(|other| several(other))
    };
    let mut taken = BTreeSet::new();
    let mut encounters = Vec::new();
    for one in &candidates {
        let &(_, a, b, place, why) = one;
        let apart = !came(one) && (grouped(a) || grouped(b));
        if apart || taken.contains(a) || taken.contains(b) {
            continue;
        }
        taken.extend([a, b]);
        let mut people = vec![a, b];
        if came(one) {
            let mut next = 0;
            while let Some(id) = people.get(next) {
                let others = links.get(*id).into_iter().flatten().copied();
                people.extend(
                    others
                        .filter(|other| taken.insert(*other))
                        .collect::<Vec<_>>(),
                );
                next += 1;
            }
        }
        encounters.push(Encounter {
            place: place.clone(),
            agents: [a.clone(), b.clone()],
            why,
            sought_by: sought.get(&(a, b)).copied().cloned(),
            joined: people.into_iter().skip(2).cloned().collect(),
        });
    }
    encounters
}

#[cfg(test)]
mod tests;
