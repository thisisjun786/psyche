// SPDX-License-Identifier: AGPL-3.0-only
//! What a character is after over several days.
use super::{Entry, ask, ledger::*, meet};
use std::cmp::Reverse;

#[cfg(test)]
mod tests;

/// Where two dates collide, what was agreed with someone comes first, the latest word before
/// older ones.
pub(super) fn precedence(life: &Life, step: &Attempt) -> (bool, Reverse<Ms>) {
    let plan = step.plan.as_ref().and_then(|id| life.plans.get(id));
    (step.with.is_empty(), Reverse(plan.map_or(0, |p| p.set)))
}

impl Plan {
    fn open(
        agents: Vec<AgentId>,
        aim: &str,
        next: Option<Next>,
        origin: Option<(Seq, Ms)>,
        set: Ms,
    ) -> Self {
        Self {
            agents,
            by: None,
            aim: aim.into(),
            written: origin.map(|o| o.1),
            next,
            state: PlanState::Open,
            kept: vec![],
            unanswered: None,
            ended: None,
            trail: origin.iter().map(|o| o.0).collect(),
            changed: 0,
            worded: origin.map(|o| o.1),
            set,
        }
    }

    /// The aim for reading. It is read for as long as the plan is open, so one that speaks of
    /// today goes with the day it was written.
    pub(super) fn told(&self, setting: &Setting) -> String {
        match self.written {
            Some(at) => ask::dated(setting, self.aim.clone(), at),
            None => self.aim.clone(),
        }
    }

    /// Whether the next step may speak of the day it was written as if it were its own.
    pub(super) fn leans(&self) -> bool {
        let next = self.next.as_ref();
        self.worded.is_some() && next.is_some_and(|n| ask::points_in_time(&n.what))
    }

    /// The next step for reading at `now`, on whichever day that is.
    pub(super) fn coming(&self, setting: &Setting, now: Ms) -> Option<Next> {
        let mut next = self.next.clone()?;
        if let Some(at) = self
            .worded
            .filter(|at| setting.day(now) != setting.day(*at))
        {
            next.what = ask::dated(setting, next.what, at);
        }
        Some(next)
    }

    pub(super) fn active_for(&self, agent: &str) -> bool {
        matches!(self.state, PlanState::Open | PlanState::Held)
            && self.agents.iter().any(|a| a == agent)
    }

    /// Whether it has ended, however it did.
    pub(super) fn over(&self) -> bool {
        matches!(
            self.state,
            PlanState::Done | PlanState::Failed | PlanState::Dropped
        )
    }

    fn touch(&mut self, seq: Seq) {
        if self.trail.last() != Some(&seq) {
            self.trail.push(seq);
        }
    }

    fn end(&mut self, state: PlanState, why: &str) {
        self.state = state;
        self.ended = Some(why.into());
        self.next = None;
        self.unanswered = None;
    }
}

/// What two people put forward or agreed on in talks with a guest and have not settled.
pub(super) fn between<'a>(
    life: &'a Life,
    [a, b]: &[AgentId; 2],
) -> impl Iterator<Item = (&'a PlanId, &'a Plan)> {
    let (a, b) = (a.clone(), b.clone());
    life.plans.iter().filter(move |(_, p)| {
        p.by.is_some() && !p.over() && p.agents.contains(&a) && p.agents.contains(&b)
    })
}

/// Records what came of a talk with a guest. An offer that was accepted keeps who made it.
fn settle(
    life: &mut Life,
    id: PlanId,
    agents: &[AgentId],
    offer: &Offer,
    (seq, close): (Seq, &Close),
    accepted: bool,
) {
    let Some(basis) = &offer.basis else { return };
    if offer.plan.is_none() {
        let origin = Some((seq, close.at));
        let mut plan = Plan::open(agents.to_vec(), &offer.aim, None, origin, close.until);
        plan.by = Some(basis.by.clone());
        if !accepted {
            plan.state = PlanState::Proposed;
        }
        life.plans.insert(id, plan);
        return;
    }
    let ours = |p: &&mut Plan| !p.over() && agents.iter().all(|a| p.agents.contains(a));
    let Some(plan) = life.plans.get_mut(&id).filter(ours) else {
        return;
    };
    if !offer.over {
        plan.state = PlanState::Open;
    } else if plan.state == PlanState::Proposed {
        // It never stood, so its end is no news to anyone.
        life.plans.remove(&id);
        return;
    } else if basis.kept {
        plan.end(PlanState::Done, "It was done.");
    } else {
        plan.end(PlanState::Dropped, "It no longer stands between them.");
    }
    plan.touch(seq);
}

pub(super) fn start(life: &mut Life, setting: &Setting) {
    for (n, p) in setting.promises.iter().enumerate() {
        life.plans.insert(
            format!("promise#{n}"),
            Plan::open(p.agents.clone(), &p.aim, Some(p.next.clone()), None, 0),
        );
    }
    sprout(life, setting);
}

/// Opens the seeds whose day has come, so an aim stands before its waking is asked.
fn sprout(life: &mut Life, setting: &Setting) {
    for (n, seed) in setting.seeds.iter().enumerate() {
        let day = life.days.get(&seed.agent).map_or(0, |d| d.day);
        if seed.day <= day {
            life.plans
                .entry(format!("seed#{n}"))
                .or_insert_with(|| Plan::open(vec![seed.agent.clone()], &seed.aim, None, None, 0));
        }
    }
}

fn moves(life: &mut Life, entry: &Entry<'_>, agent: &str, at: Ms, changes: &[PlanMove]) {
    let mut new = 0;
    for change in changes {
        let id = match change {
            PlanMove::New { aim, next } => {
                life.plans.insert(
                    format!("{}#{new}", entry.key),
                    Plan::open(
                        vec![agent.into()],
                        aim,
                        next.clone(),
                        Some((entry.seq, at)),
                        at,
                    ),
                );
                new += 1;
                continue;
            }
            PlanMove::Next { plan, .. }
            | PlanMove::Worded { plan, .. }
            | PlanMove::Done { plan }
            | PlanMove::Drop { plan, .. } => plan,
        };
        let Some(plan) = life.plans.get_mut(id).filter(|p| p.active_for(agent)) else {
            continue;
        };
        match change {
            PlanMove::Next { next, .. } => {
                plan.state = PlanState::Open;
                plan.next = Some(next.clone());
                plan.worded = Some(at);
                plan.set = at;
                plan.unanswered = None;
            }
            PlanMove::Worded { step, what, .. } => {
                let Some(next) = plan.next.as_mut().filter(|n| *n == step) else {
                    continue;
                };
                next.what.clone_from(what);
                plan.worded = None;
            }
            PlanMove::Done { .. } if !plan.kept.is_empty() => {
                plan.end(PlanState::Done, "A step was kept and the aim was met.");
            }
            PlanMove::Drop { why, .. } => plan.end(PlanState::Dropped, why),
            PlanMove::New { .. } | PlanMove::Done { .. } => continue,
        }
        plan.touch(entry.seq);
    }
}

fn overdue(life: &mut Life, agent: &str, at: Ms, seq: Seq) {
    for plan in life.plans.values_mut() {
        if plan.active_for(agent) && plan.next.as_ref().is_some_and(|n| n.at < at) {
            plan.next = None;
            plan.unanswered.get_or_insert(0);
            plan.touch(seq);
        }
    }
}

fn judge(life: &mut Life, setting: &Setting, tick: &Tick, seq: Seq) {
    let day =
        |at: Ms| (i128::from(at / 60_000) + i128::from(setting.utc_offset_min)).div_euclid(1440);
    // A missed meeting outweighs a successful trip by the other participant.
    let mut results = std::collections::BTreeMap::new();
    for verdict in &tick.verdicts {
        let attempt = &verdict.attempt;
        let Some(id) = &attempt.plan else { continue };
        let Some(plan) = life.plans.get_mut(id) else {
            continue;
        };
        if !plan.active_for(&verdict.agent) || plan.state != PlanState::Open {
            continue;
        }
        plan.touch(seq);
        if plan
            .next
            .as_ref()
            .is_some_and(|next| day(next.at) != day(tick.at) || next.place != attempt.place)
        {
            continue;
        }
        *results.entry(id).or_insert(true) &=
            verdict.result == Outcome::Went && verdict.missed.is_empty();
    }
    for (id, kept) in results {
        if let Some(plan) = life.plans.get_mut(id) {
            plan.next = None;
            plan.unanswered = (!kept).then_some(0);
            if kept {
                plan.kept.push(seq);
            }
        }
    }
}

pub(super) fn apply(life: &mut Life, before: &Life, setting: &Setting, entry: &Entry<'_>) {
    match entry.body {
        Body::Sleep(sleep) => {
            overdue(life, &sleep.agent, sleep.at, entry.seq);
            sprout(life, setting);
        }
        Body::Wake(wake) => {
            overdue(life, &wake.agent, wake.at, entry.seq);
            moves(life, entry, &wake.agent, wake.at, &wake.plans);
            for plan in life.plans.values_mut() {
                if plan.agents.first() != Some(&wake.agent) || plan.trail.last() == Some(&entry.seq)
                {
                    continue;
                }
                if let Some(count) = plan.unanswered {
                    let wakes = count.saturating_add(1);
                    plan.unanswered = Some(wakes);
                    // Another day without an answer is no event. Giving up is.
                    if wakes >= setting.rules.lapse_days {
                        plan.touch(entry.seq);
                        plan.end(PlanState::Failed, "A missed step went unanswered.");
                    }
                }
            }
        }
        Body::Rethink(r) => moves(life, entry, &r.agent, r.at, &r.plans),
        Body::Close(close) => {
            let agents = before
                .meeting
                .as_ref()
                .filter(|m| m.open.meeting == close.meeting)
                .map(|m| m.open.encounter.agents.to_vec())
                .or_else(|| {
                    let (a, b) = close.meeting.rsplit('/').next()?.split_once('+')?;
                    Some(vec![a.into(), b.into()])
                })
                .unwrap_or_else(|| close.sides.iter().map(|s| s.agent.clone()).collect());
            if agents.len() == 2 {
                for (n, offer) in meet::proposed(before, close) {
                    let id = format!("{}#open{n}", entry.key);
                    settle(life, id, &agents, &offer, (entry.seq, close), false);
                }
                for (n, offer) in meet::standing(setting, before, close) {
                    if offer.basis.is_some() {
                        let new = || format!("{}#{n}", entry.key);
                        let id = offer.plan.clone().unwrap_or_else(new);
                        settle(life, id, &agents, &offer, (entry.seq, close), true);
                        continue;
                    }
                    if let Some(id) = &offer.plan {
                        let shared = |p: &&mut Plan| agents.iter().all(|a| p.active_for(a));
                        if let Some(plan) = life.plans.get_mut(id).filter(shared) {
                            if offer.over {
                                plan.end(PlanState::Dropped, "They let it go together.");
                            } else if offer.next.is_some() {
                                plan.state = PlanState::Open;
                                plan.next.clone_from(&offer.next);
                                plan.worded = Some(close.at);
                                plan.set = close.until;
                                plan.unanswered = None;
                            }
                            plan.touch(entry.seq);
                        }
                        continue;
                    }
                    life.plans.insert(
                        format!("{}#{n}", entry.key),
                        Plan::open(
                            agents.clone(),
                            &offer.aim,
                            offer.next.clone(),
                            Some((entry.seq, close.at)),
                            close.until,
                        ),
                    );
                }
            }
        }
        Body::Tick(tick) => judge(life, setting, tick, entry.seq),
        Body::Gap(gap) => {
            for plan in life.plans.values_mut() {
                if plan
                    .next
                    .as_ref()
                    .is_some_and(|n| (gap.from..=gap.to).contains(&n.at))
                {
                    plan.next = None;
                    plan.state = PlanState::Held;
                    plan.touch(entry.seq);
                }
            }
            sprout(life, setting);
        }
        Body::Chat(_) | Body::Open(_) | Body::Turn(_) | Body::In(_) | Body::Talked(_) => {}
    }
}

pub(super) fn today(life: &Life, agent: &str, from: Ms, until: Ms) -> Vec<Attempt> {
    let mut attempts = Vec::new();
    for (id, plan) in &life.plans {
        let Some(next) = &plan.next else { continue };
        if plan.state == PlanState::Open
            && plan.active_for(agent)
            && (from..until).contains(&next.at)
        {
            attempts.push(Attempt {
                at: next.at,
                until: next.at.saturating_add(3_600_000).min(until),
                place: next.place.clone(),
                what: next.what.clone(),
                with: plan
                    .agents
                    .iter()
                    .filter(|a| *a != agent)
                    .cloned()
                    .collect(),
                plan: Some(id.clone()),
            });
        }
    }
    attempts.sort_by_key(|a| a.at);
    attempts
}

pub(super) fn unanswered(life: &Life, agent: &str) -> Vec<PlanId> {
    life.plans
        .iter()
        .filter(|(_, p)| {
            p.active_for(agent) && (p.state == PlanState::Held || p.unanswered.is_some())
        })
        .map(|(id, _)| id.clone())
        .collect()
}
