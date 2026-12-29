// SPDX-License-Identifier: MIT
//! A character whose mind is outside World, such as another program's agent. World asks no
//! model for them and gives them no day. They call on someone, and the host brings their words
//! turn by turn. The other one is asked as in any meeting, with the same limits on what they show.
use super::{judge, ledger::*};
use contracts::run::WorkerError;

#[cfg(test)]
mod tests;

/// Speaks for the characters marked `outside`. The answers stay the same until the step they
/// were given for is recorded.
pub trait Guest: Send + Sync {
    /// The visitor and whom they call on, while they want to and nothing else is due.
    fn visits(&self) -> Option<(AgentId, AgentId)>;
    /// The words of turn `n` in this meeting. `None` while they are still to come.
    fn says(&self, meeting: &str, n: u32) -> Option<Said>;
}

/// One turn of a guest. Empty words without an act are a silence.
#[derive(Clone, Debug, PartialEq)]
pub struct Said {
    say: String,
    does: Option<String>,
    leaves: bool,
}

impl Said {
    /// Line breaks become spaces, as everyone in World speaks on one line.
    ///
    /// # Errors
    /// Refuses more than 2048 bytes. Nothing is ever cut.
    pub fn new(say: &str, does: Option<&str>, leaves: bool) -> Result<Self, WorkerError> {
        let line = |text: &str| {
            let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
            if line.len() > 2048 {
                return Err(WorkerError("a turn holds at most 2048 bytes".into()));
            }
            Ok(line)
        };
        Ok(Self {
            say: line(say)?,
            does: does.map(line).transpose()?.filter(|does| !does.is_empty()),
            leaves,
        })
    }

    fn words(self) -> Option<Words> {
        let silent = self.say.is_empty() && self.does.is_none() && !self.leaves;
        (!silent).then_some(Words {
            say: self.say,
            does: self.does,
            offer: None,
            answer: None,
            mentions: vec![],
            leaves: self.leaves,
        })
    }
}

fn outside(setting: &Setting, agent: &str) -> bool {
    setting.person(agent).is_some_and(|p| p.outside)
}

/// The open meeting that goes on only with a guest's words.
fn awaited<'a>(setting: &Setting, life: &'a Life, due: Option<&Due>) -> Option<(&'a Running, u32)> {
    match due {
        Some(Due::Turn { agent, n, .. }) if outside(setting, agent) => {
            life.meeting.as_ref().map(|r| (r, *n))
        }
        _ => None,
    }
}

/// When a guest who says no more counts as gone, so that life goes on without them.
pub(super) fn leaves_at(setting: &Setting, life: &Life, due: Option<&Due>) -> Option<Ms> {
    let (running, _) = awaited(setting, life, due)?;
    let last = running.open.at.saturating_add(setting.rules.grace_ms);
    Some(last.saturating_add(1))
}

/// The guest's side of the turn that is due. `None` if the turn belongs to someone else, and
/// `Some(None)` while their words are still to come.
pub(super) fn turn(
    setting: &Setting,
    life: &Life,
    due: Option<&Due>,
    guest: Option<&dyn Guest>,
    now: Ms,
) -> Option<Option<Body>> {
    let (running, n) = awaited(setting, life, due)?;
    let Some(Due::Turn { meeting, agent, .. }) = due else {
        return None;
    };
    let body = |words| {
        Body::Turn(Turn {
            meeting: meeting.clone(),
            n,
            agent: agent.clone(),
            words,
        })
    };
    if let Some(said) = guest.and_then(|g| g.says(&running.open.meeting, n)) {
        return Some(Some(body(said.words())));
    }
    let gone = leaves_at(setting, life, due).is_some_and(|at| now >= at);
    let left = Said {
        say: String::new(),
        does: None,
        leaves: true,
    };
    Some(gone.then(|| body(left.words())))
}

/// How a guest meets someone where they are. They speak first.
///
/// # Errors
/// Says why the other cannot be met now.
pub(super) fn call(
    setting: &Setting,
    life: &Life,
    now: Ms,
    (visitor, resident): (&str, &str),
) -> Result<Encounter, &'static str> {
    if !outside(setting, visitor) {
        return Err("the visitor is not marked outside in the cast");
    }
    if setting.person(resident).is_none() || outside(setting, resident) {
        return Err("nobody of that name lives here");
    }
    let awake = life.days.get(resident).is_some_and(|d| d.awake);
    let Some(stay) = life.stays.get(resident).filter(|_| awake) else {
        return Err("they are asleep");
    };
    if life.meeting.is_some() || !life.waiting.is_empty() || stay.talk_until > now {
        return Err("they are in another talk");
    }
    if stay.back_at > now || judge::departed(setting, life, resident, now).is_some() {
        return Err("they are on their way somewhere");
    }
    let mut agents = [visitor.to_owned(), resident.to_owned()];
    agents.sort();
    let between =
        |a: &str, b: &str| (a == visitor && b == resident) || (a == resident && b == visitor);
    let known = setting.ties.iter().any(|t| between(&t.from, &t.toward))
        || life.chatted.contains_key(&agents.join("+"));
    let unsettled = life
        .matters
        .values()
        .any(|m| m.settled.is_none() && between(&m.of, &m.toward));
    Ok(Encounter {
        place: stay.place.clone(),
        agents,
        why: match (known, unsettled) {
            (false, _) => Meaning::First,
            (true, true) => Meaning::Unsettled,
            (true, false) => Meaning::Sought,
        },
        sought_by: Some(visitor.to_owned()),
    })
}

/// An hour with nobody's attempt in it. A guest may arrive in it.
pub(super) fn arrive(at: Ms, encounter: Option<&Encounter>) -> Body {
    let sight = |e: &Encounter| Sight {
        place: e.place.clone(),
        agents: e.agents.to_vec(),
    };
    Body::Tick(Tick {
        at,
        verdicts: vec![],
        sights: encounter.map(sight).into_iter().collect(),
        encounters: encounter.cloned().into_iter().collect(),
    })
}
