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

fn local(setting: &Setting, at: Ms) -> Value {
    let minutes = i128::from(at / 60_000) + i128::from(setting.utc_offset_min);
    let days = minutes.div_euclid(1440);
    let weekdays = [
        "Thursday",
        "Friday",
        "Saturday",
        "Sunday",
        "Monday",
        "Tuesday",
        "Wednesday",
    ];
    // Count March-based years in a Gregorian 400-year cycle from 0000-03-01.
    let z = days + 719_468;
    let d = z.rem_euclid(146_097);
    let y = (d - d / 1460 + d / 36524 - d / 146096) / 365;
    let ordinal = d - (365 * y + y / 4 - y / 100);
    let m = (5 * ordinal + 2) / 153;
    let date = ordinal - (153 * m + 2) / 5 + 1;
    let month = if m < 10 { m + 3 } else { m - 9 };
    let year = z.div_euclid(146_097) * 400 + y + i128::from(month <= 2);
    json!({"at":at, "date":format!("{year:04}-{month:02}-{date:02}"),
        "weekday":weekdays[days.rem_euclid(7) as usize], "time":clock(setting.minute(at))})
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

    /// When everyone else in the plan is awake to hear of a new step.
    pub(super) fn all_awake(&self, plan: &Plan) -> Ms {
        let others = plan.agents.iter().filter(|a| **a != self.who.id);
        others
            .filter_map(|a| match self.life.days.get(a) {
                Some(d) => (!d.awake).then_some(d.until),
                None => {
                    let person = self.setting.person(a)?;
                    Some(self.setting.upcoming(self.at, person.wakes))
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
            if b == id {
                ids.insert(a.as_str());
            }
        }
        for plan in self.life.plans.values().filter(|p| p.agents.contains(id)) {
            ids.extend(plan.agents.iter().map(String::as_str));
        }
        for k in self.life.known.get(id).into_iter().flatten() {
            ids.extend(k.with.iter().map(String::as_str));
            match &k.how {
                How::Heard { from, .. } | How::Read { author: from } => {
                    ids.insert(from);
                }
                _ => {}
            }
        }
        ids.retain(|a| *a != id && self.setting.person(a).is_some());
        ids
    }

    pub(super) fn morning(&self, agenda: Agenda) -> Value {
        let id = &self.who.id;
        let here = self.life.stays.get(id).map_or(&self.who.home, |s| &s.place);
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
                json!({"id":p.id,"name":p.name,"toward":toward})
            })
            .collect();
        let plans: BTreeMap<_, _> = self
            .life
            .plans
            .iter()
            .filter(|(_, p)| self.open(p))
            .map(|(id, p)| {
                let mut item = json!(p);
                let awake = self.all_awake(p);
                if awake > self.at {
                    item["not_before"] = local(self.setting, awake);
                }
                (id, item)
            })
            .collect();
        let today: Vec<_> = agenda
            .today
            .iter()
            .map(|a| {
                let mut item = json!(a);
                item["start"] = local(self.setting, a.at);
                item["end"] = local(self.setting, a.until);
                item
            })
            .collect();
        let mut input = json!({"now":local(self.setting,self.at),"bedtime":local(self.setting,self.until()),
            "here":here,"places":places,"people":people,"plans":plans,"today":today,"unanswered":agenda.unanswered});
        if let Due::Rethink { about, .. } = self.due {
            input["words"] = json!(
                self.life
                    .known
                    .get(id)
                    .into_iter()
                    .flatten()
                    .filter(|k| about.contains(&k.seq) && matches!(k.how, How::Told { .. }))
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
