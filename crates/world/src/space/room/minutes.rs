// SPDX-License-Identifier: AGPL-3.0-only
//! What became of the matters of a room, for a core that carries it to the person.
use super::{Advice, Agenda, OVER, Passed, Reality, Space, Supposition, void};
use crate::{
    life::ledger::AgentId,
    stream::{Fold, Stream, source},
};
use psys_outlets::{
    At, Owner,
    commit::{Record, RecordReader},
    outlets::SourceRef,
    run::WorkerError,
};
use serde::Deserialize;
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

/// How a matter ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum End {
    Advice(Advice),
    /// A room that only supposes came to this. It is no advice and no fact.
    Supposed(Supposition),
    /// What each member came to alone after hearing the others.
    Drafts(Vec<(AgentId, String)>),
    /// The room could not finish it.
    GaveUp,
}

/// One matter that was taken up in the room.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Minute {
    pub matter: String,
    /// Of the space it was taken up in. Say it along wherever this is told.
    pub reality: Reality,
    /// What another space handed over, if that is why it was asked.
    pub cause: Option<Passed>,
    /// `None` while no record names it.
    pub question: Option<String>,
    /// When the decision is due.
    pub by: Option<At>,
    /// When the room last worked on it.
    pub at: At,
    /// `None` while it goes on.
    pub end: Option<End>,
    /// What it rests on. Withdrawing one of them takes the matter back.
    pub sources: Vec<SourceRef>,
}

#[derive(Clone)]
struct Book {
    space: Space,
    matters: BTreeMap<String, Minute>,
    /// Those of which nothing counts any more.
    void: BTreeSet<String>,
}

fn end(record: &Record, body: &Value) -> Option<End> {
    match record.proposal.kind.as_str() {
        "space_advice" => match Supposition::read(record, body) {
            Some(supposed) => Some(End::Supposed(supposed)),
            None => serde_json::from_value(body.clone()).ok().map(End::Advice),
        },
        "space_revisions" => {
            let drafts = body["drafts"].as_array()?.iter();
            let drafts = drafts.filter_map(|one| {
                Some((one["by"].as_str()?.into(), one["draft"].as_str()?.into()))
            });
            Some(End::Drafts(drafts.collect()))
        }
        "space_gave_up" => Some(End::GaveUp),
        _ => None,
    }
}

impl Fold for Book {
    fn add(&mut self, record: Record) -> Result<(), WorkerError> {
        let body = super::super::body(&self.space, &record)?;
        let Some(matter) = body["matter"].as_str() else {
            return Ok(());
        };
        if void(&self.space, &record.proposal.kind) {
            self.matters.remove(matter);
            self.void.insert(matter.into());
        }
        if self.void.contains(matter) {
            return Ok(());
        }
        let end = end(&record, &body);
        if end.is_none() && OVER.contains(&record.proposal.kind.as_str()) {
            // Nobody worked on it, so there is nothing to tell.
            self.matters.remove(matter);
            return Ok(());
        }
        let (mut question, mut by, mut sources) = (None, None, vec![]);
        let mut cause = Passed::deserialize(&body["cause"]).ok();
        if let Some(known) = self.matters.remove(matter) {
            (question, by, sources) = (known.question, known.by, known.sources);
            cause = known.cause.or(cause);
        }
        sources.push(source(record.seq));
        sources.extend(record.proposal.made_from);
        sources.sort();
        sources.dedup();
        let minute = Minute {
            matter: matter.into(),
            reality: self.space.reality(),
            cause,
            question: body["question"].as_str().map(Into::into).or(question),
            by: body["by_when"].as_u64().map(At).or(by),
            at: record.proposal.at,
            end,
            sources,
        };
        self.matters.insert(matter.into(), minute);
        Ok(())
    }
}

/// Reads the records of one room.
pub struct Minutes {
    seat: Arc<dyn RecordReader>,
    stream: Stream<Book>,
    agenda: Option<Arc<dyn Agenda>>,
}

impl Minutes {
    #[must_use]
    pub fn new(space: Space, owner: Owner, seat: Arc<dyn RecordReader>) -> Self {
        let engine = space.engine();
        let matters = BTreeMap::new();
        let void = BTreeSet::new();
        let nothing = Book {
            space,
            matters,
            void,
        };
        Self {
            seat,
            stream: Stream::new(engine, owner, nothing),
            agenda: None,
        }
    }

    /// Ask whoever brought a matter whether it is still about how things are. Without it, only
    /// what was withdrawn or stopped is left out.
    #[must_use]
    pub fn with_agenda(mut self, agenda: Arc<dyn Agenda>) -> Self {
        self.agenda = Some(agenda);
        self
    }

    /// Every matter that stands and was not stopped or overtaken, in the order in which the room last worked on them.
    ///
    /// # Errors
    /// The seat could not be read.
    pub async fn all(&self) -> Result<Vec<Minute>, WorkerError> {
        let seen = self.stream.read(self.seat.as_ref()).await?;
        let mut all: Vec<_> = seen.state.matters.values().cloned().collect();
        if let Some(agenda) = self.agenda.as_ref().filter(|_| !all.is_empty()) {
            let ids: Vec<_> = all.iter().map(|minute| minute.matter.clone()).collect();
            let gone = agenda.overtaken(&ids).await?;
            all.retain(|minute| !gone.contains(&minute.matter));
        }
        all.sort_by(|a, b| (a.at, &a.matter).cmp(&(b.at, &b.matter)));
        Ok(all)
    }
}
