// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use std::collections::BTreeMap;

pub(super) struct Agenda {
    pub today: Vec<Attempt>,
    pub unanswered: Vec<PlanId>,
    pub unread: Vec<Seq>,
}

fn clock(min: u32) -> String {
    format!("{:02}:{:02}", min / 60, min % 60)
}

impl Day<'_> {
    pub(super) fn today(&self) -> Vec<Attempt> {
        if matches!(self.due, Due::Wake { .. }) {
            plan::today(self.life, &self.who.id, self.at, self.until())
        } else {
            self.remaining().to_vec()
        }
    }

    pub(super) fn agenda(&self) -> Agenda {
        let id = &self.who.id;
        let waking = matches!(self.due, Due::Wake { .. });
        Agenda {
            today: self.today(),
            unanswered: plan::unanswered(self.life, id),
            unread: if waking {
                post::unread(self.life, id)
            } else {
                vec![]
            },
        }
    }

    pub(super) fn shown_posts<'a>(
        &'a self,
        ids: &'a [Seq],
    ) -> impl Iterator<Item = (Seq, &'a Post)> {
        ids.iter()
            .filter_map(|id| self.life.posts.get(id).map(|p| (*id, p)))
    }

    pub(super) fn open(&self, plan: &Plan) -> bool {
        matches!(plan.state, PlanState::Open | PlanState::Held)
            && plan.agents.contains(&self.who.id)
    }

    /// What two agreed on stands until both change it. Alone, one can only call it off.
    pub(super) fn agreed(&self, plan: &Plan) -> bool {
        // One with a guest has no step to move: nobody can tell when they are here.
        plan.by.is_some()
            || plan.agents.len() > 1 && plan.next.as_ref().is_some_and(|n| n.at >= self.at)
    }

    /// The plans that `next`, `done` and `drop` may name now.
    pub(super) fn choices(&self) -> [Vec<&PlanId>; 3] {
        let pick = |fits: &dyn Fn(&Plan) -> bool| {
            let plans = self.life.plans.iter();
            plans
                .filter(|(_, p)| self.open(p) && fits(p))
                .map(|(id, _)| id)
                .collect()
        };
        [
            pick(&|p| !self.agreed(p)),
            pick(&|p| !self.agreed(p) && !p.kept.is_empty()),
            pick(&|_| true),
        ]
    }

    /// The journey this character is on while thinking again.
    pub(super) fn way(&self) -> Option<judge::Way> {
        matches!(self.due, Due::Rethink { .. })
            .then(|| judge::departed(self.setting, self.life, &self.who.id, self.at))?
    }

    /// Where this character is, and from when they can leave. On the way it is where they set out
    /// from, once they are back there.
    pub(super) fn here(&self) -> (&PlaceId, Ms) {
        match self.life.stays.get(&self.who.id) {
            Some(stay) => {
                let free = match self.due {
                    Due::Rethink { .. } => stay.talk_until,
                    _ => stay.busy_until,
                };
                let back = self.way().map_or(self.at, |w| w.back);
                (&stay.place, free.max(back))
            }
            None => (&self.who.home, self.at),
        }
    }

    /// When everyone else in the plan is awake to hear of a new step.
    pub(super) fn all_awake(&self, plan: &Plan) -> Ms {
        let others = plan.agents.iter().filter(|a| **a != self.who.id);
        others
            .filter_map(|a| match self.life.days.get(a) {
                Some(d) => (!d.awake).then_some(d.until),
                None => {
                    let person = self.setting.person(a)?;
                    Some(clock::first_rise(self.setting, self.life, person))
                }
            })
            .fold(self.at, Ms::max)
    }

    pub(super) fn people(&self) -> BTreeSet<&str> {
        let id = &self.who.id;
        let mut ids = BTreeSet::new();
        for tie in &self.setting.ties {
            if tie.from == *id {
                ids.insert(tie.toward.as_str());
            }
        }
        for (a, b) in &self.life.met {
            if a == id {
                ids.insert(b.as_str());
            }
        }
        for plan in self.life.plans.values().filter(|p| p.agents.contains(id)) {
            ids.extend(plan.agents.iter().map(String::as_str));
        }
        for k in self.life.known.get(id).into_iter().flatten() {
            // Seeing someone does not tell who they are.
            match &k.how {
                How::Heard { from, .. } | How::Read { author: from } => {
                    ids.insert(from);
                }
                _ => {}
            }
        }
        // They can look for whoever they stood with, even without a name.
        let stood = |a: &str, b: &str| self.life.chatted.contains_key(&format!("{a}+{b}"));
        for p in &self.setting.cast {
            if stood(id, &p.id) || stood(&p.id, id) {
                ids.insert(&p.id);
            }
        }
        ids.retain(|a| *a != id && self.setting.person(a).is_some());
        ids
    }

    /// What changes least comes first, so that a character's runs share their front. What is
    /// planned comes late and the time last.
    pub(super) fn morning(&self, agenda: Agenda, minds: &Minds, remembered: &[&String]) -> Value {
        let id = &self.who.id;
        let (here, free) = self.here();
        let places: Vec<_> = self
            .setting
            .places
            .iter()
            .map(|p| {
                let open: Vec<_> = p.open.iter().map(|&(a, b)| [clock(a), clock(b)]).collect();
                let travel = self.setting.travel(here, &p.id) / 60_000;
                json!({"id":p.id, "name":p.name, "open":open, "travel_minutes":travel})
            })
            .collect();
        let people: Vec<_> = self
            .people()
            .into_iter()
            .filter_map(|a| self.setting.person(a))
            .map(|p| {
                let toward = bond::toward(self.setting, self.life, minds, id, &p.id);
                let seen = known::seen(self.life, id, &p.id)
                    .map(|(at, place)| json!({"at":at,"place":place}));
                let name = known::knows_name(self.setting, self.life, id, &p.id).then_some(&p.name);
                json!({"id":p.id,"name":name,"toward":toward,"seen":seen})
            })
            .collect();
        let plans: BTreeMap<_, _> = self
            .life
            .plans
            .iter()
            .filter(|(_, p)| self.open(p))
            .map(|(id, p)| {
                let mut item = json!(p);
                item["aim"] = json!(p.told(self.setting));
                item["next"] = json!(p.coming(self.setting, self.at));
                let awake = self.all_awake(p);
                if awake > self.at {
                    item["not_before"] = json!(self.setting.stamp(awake));
                }
                (id, item)
            })
            .collect();
        let today: Vec<_> = agenda.today.iter().map(|a| json!(a)).collect();
        let alone = known::alone(self.setting, self.who);
        let alone: Vec<_> = alone.into_iter().chain(&self.who.secrets).collect();
        let mut input = json!({"agent":id,"only_you_know":alone,"places":places,
            "known":known::brief(self.setting, self.life, id),"people":people,"remembered":remembered});
        if let Due::Rethink { about, .. } = self.due {
            let doing = self.life.stays.get(id).filter(|s| s.busy_until > free);
            input["doing"] = json!(doing.map(|s| json!({"what":s.what,"until":s.busy_until})));
            input["news"] = json!(known::news(self.life, id, about));
        } else {
            input["posts"] = Value::Array(
                self.shown_posts(&agenda.unread)
                    .map(|(seq, p)| json!({"seq":seq,"author":p.author,"text":p.text}))
                    .collect(),
            );
        }
        input["plans"] = json!(plans);
        let [next, done, drop] = self.choices();
        input["plan_moves"] = json!({"next":next,"done":done,"drop":drop});
        input["unanswered"] = json!(agenda.unanswered);
        input["today"] = json!(today);
        let leaning: Vec<_> = self
            .leaning()
            .map(|(id, p)| {
                let what = p.next.as_ref().map(|n| &n.what);
                let written = p.worded.map(|at| self.setting.stamp(at));
                json!({"plan":id,"what":what,"written":written})
            })
            .collect();
        if !leaning.is_empty() {
            input["reword"] = json!(leaning);
        }
        input["here"] = json!(here);
        if let Some(way) = self.way() {
            input["on_the_way"] = json!({"to":way.to,"there":self.setting.stamp(way.there)});
        }
        input["free_from"] = json!(self.setting.stamp(free));
        input["bedtime"] = json!(self.setting.stamp(self.until()));
        input["now"] = json!(self.setting.stamp(self.at));
        input
    }
}
