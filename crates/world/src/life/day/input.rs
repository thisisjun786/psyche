// SPDX-License-Identifier: MIT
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
        plan.agents.len() > 1 && plan.next.as_ref().is_some_and(|n| n.at >= self.at)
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

    pub(super) fn morning(&self, agenda: Agenda) -> Value {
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
                let toward = bond::toward(self.setting, self.life, id, &p.id);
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
        let mut input = json!({"now":self.setting.stamp(self.at),"bedtime":self.setting.stamp(self.until()),
            "here":here,"free_from":self.setting.stamp(free),"places":places,"people":people,"plans":plans,"today":today,"unanswered":agenda.unanswered});
        let others = self.setting.cast.iter().filter(|c| c.id != *id);
        let shared: BTreeSet<_> = others.flat_map(|c| &c.knows).collect();
        let alone = self.who.knows.iter().filter(|k| !shared.contains(k));
        input["only_you_know"] = alone.map(|k| json!(k)).collect();
        if let Some(way) = self.way() {
            input["on_the_way"] = json!({"to":way.to,"there":self.setting.stamp(way.there)});
        }
        if let Due::Rethink { about, .. } = self.due {
            let doing = self.life.stays.get(id).filter(|s| s.busy_until > free);
            input["doing"] = json!(doing.map(|s| json!({"what":s.what,"until":s.busy_until})));
            input["news"] = json!(
                self.life
                    .known
                    .get(id)
                    .into_iter()
                    .flatten()
                    .filter(|k| about.contains(&k.seq))
                    .collect::<Vec<_>>()
            );
        } else {
            input["posts"] = Value::Array(
                self.shown_posts(&agenda.unread)
                    .map(|(seq, p)| json!({"seq":seq,"author":p.author,"text":p.text}))
                    .collect(),
            );
        }
        input
    }
}
