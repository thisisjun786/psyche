// SPDX-License-Identifier: AGPL-3.0-only
mod group;

use super::{due, ending, schema, spoken};
use crate::{
    draw::memory,
    life::{ask, bond, known, ledger::*, plan},
    voices::Minds,
};
use psys_outlets::run::{Runs, WorkerError};
use serde_json::{Value, json};

const CHAT: &str = "Tell a passing exchange for both people in one or two short, finished sentences. Let their voices show in an ordinary remark or gesture tied to what they are doing. spoke in a sheet is how that one has spoken to the other until now: they are as formal or familiar with them again, whatever their usual way is. A name it gives need not be said each time. If together is true, they came to do this together: show it, and one small thing that came of it. If it is false, each is here on their own, however alike what they are doing sounds. When sought_by names one of them, that one has come to the other with it: show it brought up and how the other takes it, and settle whatever small thing can be settled on the spot. Stay with what both could see or hear. earlier is what the two last went through together: go on from there and never repeat what was already said or found out. If a name is null, say who it is by what can be seen and let nobody use or learn that name. No private thoughts, backstory, promises or changes of heart.";
const TURN: &str = "Take one turn in your own voice, as long as the moment asks: a few words when they are enough, several sentences when there is something to explain, tell or work out. Talk with them, never lecture. React to what they just said and asked, or start with what brought you here, and bring something of your own to it: a reason, a question, a detail or an idea. Say just what you would say aloud. If you only do something without a word, leave say empty. You can disagree, dodge, get bored or leave. Never recap the talk. In does put only your own visible act, if any. Never narrate the other person. If reason is first, you two have never met and share no past. A null name is one you do not know until they say it. toward.closeness is where you stand with them. Let it show in how warm or cool you are, how much you care how things are for them and how far you go to work things out. Never recite it. toward.spoke is how you spoke to them last time: speak to them that way again, whatever your usual way is, unless one of you now asks to change it or something between you has. Both of you stay in this place while you talk. Going elsewhere, or looking for, finding or repairing something, happens after the talk and its result is not yours to state. To do it together, offer it. Whatever the two of you can decide, tell, show, hand over or do right here belongs in this talk: do it now instead of putting it off. If one of you needs to know something first, ask it or tell it. wants, when given, is what you hope for from them or from this talk, apart from what you hide. Go after it in your own way, and when it helps, tell them why it matters to you and how things stand with you, unless the want itself says that a reason is to stay private or unsaid, for instance so as not to worry them. Then never tell or hint at that reason, even when asked, and still go after the want itself. A first no is seldom the end of it: ask what stands in the way, then offer something else, meet them partway or ask for less, as far as you really would. Never give up a want only to be agreeable, and never press the same request again unchanged. Let go of one that is settled, or that they still refuse once you have heard each other out. Nobody has to fill the time, but having said a thing once does not settle it: stay to hear how they take it. Before you go, both of you should be done: what each came for or asked is worked through and how each feels about it has been heard. A thank you, one answer, one dodge, one refusal or a plan to talk again is not yet that. leaves ends the talk for both of you, so nothing you ask, offer or bring up in that turn will be worked out. While there is still something of that kind, or their last line has some, answer and stay. When all is said, take your leave as you would with leaves still false and let them take theirs. Set leaves to true once both have, and never draw out a talk that is over. If they turn hostile, or you are truly too angry, bored or uncomfortable to go on, you may leave at any moment. turns_left counts the lines of both of you. When closing is true, few are left: open nothing new, but still settle what is open between you. Answer what was asked, fix the next step if there is one, and say how to reach each other if you will need to. Then bring the talk to a close together. When turns_left is 1, leaves is always true. If they leave, this is your last reply. Offer a shared aim only if you mean it. Both of you will know the aim if agreed. An optional future step uses a listed place, days counted from today with zero for today, and a local HH:MM still ahead. In next.what say plainly what the two of you would do together, naming no one and in nobody's voice, never a motive, secret or feeling. The aim, and a next.what for another day, are read on later days: say outright what they refer to, never with a word like today, yesterday, tomorrow or now. To move a plan you two already share, offer its id in plan with the new next, or over true to let it go together. For anything new plan is null and over false. Answer only their open offer by its turn number and your own yes or no. Use null for absent fields. In mentions list only record numbers you actually speak about. Never quote or summarize private memories, messages or posts.";
/// Follows [`TURN`] for someone who has secrets. It is the same in each of their turns.
const GUARDED: &str = "What you keep to yourself, in only_you_know, secrets or anywhere in brief, remembered or plans, stays unsaid if it is untold, hidden, shameful or was told to you in confidence, even when it is the reason for something in wants. Being accused, pressed, pitied or sorry, a quarrel, or a first meeting is no reason to confess it, confirm it or hint at it: dodge, deny, lie, get angry or change the subject, as you would. Only someone who has earned it over earlier talks may ever hear a secret, and only because you chose to tell it. held_back counts things you keep so close that not even this page holds them. When the talk comes near one, give nothing away and never make up what it is. All this is for those things alone. The rest of brief is ordinary, even when they do not know it yet: bring it up yourself when it helps them or the matter at hand. About everything else, what you want and how things stand with you included, except a reason that wants keeps private, be as open and warm as you would be with them.";
/// Follows [`TURN`] for everyone else.
const OPEN: &str = "What you know and how things stand with you is ordinary: speak of it freely, in your own way, when it comes up or helps them understand. Only what brief, remembered or plans says is untold or was told to you in confidence, and a reason that wants keeps private, stays unsaid, however hard they press.";
const WITNESS: &str = "In one or two short, finished sentences report only what both people could see or hear in these turns. Attribute claims to the speaker, and say whose each act, sound and thing is. Name who offered, asked for, refused or promised what, and keep every amount, limit, date and condition with the one who set it: an offer of one is never told as the other's, and one that nobody accepted is still only an offer. A claim about the other person is no evidence of their response. Only agreed lists agreements. If a name is null, say who it is by what can be seen. Leave out motives, feelings and invented history.";
const SIDE: &str = "Report only the exchange. toward.spoke is how you spoke to them until now. If you still did at the end, spoke is null. If there was none, or you ended up more formal or more familiar or call them something else now, describe in spoke in a few words how you spoke to them by the end, how formal or familiar, and what you call them. Both of you know it, so put there only what the other could hear or see, never a feeling or a reason. Never quote a line there. took is almost always null. Only when this talk showed you something about yourself that will still hold in a year, give it in one short sentence in the first person: something you like, or a way you are. It is about you alone, never about the other, a fact, a plan, a secret or how you feel now. In told keep what you said aloud about your own life, for tonight and for your next talk with them. Keep there too, one item each, what was offered, asked for, refused, agreed to or promised between you, with the exact amount, limit, date or condition. In each say who put it forward and whether the other said yes: I for yourself, and for the other their name or what can be seen of them. What you offered was never theirs, and what they offered was never yours. Put no reason or fact there that you left unsaid. In heard give the other speaker's version of records they mentioned, using their numbers in about. Keep claims distinct from facts. Keep feelings and relationship judgments out of this account. Empty lists are fine. Never speak for the other person. Never quote or summarize private memories, messages or posts.";

/// Follows [`WITNESS`] in a talk with a guest, who can offer and accept only in plain words.
const TERMS: &str = "Then fill terms from these turns. The input's terms are what these two put forward in earlier talks and have not settled: by put it forward, and state is proposed while nobody has said yes and open once it stands. In terms.held give each by its plan: same if it did not come up or nothing changed, agreed if the one who did not put it forward now says yes to it as it is, kept if both treat it as done, over if it was refused or withdrawn, if both let it go or if new terms took its place. line is the turn that shows it, or null for same. An agreement is not over because only one of them wants out or because its day has passed. In terms.new list each concrete offer, request, limit or promise of these turns that the input's terms do not hold, only in the last form it took. line is the turn that put it forward in that form. yes is the turn in which the other accepted just that, or null: a question, a thank you, a maybe or a counteroffer accepts nothing. ended is a later turn of this talk in which it was refused or withdrawn, both let it go or it was done, or null while it is still on offer or stands. One of them alone cannot end what both agreed on. promise is true only when the speaker of line bound themself to do something and needs no yes. In what say in one plain sentence who does what for whom, with every amount, limit, date and condition as it was said. Leave out small talk, opinions and what was already done on the spot. Empty lists are fine.";
/// Follows [`TURN`] once there is something from earlier talks to stand by.
const BEFORE: &str = "told, when given, holds your own notes of what you told them in earlier talks and of what was offered, refused, agreed or promised between you. A plan with by was put forward by that one: while its state is proposed nobody has said yes to it, and once it is open it stands. Stand by all of it. An amount, limit or promise that was yours is still yours, and theirs is theirs, whoever brings it up now. If they remember it otherwise, say how it was. Either of you may still change it, as something new. Never recite the notes.";

fn scene(setting: &Setting, life: &Life, at: Ms, e: &Encounter) -> Value {
    let people = e.people().map(|id| {
        let doing = life
            .stays
            .get(id)
            .filter(|s| s.place == e.place && s.busy_until > at)
            .and_then(|s| s.what.as_deref());
        json!({"id":id,"name":setting.person(id).map(|p|&p.name),"doing":doing})
    });
    let people: Vec<_> = people.collect();
    json!({"at":at,"place":e.place,"people":people})
}

/// Takes out each name that someone else there has no way to know. All keep what is written from
/// this.
fn unnamed(setting: &Setting, life: &Life, e: &Encounter, turns: &[Turn], scene: &mut Value) {
    for (i, id) in e.people().enumerate() {
        let spoke =
            |t: &Turn| t.agent == *id && t.words.as_ref().is_some_and(|w| !w.say.trim().is_empty());
        let known = e
            .others(id)
            .all(|other| known::knows_name(setting, life, other, id));
        if !turns.iter().any(spoke) && !known {
            scene["people"][i]["name"] = Value::Null;
        }
    }
}

/// The last things these two went through together, only as both know them.
fn earlier(life: &Life, at: Ms, e: &Encounter) -> Vec<Value> {
    let [a, b] = e
        .agents
        .each_ref()
        .map(|id| life.known.get(id).map_or(&[][..], Vec::as_slice));
    let both = |k: &&Known| {
        matches!(k.how, How::TookPart | How::Met)
            && k.occurred < at
            && !k.what.is_empty()
            && k.with.contains(&e.agents[1])
            && b.iter().any(|o| {
                o.seq == k.seq
                    && matches!(o.how, How::TookPart | How::Met)
                    && o.with.contains(&e.agents[0])
                    && o.what == k.what
            })
    };
    let mut last: Vec<_> = a
        .iter()
        .rev()
        .filter(both)
        .take(2)
        .map(|k| json!({"at":k.occurred,"what":k.what}))
        .collect();
    last.reverse();
    last
}

/// Whether a step of one shared plan is what both are in the middle of here.
fn together(life: &Life, at: Ms, e: &Encounter) -> bool {
    let [a, b] = e.agents.each_ref().map(|id| {
        life.stays
            .get(id)
            .filter(|s| s.place == e.place && s.busy_until > at)
            .and_then(|s| s.plan.as_ref())
    });
    a.is_some() && a == b
}

pub(super) fn runs(
    setting: &Setting,
    life: &Life,
    step: &Due,
    minds: &Minds,
) -> Result<Runs, WorkerError> {
    if due(setting, life).as_ref() != Some(step) {
        return Err(WorkerError("stale meeting step".into()));
    }
    let person = |id: &str| {
        setting
            .person(id)
            .ok_or_else(|| WorkerError("unknown participant".into()))
    };
    if let Due::Chat { at, encounter } = step {
        let mut input = scene(setting, life, *at, encounter);
        let mut sheets = vec![];
        for id in &encounter.agents {
            let voice = minds.voice(id).cloned().unwrap_or_default();
            sheets.push(json!({"id":id,"perspective":voice.perspective,"tone":voice.tone}));
        }
        unnamed(setting, life, encounter, &[], &mut input);
        // Their sheets may hold the name that is hidden here.
        for (i, id) in encounter.agents.iter().enumerate() {
            if input["people"][i]["name"].is_null() {
                let name = &person(id)?.name;
                for sheet in &mut sheets {
                    for part in ["perspective", "tone"] {
                        let text = sheet[part].as_str().unwrap_or_default().replace(name, id);
                        sheet[part] = json!(text);
                    }
                }
            }
        }
        // Each heard how the other spoke, so this belongs to both of them. It may hold either name.
        if (0..2).all(|i| !input["people"][i]["name"].is_null()) {
            let [a, b] = &encounter.agents;
            for (sheet, (from, to)) in sheets.iter_mut().zip([(a, b), (b, a)]) {
                sheet["spoke"] = bond::toward(setting, life, minds, from, to)["spoke"].take();
            }
        }
        input["sheets"] = Value::Array(sheets);
        input["together"] = json!(together(life, *at, encounter));
        input["sought_by"] = json!(encounter.sought_by);
        input["earlier"] = json!(earlier(life, *at, encounter));
        return Ok(Runs::one(ask::run(
            setting,
            "world_chat",
            None,
            ask::as_witness(CHAT),
            &input,
            &schema::what(),
        )));
    }
    let ready = || WorkerError("meeting step needs no model".into());
    let r = life.meeting.as_ref().ok_or_else(ready)?;
    let e = &r.open.encounter;
    if e.group() {
        return group::runs(setting, life, step, r, minds);
    }
    let mut common = scene(setting, life, r.open.at, e);
    let turns = r.turns.iter();
    common["turns"] = turns
        .map(|t| json!({"n":t.n,"agent":t.agent,"words":t.words}))
        .collect();
    common["agreed"] = json!(match step {
        Due::Close { .. } =>
            super::agreed(setting, life, r, super::ends(r.open.at, super::last(r))),
        _ => super::answers::agreements(&r.turns),
    });
    common["ending"] = json!(ending(setting, r));
    let guest = super::with_guest(setting, r);
    let seen_by = |id: &AgentId| {
        let mut scene = common.clone();
        let other = usize::from(id == &e.agents[0]);
        if !known::knows_name(setting, life, id, &e.agents[other]) {
            scene["people"][other]["name"] = Value::Null;
        }
        scene
    };
    // What stays the same all through the talk. The scene grows with every turn, so it comes
    // after this and each turn shares its front with the last.
    let private = |id: &AgentId| {
        let other = &e.agents[usize::from(id == &e.agents[0])];
        // Only the holder of an unsettled matter knows it is why they meet.
        let reason = (e.why != Meaning::Unsettled
            || life
                .matters
                .values()
                .any(|m| m.settled.is_none() && m.of == *id && m.toward == *other))
        .then_some(e.why);
        let plans: Vec<_> = life.plans.iter()
            .filter(|(_,p)| p.agents.contains(id) && matches!(p.state,PlanState::Open|PlanState::Held))
            .chain(plan::between(life, &e.agents).filter(|(_, p)| p.state == PlanState::Proposed))
            .map(|(key,p)| {
                let mut item = json!({"id":key,"aim":p.told(setting),"next":p.coming(setting,r.open.at),"agents":p.agents,"state":p.state});
                if let Some(by) = &p.by {
                    item["by"] = json!(by);
                }
                item
            }).collect();
        let notes: Vec<_> = minds
            .remembered
            .iter()
            .filter(|(a, _)| a == id)
            .map(|(_, text)| text)
            .collect();
        json!({"you":id,"other":other,"reason":reason,
            "brief":known::brief(setting,life,id),"toward":bond::toward(setting,life,minds,id,other),
            "plans":plans,"remembered":notes})
    };
    let recalls = |id: &AgentId| minds.remembered.iter().any(|(a, _)| a == id);
    match step {
        Due::Turn { agent, n, .. } => {
            let mut input = private(agent);
            let who = person(agent)?;
            let guarded = !who.secrets.is_empty();
            if guarded {
                input["only_you_know"] = json!(known::kept_back(setting, who));
            }
            // Nobody can say what they are not shown, however hard the other presses.
            let mut wants: Vec<_> = who.wants.iter().collect();
            if guarded && known::have_talked(life, &e.agents[0], &e.agents[1]) {
                input["secrets"] = json!(who.secrets);
            } else if guarded {
                input["held_back"] = json!(who.secrets.len());
                // A want that repeats a secret would show it after all.
                let secrets: Vec<_> = who.secrets.iter().map(String::as_str).collect();
                wants.retain(|w| !memory::holds(w, &secrets));
            }
            if !wants.is_empty() {
                input["wants"] = json!(wants);
            }
            let told = known::told(
                setting,
                life,
                agent,
                &e.agents[usize::from(agent == &e.agents[0])],
            );
            let before = !told.is_empty() || plan::between(life, &e.agents).next().is_some();
            if !told.is_empty() {
                input["told"] = json!(told);
            }
            let own = if guarded { GUARDED } else { OPEN };
            let mut task = if before {
                format!("{TURN} {own} {BEFORE}")
            } else {
                format!("{TURN} {own}")
            };
            if recalls(agent) {
                task = format!("{task} {}", ask::REMEMBERED);
            }
            input["places"] = json!(setting.places.iter().map(|p| &p.id).collect::<Vec<_>>());
            input["scene"] = seen_by(agent);
            input["turn"] = json!(n);
            let limit = setting.rules.turns;
            let left = limit.saturating_sub(n.saturating_sub(1));
            input["turns_left"] = json!(left);
            // Two lines each to settle what is open. A short talk still needs room to begin.
            input["closing"] = json!(left <= (limit / 3).min(4));
            Ok(Runs::one(ask::run(
                setting,
                "world_turn",
                Some(agent),
                ask::as_character(who, minds.voice(agent), &task),
                &input,
                &schema::turn(),
            )))
        }
        Due::Close { .. } if spoken(r) => {
            let mut seen = common.clone();
            unnamed(setting, life, e, &r.turns, &mut seen);
            let (mut task, mut shape) = (WITNESS.to_owned(), schema::what());
            let mut own = format!("{SIDE}\n{}", bond::MATTERS);
            if guest {
                task = format!("{task}\n{TERMS}");
                shape = schema::what_and_terms();
                own = format!("{own} {}", bond::AGREED);
                seen["terms"] = plan::between(life, &e.agents)
                    .map(|(id, p)| {
                        json!({"plan":id,"by":p.by,"state":p.state,"what":p.told(setting)})
                    })
                    .collect();
            }
            let mut runs = Runs::one(ask::run(
                setting,
                "world_witness",
                None,
                ask::as_witness(&task),
                &seen,
                &shape,
            ));
            // A guest keeps their own account of it.
            for id in e
                .agents
                .iter()
                .filter(|id| person(id).is_ok_and(|p| !p.outside))
            {
                let mut input = private(id);
                input["scene"] = seen_by(id);
                let mut own = own.clone();
                if recalls(id) {
                    own = format!("{own} {}", ask::REMEMBERED);
                }
                runs.others.push(ask::run(
                    setting,
                    "world_side",
                    Some(id),
                    ask::as_character(person(id)?, minds.voice(id), &own),
                    &input,
                    &schema::side(),
                ));
            }
            Ok(runs)
        }
        _ => Err(ready()),
    }
}
