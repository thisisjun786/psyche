// SPDX-License-Identifier: MIT
//! What the mind needs from outside, apart from the outlets. Nothing here is a source of truth: a `View` can be dropped
//! and filled again from the journal and the commit seat.
use super::claim::{Claim, Moment, Ref, Span, Verdict};
use psyche_outlets::{BoxFuture, Cancel, Owner, commit::Unsure};

/// An original line. It can be found even when no claim was drawn from it.
#[derive(Clone, Debug, PartialEq)]
pub struct Said {
    pub source: Ref,
    pub session: String,
    /// Place within the session, for reading what stood before and after.
    pub place: u64,
    pub speaker: String,
    pub at: Moment,
    pub text: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Mark {
    /// The last committed record that is in the view.
    pub record: u64,
    /// The last withdrawal that is in the view.
    pub withdrawal: u64,
}

/// What came after a mark, for one owner. The vectors stand in the order of `said` and `claims`.
#[derive(Clone, Debug, Default)]
pub struct Batch {
    pub said: Vec<(Said, Vec<f32>)>,
    pub claims: Vec<(u64, Claim, Vec<f32>)>,
    pub verdicts: Vec<(u64, Verdict)>,
    pub fallen: Vec<Ref>,
    pub upto: Mark,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Item {
    Claim(u64),
    Said(Ref),
}

/// Better first. The score is only comparable within one answer of one path.
#[derive(Clone, Debug, PartialEq)]
pub struct Hit {
    pub item: Item,
    pub score: f32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Scope {
    /// Only what was known by then. `None` is now.
    pub known_by: Option<Moment>,
    /// Only what held or was said within it.
    pub within: Option<Span>,
    /// Also claims that were replaced. The answer to "what did we think before".
    pub replaced: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Kept {
    pub seq: u64,
    pub claim: Claim,
    /// The claim that replaced this one, by a standing verdict or by its own `replaces`.
    pub replaced_by: Option<u64>,
    /// Claims that a standing verdict calls undecided against this one. Never guessed from likeness.
    pub undecided: Vec<u64>,
    /// Claims that say the same again.
    pub repeats: Vec<u64>,
}

/// Read model over claims and lines. Every call stays within one owner. What has fallen is never returned.
pub trait View: Send + Sync {
    fn mark<'a>(&'a self, owner: &'a Owner) -> BoxFuture<'a, Result<Mark, Unsure>>;
    /// All of the batch and the new mark in one transaction. A batch at or before the mark changes nothing.
    fn apply<'a>(&'a self, owner: &'a Owner, batch: &'a Batch)
    -> BoxFuture<'a, Result<(), Unsure>>;
    /// Forget everything derived for this owner. The next `apply` starts from zero.
    fn clear<'a>(&'a self, owner: &'a Owner) -> BoxFuture<'a, Result<(), Unsure>>;

    fn by_meaning<'a>(
        &'a self,
        owner: &'a Owner,
        vector: &'a [f32],
        scope: Scope,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<Hit>, Unsure>>;
    fn by_words<'a>(
        &'a self,
        owner: &'a Owner,
        query: &'a str,
        scope: Scope,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<Hit>, Unsure>>;
    /// Claims that share people, things or evidence with the seeds, or stand one relation away.
    fn by_links<'a>(
        &'a self,
        owner: &'a Owner,
        seeds: &'a [Item],
        names: &'a [String],
        scope: Scope,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<Hit>, Unsure>>;
    /// Nearest in time to the span first.
    fn by_time<'a>(
        &'a self,
        owner: &'a Owner,
        span: Span,
        scope: Scope,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<Hit>, Unsure>>;

    fn claims<'a>(
        &'a self,
        owner: &'a Owner,
        seqs: &'a [u64],
    ) -> BoxFuture<'a, Result<Vec<Kept>, Unsure>>;
    /// Standing verdicts that touch any of these claims, each once, by record number. Reason, boundary and time are here.
    fn verdicts<'a>(
        &'a self,
        owner: &'a Owner,
        seqs: &'a [u64],
    ) -> BoxFuture<'a, Result<Vec<(u64, Verdict)>, Unsure>>;
    /// The lines themselves, each with `around` lines before and after from the same session, in order, once each.
    fn lines<'a>(
        &'a self,
        owner: &'a Owner,
        of: &'a [Ref],
        around: usize,
    ) -> BoxFuture<'a, Result<Vec<Said>, Unsure>>;
    /// Earlier and later versions of one claim, oldest first.
    fn versions<'a>(
        &'a self,
        owner: &'a Owner,
        seq: u64,
    ) -> BoxFuture<'a, Result<Vec<Kept>, Unsure>>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Use {
    Stored,
    Asked,
}

/// Turns text into vectors. The host chooses the model. Vectors of different names are never compared.
pub trait Embed: Send + Sync {
    fn name(&self) -> &str;
    fn dims(&self) -> usize;
    fn embed<'a>(
        &'a self,
        texts: &'a [String],
        purpose: Use,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<Vec<Vec<f32>>, PortError>>;
}

/// Scores how well each text answers the question. Optional: without it the fused order stands.
pub trait Judge: Send + Sync {
    fn score<'a>(
        &'a self,
        question: &'a str,
        texts: &'a [String],
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<Vec<f32>, PortError>>;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PortError(pub String);
