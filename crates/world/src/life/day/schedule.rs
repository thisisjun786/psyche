// SPDX-License-Identifier: MIT
use super::*;

const MINUTE: Ms = 60_000;

fn insert(tries: &mut Vec<Attempt>, attempt: Attempt) {
    let i = tries.partition_point(|a| a.until <= attempt.at);
    if attempt.at < attempt.until && tries.get(i).is_none_or(|a| attempt.until <= a.at) {
        tries.insert(i, attempt);
    }
}

impl Day<'_> {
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
            what: text(&v["what"])?,
            with,
            plan: None,
        })
    }

    fn next(&self, v: &Value) -> Option<Next> {
        Some(Next {
            at: ask::when(self.setting, self.at, v)?,
            place: self.setting.place(v["place"].as_str()?)?.id.clone(),
            what: text(&v["what"])?,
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
        // Waking and new words come before the tick of a step due at the same instant.
        for mut a in self.today() {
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

    fn change(&self, v: &Value, changed: &mut BTreeSet<PlanId>) -> Option<PlanMove> {
        if v["move"] == "new" {
            let next = if v["next"].is_null() {
                None
            } else {
                Some(self.next(&v["next"])?)
            };
            return Some(PlanMove::New {
                aim: text(&v["aim"])?,
                next: next.filter(|n| self.reaches(n)),
            });
        }
        let id = v["plan"].as_str()?;
        let p = self.life.plans.get(id).filter(|p| self.open(p))?;
        let plan = id.to_owned();
        // What two agreed on stands until both change it. Alone, one can only call it off.
        let agreed = p.agents.len() > 1 && p.next.as_ref().is_some_and(|n| n.at >= self.at);
        let change = match v["move"].as_str()? {
            "next" | "done" if agreed => return None,
            "next" => PlanMove::Next {
                plan,
                next: self
                    .next(&v["next"])
                    .filter(|n| n.at >= self.all_awake(p) && self.reaches(n))?,
            },
            "drop" => PlanMove::Drop {
                plan,
                why: text(&v["why"])?,
            },
            "done" if !p.kept.is_empty() => PlanMove::Done { plan },
            _ => return None,
        };
        changed.insert(id.to_owned()).then_some(change)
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
        let mut changed = BTreeSet::new();
        let plans: Vec<_> = items(answer, "plans")
            .iter()
            .filter_map(|v| self.change(v, &mut changed))
            .collect();
        let mut tries = self.promised(&changed);
        for a in self.dated(&plans) {
            insert(&mut tries, a);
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
