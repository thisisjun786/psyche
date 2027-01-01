// SPDX-License-Identifier: AGPL-3.0-only
//! Which step comes next, and what a gap closes.
use super::{Entry, judge, ledger::*, meet, plan};
use std::collections::BTreeSet;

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

pub(super) fn apply(life: &mut Life, setting: &Setting, entry: &Entry<'_>, terms: &meet::Terms) {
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
            let so_far = SoFar::of(setting, life, &w.agent, w.at);
            life.days.insert(
                w.agent.clone(),
                DayState {
                    day: w.day,
                    awake: true,
                    until: w.until,
                    tries: w.tries.clone(),
                },
            );
            follow_plans(life, setting, (entry.key, w.at), &w.agent, &w.plans, so_far);
            move_shared(life, setting, &w.agent, w.at, &w.plans);
        }
        Body::Rethink(r) => {
            let so_far = SoFar::of(setting, life, &r.agent, r.at);
            if let Some(d) = life.days.get_mut(&r.agent)
                && d.awake
                && d.day == r.day
            {
                d.tries.clone_from(&r.tries);
                life.unweighed.remove(&r.agent);
                follow_plans(life, setting, (entry.key, r.at), &r.agent, &r.plans, so_far);
                move_shared(life, setting, &r.agent, r.at, &r.plans);
            }
        }
        Body::Tick(t) => {
            // Judged once, the instant is over for everyone.
            life.judged = Some(t.at);
            for d in life.days.values_mut() {
                d.tries.retain(|a| a.at != t.at);
            }
            // What they still mean to do may lean on what just came to nothing.
            for v in t.verdicts.iter().filter(|v| v.result != Outcome::Went) {
                weigh(life, &v.agent, t.at, entry.seq);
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
            for person in setting.cast.iter().filter(|p| !p.outside) {
                let day = resume(setting, life, person, g.to);
                life.days.insert(person.id.clone(), day);
            }
        }
        Body::In(words) => {
            if life.outside.insert(entry.key.into()) {
                for (agent, d) in &life.days {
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
            if let Some(m) = &life.meeting
                && m.open.meeting == c.meeting
            {
                let agents: &Vec<_> = &m.open.encounter.people().cloned().collect();
                for (n, offer) in &terms.standing {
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
                            schedule(life, (setting, c.until), agents, agent, &id, step);
                        }
                    }
                }
                // What was said may settle what they still meant to do, or fill an empty day.
                for side in &c.sides {
                    weigh(life, &side.agent, c.until, entry.seq);
                }
            }
        }
        Body::Open(_) | Body::Turn(_) | Body::Chat(_) => {}
    }
}

/// Has them think again about what is left of their day, if anything is.
fn weigh(life: &mut Life, agent: &str, at: Ms, seq: Seq) {
    if life
        .days
        .get(agent)
        .is_some_and(|d| d.awake && (!d.tries.is_empty() || d.until >= at + HOUR))
    {
        let news = life.unweighed.entry(agent.into()).or_default();
        if news.last() != Some(&seq) {
            news.push(seq);
        }
    }
}

/// The day of someone before they thought about it, and the journey they were on.
struct SoFar {
    /// Absent while they slept.
    tries: Option<Vec<Attempt>>,
    way: Option<judge::Way>,
}

impl SoFar {
    fn of(setting: &Setting, life: &Life, agent: &str, at: Ms) -> Self {
        let day = life.days.get(agent).filter(|d| d.awake);
        Self {
            tries: day.map(|d| d.tries.clone()),
            way: judge::departed(setting, life, agent, at),
        }
    }
}

/// The day was written down with the plans as they stood then. Where an agreement was taken
/// back since, the day holds the steps the plans have without it.
fn follow_plans(
    life: &mut Life,
    setting: &Setting,
    (key, at): (&str, Ms),
    agent: &str,
    moves: &[PlanMove],
    so_far: SoFar,
) {
    let Some(until) = life.days.get(agent).map(|d| d.until) else {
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
    let today = || plan::today(life, agent, at, until);
    let mut now = so_far.tries.unwrap_or_else(today);
    now.retain(|a| a.at >= at && a.plan.as_ref().is_some_and(|id| !own(id)));
    now.sort_by_key(|a| plan::precedence(life, a));
    now.iter_mut().for_each(|a| reword(a, moves));
    let same = |a: &Attempt, b: &Attempt| {
        (&a.plan, a.at, &a.place, &a.what) == (&b.plan, b.at, &b.place, &b.what)
    };
    let Some(d) = life.days.get_mut(agent) else {
        return;
    };
    d.tries
        .retain(|a| a.plan.as_ref().is_none_or(own) || now.iter().any(|b| same(a, b)));
    d.tries.sort_by_key(|a| a.at);
    let tries = |life: &Life| life.days.get(agent).map_or(vec![], |d| d.tries.clone());
    let way = so_far.way;
    for step in now {
        // Where two dates collide, the day was written down with one of them.
        if tries(life)
            .iter()
            .all(|a| a.plan.is_none() || apart(a, &step))
        {
            date(life, setting, at, agent, step, way.as_ref());
        }
    }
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

fn move_shared(life: &mut Life, setting: &Setting, mover: &str, at: Ms, moves: &[PlanMove]) {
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
        let Some(plan) = life.plans.get(id) else {
            continue;
        };
        if !matches!(plan.state, PlanState::Open | PlanState::Held)
            || !plan.agents.iter().any(|a| a == mover)
            || (matches!(change, PlanMove::Done { .. }) && plan.kept.is_empty())
        {
            continue;
        }
        let agents = plan.agents.clone();
        for agent in agents.iter().filter(|a| *a != mover) {
            if let Some(d) = life.days.get_mut(agent) {
                d.tries.retain(|a| a.plan.as_ref() != Some(id));
                if let Some(next) = step {
                    schedule(life, (setting, at), &agents, agent, id, next);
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

/// Lays a day out for someone who is at `place` and free from `free` on. Dates stay where they
/// are, with time to get there. What has no room before one comes after it. How long a date
/// takes was never said, so it is over when they have to leave for the next thing. The date at
/// `new` came up after the rest was planned, so nothing was meant to end it.
pub(super) fn lay(
    setting: &Setting,
    (place, mut free): (&str, Ms),
    until: Ms,
    mut dates: Vec<Attempt>,
    mut ordinary: Vec<Attempt>,
    new: Option<Ms>,
) -> Vec<Attempt> {
    const SOON: Ms = 10 * 60_000;
    dates.sort_by_key(|a| a.at);
    ordinary.sort_by_key(|a| a.at);
    let mut listed = BTreeSet::new();
    ordinary.retain(|a| {
        // The date itself, listed once more.
        let date = dates.iter().any(|d| (d.at, &d.place) == (a.at, &a.place));
        !date && listed.insert((a.at, a.place.clone(), a.what.clone()))
    });
    // However short an earlier layout left a date, it starts from its hour again. They leave it in
    // time for the next one, but stay a while.
    for i in 0..dates.len() {
        let d = &dates[i];
        let end = dates.get(i + 1).map_or(until, |next| {
            let leave = next
                .at
                .saturating_sub(setting.travel(&d.place, &next.place));
            leave.max(d.at.saturating_add(SOON)).min(next.at)
        });
        dates[i].until = d.at.saturating_add(HOUR).min(end).min(until);
    }
    let mut dates = dates.into_iter().peekable();
    let mut place = place.to_owned();
    let mut day: Vec<Attempt> = vec![];
    for mut a in ordinary {
        let requested = a.at..a.until;
        let length = a.until - a.at;
        let put_off = |a: &mut Attempt, ready: Ms| {
            a.at = ready.div_ceil(60_000) * 60_000;
            a.until = a.at.saturating_add(length);
        };
        // Another thing may have waited for the same date before it.
        let waits = |d: &Attempt| {
            let over = d.until.saturating_add(setting.travel(&d.place, &a.place));
            a.at <= d.at || (new == Some(d.at) && a.at < over)
        };
        let mut late = day.iter().any(|d| d.plan.is_some() && waits(d));
        if late {
            let ready = free.saturating_add(setting.travel(&place, &a.place));
            put_off(&mut a, ready);
        }
        // The date it ends, and when that would have ended.
        let mut cut: Option<(usize, Ms)> = None;
        // Once the way there has eaten nearly all of it, all of it comes later.
        let begin = |a: &mut Attempt, ready: Ms| {
            a.at = a.at.max(ready.div_ceil(60_000) * 60_000);
            if a.until < a.at.saturating_add(length.min(SOON)) {
                a.until = a.at.saturating_add(length);
            }
        };
        while let Some(date) = dates.peek_mut() {
            let whole = date.until;
            let way = setting.travel(&date.place, &a.place);
            let soon = a.at < whole.saturating_add(way);
            if a.at <= date.at || ((late || new == Some(date.at)) && soon) {
                let mut before = a.clone();
                begin(
                    &mut before,
                    free.saturating_add(setting.travel(&place, &a.place)),
                );
                let leave = date
                    .at
                    .saturating_sub(setting.travel(&a.place, &date.place));
                before.until = before.until.min(leave);
                if before.until >= before.at.saturating_add(length.min(SOON)) {
                    a = before;
                    break;
                }
                // All of it comes after the date.
                late = true;
                put_off(&mut a, whole.saturating_add(way));
            } else if soon {
                // They leave in time for it, but stay a while.
                begin(&mut a, date.at.saturating_add(SOON).saturating_add(way));
                date.until = whole.min(a.at - way);
            }
            // It follows this date now, not the one before.
            if let Some((i, until)) = cut.replace((day.len(), whole)) {
                day[i].until = until;
            }
            place.clone_from(&date.place);
            free = date.until;
            day.extend(dates.next());
        }
        let ready = free.saturating_add(setting.travel(&place, &a.place));
        begin(&mut a, ready);
        a.until = a.until.min(until);
        if a.at < a.until {
            if a.until > requested.end {
                judge::trim_at_closing(setting, &mut a, Some(requested));
            }
            place.clone_from(&a.place);
            free = a.until;
            day.push(a);
        } else if let Some((i, until)) = cut {
            day[i].until = until;
            free = until;
        }
    }
    day.extend(dates);
    day
}

/// Whether two dates leave each other their whole hour, however short a layout made them.
fn apart(a: &Attempt, b: &Attempt) -> bool {
    a.at.abs_diff(b.at) >= HOUR
}

/// From when a day is laid out for someone on the way. They go on if the first thing is where
/// they are going, and turn round otherwise.
pub(super) fn sets_out(way: &judge::Way, dates: &[Attempt], ordinary: &[Attempt]) -> Ms {
    let first = dates.iter().chain(ordinary).min_by_key(|a| a.at);
    if first.is_some_and(|a| a.place == way.to) {
        way.left
    } else {
        way.back
    }
}

/// Puts a date into the day of someone awake. Another date in its way is gone, anything else
/// makes room.
fn date(
    life: &mut Life,
    setting: &Setting,
    at: Ms,
    agent: &str,
    step: Attempt,
    way: Option<&judge::Way>,
) {
    let home = setting.person(agent).map_or("", |p| &p.home);
    let stay = life.stays.get(agent);
    let (place, free) = stay.map_or((home, at), |s| (&s.place, s.busy_until.max(at)));
    let Some(d) = life.days.get_mut(agent) else {
        return;
    };
    let (mut dates, ordinary): (Vec<_>, Vec<_>) = std::mem::take(&mut d.tries)
        .into_iter()
        .partition(|a| a.plan.is_some());
    dates.retain(|a| apart(a, &step));
    let new = Some(step.at);
    dates.push(step);
    let free = way.map_or(free, |w| sets_out(w, &dates, &ordinary));
    d.tries = lay(setting, (place, free), d.until, dates, ordinary, new);
}

fn schedule(
    life: &mut Life,
    (setting, at): (&Setting, Ms),
    agents: &[AgentId],
    agent: &str,
    id: &str,
    step: &Next,
) {
    let Some(d) = life.days.get(agent) else {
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
    let way = judge::departed(setting, life, agent, at);
    date(life, setting, at, agent, step, way.as_ref());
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
    for person in setting.cast.iter().filter(|p| !p.outside) {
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
        | Due::Visit { at, .. }
        | Due::Reach { at }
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
