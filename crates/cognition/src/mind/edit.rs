// SPDX-License-Identifier: AGPL-3.0-only
//! Direct corrections. Use the same commit seat as `Engine`.
//!
//! 1. Authenticate the owner. Journal one fresh, immutable, single-line stretch
//!    with the person's exact words and persist the pending target, cursor and
//!    span with it. Register the sources. Make it available by `Past::stretch`
//!    but keep it out of background work until settlement.
//! 2. Call `Edits::correct`. After a crash replay the same pending intent with
//!    a fresh clock, waiting out any lease. Only on success expose this stretch
//!    through `Past::ended`. Never copy the line into a second stretch. On
//!    rejection keep the rejected input out of extraction and refresh the list.
//! 3. Withdraw the new line to undo. Forget the original evidence separately
//!    to remove it too. Invalidate displayed copies on withdrawal.

mod inspect;
#[cfg(test)]
mod tests;

use super::{
    claim::{
        Claim, Kind, Moment, Quote, Ref, RevisionState, Span, Standing, Verdict, Visibility, Why,
    },
    engine::{NAME, kind},
    ports::{Kept, View},
};
use psyche_outlets::{
    At, Json, Owner,
    commit::{Claimed, Commit, Committed, Proposal, Record, Refusal, Step, StepKey, Unsure},
    outlets::SourceRef,
    past::{By, Past, What},
};
use std::{collections::HashSet, sync::Arc};

/// Reconsider decisions that depend on an earlier value, including through
/// a reading or page. A withdrawn correction no longer has a live verdict.
pub(super) fn invalidated(rows: &[Record], since: u64) -> HashSet<SourceRef> {
    let changed: HashSet<_> = rows
        .iter()
        .rev()
        .take_while(|row| row.seq > since)
        .filter(|row| row.proposal.kind == kind::VERDICT && row.key.0.starts_with("correct/"))
        .filter_map(|row| row.proposal.made_from.first().cloned())
        .collect();
    dependents(rows, changed)
}

pub(super) fn dependents(rows: &[Record], mut changed: HashSet<SourceRef>) -> HashSet<SourceRef> {
    if !changed.is_empty() {
        // Each dependent comes after all of its parents in the ledger.
        for row in rows {
            if row.proposal.kind == kind::CLAIM
                && row.proposal.made_from.iter().any(|r| changed.contains(r))
            {
                changed.insert(record(row.seq));
            }
        }
    }
    changed
}

/// Direct access to the owner's ledger without a model.
pub struct Edits(pub Arc<dyn Commit>);

/// Rows in commit order. A current, settled value has no `replaced_by`
/// and an empty `undecided`. Show undecided peers together.
/// `claim.evidence` gives the original lines and byte ranges. For indirect
/// sources use `recall::trace` on the followed view.
pub struct Listing {
    pub through: u64,
    /// Resume after this record, even when the page contained no claims.
    pub after: u64,
    pub claims: Vec<Kept>,
}

/// `seq` and `seen` are the selected row and `Listing::through` as displayed.
/// An omitted interval preserves the previous interval.
pub struct Correction<'a> {
    pub seq: u64,
    pub seen: u64,
    pub stretch: &'a SourceRef,
    pub held: Option<Span>,
    pub now: At,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    /// Missing, withdrawn or outside the owner's scope.
    Unavailable,
    Replaced,
    Changed,
    Behind,
    /// Correct the sources of a reading or page.
    Thought,
    InvalidLine,
    InvalidSpan,
    /// The journal entry has already settled another intent.
    Conflict,
    Held(At),
    Exhausted,
    Refused(Refusal),
    Uncertain(Unsure),
    InvalidRecord,
}

impl From<Unsure> for Error {
    fn from(value: Unsure) -> Self {
        Self::Uncertain(value)
    }
}

fn record(seq: u64) -> SourceRef {
    SourceRef {
        id: format!("record:{seq}"),
        revision: 1,
    }
}

fn moment(at: At) -> Result<Moment, Error> {
    i64::try_from(at.0)
        .map(Moment)
        .map_err(|_| Error::InvalidLine)
}

impl Edits {
    /// Commit the person's claim, then a corrected verdict using its receipt.
    /// A crash between writes leaves both statements standing. Nothing is lost.
    /// On startup the host must repeat unfinished corrections with the original
    /// intent before offering the line to the background engine. The repeat
    /// reads the first receipt and finishes the verdict without another claim.
    /// Success means the verdict is committed, or the old claim fell after the
    /// first write and the correction stands alone. Returns the new claim number.
    pub async fn correct(
        &self,
        owner: &Owner,
        past: &dyn Past,
        edit: Correction<'_>,
    ) -> Result<u64, Error> {
        let stretch = past
            .stretch(owner, edit.stretch)
            .await?
            .ok_or(Error::Unavailable)?;
        let [line] = stretch.lines.as_slice() else {
            return Err(Error::InvalidLine);
        };
        let What::Said {
            by: By::Person,
            text,
        } = &line.what
        else {
            return Err(Error::InvalidLine);
        };
        if stretch.source != *edit.stretch
            || text.trim().is_empty()
            || [&line.source, edit.stretch]
                .iter()
                .any(|s| s.id.trim().is_empty() || s.id.starts_with("record:"))
        {
            return Err(Error::InvalidLine);
        }
        // The single line is the whole of chunk zero. Ledger::finished ignores
        // the version, so this receipt also settles ordinary form extraction.
        let id = stretch.source.id.replace('%', "%25").replace('/', "%2F");
        // Receipts survive withdrawal. Keep the dates in the claim only.
        let explicit = u8::from(edit.held.is_some());
        let key = StepKey(format!(
            "form/edit:{}:{explicit}/{id}/{}/0",
            edit.seq, stretch.source.revision
        ));
        let decision = StepKey(format!(
            "correct/1/{}/{}",
            line.source.revision, line.source.id
        ));
        let receipt = self.receipt(owner, &key).await?;
        let (new, replay) = if let Some(seq) = receipt {
            (seq, true)
        } else {
            let old = self.original(owner, edit.seq).await?;
            if matches!(old.kind, Kind::Reading | Kind::Page) {
                return Err(Error::Thought);
            }
            let held = edit.held.unwrap_or(old.held);
            if held.from.zip(held.to).is_some_and(|(a, b)| a >= b) {
                return Err(Error::InvalidSpan);
            }
            let learned_at = moment(edit.now)?;
            let claim = Claim {
                confidence: None,
                visibility: old.visibility,
                layer: old.layer,
                revision_state: old.revision_state.map(|_| RevisionState::Edited),
                kind: old.kind,
                origin: None,
                text: text.clone(),
                relation: None,
                about: vec![],
                held,
                said_at: Some(moment(line.at)?),
                utc_offset_min: line.utc_offset_min,
                // An inherited interval keeps the calendar that set its bounds.
                held_utc_offset_min: (edit.held.is_none() && held != Span::default())
                    .then(|| old.held_offset().unwrap_or_default())
                    .filter(|offset| *offset != line.utc_offset_min.unwrap_or_default()),
                // For private claims the holder also determines who may read the correction.
                holder: match old.visibility {
                    Visibility::Private => old.holder,
                    Visibility::Shared => owner.person().into(),
                },
                learned_at,
                fiction: old.fiction,
                always: old.always && !old.fiction,
                evidence: vec![Quote {
                    line: Ref::from(&line.source),
                    start: 0,
                    end: u32::try_from(text.len()).map_err(|_| Error::InvalidLine)?,
                }],
                derived_from: vec![],
                replaces: None,
            };
            let step = Step {
                engine: NAME.into(),
                owner: owner.clone(),
                key: key.clone(),
                basis: vec![record(edit.seq), line.source.clone(), stretch.source],
                seen: Some(edit.seen),
            };
            self.check(owner, &edit).await?;
            let proposal = Proposal {
                kind: kind::CLAIM.into(),
                at: edit.now,
                made_from: claim.rests_on(),
                body: Json(serde_json::to_string(&claim).map_err(|_| Error::InvalidRecord)?),
            };
            match self.write(step, vec![proposal]).await? {
                Some(seq) => (seq, false),
                None => (
                    self.receipt(owner, &key).await?.ok_or(Error::Conflict)?,
                    true,
                ),
            }
        };
        if replay {
            let saved = self.original(owner, new).await?;
            if saved.text != *text
                || saved.rests_on() != [line.source.clone()]
                || edit.held.is_some_and(|span| saved.held != span)
                || saved.said_at != Some(moment(line.at)?)
            {
                return Err(Error::Conflict);
            }
        }
        let verdict = Verdict {
            earlier: Ref::from(&record(edit.seq)),
            later: Ref::from(&record(new)),
            standing: Standing::Replaces(Why::Corrected),
            boundary: None,
            learned_at: moment(edit.now)?,
        };
        let step = Step {
            engine: NAME.into(),
            owner: owner.clone(),
            key: decision,
            basis: verdict.rests_on(),
            // This completes the accepted edit even across a crash. It
            // depends on the two immutable endpoints, not a background read.
            seen: None,
        };
        let proposal = Proposal {
            kind: kind::VERDICT.into(),
            at: edit.now,
            made_from: verdict.rests_on(),
            body: Json(serde_json::to_string(&verdict).map_err(|_| Error::InvalidRecord)?),
        };
        let positions = super::engine::link::Positions::for_edit(self.0.as_ref(), owner, edit.seq)
            .await
            .map_err(|_| Error::InvalidRecord)?;
        let link = positions.link(&verdict).ok_or(Error::InvalidRecord)?;
        match self.write(step, vec![proposal, link]).await {
            Ok(_) => Ok(new),
            Err(Error::Refused(Refusal::Withdrawn)) => {
                let old = record(edit.seq);
                let fallen = self.0.fallen(&[old.clone(), record(new)]).await?;
                if fallen == [old] {
                    Ok(new)
                } else {
                    Err(Error::Unavailable)
                }
            }
            Err(error) => Err(error),
        }
    }

    async fn write(&self, step: Step, proposals: Vec<Proposal>) -> Result<Option<u64>, Error> {
        let count = proposals.len();
        match self.0.claim(step, proposals[0].at, 30_000, u8::MAX).await? {
            Claimed::Yours(lease) => match self.0.commit(lease, proposals).await? {
                Committed::Written(ids) if ids.len() == count => Ok(ids.first().copied()),
                Committed::Written(_) => Err(Error::InvalidRecord),
                Committed::Refused(reason) => Err(Error::Refused(reason)),
                Committed::Already(_) => Ok(None),
            },
            Claimed::No(reason) => Err(Error::Refused(reason)),
            Claimed::Held(until) => Err(Error::Held(until)),
            Claimed::GiveUp(lease) => {
                self.0.release(lease).await?;
                Err(Error::Exhausted)
            }
            Claimed::Already => Ok(None),
        }
    }
}
