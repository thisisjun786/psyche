// SPDX-License-Identifier: AGPL-3.0-only
//! What gives an agent a reason to speak first: open goals, promises that are still to be kept,
//! questions that a shared room left open and news that was not told yet. Everything here
//! comes from a record. Fiction is never a reason.
use crate::{clotho::minutes, declared::standing::Gate, goals::Goals};
use psys_behavior::{contacts::Room, notices::Notices};
use psys_outlets::{At, outlets::SourceRef, run::WorkerError};
use psys_world::space::{End, Minute, Minutes, Reality};
use std::{
    collections::BTreeSet,
    sync::{Arc, Mutex, PoisonError},
};

/// One open matter in words, with the records that it stands on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Ground {
    pub text: String,
    pub sources: Vec<SourceRef>,
}

pub(crate) struct Grounds {
    pub goals: Arc<Goals>,
    pub room: Arc<Room>,
    pub notices: Option<Arc<Notices>>,
    /// The rooms on real work, by the name of their space. One that ended meanwhile gives no reason.
    pub rooms: Vec<(String, Gate, Arc<Minutes>)>,
    /// What could not be read and was reported.
    pub reported: Mutex<BTreeSet<String>>,
}

/// What a room left open. A conclusion counts only if it came after `since`, or the same old
/// dispute would be brought up at every greeting.
fn open(space: &str, minute: &Minute, since: Option<u64>) -> Option<Ground> {
    let question = minute.question.as_ref()?;
    let fresh = since.is_none_or(|since| minute.at.0 > since);
    let what = match &minute.end {
        None => "the members are still talking about it".into(),
        Some(_) if !fresh => return None,
        Some(End::GaveUp) => "the room could not finish it".into(),
        Some(end @ End::Advice(advice)) if !advice.disputes.is_empty() => minutes::words(end)?,
        Some(end @ End::Supposed(supposed))
            if !supposed.disputes.is_empty() || !supposed.questions.is_empty() =>
        {
            minutes::words(end)?
        }
        // Settled. What it came to is news and goes its own way.
        Some(_) => return None,
    };
    let kind = match minute.reality {
        Reality::Hypothetical => "Hypothetical question, about nothing that happened,",
        _ => "Open question",
    };
    Some(Ground {
        text: format!("{kind} of the shared room {space}: {question} ({what})"),
        sources: minute.sources.clone(),
    })
}

impl Grounds {
    /// Everything that is open now. One source that cannot be read leaves the others. `since`
    /// is when the agent last had this occasion to speak.
    pub async fn gather(&self, since: Option<u64>) -> Vec<Ground> {
        let mut all = vec![];
        match self.goals.unfinished().await {
            Ok(goals) => all.extend(goals.into_iter().map(|goal| Ground {
                text: format!("Open goal {goal}"),
                sources: vec![],
            })),
            Err(cause) => self.missing("the open goals", &cause),
        }
        match self.room.obligations().await {
            Ok(promises) => all.extend(promises.into_iter().map(|(promise, accepted)| {
                let due = self.room.clock(At(promise.due_ms));
                Ground {
                    text: format!("Promised for {due}: {}", promise.text),
                    sources: vec![accepted],
                }
            })),
            Err(cause) => self.missing("the promises", cause),
        }
        for (space, gate, minutes) in &self.rooms {
            let standing = async {
                match gate.now().await?.ended {
                    Some(_) => Ok::<_, WorkerError>(vec![]),
                    None => minutes.all().await,
                }
            };
            match standing.await {
                Ok(minutes) => {
                    all.extend(minutes.iter().filter_map(|one| open(space, one, since)));
                }
                Err(cause) => self.missing(&format!("the space {space}"), &cause.0),
            }
        }
        if let Some(notices) = &self.notices {
            match notices.mentionable().await {
                Ok(news) => all.extend(news.into_iter().map(|(one, sources)| Ground {
                    text: format!("News not told yet: {}: {}", one.title, one.text),
                    sources,
                })),
                Err(cause) => self.missing("the news", cause),
            }
        }
        // What the person excluded gives no reason either.
        all.retain(|ground| self.room.checked(&ground.text).is_ok());
        all
    }

    /// Said once for each source. The greeting goes on without it.
    fn missing(&self, what: &str, cause: &str) {
        let mut reported = self.reported.lock().unwrap_or_else(PoisonError::into_inner);
        if reported.insert(what.into()) {
            crate::report()(&format!("a check-in was written without {what} ({cause})"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use psys_world::space::{Advice, Dispute};

    fn minute(end: Option<End>) -> Minute {
        Minute {
            matter: "move".into(),
            question: Some("Do we leave?".into()),
            by: None,
            reality: psys_world::space::Reality::Real,
            cause: None,
            at: At(100),
            end,
            sources: vec![],
        }
    }

    fn advice(disputes: &[&str]) -> Option<End> {
        let disputes = disputes.iter().map(|about| Dispute {
            about: (*about).into(),
            positions: vec![],
        });
        Some(End::Advice(Advice {
            answer: "Leave.".into(),
            points: vec![],
            conditions: vec![],
            disputes: disputes.collect(),
            unknowns: vec![],
            originals: 0,
        }))
    }

    #[test]
    fn a_room_gives_a_reason_while_it_talks_and_once_when_it_ends_in_dispute() {
        assert!(open("desk", &minute(None), Some(500)).is_some());
        let disputed = minute(advice(&["The fee"]));
        let told = open("desk", &disputed, Some(50)).unwrap();
        assert!(told.text.contains("Do we leave?") && told.text.contains("The fee"));
        assert!(open("desk", &disputed, None).is_some());
        assert!(open("desk", &disputed, Some(100)).is_none(), "said before");
        assert!(open("desk", &minute(advice(&[])), None).is_none());
    }
}
