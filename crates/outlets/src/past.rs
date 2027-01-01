// SPDX-License-Identifier: AGPL-3.0-only
//! What an engine may read of past conversations. Reading only: it takes no lock and does not take a session over.
//! The record implements it, so a run without Moirai leaves the same past, and an engine plugged in later finds it.
use crate::{
    At, BoxFuture, Json, Owner,
    commit::Unsure,
    outlets::{How, SourceRef},
};

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum By {
    Person,
    Agent,
    /// Speaker label supplied by the caller. It confers no role.
    Other(String),
}

impl By {
    /// Who said the words of a message. In a shared chat only the person the
    /// agent belongs to counts as [`Self::Person`].
    #[must_use]
    pub fn wrote(message: &psys_types::Message) -> Self {
        match &message.speaker {
            Some(speaker) if !speaker.owner => Self::Other(speaker.label()),
            _ => Self::Person,
        }
    }
}
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum What {
    Said {
        by: By,
        text: String,
    },
    /// An act and how it really ended, as the host saw it. "I sent it" is only something the agent said.
    Did {
        tool: String,
        args: Json,
        how: How,
        text: String,
    },
    /// What a plug had given the model, and the records it came from.
    Noted {
        plug: String,
        text: String,
        from: Vec<SourceRef>,
    },
}
/// Follow copies and relays to their root to count the same evidence once.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Of {
    Copy(SourceRef),
    Relay(SourceRef),
}
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Line {
    pub source: SourceRef,
    /// The host sets this only when it knows the source of a quoted reply, words
    /// carried over from another conversation, or a child's words passed on unchanged.
    /// Similar text alone is never enough. `None` means the origin is unknown and
    /// does not establish originality. Withdrawing the original leaves its copy intact.
    pub of: Option<Of>,
    pub at: At,
    /// Minutes ahead of UTC when written. Unknown offsets stay unknown.
    pub utc_offset_min: Option<i32>,
    pub what: What,
}
/// One run that has ended, for any reason. Lines as recorded, never a summary. A withdrawn line is left out, and the
/// revision of the stretch rises.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Stretch {
    pub source: SourceRef,
    pub session: String,
    pub lines: Vec<Line>,
}

/// Placement within a session, independent of the original line's identity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LineGroup {
    /// Last inclusive compaction cut strictly before this exchange, or zero.
    pub after_cut: u64,
    /// Placement sequence of the exchange. A call batch and its immediate
    /// results share the assistant's sequence.
    pub exchange: u64,
}

pub struct GroupedStretch {
    pub stretch: Stretch,
    /// One per original line in the same order, or empty for a flat history.
    pub groups: Vec<LineGroup>,
}

pub trait Past: Send + Sync {
    /// Every stretch of this owner, oldest end first. All of them: runs end in another order than they began, so a
    /// position to go on from would miss some. What is done already is known from `Commit::done`.
    fn ended<'a>(&'a self, owner: &'a Owner)
    -> BoxFuture<'a, Result<Vec<(SourceRef, At)>, Unsure>>;
    /// `None`: it is gone, or not at this revision any more.
    fn stretch<'a>(
        &'a self,
        owner: &'a Owner,
        source: &'a SourceRef,
    ) -> BoxFuture<'a, Result<Option<Stretch>, Unsure>>;
    /// Those of `sources` that are still there, in any order. An
    /// implementation that reads everything to find one stretch overrides this.
    fn stretches<'a>(
        &'a self,
        owner: &'a Owner,
        sources: &'a [SourceRef],
    ) -> BoxFuture<'a, Result<Vec<Stretch>, Unsure>> {
        Box::pin(async move {
            let mut found = Vec::with_capacity(sources.len());
            for source in sources {
                found.extend(self.stretch(owner, source).await?);
            }
            Ok(found)
        })
    }

    /// Those of `sources` whose original was deleted or replaced since this
    /// revision, from one lookup. Ask right before quoting them. A source that
    /// this past does not hold is not among them.
    fn gone<'a>(
        &'a self,
        _owner: &'a Owner,
        _sources: &'a [SourceRef],
    ) -> BoxFuture<'a, Result<Vec<SourceRef>, Unsure>> {
        Box::pin(async { Ok(vec![]) })
    }

    /// Read originals and their grouping from the same snapshot. Stores
    /// without compaction keep their existing single-stretch behavior.
    fn grouped_stretches<'a>(
        &'a self,
        owner: &'a Owner,
        sources: &'a [SourceRef],
    ) -> BoxFuture<'a, Result<Vec<GroupedStretch>, Unsure>> {
        Box::pin(async move {
            Ok(self
                .stretches(owner, sources)
                .await?
                .into_iter()
                .map(|stretch| GroupedStretch {
                    stretch,
                    groups: vec![],
                })
                .collect())
        })
    }
}
