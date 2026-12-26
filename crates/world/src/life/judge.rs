// SPDX-License-Identifier: MIT
//! Where an attempt ends up. Code decides time, place and presence.
use super::{Entry, ledger::*};
use std::collections::{BTreeMap, BTreeSet};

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
            plan: None,
        },
    );
}

fn together(life: &mut Life, encounter: &Encounter, at: Ms, until: Ms) {
    for agent in &encounter.agents {
        let stay = life.stays.entry(agent.clone()).or_insert_with(|| Stay {
            place: encounter.place.clone(),
            what: None,
            from: at,
            busy_until: until,
            talk_until: until,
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

pub(super) fn apply(life: &mut Life, before: &Life, setting: &Setting, entry: &Entry<'_>) {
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
            for person in &setting.cast {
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
                            plan: v.attempt.plan.clone(),
                        },
                    );
                }
            }
        }
        Body::Chat(chat) => {
            let [a, b] = &chat.encounter.agents;
            life.chatted.insert(format!("{a}+{b}"), chat.at);
            life.met
                .extend([(a.clone(), b.clone()), (b.clone(), a.clone())]);
            together(life, &chat.encounter, chat.at, chat.until);
        }
        Body::Open(open) => {
            if open.held {
                let [a, b] = &open.encounter.agents;
                life.chatted.insert(format!("{a}+{b}"), open.at);
                together(life, &open.encounter, open.at, open.at);
            }
        }
        Body::Close(close) => {
            if let Some(running) = &before.meeting {
                let open = &running.open;
                if open.held && open.meeting == close.meeting {
                    together(life, &open.encounter, open.at, close.until);
                    // Whoever hears the other speak knows them from then on.
                    let [a, b] = &open.encounter.agents;
                    for t in &running.turns {
                        if t.words.as_ref().is_some_and(|w| !w.say.trim().is_empty()) {
                            let other = if t.agent == *a { b } else { a };
                            life.met.insert((other.clone(), t.agent.clone()));
                        }
                    }
                }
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

/// The first minute of the attempt at which the doors are closed.
fn closed_at(setting: &Setting, place: &Place, attempt: &Attempt) -> Option<Ms> {
    if place.open.is_empty() {
        return None;
    }
    // Check every touched local minute, at most one complete repeating day.
    let start = attempt.at / 60_000;
    let last = (attempt.until - 1) / 60_000 - start;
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

/// The hour of a dated step is ours, not the character's: closing time ends it.
fn clipped(setting: &Setting, attempt: &Attempt) -> Attempt {
    let mut attempt = attempt.clone();
    if attempt.plan.is_some()
        && attempt.until > attempt.at
        && let Some(place) = setting.place(&attempt.place)
        && let Some(end) = closed_at(setting, place, &attempt).filter(|t| *t > attempt.at)
    {
        attempt.until = end;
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
    if closed_at(setting, place, attempt).is_some() {
        Outcome::Closed
    } else if attempt.at - free < setting.travel(origin, &place.id) {
        Outcome::TooFar
    } else {
        Outcome::Went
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
            .filter(|o| o.held && o.encounter.agents.contains(agent));
        let (mut place, available, talk) = life
            .stays
            .get(agent)
            .map_or((&person.home, life.now, life.now), |s| {
                (&s.place, s.busy_until, s.talk_until)
            });
        if let Some(open) = running {
            place = &open.encounter.place;
        }
        let mut free = day.awake && running.is_none() && at >= life.now;
        for attempt in day.tries.iter().filter(|t| t.at == at) {
            let step = clipped(setting, attempt);
            let result = if free {
                // A promise ends an own activity early, but not before it was made.
                let leaves = attempt.plan.as_ref().map_or(available, |id| {
                    let set = life.plans.get(id).map_or(0, |p| p.set);
                    available.min(talk).max(set)
                });
                outcome(setting, (place, leaves), &step)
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
        // Whoever has to be elsewhere by now is on the way, not here to be met.
        let next = day.tries.iter().filter(|t| t.at >= at).min_by_key(|t| t.at);
        let gone = running.is_none()
            && available <= at
            && next.is_some_and(|t| {
                t.at > at
                    && t.place != *place
                    && t.at.saturating_sub(setting.travel(place, &t.place)) <= at
            });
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
            let met = |a: &AgentId, b: &AgentId| life.met.contains(&(a.clone(), b.clone()));
            let strangers = !known && !(met(a, b) && met(b, a));
            let (priority, why) = if strangers && talked {
                continue;
            } else if strangers {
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
            candidates.push((priority, a, b, &sight.place, why));
        }
    }
    candidates.sort_unstable();
    let mut taken = BTreeSet::new();
    let mut encounters = Vec::new();
    for (_, a, b, place, why) in candidates {
        if !taken.contains(a) && !taken.contains(b) {
            taken.extend([a, b]);
            encounters.push(Encounter {
                place: place.clone(),
                agents: [a.clone(), b.clone()],
                why,
                sought_by: sought.get(&(a, b)).copied().cloned(),
            });
        }
    }
    encounters
}

#[cfg(test)]
mod tests;
