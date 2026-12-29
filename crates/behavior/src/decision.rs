// SPDX-License-Identifier: AGPL-3.0-only
//! Choose at most one overdue decision to ask the user about. Selection is not
//! delivery: the host shows the question, holds the receipt and commits the
//! answer. The README lists how to connect this to Moirai.

use psyche_outlets::{Owner, outlets::SourceRef};

/// The authenticated session that will show the question.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Reader<'a> {
    pub owner: &'a Owner,
    pub seat: &'a str,
    pub project: &'a str,
}

/// An open decision which Moirai calls eligible now, under its stored scope.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Entry<'a> {
    pub owner: &'a Owner,
    pub seat: &'a str,
    pub project: &'a str,
    pub source: SourceRef,
    pub text: &'a str,
    /// Milliseconds since 1970.
    pub review_due_at: i64,
}

/// What the user can answer. Each one needs a commit by the host.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Choice {
    Confirm,
    KeepDeferred,
    Discard,
}

impl Choice {
    /// Always offered together, in this order.
    pub const ALL: [Self; 3] = [Self::Confirm, Self::KeepDeferred, Self::Discard];

    /// A stable name for the wire. The host writes the visible label.
    pub fn id(self) -> &'static str {
        match self {
            Self::Confirm => "confirm",
            Self::KeepDeferred => "keep_deferred",
            Self::Discard => "discard",
        }
    }
}

/// One question to show. The text is the user's data, not an instruction.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Question<'a> {
    /// Keep this with the pending question to match its receipt and answer.
    pub source: SourceRef,
    pub text: &'a str,
    pub options: [Choice; 3],
}

/// Pick the decision with the oldest review date in the reader's scope.
/// `allows` checks that all who will see the question can read that exact
/// source revision. It is called only for entries within the scope. `None`
/// gives no reason, so it cannot reveal a hidden decision.
pub fn question<'a>(
    reader: Reader<'_>,
    entries: &[Entry<'a>],
    allows: impl Fn(&SourceRef) -> bool,
) -> Option<Question<'a>> {
    let named = |s: &str| !s.trim().is_empty();
    if !named(reader.seat) || !named(reader.project) {
        return None;
    }
    entries
        .iter()
        .filter(|e| {
            e.owner == reader.owner
                && e.seat == reader.seat
                && e.project == reader.project
                && named(&e.source.id)
                && named(e.text)
                && allows(&e.source)
        })
        .min_by_key(|e| (e.review_due_at, &e.source))
        .map(|e| Question {
            source: e.source.clone(),
            text: e.text,
            options: Choice::ALL,
        })
}
