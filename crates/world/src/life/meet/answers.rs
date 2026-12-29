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
    let what = required(&value["what"])?;
    if !crate::prose::finished(&what) {
        return Err(WorkerError("meeting account stops midway".into()));
    }
    Ok(what)
}

fn offer(setting: &Setting, life: &Life, r: &Running, v: &Value) -> Option<Offer> {
    let at = r.open.at;
    let shared = v["plan"].as_str().and_then(|id| {
        let plan = life.plans.get(id)?;
        let pair = &r.open.encounter.agents;
        let theirs = plan.agents.len() == 2 && pair.iter().all(|a| plan.agents.contains(a));
        let open = matches!(plan.state, PlanState::Open | PlanState::Held);
        (theirs && open).then(|| (id.to_owned(), plan))
    });
    let over = v["over"] == true;
    if over && shared.is_none() {
        return None;
    }
    let next = &v["next"];
    let plain = |v: &Value| {
        let text = ask::undated(&text(v)?);
        (!text.trim().is_empty()).then_some(text)
    };
    let (plan, aim) = match shared {
        Some((id, plan)) => (Some(id), plan.told(setting)),
        None => (None, plain(&v["aim"])?),
    };
    let step = || {
        let place = setting.place(next["place"].as_str()?)?;
        Some(Next {
            at: ask::when(setting, at, next)?,
            place: place.id.clone(),
            what: plain(&next["what"])?,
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
    let words = Words {
        say,
        does,
        offer: offer(setting, life, r, &v["offer"]),
        answer,
        mentions,
        leaves: v["leaves"] == true,
    };
    if gives_away(setting, life, r, agent, &words) {
        return Err(WorkerError("a secret was given away".into()));
    }
    Ok(words)
}

/// Whether the words repeat a secret of the speaker's to someone they have never talked with.
/// The request leaves those out, but a memory or a plan of their own can still hold one.
/// What the other already said, or what is open between them, gives nothing away.
fn gives_away(setting: &Setting, life: &Life, r: &Running, agent: &str, words: &Words) -> bool {
    let pair = &r.open.encounter.agents;
    let other = &pair[usize::from(agent == pair[0])];
    let Some(person) = setting.person(agent) else {
        return false;
    };
    if person.secrets.is_empty() || known::have_talked(life, agent, other) {
        return false;
    }
    let secrets: Vec<_> = person.secrets.iter().map(String::as_str).collect();
    let mut open: Vec<_> = setting
        .ties
        .iter()
        .filter(|t| pair.contains(&t.from) && pair.contains(&t.toward))
        .filter_map(|t| t.unsettled.as_deref())
        .collect();
    let heard = r.turns.iter().filter(|t| t.agent == *other);
    open.extend(heard.filter_map(|t| Some(t.words.as_ref()?.say.as_str())));
    let offer = words.offer.as_ref();
    let said = [
        Some(words.say.as_str()),
        words.does.as_deref(),
        offer.map(|o| o.aim.as_str()),
        offer.and_then(|o| Some(o.next.as_ref()?.what.as_str())),
    ];
    let said: Vec<_> = said.into_iter().flatten().collect();
    memory::copied(&Value::from(said), &secrets, &open)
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
    if !v["told"].is_array() || !v["heard"].is_array() || !v["matters"].is_object() {
        return Err(WorkerError("missing meeting account".into()));
    }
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
    let matters = bond::admit(
        life,
        agent,
        std::slice::from_ref(other),
        bond::moves(&v["matters"]),
    );
    Ok(Side {
        agent: agent.clone(),
        manner: text(&v["manner"]).filter(|t| bond::text_ok(t) && !quotes(t, &r.turns)),
        told: items(&v["told"]).filter_map(text).collect(),
        heard,
        matters,
    })
}
