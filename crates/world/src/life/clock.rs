// SPDX-License-Identifier: MIT
//! Which step comes next, and what a gap closes.
use super::{Entry, ledger::*, meet, plan};

#[cfg(test)]
mod tests;

const HOUR: Ms = 3_600_000;

fn first_wake(setting: &Setting, person: &Character) -> Ms {
    if setting.begin.is_multiple_of(60_000) && setting.minute(setting.begin) == person.wakes {
        setting.begin
    } else {
        setting.upcoming(setting.begin, person.wakes)
    }
}

fn usually_up(setting: &Setting, person: &Character, at: Ms) -> bool {
    let minute = setting.minute(at);
    if person.wakes < person.sleeps {
        (person.wakes..person.sleeps).contains(&minute)
    } else {
        minute >= person.wakes || minute < person.sleeps
    }
}

/// When someone who falls asleep at `at` gets up again.
pub(super) fn wakes_after(setting: &Setting, person: &Character, at: Ms) -> Ms {
    let earliest = at.saturating_add(setting.rules.min_sleep_ms.max(1));
    setting.upcoming(earliest - 1, person.wakes)
}

/// The usual waking, or an earlier one in time for a date of theirs, never before `rested`.
fn in_time(setting: &Setting, life: &Life, person: &Character, rested: Ms, usual: Ms) -> Ms {
    life.plans
        .values()
        .filter(|p| p.state == PlanState::Open && p.active_for(&person.id))
        .filter_map(|p| p.next.as_ref().filter(|n| n.at >= rested))
        .map(|n| {
            let way = setting.travel(&person.home, &n.place);
            n.at.saturating_sub(way).max(rested)
        })
        .fold(usual, Ms::min)
}

/// When someone who falls asleep now gets up.
pub(super) fn rises(setting: &Setting, life: &Life, person: &Character, at: Ms) -> Ms {
    let rested = at.saturating_add(setting.rules.min_sleep_ms.max(60_000));
    in_time(
        setting,
        life,
        person,
        rested,
        wakes_after(setting, person, at),
    )
}

/// When someone gets up for the first time.
pub(super) fn first_rise(setting: &Setting, life: &Life, person: &Character) -> Ms {
    let usual = first_wake(setting, person);
    in_time(setting, life, person, setting.begin, usual)
}

/// Whether they can be there then, as they sleep night after night from now on. They get up
/// early for a date, as `rises` has it, once they have slept enough. `talk` is the end of a
/// talk they are in. A step set for their sleep would never be judged.
pub(super) fn up_for(setting: &Setting, life: &Life, agent: &str, talk: Ms, next: &Next) -> bool {
    let Some(person) = setting.person(agent) else {
        return false;
    };
    let at = next.at;
    let way = setting.travel(&person.home, &next.place);
    let rest = setting.rules.min_sleep_ms.max(60_000).saturating_add(way);
    let (wakes, slept) = match life.days.get(agent) {
        Some(d) if d.awake => {
            let talked = life.stays.get(agent).map_or(0, |s| s.talk_until);
            let bed = d.until.max(talked).max(talk);
            if at < bed {
                return true;
            }
            (wakes_after(setting, person, bed), at - bed)
        }
        // This waking is settled already.
        Some(d) => (d.until, 0),
        None => (first_rise(setting, life, person), 0),
    };
    if at < wakes.saturating_add(way) {
        return slept >= rest;
    }
    let bed = setting.upcoming(wakes, person.sleeps);
    if at < bed {
        return true;
    }
    // From a bedtime at the usual minute on, every round of night and day is alike.
    let wakes = wakes_after(setting, person, bed);
    let round = setting.upcoming(wakes, person.sleeps) - bed;
    (at - bed) % round >= rest
}

fn resume(setting: &Setting, life: &Life, person: &Character, to: Ms) -> DayState {
    let old = life.days.get(&person.id);
    let (day, earliest) = match old {
        Some(d) if d.awake => (d.day.saturating_add(1), to),
        Some(d) => (d.day, d.until),
        None => (0, first_rise(setting, life, person)),
    };
    let waking_hours = usually_up(setting, person, to);
    let until = if earliest > to {
        earliest
    } else if waking_hours {
        to
    } else {
        in_time(
            setting,
            life,
            person,
            to,
            setting.upcoming(to, person.wakes),
        )
    };
    DayState {
        day,
        awake: false,
        until,
        tries: vec![],
    }
}

pub(super) fn apply(life: &mut Life, before: &Life, setting: &Setting, entry: &Entry<'_>) {
    match entry.body {
        Body::Wake(w) => {
            if setting.person(&w.agent).is_none()
                || life
                    .days
                    .get(&w.agent)
                    .is_some_and(|d| d.awake || d.day != w.day)
            {
                return;
            }
            life.days.insert(
                w.agent.clone(),
                DayState {
                    day: w.day,
                    awake: true,
                    until: w.until,
                    tries: w.tries.clone(),
                },
            );
            follow_plans(life, before, (entry.key, w.at), &w.agent, &w.plans);
            move_shared(life, before, &w.agent, w.at, &w.plans);
        }
        Body::Rethink(r) => {
            if let Some(d) = life.days.get_mut(&r.agent)
                && d.awake
                && d.day == r.day
            {
                d.tries.clone_from(&r.tries);
                life.unweighed.remove(&r.agent);
                follow_plans(life, before, (entry.key, r.at), &r.agent, &r.plans);
                move_shared(life, before, &r.agent, r.at, &r.plans);
            }
        }
        Body::Tick(t) => {
            // Judged once, the instant is over for everyone.
            life.judged = Some(t.at);
            for d in life.days.values_mut() {
                d.tries.retain(|a| a.at != t.at);
            }
        }
        Body::Sleep(s) => {
            if let Some(d) = life.days.get_mut(&s.agent)
                && d.awake
                && d.day == s.day
            {
                d.awake = false;
                d.day = s.day.saturating_add(1);
                d.until = s
                    .next_wake
                    .max(s.at.saturating_add(setting.rules.min_sleep_ms));
                d.tries.clear();
                life.unweighed.remove(&s.agent);
            }
        }
        Body::Gap(g) => {
            life.unweighed.clear();
            for person in &setting.cast {
                let day = resume(setting, before, person, g.to);
                life.days.insert(person.id.clone(), day);
            }
        }
        Body::In(words) => {
            if life.outside.insert(entry.key.into()) {
                for (agent, d) in &before.days {
                    if d.awake && words.to.contains(agent) {
                        life.unweighed
                            .entry(agent.clone())
                            .or_default()
                            .push(entry.seq);
                    }
                }
            }
        }
        Body::Talked(talk) => {
            life.outside.insert(entry.key.into());
            let last = life.talked.entry(talk.agent.clone()).or_default();
            *last = talk.until.max(*last);
        }
        Body::Close(c) => {
            if let Some(m) = &before.meeting
                && m.open.meeting == c.meeting
            {
                let agents = &m.open.encounter.agents;
                for (n, offer) in meet::standing(setting, before, c) {
                    if offer.plan.is_some() && (offer.over || offer.next.is_some()) {
                        for agent in agents {
                            if let Some(d) = life.days.get_mut(agent) {
                                d.tries.retain(|a| a.plan != offer.plan);
                            }
                        }
                    }
                    if let Some(step) = &offer.next
                        && step.at >= c.until
                    {
                        let new = || format!("{}#{n}", entry.key);
                        let id = offer.plan.clone().unwrap_or_else(new);
                        for agent in agents {
                            schedule(life, agents, agent, &id, step);
                        }
                    }
                }
                // What was said may settle what they still meant to do, or fill an empty day.
                for side in &c.sides {
                    if life.days.get(&side.agent).is_some_and(|d| {
                        d.awake && (!d.tries.is_empty() || d.until >= c.until + HOUR)
                    }) {
                        let news = life.unweighed.entry(side.agent.clone()).or_default();
                        news.push(entry.seq);
                    }
                }
            }
        }
        Body::Open(_) | Body::Turn(_) | Body::Chat(_) => {}
    }
}

/// The day was written down with the plans as they stood then. Where an agreement was taken
/// back since, the day holds the steps the plans have without it.
fn follow_plans(
    life: &mut Life,
    before: &Life,
    (key, at): (&str, Ms),
    agent: &str,
    moves: &[PlanMove],
) {
    let Some(d) = life.days.get_mut(agent) else {
        return;
    };
    let own = |id: &PlanId| {
        let new = id.strip_prefix(key).is_some_and(|n| n.starts_with('#'));
        new || moves.iter().any(|m| match m {
            PlanMove::New { .. } | PlanMove::Worded { .. } => false,
            PlanMove::Next { plan, .. } | PlanMove::Done { plan } | PlanMove::Drop { plan, .. } => {
                plan == id
            }
        })
    };
    // A step that gave way to another date is not in the day so far, though its plan stands.
    let mut now = match before.days.get(agent) {
        Some(day) if day.awake => day.tries.clone(),
        _ => plan::today(before, agent, at, d.until),
    };
    now.retain(|a| a.at >= at && a.plan.as_ref().is_some_and(|id| !own(id)));
    now.sort_by_key(|a| plan::precedence(before, a));
    now.iter_mut().for_each(|a| reword(a, moves));
    let same = |a: &Attempt, b: &Attempt| {
        (&a.plan, a.at, &a.place, &a.what) == (&b.plan, b.at, &b.place, &b.what)
    };
    d.tries
        .retain(|a| a.plan.as_ref().is_none_or(own) || now.iter().any(|b| same(a, b)));
    for step in now {
        let apart = |a: &Attempt| a.until <= step.at || step.until <= a.at;
        // Where two dates collide, the day was written down with one of them.
        if d.tries.iter().all(|a| a.plan.is_none() || apart(a)) {
            date(&mut d.tries, step);
        }
    }
    d.tries.sort_by_key(|a| a.at);
}

pub(super) fn reword(attempt: &mut Attempt, moves: &[PlanMove]) {
    for change in moves {
        if let PlanMove::Worded { plan, step, what } = change
            && attempt.plan.as_ref() == Some(plan)
            && step.is(attempt)
        {
            attempt.what.clone_from(what);
        }
    }
}

fn move_shared(life: &mut Life, before: &Life, mover: &str, at: Ms, moves: &[PlanMove]) {
    for (_, d) in life.days.iter_mut().filter(|(agent, _)| *agent != mover) {
        d.tries.iter_mut().for_each(|a| reword(a, moves));
    }
    for change in moves {
        let (id, step) = match change {
            PlanMove::New { .. } | PlanMove::Worded { .. } => continue,
            PlanMove::Next { plan, next } if next.at > at => (plan, Some(next)),
            PlanMove::Next { .. } => continue,
            PlanMove::Done { plan } | PlanMove::Drop { plan, .. } => (plan, None),
        };
        let Some(plan) = before.plans.get(id) else {
            continue;
        };
        if !matches!(plan.state, PlanState::Open | PlanState::Held)
            || !plan.agents.iter().any(|a| a == mover)
            || (matches!(change, PlanMove::Done { .. }) && plan.kept.is_empty())
        {
            continue;
        }
        for agent in plan.agents.iter().filter(|a| *a != mover) {
            if let Some(d) = life.days.get_mut(agent) {
                d.tries.retain(|a| a.plan.as_ref() != Some(id));
                if let Some(next) = step {
                    schedule(life, &plan.agents, agent, id, next);
                }
            }
        }
    }
}

pub(super) fn insert(tries: &mut Vec<Attempt>, attempt: Attempt) {
    let i = tries.partition_point(|a| a.until <= attempt.at);
    if attempt.at < attempt.until && tries.get(i).is_none_or(|a| attempt.until <= a.at) {
        tries.insert(i, attempt);
    }
}

/// Puts an ordinary step into a day that holds its dates. How long a date takes was never said,
/// so it is over when they go on to the next thing. What comes before it ends when it begins.
pub(super) fn fit(tries: &mut Vec<Attempt>, mut a: Attempt) {
    let start = a.at;
    for b in tries.iter_mut().filter(|b| b.plan.is_some()) {
        if b.at == start && (&b.place, &b.with) == (&a.place, &a.with) {
            return;
        } else if a.at < b.at {
            a.until = a.until.min(b.at);
        } else if a.at < b.until {
            let on = a.at.max(b.at.saturating_add(10 * 60_000));
            if on < a.until {
                (a.at, b.until) = (on, on.min(b.until));
            }
        }
    }
    insert(tries, a);
}

/// Puts a date into a day. Another date in its way is gone, anything else makes room.
fn date(tries: &mut Vec<Attempt>, step: Attempt) {
    let (clear, mut others): (Vec<_>, Vec<_>) = std::mem::take(tries)
        .into_iter()
        .partition(|a| a.until <= step.at || step.until <= a.at);
    others.retain(|a| a.plan.is_none());
    tries.extend(clear);
    tries.push(step);
    tries.sort_by_key(|a| a.at);
    for a in others {
        fit(tries, a);
    }
}

fn schedule(life: &mut Life, agents: &[AgentId], agent: &str, id: &str, step: &Next) {
    let Some(d) = life.days.get_mut(agent) else {
        return;
    };
    if !d.awake || step.at >= d.until {
        return;
    }
    let until = step.at.saturating_add(HOUR).min(d.until);
    let step = Attempt {
        at: step.at,
        until,
        place: step.place.clone(),
        what: step.what.clone(),
        with: agents.iter().filter(|a| *a != agent).cloned().collect(),
        plan: Some(id.into()),
    };
    date(&mut d.tries, step);
}

fn outside_at(item: &Outside) -> Ms {
    match item {
        Outside::Words { at, .. } => *at,
        Outside::Talked { until, .. } => *until,
    }
}

// Declaration order breaks ties. A meeting already waiting bypasses this order.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum Order {
    Outside,
    Wake,
    Rethink,
    Tick,
    Sleep,
}

fn pending(setting: &Setting, life: &Life, outside: &[Outside], now: Ms) -> Option<Due> {
    let mut first = None;
    let mut consider = |at, order, due| {
        if first
            .as_ref()
            .is_none_or(|(time, priority, _)| (at, &order) < (*time, priority))
        {
            first = Some((at, order, due));
        }
    };
    // A gap sends everyone home, so none opens while two are still talking.
    let talking = life
        .days
        .iter()
        .any(|(id, d)| d.awake && life.stays.get(id).is_some_and(|s| s.talk_until > now));
    let stale = |end| !talking && now.saturating_sub(end) > setting.rules.grace_ms;
    for person in &setting.cast {
        let agent = &person.id;
        let state = life.days.get(agent);
        // Nobody falls asleep in the middle of a talk.
        let until = state.map_or_else(
            || first_rise(setting, life, person),
            |d| match life.stays.get(agent) {
                Some(s) if d.awake => d.until.max(s.talk_until),
                _ => d.until,
            },
        );
        if stale(until) || state.is_some_and(|d| d.tries.iter().any(|a| stale(a.until))) {
            return Some(Due::Gap {
                from: life.now,
                to: now,
            });
        }
        if let Some(d) = state
            && d.awake
        {
            consider(
                until,
                Order::Sleep,
                Due::Sleep {
                    agent: agent.clone(),
                    day: d.day,
                    at: until,
                },
            );
            if let Some(about) = life.unweighed.get(agent).filter(|v| !v.is_empty()) {
                consider(
                    life.now,
                    Order::Rethink,
                    Due::Rethink {
                        agent: agent.clone(),
                        day: d.day,
                        at: life.now,
                        about: about.clone(),
                    },
                );
            }
            for a in &d.tries {
                consider(a.at, Order::Tick, Due::Tick { at: a.at });
            }
        } else {
            consider(
                until,
                Order::Wake,
                Due::Wake {
                    agent: agent.clone(),
                    day: state.map_or(0, |d| d.day),
                    at: until,
                },
            );
        }
    }
    for item in outside {
        // The same talk can come back under another name, never with a later end.
        let told = matches!(item, Outside::Talked { agent, until, .. }
            if life.talked.get(agent).is_some_and(|last| until <= last));
        let due = Due::Outside(item.clone());
        if !told && !life.outside.contains(&due.key()) {
            consider(outside_at(item), Order::Outside, due);
        }
    }
    first.map(|(_, _, due)| due)
}

pub(super) fn next(
    setting: &Setting,
    life: &Life,
    meeting: Option<Due>,
    outside: &[Outside],
    now: Ms,
) -> Option<Due> {
    let now = now.max(life.now);
    meeting.or_else(|| pending(setting, life, outside, now).filter(|due| instant(life, due) <= now))
}

pub(super) fn wake_at(
    setting: &Setting,
    life: &Life,
    meeting: Option<&Due>,
    outside: &[Outside],
    now: Ms,
) -> Option<Ms> {
    let now = now.max(life.now);
    let later = now.checked_add(1)?;
    if meeting.is_some() {
        return Some(later);
    }
    let due = pending(setting, life, outside, now)?;
    Some(instant(life, &due).max(later))
}

pub(super) fn instant(life: &Life, due: &Due) -> Ms {
    let time = match due {
        Due::Wake { at, .. }
        | Due::Rethink { at, .. }
        | Due::Tick { at }
        | Due::Chat { at, .. }
        | Due::Open { at, .. }
        | Due::Sleep { at, .. } => *at,
        Due::Turn { .. } | Due::Close { .. } => {
            life.meeting.as_ref().map_or(life.now, |m| m.open.at)
        }
        Due::Outside(item) => outside_at(item),
        Due::Gap { to, .. } => *to,
    };
    time.max(life.now)
}
