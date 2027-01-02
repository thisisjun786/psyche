// SPDX-License-Identifier: AGPL-3.0-only
use crate::{
    draw::{draft::parse, memory},
    life::{ask, bond, known, ledger::*, plan},
};
use psys_outlets::run::{Asked, WorkerError};
use serde_json::Value;
use std::collections::BTreeSet;

fn text(v: &Value) -> Option<String> {
    ask::line(v.as_str()?).filter(|line| !line.is_empty())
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
    // One yes cannot bind everyone who listens, so a group settles nothing by offer and answer.
    if r.open.encounter.group() {
        return None;
    }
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
        basis: None,
    })
}

/// What the witness of a guest's talk read from its lines: what stands, and what is only put
/// forward. The model names lines, and code takes from them who offered and who said yes.
pub(super) fn terms(
    setting: &Setting,
    life: &Life,
    r: &Running,
    one: &Asked<'_>,
) -> Result<(Vec<Offer>, Vec<Offer>), WorkerError> {
    const NEW: usize = 8;
    let v: Value = parse(&one.answer.0)?;
    let terms = &v["terms"];
    let pair = &r.open.encounter.agents;
    let speaker = |n: &Value| {
        let n = u32::try_from(n.as_u64()?).ok()?;
        let turn = r.turns.iter().find(|t| t.n == n)?;
        let words = turn.words.as_ref()?;
        (!words.say.trim().is_empty() || words.does.is_some()).then_some((n, &turn.agent))
    };
    let held: Vec<_> = plan::between(life, pair).collect();
    let (mut agreed, mut proposed) = (vec![], vec![]);
    let mut named = BTreeSet::new();
    for item in items(&terms["held"]) {
        let found = held.iter().find(|(id, _)| item["plan"] == id.as_str());
        let Some((&(id, plan), (line, agent))) = found.zip(speaker(&item["line"])) else {
            continue;
        };
        let Some(by) = plan.by.clone() else { continue };
        let now = item["now"].as_str().unwrap_or_default();
        let accepts = now == "agreed" && plan.state == PlanState::Proposed && *agent != by;
        let kept = now == "kept";
        if !(accepts || kept || now == "over") || !named.insert(id) {
            continue;
        }
        agreed.push(Offer {
            plan: Some(id.clone()),
            aim: plan.told(setting),
            next: None,
            over: !accepts,
            basis: Some(Basis {
                by,
                line,
                yes: accepts.then_some(line),
                kept,
            }),
        });
    }
    // Nobody reads a secret here that was not said aloud. Still, a note that lasts holds none.
    let secrets: Vec<_> = pair
        .iter()
        .filter_map(|id| setting.person(id))
        .flat_map(|p| p.secrets.iter().map(String::as_str))
        .collect();
    let mut aims: BTreeSet<_> = held
        .iter()
        .filter(|(id, _)| !named.contains(id))
        .map(|(_, p)| p.aim.clone())
        .collect();
    for item in items(&terms["new"]) {
        let Some((line, by)) = speaker(&item["line"]) else {
            continue;
        };
        // Refused, withdrawn or done before the talk was over, it leaves nothing open.
        if speaker(&item["ended"]).is_some_and(|(n, _)| n > line) {
            continue;
        }
        let aim = text(&item["what"]).map(|t| ask::undated(&t));
        let Some(aim) = aim.filter(|t| !t.trim().is_empty() && !memory::holds(t, &secrets)) else {
            continue;
        };
        if agreed.len() + proposed.len() == NEW + named.len() || !aims.insert(aim.clone()) {
            continue;
        }
        let promise = item["promise"] == true;
        // A promise binds without a yes, so it does not rest on one either.
        let yes = speaker(&item["yes"]).filter(|(n, agent)| !promise && *n > line && *agent != by);
        let stands = yes.is_some() || promise;
        let offer = Offer {
            plan: None,
            aim,
            next: None,
            over: false,
            basis: Some(Basis {
                by: by.clone(),
                line,
                yes: yes.map(|(n, _)| n),
                kept: false,
            }),
        };
        if stands { &mut agreed } else { &mut proposed }.push(offer);
    }
    Ok((agreed, proposed))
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

/// Whether the words repeat a secret of the speaker's while someone listens whom they have never
/// talked with.
/// The request leaves those out, but a memory or a plan of their own can still hold one.
/// What the other already said, or what is open between them, gives nothing away.
fn gives_away(setting: &Setting, life: &Life, r: &Running, agent: &str, words: &Words) -> bool {
    let here = &r.open.encounter;
    let Some(person) = setting.person(agent) else {
        return false;
    };
    if person.secrets.is_empty()
        || here
            .others(agent)
            .all(|other| known::have_talked(life, agent, other))
    {
        return false;
    }
    let secrets: Vec<_> = person.secrets.iter().map(String::as_str).collect();
    let mut open: Vec<_> = setting
        .ties
        .iter()
        // What is open between two of them is news to a third.
        .filter(|t| {
            !here.group() && here.agents.contains(&t.from) && here.agents.contains(&t.toward)
        })
        .filter_map(|t| t.unsettled.as_deref())
        .collect();
    let heard = r.turns.iter().filter(|t| t.agent != agent);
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

/// Whether a note of what someone said holds something they keep to themselves and that nobody
/// there said aloud. Read again before the next talk, it would pass for told.
fn unsaid(setting: &Setting, r: &Running, agent: &str, note: &str) -> bool {
    let Some(person) = setting.person(agent) else {
        return false;
    };
    let words = r.turns.iter().filter_map(|t| t.words.as_ref());
    let said: Vec<_> = words
        .flat_map(|w| [Some(w.say.as_str()), w.does.as_deref()])
        .flatten()
        .collect();
    let mut kept = person
        .secrets
        .iter()
        .chain(known::kept_back(setting, person));
    kept.any(|k| {
        let part = [k.as_str()];
        memory::holds(note, &part) && !said.iter().any(|line| memory::holds(line, &part))
    })
}

pub(super) fn side(
    setting: &Setting,
    life: &Life,
    r: &Running,
    agent: &AgentId,
    one: &Asked<'_>,
) -> Result<Side, WorkerError> {
    let v: Value = parse(&one.answer.0)?;
    if !v["told"].is_array() || !v["heard"].is_array() || !v["matters"].is_object() {
        return Err(WorkerError("missing meeting account".into()));
    }
    let here = &r.open.encounter;
    let others: Vec<_> = here.others(agent).cloned().collect();
    let heard = items(&v["heard"])
        .filter_map(|h| {
            let about = h["about"].as_u64()?;
            let teller = r.turns.iter().find(|t| {
                t.agent != *agent
                    && t.words
                        .as_ref()
                        .is_some_and(|w| w.mentions.contains(&about))
            })?;
            Some(Heard {
                from: teller.agent.clone(),
                about,
                text: text(&h["text"])?,
            })
        })
        .collect();
    let matters = bond::admit(life, agent, &others, bond::moves(&v["matters"]));
    Ok(Side {
        agent: agent.clone(),
        spoke: text(&v["spoke"])
            .filter(|t| !here.group() && bond::text_ok(t) && !quotes(t, &r.turns)),
        took: text(&v["took"])
            .filter(|t| bond::text_ok(t) && !quotes(t, &r.turns) && !unsaid(setting, r, agent, t)),
        told: items(&v["told"])
            .filter_map(text)
            .filter(|note| !unsaid(setting, r, agent, note))
            .collect(),
        heard,
        matters,
    })
}
