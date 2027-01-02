// SPDX-License-Identifier: AGPL-3.0-only
//! Records that say the same as a canonical one under an older or a private
//! kind. A view reads both through [`super::read`], so nothing that an earlier
//! version saved is copied, rewritten or lost.
//!
//! Lachesis no longer writes the kinds of this file that start with `pieria_`,
//! except `pieria_rule` for a rule the person has not approved and
//! `pieria_contact`. World and the spaces keep their own detailed records, and
//! the events of a space are read out of them.
use super::{
    Address, Aspect, Basis, Contact, Decay, Ending, Event, Feeling, Growth, Reality, Register,
    Rule, RuleEnded, RuleScope, Shade, Shift, SpaceEnded, SpaceEvent, SpaceOpened, Terms,
    Withdrawal,
};
use crate::commit::Record;
use serde::Deserialize;
use serde_json::{Error, Value, from_str};

/// Begins the name of the stream that held everything about one agent's heart.
pub(crate) const PERSONA: &str = "persona/";
/// Begins the name of the stream that held the rules of one project.
pub(crate) const PROJECT: &str = "project/";
/// The stream that holds every contact of one person.
pub(crate) const ROOM: &str = "room";
/// The stream of the village.
pub(crate) const VILLAGE: &str = "world";

#[derive(Deserialize)]
struct Felt {
    #[serde(default)]
    shade: Option<Shade>,
    #[serde(default)]
    toward: Option<String>,
    steps: i8,
    decay: Decay,
    #[serde(default)]
    after: Option<String>,
}

impl Felt {
    fn shift(self, feeling: Feeling) -> (Option<String>, Event) {
        let basis = self.after.map(|id| Basis { id, revision: 1 });
        let shift = Shift {
            feeling,
            shade: self.shade,
            steps: self.steps,
            decay: self.decay,
            basis: basis.into_iter().collect(),
        };
        (self.toward, Event::Shift(shift))
    }
}

#[derive(Deserialize)]
struct Addressed {
    toward: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    nameless: bool,
    #[serde(default)]
    register: Option<Register>,
    asked: bool,
}

#[derive(Deserialize)]
struct Own {
    kind: String,
    text: String,
}

#[derive(Deserialize)]
struct Decided {
    rule: String,
    recipient: String,
    standing: String,
    #[serde(default)]
    words: Option<Words>,
}

#[derive(Deserialize)]
struct Words {
    task: String,
    home: String,
    kind: String,
    text: String,
    version: u64,
    #[serde(default)]
    project: Option<String>,
}

/// What an older record says, and toward whom if it names somebody.
pub(super) fn read(record: &Record) -> Option<Result<(Option<String>, Event), Error>> {
    let body = record.proposal.body.0.as_str();
    match record.proposal.kind.as_str() {
        "pieria_mood" => Some(from_str::<Felt>(body).map(|felt| felt.shift(Feeling::Mood))),
        "pieria_closeness" => {
            Some(from_str::<Felt>(body).map(|felt| felt.shift(Feeling::Closeness)))
        }
        "pieria_address" => Some(from_str::<Addressed>(body).map(|old| {
            let address = Address {
                name: old.name,
                nameless: old.nameless,
                register: old.register,
                asked: old.asked,
                ..Address::default()
            };
            (Some(old.toward), Event::Address(address))
        })),
        "pieria_own" => Some(from_str::<Own>(body).map(|own| {
            let aspect = match own.kind.as_str() {
                "growth" => Aspect::Insight,
                _ => Aspect::Preference,
            };
            let growth = Growth {
                aspect,
                topic: String::new(),
                text: own.text,
                basis: vec![],
            };
            (None, Event::Growth(growth))
        })),
        "pieria_rule" => match from_str::<Decided>(body) {
            Ok(decided) => rule(record, decided).map(|event| Ok((None, event))),
            Err(error) => Some(Err(error)),
        },
        "pieria_contact" => {
            let id = format!("record:{}", record.seq);
            Some(Ok((None, Event::Contact(Contact { id }))))
        }
        kind => space(kind, body).map(|event| Ok((None, event))),
    }
}

/// `None` while the person has approved nothing.
fn rule(record: &Record, decided: Decided) -> Option<Event> {
    if decided.standing == "withdrawn" {
        // It named no version, and an ended rule never comes back.
        return Some(Event::RuleEnded(RuleEnded {
            id: decided.rule,
            version: u64::MAX,
            recipient: Some(decided.recipient),
        }));
    }
    let words = decided.words.filter(|words| words.version > 0)?;
    let held = match decided.standing.as_str() {
        "approved" => false,
        "conflict" => true,
        _ => return None,
    };
    let scope = if record.owner.agent().starts_with(PROJECT) {
        RuleScope::Project
    } else {
        RuleScope::Conversation
    };
    Some(Event::Rule(Rule {
        id: decided.rule,
        version: words.version,
        scope,
        text: words.text,
        basis: vec![],
        held,
        terms: Some(Terms {
            recipient: decided.recipient,
            home: words.home,
            task: words.task,
            kind: words.kind,
            project: words.project,
        }),
    }))
}

/// What happened in a space, without the working records of the engine.
fn space(kind: &str, body: &str) -> Option<Event> {
    let village = || Some((Reality::Fiction, Withdrawal::Keep));
    let field = match kind {
        "life_chat" | "life_close" => "what",
        "world_event" => "event",
        "space_made" | "space_stopped" | "space_gave_up" => "",
        "space_turn" => "say",
        "space_advice" => "answer",
        "space_change" => "text",
        _ => return None,
    };
    let body: Value = from_str(body).ok()?;
    let (reality, withdrawal) = if kind.starts_with("space_") {
        let reality = Reality::deserialize(&body["reality"]).ok()?;
        let own = Withdrawal::deserialize(&body["withdrawal"]);
        (reality, own.unwrap_or(reality.usual()))
    } else {
        village()?
    };
    if kind == "space_made" {
        return Some(Event::SpaceOpened(SpaceOpened {
            reality,
            withdrawal,
        }));
    }
    let matter = body["matter"].as_str().map(str::to_owned);
    if kind == "space_stopped" || kind == "space_gave_up" {
        // What failed on real work or in a story still happened. A supposition that failed says
        // nothing.
        let counts = kind == "space_stopped" || reality == Reality::Hypothetical;
        let how = Ending::Stopped;
        let ended = Event::SpaceEnded(SpaceEnded { how, matter });
        return Some(ended).filter(|ended| counts && ended.valid());
    }
    let text = body[field]
        .as_str()
        .filter(|text| !text.trim().is_empty())?;
    Some(Event::SpaceEvent(SpaceEvent {
        reality,
        withdrawal,
        text: text.into(),
        matter,
        basis: vec![],
    }))
}
