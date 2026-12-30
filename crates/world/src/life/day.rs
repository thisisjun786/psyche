// SPDX-License-Identifier: AGPL-3.0-only
//! One private decision at waking, on new information, or at bedtime.
mod bedtime;
#[cfg(test)]
mod bedtime_tests;
mod input;
mod schedule;
mod schema;
#[cfg(test)]
mod tests;

use super::{ask, bond, clock, judge, known, ledger::*, plan, post};
use crate::draw::draft::parse;
use psys_outlets::run::{Asked, Runs, WorkerError};
use serde_json::{Value, json};
use std::collections::BTreeSet;

const MORNING: &str = "Choose a handful of things you actually want to try before bed. If there is news, reconsider only the remaining day in its light: leave out what is already done or settled and keep what still makes sense. What you are doing now ends unless you list it again from free_from on. Return the full remaining list of ordinary tries, including any you still want. Look at recent days. Let one small, concrete, unfinished detail pull you somewhere different today. Leave room for habit, hesitation and empty time. Meals and chores at home go on without being listed: list one only when there is something of you in how you do it. Going out to eat is a try like any other: you are only where a try has taken you. You owe nobody a list of achievements. When something has got hold of you that today will not finish, and nothing in plans holds it already, open it as a new plan with its own purpose, so that it is still yours tomorrow. Many mornings bring none: what you already have in plans comes first.
Use local HH:MM after now, ending by bedtime. Midnight does not end your waking day. Check opening hours and travel. Use only supplied place and people ids. A person whose name is null is one you cannot name. With means whom you seek, never a promise they will come. Whatever needs someone else, like asking, showing or handing over, names them in with. seen is where you last saw them, not where they are now: go where what you know of them makes it likely. Onlookers see every attempt's what and every next step's what. Whoever is in the same place reads it word for word and knows it from then on. Write only what you set out to do as someone across the room could see it: nothing in only_you_know, which nobody else here knows, and nothing hidden is named there, only the movement it takes. Never a motive, secret or feeling, never the words you mean to say to someone, and never how it turns out. Put motives in the purpose of a new plan.
Dated steps are kept automatically. Do not repeat them as tries. A plan whose next is null has no step yet. Give it one with next if you still want it. Answer unanswered plans. Use next to move a step, drop to cancel with a reason, done only after a kept step, and new only for a personal plan. A dated step of a plan with more than one agent stands as agreed: only the two of you can move it, when you talk. Alone you either keep it or drop it, and the other is told why. Anything you mean to do by yourself is a try or a new plan, never the next of a shared one. For a next step, days counts local calendar midnights from now, zero for today. The what of a step on another day, and the purpose of a new plan, are read on later days: say outright what they refer to, never with a word like today, yesterday, tomorrow or now. The what of a shared step goes into everyone's day, so say plainly what you do together, naming no one and in nobody's voice. A shared plan with not_before has someone still asleep, so its step cannot come earlier than that. A shared agreement requires an accepted offer. Only comment on shown posts if you feel like it. Never quote private memories, messages or posts. Keep each text on one line.";

/// Asked only on a morning that has such a step.
const REWORD: &str = "Each item of reword is a step of today that was worded earlier, at the time in written. A word like today, yesterday or now in it may speak of that time or already of this day, and two such words in one step may differ. For each thing it points at, look in what you know for the day it was really made or done. Then in reworded give the step with its plan id, saying it so that it is true read today. Where it already is, leave it. Where you cannot tell the day, leave the day out. Change only such words. Same act, nothing added, no date in brackets. The time, the place and the people stay as they are.";

/// Asked only while something agreed on with a guest is open.
const VISITOR: &str = "A plan with by was agreed in a talk with someone who comes and goes, and by put it forward. It has no step and needs none. What you owe in it you do yourself, as a try. It stands until it is done or you two settle it, however many days that takes: drop it only when it can no longer hold.";

const NIGHT: &str = "Look back in your own voice, the way you talk to yourself. In went take up the successful ticks that left something with you, each by its tick number, and leave out what went like any other day. For something you did alone, describe the recorded action in your own words. Never give a result for a failed attempt or add details that were not recorded. Never invent a conversation, an agreement or anyone's presence. A missed person was absent. Keep recorded chats and meetings as they were. Never contradict anything in told. Whatever was offered, agreed or promised stays with the one who did it, with its amounts and dates as they were.
Write a short personal summary of this day only. The day is ticks, meetings and told. What known holds from earlier days is background, never something that happened today. Leave unfinished things unfinished. post is a line of yours on the timeline, where everyone here and the person can read it. Go by how open your character is: someone chatty puts up something small on most nights, someone sparing with words lets most nights pass, someone closed hardly ever does it. posted is what you put up lately: never say the same again, and unless you are the chatty kind stay quiet the night after. It can be small, something seen, made, wondered about or funny, and it need not sum up the day. Null means nothing tonight. Never quote or summarize private memories, messages or posts. Record what happened without inferring changes in feelings, tastes or relationships. Empty lists are fine. Keep each text on one line.";

struct Day<'a> {
    setting: &'a Setting,
    life: &'a Life,
    due: &'a Due,
    who: &'a Character,
    day: u32,
    at: Ms,
}

impl<'a> Day<'a> {
    fn new(setting: &'a Setting, life: &'a Life, due: &'a Due) -> Result<Self, WorkerError> {
        let (agent, day, at) = match due {
            Due::Wake { agent, day, at }
            | Due::Rethink { agent, day, at, .. }
            | Due::Sleep { agent, day, at } => (agent, *day, *at),
            _ => return Err(WorkerError("expected a day decision".into())),
        };
        let who = setting
            .person(agent)
            .ok_or_else(|| WorkerError("unknown sleeper".into()))?;
        Ok(Self {
            setting,
            life,
            due,
            who,
            day,
            at,
        })
    }

    fn until(&self) -> Ms {
        if matches!(self.due, Due::Rethink { .. })
            && let Some(state) = self.life.days.get(&self.who.id)
        {
            return state.until;
        }
        self.setting.upcoming(self.at, self.who.sleeps)
    }

    fn remaining(&self) -> &[Attempt] {
        self.life.days.get(&self.who.id).map_or(&[], |d| &d.tries)
    }

    fn sleep(&self) -> Sleep {
        Sleep {
            agent: self.who.id.clone(),
            day: self.day,
            at: self.at,
            next_wake: clock::rises(self.setting, self.life, self.who, self.at),
            went: vec![],
            summary: None,
            post: None,
            matters: vec![],
        }
    }
}

pub(super) fn ask(
    setting: &Setting,
    life: &Life,
    due: &Due,
    remembered: &[(AgentId, String)],
) -> Result<Runs, WorkerError> {
    let day = Day::new(setting, life, due)?;
    let id = &day.who.id;
    let (task, mut input, schema) = match due {
        Due::Sleep { .. } => (
            format!("{NIGHT}\n{}", bond::MATTERS),
            day.bedtime(),
            schema::night(),
        ),
        _ => {
            let mut task = MORNING.to_owned();
            let mut input = day.morning(day.agenda());
            let mut schema = schema::morning(matches!(due, Due::Wake { .. }), day.choices());
            if life.plans.values().any(|p| p.by.is_some() && day.open(p)) {
                task = format!("{task}\n{VISITOR}");
            }
            let leaning: Vec<_> = day.leaning().collect();
            if !leaning.is_empty() {
                task = format!("{task}\n{REWORD}");
                input["reword"] = leaning
                    .iter()
                    .map(|(id, p)| {
                        let what = p.next.as_ref().map(|n| &n.what);
                        json!({"plan":id,"what":what,"written":p.worded.map(|at| setting.stamp(at))})
                    })
                    .collect();
                schema::reworded(&mut schema, leaning.iter().map(|(id, _)| *id).collect());
            }
            (task, input, schema)
        }
    };
    input["step"] = json!(due.key());
    input["agent"] = json!(id);
    input["known"] = known::brief(setting, life, id);
    input["remembered"] = json!(
        remembered
            .iter()
            .filter(|(a, _)| a == id)
            .map(|(_, text)| text)
            .collect::<Vec<_>>()
    );
    Ok(Runs::one(ask::run(
        setting,
        "life_day",
        Some(id),
        ask::as_character(day.who, &task),
        &input,
        &schema,
    )))
}

pub(super) fn read(
    setting: &Setting,
    life: &Life,
    due: &Due,
    asked: &[Asked<'_>],
) -> Result<Body, WorkerError> {
    let day = Day::new(setting, life, due)?;
    let [Asked { run, answer }] = asked else {
        return Err(WorkerError("expected one day answer".into()));
    };
    let input: Value = parse(&run.input)?;
    if run.owner != setting.owner || input["step"] != due.key() || input["agent"] != day.who.id {
        return Err(WorkerError("wrong day input".into()));
    }
    let answer: Value = parse(&answer.0)?;
    match due {
        Due::Sleep { .. } => day.reflect(&answer),
        _ => day.schedule(&input, &answer),
    }
}

pub(super) fn give_up(setting: &Setting, life: &Life, due: &Due) -> Body {
    let Ok(day) = Day::new(setting, life, due) else {
        return Body::Gap(Gap {
            from: life.now,
            to: life.now,
        });
    };
    match due {
        Due::Sleep { .. } => Body::Sleep(day.sleep()),
        Due::Rethink {
            agent,
            day: n,
            at,
            about,
        } => Body::Rethink(Rethink {
            agent: agent.clone(),
            day: *n,
            at: *at,
            about: about.clone(),
            tries: day.remaining().to_vec(),
            plans: vec![],
            gave_up: true,
        }),
        _ => Body::Wake(Wake {
            agent: day.who.id.clone(),
            day: day.day,
            at: day.at,
            until: day.until(),
            tries: day.promised(&BTreeSet::new()),
            plans: vec![],
            read: day
                .shown_posts(&post::unread(life, &day.who.id))
                .map(|(seq, _)| seq)
                .collect(),
            comments: vec![],
            gave_up: true,
        }),
    }
}

fn items<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    value[key].as_array().map_or(&[], Vec::as_slice)
}

fn text(value: &Value) -> Option<String> {
    let s = value.as_str()?;
    (s.len() <= 2048
        && !s.trim().is_empty()
        && !s.contains(['\n', '\r', '\u{85}', '\u{2028}', '\u{2029}']))
    .then(|| s.to_owned())
}

fn unusable() -> WorkerError {
    WorkerError("no usable day answer".into())
}
