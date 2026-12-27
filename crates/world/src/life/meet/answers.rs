// SPDX-License-Identifier: MIT
use crate::{
    draw::{draft::parse, memory},
    life::{ask, bond, known, ledger::*},
};
use contracts::run::{Asked, WorkerError};
use serde_json::Value;
use std::collections::BTreeSet;

fn text(v: &Value) -> Option<String> {
    let s = v.as_str()?;
    (s.len() <= 2048 && !s.trim().is_empty() && !s.contains(['\r', '\n', '\u{2028}', '\u{2029}']))
        .then(|| s.to_owned())
}

fn required(v: &Value) -> Result<String, WorkerError> {
    text(v).ok_or_else(|| WorkerError("missing or invalid meeting text".into()))
}

fn items(v: &Value) -> impl Iterator<Item = &Value> {
    v.as_array().into_iter().flatten()
}

pub(super) fn what(one: &Asked<'_>) -> Result<String, WorkerError> {
    let value: Value = parse(&one.answer.0)?;
    required(&value["what"])
}

fn offer(setting: &Setting, life: &Life, r: &Running, v: &Value) -> Option<Offer> {
    let at = r.open.at;
    let shared = v["plan"].as_str().and_then(|id| {
        let plan = life.plans.get(id)?;
        let pair = &r.open.encounter.agents;
        let theirs = plan.agents.len() == 2 && pair.iter().all(|a| plan.agents.contains(a));
        let open = matches!(plan.state, PlanState::Open | PlanState::Held);
        (theirs && open).then(|| (id.to_owned(), plan.aim.clone()))
    });
    let over = v["over"] == true;
    if over && shared.is_none() {
        return None;
    }
    let next = &v["next"];
    let (plan, aim) = match shared {
        Some((id, aim)) => (Some(id), aim),
        None => (None, text(&v["aim"])?),
    };
    let step = || {
        let place = setting.place(next["place"].as_str()?)?;
        let then = ask::when(setting, at, next)?;
        let up = |a: &AgentId| life.days.get(a).is_none_or(|d| then < d.until);
        let same = setting.day(then) == setting.day(at) && r.open.encounter.agents.iter().all(up);
        let what = text(&next["what"])?;
        Some(Next {
            at: then,
            place: place.id.clone(),
            what: if same {
                what
            } else {
                // Both know the aim, so it can stand in.
                ask::on_its_day(what).or_else(|| ask::on_its_day(aim.clone()))?
            },
        })
    };
    let next = if over { None } else { step() };
    Some(Offer {
        plan,
        aim,
        next,
        over,
    })
}

fn outstanding<'a>(turns: &'a [Turn], agent: &str, n: u32) -> Option<&'a Offer> {
    let index = turns.iter().position(|t| t.n == n)?;
    let (turn, later) = turns.get(index..)?.split_first()?;
    if turn.agent == agent
        || later.iter().any(|t| {
            t.words
                .as_ref()
                .and_then(|w| w.answer.as_ref())
                .is_some_and(|a| a.offer == n)
        })
    {
        return None;
    }
    turn.words.as_ref()?.offer.as_ref()
}

/// What both said yes to. About one plan the last word counts.
pub(super) fn agreements(turns: &[Turn]) -> Vec<Offer> {
    let mut decided = BTreeSet::new();
    let mut agreed: Vec<_> = turns
        .iter()
        .enumerate()
        .rev()
        .filter_map(|(i, t)| {
            let answer = t.words.as_ref()?.answer.as_ref()?;
            if !answer.yes {
                return None;
            }
            outstanding(&turns[..i], &t.agent, answer.offer).cloned()
        })
        .filter(|o| match &o.plan {
            Some(id) => (o.over || o.next.is_some()) && decided.insert(id.clone()),
            None => true,
        })
        .collect();
    agreed.reverse();
    agreed
}

pub(super) fn words(
    setting: &Setting,
    life: &Life,
    r: &Running,
    agent: &str,
    one: &Asked<'_>,
) -> Result<Words, WorkerError> {
    let v: Value = parse(&one.answer.0)?;
    let answer = serde_json::from_value::<Answer>(v["answer"].clone())
        .ok()
        .filter(|a| outstanding(&r.turns, agent, a.offer).is_some());
    let mentions = items(&v["mentions"])
        .filter_map(Value::as_u64)
        .filter(|&seq| known::knows(life, agent, seq))
        .collect();
    let does = text(&v["does"]);
    // A gesture alone is an answer too.
    let say = match (text(&v["say"]), &does) {
        (None, Some(_)) if v["say"].as_str().is_some_and(|s| s.trim().is_empty()) => String::new(),
        _ => required(&v["say"])?,
    };
    Ok(Words {
        say,
        does,
        offer: offer(setting, life, r, &v["offer"]),
        answer,
        mentions,
        leaves: v["leaves"] == true,
    })
}

fn shift(v: &Value) -> Option<Shift> {
    let because = items(&v["because"])
        .filter_map(|c| {
            if c == "this" {
                Some(Cause::This)
            } else {
                c.as_u64().map(Cause::Record)
            }
        })
        .collect();
    Some(Shift {
        toward: text(&v["toward"])?,
        way: serde_json::from_value(v["way"].clone()).ok()?,
        because,
        note: text(&v["note"])?,
    })
}

/// Whether a note repeats a line of the talk, which nothing keeps.
fn quotes(note: &str, turns: &[Turn]) -> bool {
    let said: Vec<_> = turns
        .iter()
        .filter_map(|t| t.words.as_ref())
        .map(|w| w.say.trim())
        .filter(|say| !say.is_empty())
        .collect();
    // A line of a word or two counts where it stands by itself, not inside another word.
    let whole = |say: &&str| {
        note.match_indices(*say).any(|(i, _)| {
            !note[..i].ends_with(char::is_alphanumeric)
                && !note[i + say.len()..].starts_with(char::is_alphanumeric)
        })
    };
    said.iter().any(whole) || memory::copied(&note.into(), &said, &[])
}

pub(super) fn side(
    life: &Life,
    r: &Running,
    index: usize,
    one: &Asked<'_>,
) -> Result<Side, WorkerError> {
    let v: Value = parse(&one.answer.0)?;
    let pair = &r.open.encounter.agents;
    let agent = &pair[index];
    let other = &pair[1 - index];
    let heard = items(&v["heard"])
        .filter_map(|h| {
            let about = h["about"].as_u64()?;
            if !r.turns.iter().any(|t| {
                t.agent == *other
                    && t.words
                        .as_ref()
                        .is_some_and(|w| w.mentions.contains(&about))
            }) {
                return None;
            }
            Some(Heard {
                from: other.clone(),
                about,
                text: text(&h["text"])?,
            })
        })
        .collect();
    let (shifts, matters) = bond::admit(
        life,
        agent,
        std::slice::from_ref(other),
        items(&v["shifts"]).filter_map(shift).collect(),
        bond::moves(&v["matters"]),
    );
    Ok(Side {
        agent: agent.clone(),
        felt: required(&v["felt"])?,
        manner: text(&v["manner"]).filter(|t| bond::text_ok(t) && !quotes(t, &r.turns)),
        told: items(&v["told"]).filter_map(text).collect(),
        heard,
        shifts,
        matters,
    })
}
