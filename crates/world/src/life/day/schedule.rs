// SPDX-License-Identifier: MIT
use super::*;
use std::cmp::Reverse;

const MINUTE: Ms = 60_000;

/// What the answer being read has changed so far.
#[derive(Default)]
struct Changes {
    /// Every plan a move was written about, refused or not.
    named: BTreeSet<PlanId>,
    plans: BTreeSet<PlanId>,
    /// When its new steps start.
    times: Vec<Ms>,
}

fn insert(tries: &mut Vec<Attempt>, attempt: Attempt) {
    let i = tries.partition_point(|a| a.until <= attempt.at);
    if attempt.at < attempt.until && tries.get(i).is_none_or(|a| attempt.until <= a.at) {
        tries.insert(i, attempt);
    }
}

/// What someone does. The notes on written days are for reading only.
fn step(value: &Value) -> Option<String> {
    text(value)
        .map(|t| ask::undated(&t))
        .filter(|t| !t.trim().is_empty())
}

impl Day<'_> {
    /// The steps of today that were worded before it and speak of a day as theirs.
    pub(super) fn leaning(&self) -> impl Iterator<Item = (&PlanId, &Plan)> {
        let wakes = matches!(self.due, Due::Wake { .. });
        let today = self.at..self.until();
        self.life.plans.iter().filter(move |(_, p)| {
            let due = p.next.as_ref().is_some_and(|n| today.contains(&n.at));
            wakes && due && p.state == PlanState::Open && p.active_for(&self.who.id) && p.leans()
        })
    }

    /// Those steps in the words of today. Nothing but the words can change.
    fn reworded(&self, answer: &Value, done: &Changes) -> Vec<PlanMove> {
        let new = |id: &PlanId| {
            let mut said = items(answer, "reworded").iter();
            step(&said.find(|v| v["plan"] == id.as_str())?["what"])
        };
        self.leaning()
            .filter(|(id, _)| !done.plans.contains(*id))
            .filter_map(|(id, p)| {
                let next = Next {
                    what: new(id)?,
                    ..p.next.clone()?
                };
                // The one who wakes first words it for both, with only their own mind before them.
                if p.agents.len() > 1
                    && !ask::only_the_day_differs(&next.what, &p.next.as_ref()?.what)
                {
                    return None;
                }
                let plan = id.clone();
                Some(PlanMove::Next { plan, next })
            })
            .collect()
    }

    fn ordinary(&self, v: &Value, people: &BTreeSet<&str>) -> Option<Attempt> {
        let at = self.setting.upcoming(self.at, ask::minute(&v["at"])?);
        let until = self.setting.upcoming(self.at, ask::minute(&v["until"])?);
        let with: Vec<AgentId> = serde_json::from_value(v["with"].clone()).ok()?;
        if until > self.until() || at >= until || with.iter().any(|a| !people.contains(a.as_str()))
        {
            return None;
        }
        Some(Attempt {
            at,
            until,
            place: self.setting.place(v["place"].as_str()?)?.id.clone(),
            what: step(&v["what"])?,
            with,
            plan: None,
        })
    }

    fn next(&self, v: &Value) -> Option<Next> {
        Some(Next {
            at: ask::when(self.setting, self.at, v)?,
            place: self.setting.place(v["place"].as_str()?)?.id.clone(),
            what: step(&v["what"])?,
        })
    }

    /// Whether they can still get there from where they are now.
    fn reaches(&self, next: &Next) -> bool {
        let (here, free) = self.here();
        next.at >= free.saturating_add(self.setting.travel(here, &next.place))
    }

    /// The dated steps this day holds already.
    pub(super) fn promised(&self, changed: &BTreeSet<PlanId>) -> Vec<Attempt> {
        let mut tries = vec![];
        let mut today = self.today();
        // Where two dates collide, what was agreed with someone comes first, the latest word before older ones.
        today.sort_by_key(|a| {
            let plan = a.plan.as_ref().and_then(|id| self.life.plans.get(id));
            (a.with.is_empty(), Reverse(plan.map_or(0, |p| p.set)))
        });
        // Waking and new words come before the tick of a step due at the same instant.
        for mut a in today {
            if let Some(id) = &a.plan
                && !changed.contains(id)
                && a.at >= self.at
            {
                a.until = a.until.min(self.until());
                insert(&mut tries, a);
            }
        }
        tries
    }

    /// Whether everyone in it is up then, and no other dated step of theirs is in the way.
    fn free(&self, next: &Next, id: &str, agents: &[AgentId], done: &Changes) -> bool {
        let near = |at: Ms| at.abs_diff(next.at) < 60 * MINUTE;
        let mut others = self.life.plans.iter().filter(|(other, p)| {
            other.as_str() != id
                && !done.plans.contains(*other)
                && p.state == PlanState::Open
                && p.agents.iter().any(|a| agents.contains(a))
        });
        agents
            .iter()
            .all(|a| clock::up_for(self.setting, self.life, a, 0, next))
            && !done.times.iter().any(|at| near(*at))
            && !others.any(|(_, p)| {
                p.next
                    .as_ref()
                    .is_some_and(|n| n.at >= self.at && near(n.at))
            })
    }

    fn change(&self, v: &Value, done: &mut Changes) -> Option<PlanMove> {
        if v["move"] == "new" {
            let aim = text(&v["purpose"])?;
            let own = std::slice::from_ref(&self.who.id);
            // A first step that cannot be leaves the plan without a date.
            let next = self
                .next(&v["next"])
                .filter(|n| self.reaches(n) && self.free(n, "", own, done));
            done.times.extend(next.as_ref().map(|n| n.at));
            return Some(PlanMove::New { aim, next });
        }
        let id = v["plan"].as_str()?;
        let p = self.life.plans.get(id).filter(|p| self.open(p))?;
        let plan = id.to_owned();
        // A plan ends only by the first word about it, even when that word was refused.
        if !done.named.insert(plan.clone()) && v["move"] != "next" {
            return None;
        }
        let change = match v["move"].as_str()? {
            "next" | "done" if self.agreed(p) => return None,
            "next" => PlanMove::Next {
                plan,
                next: self
                    .next(&v["next"])
                    .filter(|n| n.at >= self.all_awake(p) && self.reaches(n))
                    .filter(|n| self.free(n, id, &p.agents, done))?,
            },
            "drop" => PlanMove::Drop {
                plan,
                why: text(&v["why"])?,
            },
            "done" if !p.kept.is_empty() => PlanMove::Done { plan },
            _ => return None,
        };
        if !done.plans.insert(id.to_owned()) {
            return None;
        }
        if let PlanMove::Next { next, .. } = &change {
            done.times.push(next.at);
        }
        Some(change)
    }

    fn dated(&self, plans: &[PlanMove]) -> Vec<Attempt> {
        let mut n = 0;
        let mut steps = vec![];
        for change in plans {
            let (plan, next, with) = match change {
                PlanMove::New { next, .. } => {
                    let id = format!("{}#{n}", self.due.key());
                    n += 1;
                    let Some(next) = next else { continue };
                    (id, next, vec![])
                }
                PlanMove::Next { plan, next } => {
                    let with = self
                        .life
                        .plans
                        .get(plan)
                        .into_iter()
                        .flat_map(|p| &p.agents)
                        .filter(|a| *a != &self.who.id)
                        .cloned()
                        .collect();
                    (plan.clone(), next, with)
                }
                PlanMove::Drop { .. } | PlanMove::Done { .. } => continue,
            };
            if next.at < self.until() {
                steps.push(Attempt {
                    at: next.at,
                    until: next.at.saturating_add(60 * MINUTE).min(self.until()),
                    place: next.place.clone(),
                    what: next.what.clone(),
                    with,
                    plan: Some(plan),
                });
            }
        }
        steps
    }

    /// Leaves time to get from one place to the next. Dated steps stay where they are.
    fn paced(&self, tries: Vec<Attempt>) -> Vec<Attempt> {
        let (mut place, mut free) = self.here();
        let mut day: Vec<Attempt> = vec![];
        for (i, a) in tries.iter().enumerate() {
            let mut a = a.clone();
            if a.plan.is_none() {
                let ready = free.saturating_add(self.setting.travel(place, &a.place));
                a.at = a.at.max(ready.div_ceil(MINUTE) * MINUTE);
                if let Some(b) = tries.get(i + 1).filter(|b| b.plan.is_some()) {
                    let leave = b.at.saturating_sub(self.setting.travel(&a.place, &b.place));
                    a.until = a.until.min(leave);
                }
                if a.at >= a.until {
                    continue;
                }
            }
            free = a.until;
            day.push(a);
            place = &tries[i].place;
        }
        day
    }

    pub(super) fn schedule(&self, input: &Value, answer: &Value) -> Result<Body, WorkerError> {
        let mut done = Changes::default();
        // Letting go of one plan makes room for another, in whatever order they were written.
        // About one and the same plan the first word counts.
        let written = items(answer, "plans");
        let (drops, rest): (Vec<_>, Vec<_>) = written.iter().enumerate().partition(|(i, v)| {
            v["move"] == "drop" && written[..*i].iter().all(|w| w["plan"] != v["plan"])
        });
        let mut plans: Vec<_> = drops
            .into_iter()
            .chain(rest)
            .filter_map(|(_, v)| self.change(v, &mut done))
            .collect();
        let mut tries = self.promised(&done.plans);
        for a in self.dated(&plans) {
            insert(&mut tries, a);
        }
        for change in self.reworded(answer, &done) {
            if let PlanMove::Next { plan, next } = &change {
                for a in tries.iter_mut().filter(|a| a.plan.as_ref() == Some(plan)) {
                    a.what.clone_from(&next.what);
                }
            }
            plans.push(change);
        }
        let people = self.people();
        let mut ordinary: Vec<_> = items(answer, "tries")
            .iter()
            .filter_map(|v| self.ordinary(v, &people))
            .collect();
        ordinary.sort_by_key(|a| a.at);
        for a in ordinary {
            insert(&mut tries, a);
        }
        let tries = self.paced(tries);
        let read: Vec<_> = items(input, "posts")
            .iter()
            .filter_map(|v| v["seq"].as_u64())
            .collect();
        let comments: Vec<_> = items(answer, "comments")
            .iter()
            .filter_map(|v| {
                let post = v["post"].as_u64()?;
                let text = text(&v["text"])?;
                read.contains(&post).then_some(Comment { post, text })
            })
            .collect();
        // On second thought a character may give up the rest of the day.
        let nothing_left = matches!(self.due, Due::Rethink { .. })
            && answer["tries"].as_array().is_some_and(Vec::is_empty);
        let kept_schedule = nothing_left || (!tries.is_empty() && answer["tries"].is_array());
        if !kept_schedule && plans.is_empty() && comments.is_empty() {
            return Err(unusable());
        }
        let agent = self.who.id.clone();
        let day = self.day;
        let at = self.at;
        Ok(match self.due {
            Due::Rethink { about, .. } => Body::Rethink(Rethink {
                agent,
                day,
                at,
                about: about.clone(),
                tries,
                plans,
                gave_up: false,
            }),
            _ => Body::Wake(Wake {
                agent,
                day,
                at,
                until: self.until(),
                tries,
                plans,
                read,
                comments,
                gave_up: false,
            }),
        })
    }
}
