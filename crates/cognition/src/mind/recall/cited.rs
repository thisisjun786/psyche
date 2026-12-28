// SPDX-License-Identifier: MIT
//! Check an extraction against its originals as they read now.
use crate::mind::{
    claim::{Claim, Kind, Ref},
    ports::Said,
};

/// What a ranked passage rests on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Support {
    /// An original line, or an interpretation with its own chain of bases.
    Itself,
    /// An extraction, with the current words around each of its citations.
    Cited(Vec<String>),
    /// An extraction without a single citation, or with one that no longer resolves.
    Missing,
}

/// A candidate for reranking.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Passage {
    pub text: String,
    pub support: Support,
}

// Enough to reach a negation or a condition that the quote left out.
const MARGIN: usize = 240;

/// The words around every citation, or nothing if any of them fails to resolve
/// at its exact revision and range.
pub(super) fn cited<'a>(
    claim: &Claim,
    line: impl Fn(&Ref) -> Option<&'a Said>,
) -> Option<Vec<String>> {
    if claim.evidence.is_empty() {
        return None;
    }
    let words = |quote: &crate::mind::claim::Quote| {
        let said = line(&quote.line)?;
        let (start, end) = (quote.start as usize, quote.end as usize);
        if said.text.get(start..end)?.trim().is_empty() {
            return None;
        }
        let from = said.text.floor_char_boundary(start.saturating_sub(MARGIN));
        let to = said.text.ceil_char_boundary(end.saturating_add(MARGIN));
        Some(format!("{}: {}", said.speaker, &said.text[from..to]))
    };
    claim.evidence.iter().map(words).collect()
}

/// The speaker's entire line says exactly this, so no model needs to compare them.
pub(super) fn verbatim<'a>(claim: &Claim, line: impl Fn(&Ref) -> Option<&'a Said>) -> bool {
    claim.evidence.iter().any(|quote| {
        line(&quote.line).is_some_and(|said| {
            said.speaker == claim.holder && said.text.trim() == claim.text.trim()
        })
    })
}

pub(super) fn support<'a>(claim: &Claim, line: impl Fn(&Ref) -> Option<&'a Said>) -> Support {
    if matches!(claim.kind, Kind::Reading | Kind::Page) || !claim.derived_from.is_empty() {
        return Support::Itself;
    }
    cited(claim, line).map_or(Support::Missing, Support::Cited)
}
