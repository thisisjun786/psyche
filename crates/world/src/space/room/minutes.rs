// SPDX-License-Identifier: AGPL-3.0-only
//! What became of the matters of a room, for a core that carries it to the person.
use super::{Advice, OVER, Space};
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
use serde_json::Value;
use std::{collections::BTreeMap, sync::Arc};

/// How a matter ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum End {
    Advice(Advice),
    /// What each member came to alone after hearing the others.
    Drafts(Vec<(AgentId, String)>),
    /// The room could not finish it.
    GaveUp,
}

/// One matter that was taken up in the room.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Minute {
    pub matter: String,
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
}

fn end(record: &Record, body: &Value) -> Option<End> {
    match record.proposal.kind.as_str() {
        "space_advice" => serde_json::from_value(body.clone()).ok().map(End::Advice),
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
        let end = end(&record, &body);
        if end.is_none() && OVER.contains(&record.proposal.kind.as_str()) {
            // Nobody worked on it, so there is nothing to tell.
            self.matters.remove(matter);
            return Ok(());
        }
        let (mut question, mut by, mut sources) = (None, None, vec![]);
        if let Some(known) = self.matters.remove(matter) {
            (question, by, sources) = (known.question, known.by, known.sources);
        }
        sources.push(source(record.seq));
        sources.extend(record.proposal.made_from);
        sources.sort();
        sources.dedup();
        let minute = Minute {
            matter: matter.into(),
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
}

impl Minutes {
    #[must_use]
    pub fn new(space: Space, owner: Owner, seat: Arc<dyn RecordReader>) -> Self {
        let engine = space.engine();
        let matters = BTreeMap::new();
        let nothing = Book { space, matters };
        Self {
            seat,
            stream: Stream::new(engine, owner, nothing),
        }
    }

    /// Every matter that stands, in the order in which the room last worked on them.
    ///
    /// # Errors
    /// The seat could not be read.
    pub async fn all(&self) -> Result<Vec<Minute>, WorkerError> {
        let seen = self.stream.read(self.seat.as_ref()).await?;
        let mut all: Vec<_> = seen.state.matters.values().cloned().collect();
        all.sort_by(|a, b| (a.at, &a.matter).cmp(&(b.at, &b.matter)));
        Ok(all)
    }
}
