// SPDX-License-Identifier: AGPL-3.0-only
//! What each of three or more is asked in one talk. A request is put together for one reader
//! from what that one may see. What they know of one listener never depends on another, and a
//! secret is shown to its owner only where everyone who listens could already have heard it.
use super::{super::ending, scene, schema, spoken, unnamed};
use crate::{
    draw::memory,
    life::{ask, bond, known, ledger::*},
    voices::Minds,
};
use psys_outlets::run::{Runs, WorkerError};
use serde_json::{Value, json};

const TURN: &str = "Take one turn in your own voice in a talk of several people, as long as the moment asks: a few words when they are enough, several sentences when there is something to explain, tell or work out. Everyone in scene.people hears every word. Answer what was just said or asked, or start with what brought you here, and bring something of your own to it: a reason, a question, a detail or an idea. To turn to one person, call them by name. Say just what you would say aloud, and only your own words: never write a line, an act or an answer for anyone else. If you only do something without a word, leave say empty. In does put only your own visible act, if any. You can disagree, dodge, get bored or leave. Never recap the talk. A null name is one you do not know until they say it. others holds, for each of them, where you stand with that one: let closeness and spoke show in how you speak to that person, never recite them, and never tell one what stands between you and another or what another told you alone. Going elsewhere, or finding or repairing something, happens after the talk and its result is not yours to state. wants, when given, is what you hope for from them or from this talk. Go after it in your own way, never press the same request again unchanged, and let go of one that is settled. leaves ends the talk for everyone: each of the others gets one last reply. Set it to true once what you came for is worked through, or when you are truly too angry, bored or uncomfortable to go on. turns_left counts the lines of everyone together. When closing is true, open nothing new and bring the talk to a close. In mentions list only record numbers you actually speak about. Never quote or summarize private memories, messages or posts.";
const SIDE: &str = "Report only the exchange. Several people were in it, so say of whom you speak by name or by what can be seen of them. took is almost always null. Only when this talk showed you something about yourself that will still hold in a year, give it in one short sentence in the first person: something you like, or a way you are. It is about you alone, never about the others, a fact, a plan, a secret or how you feel now. In told keep what you said aloud about your own life, for tonight. Put no reason or fact there that you left unsaid. In heard give the speaker's version of records that another one mentioned, using their numbers in about. Keep claims distinct from facts. Keep feelings and relationship judgments out of this account. Empty lists are fine. Never speak for anyone else. Never quote or summarize private memories, messages or posts.";

pub(super) fn runs(
    setting: &Setting,
    life: &Life,
    step: &Due,
    r: &Running,
    minds: &Minds,
) -> Result<Runs, WorkerError> {
    let e = &r.open.encounter;
    let person = |id: &str| {
        setting
            .person(id)
            .ok_or_else(|| WorkerError("unknown participant".into()))
    };
    let mut common = scene(setting, life, r.open.at, e);
    let turns = r.turns.iter();
    common["turns"] = turns
        .map(|t| {
            let words = t.words.as_ref();
            let words = words.map(
                |w| json!({"say":w.say,"does":w.does,"mentions":w.mentions,"leaves":w.leaves}),
            );
            json!({"n":t.n,"agent":t.agent,"words":words})
        })
        .collect();
    common["agreed"] = json!([]);
    common["ending"] = json!(ending(setting, r));
    let seen_by = |id: &AgentId| {
        let mut scene = common.clone();
        for (i, other) in e.people().enumerate() {
            if other != id && !known::knows_name(setting, life, id, other) {
                scene["people"][i]["name"] = Value::Null;
            }
        }
        scene
    };
    // Kept in front, where it stays the same all through the talk.
    let private = |id: &AgentId| {
        let others: Vec<_> = e
            .others(id)
            .map(|other| {
                json!({"id":other,"toward":bond::toward(setting, life, minds, id, other),
                    "first":!known::have_talked(life, id, other)})
            })
            .collect();
        let plans: Vec<_> = life
            .plans
            .iter()
            .filter(|(_, p)| {
                p.agents.contains(id) && matches!(p.state, PlanState::Open | PlanState::Held)
            })
            .map(|(key, p)| {
                json!({"id":key,"aim":p.told(setting),"next":p.coming(setting, r.open.at),
                    "agents":p.agents,"state":p.state})
            })
            .collect();
        let notes = minds.remembered.iter().filter(|(a, _)| a == id);
        let notes: Vec<_> = notes.map(|(_, text)| text).collect();
        json!({"you":id,"others":others,"brief":known::brief(setting, life, id),
            "plans":plans,"remembered":notes})
    };
    let recalls = |id: &AgentId| minds.remembered.iter().any(|(a, _)| a == id);
    match step {
        Due::Turn { agent, n, .. } => {
            let mut input = private(agent);
            let who = person(agent)?;
            let guarded = !who.secrets.is_empty();
            let mut wants: Vec<_> = who.wants.iter().collect();
            if guarded {
                input["only_you_know"] = json!(known::kept_back(setting, who));
                // One newcomer among the listeners is enough to keep them off this page.
                if e.others(agent).all(|o| known::have_talked(life, agent, o)) {
                    input["secrets"] = json!(who.secrets);
                } else {
                    input["held_back"] = json!(who.secrets.len());
                    let secrets: Vec<_> = who.secrets.iter().map(String::as_str).collect();
                    wants.retain(|w| !memory::holds(w, &secrets));
                }
            }
            if !wants.is_empty() {
                input["wants"] = json!(wants);
            }
            let own = if guarded { super::GUARDED } else { super::OPEN };
            let mut task = format!("{TURN} {own}");
            if recalls(agent) {
                task = format!("{task} {}", ask::REMEMBERED);
            }
            input["scene"] = seen_by(agent);
            input["turn"] = json!(n);
            let limit = setting.rules.turns;
            let left = limit.saturating_sub(n.saturating_sub(1));
            input["turns_left"] = json!(left);
            // Two lines each to settle what is open, as between two.
            let size = u32::try_from(e.people().count()).unwrap_or(u32::MAX);
            input["closing"] = json!(left <= (limit / 3).min(size.saturating_mul(2)));
            Ok(Runs::one(ask::run(
                setting,
                "world_turn",
                Some(agent),
                ask::as_character(who, minds.voice(agent), &task),
                &input,
                &schema::group_turn(),
            )))
        }
        Due::Close { .. } if spoken(r) => {
            let mut seen = common.clone();
            unnamed(setting, life, e, &r.turns, &mut seen);
            let mut runs = Runs::one(ask::run(
                setting,
                "world_witness",
                None,
                ask::as_witness(super::WITNESS),
                &seen,
                &schema::what(),
            ));
            for id in e.people() {
                let mut input = private(id);
                input["scene"] = seen_by(id);
                let mut task = format!("{SIDE}\n{}", bond::MATTERS);
                if recalls(id) {
                    task = format!("{task} {}", ask::REMEMBERED);
                }
                runs.others.push(ask::run(
                    setting,
                    "world_side",
                    Some(id),
                    ask::as_character(person(id)?, minds.voice(id), &task),
                    &input,
                    &schema::group_side(),
                ));
            }
            Ok(runs)
        }
        _ => Err(WorkerError("meeting step needs no model".into())),
    }
}
