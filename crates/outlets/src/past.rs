// SPDX-License-Identifier: MIT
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
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Line {
    pub source: SourceRef,
    pub at: At,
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
}
