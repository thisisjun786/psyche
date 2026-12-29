// SPDX-License-Identifier: AGPL-3.0-only
use super::*;

const PAGE: usize = 128;

impl Edits {
    /// One page of seat records. Use zero initially, then `Listing::after`.
    /// Call `Engine::follow` and retry on `Behind`. Restart on `Changed`.
    pub async fn list(&self, owner: &Owner, view: &dyn View, after: u64) -> Result<Listing, Error> {
        let mark = view.mark(owner).await?;
        let rows = self.0.read(NAME, owner, after, PAGE).await?;
        let retired: std::collections::HashSet<_> =
            view.retired_records(owner).await?.into_iter().collect();
        let ids: Vec<_> = rows
            .iter()
            .filter(|r| r.proposal.kind == kind::CLAIM && !retired.contains(&r.seq))
            .map(|r| r.seq)
            .collect();
        let mut claims = view.claims(owner, &ids).await?;
        // A mark can end inside a batch. Only the last number of a batch
        // counts for Step::seen. Empty and fallen steps have no visible row.
        let mut through = mark.record;
        while let Some((end, _)) = self.0.done(NAME, owner, through, PAGE).await?.last() {
            if *end <= through {
                return Err(Error::InvalidRecord);
            }
            through = *end;
        }
        if !self.0.read(NAME, owner, mark.record, 1).await?.is_empty()
            || !self.0.fallen_since(mark.withdrawal, 1).await?.is_empty()
            || claims.iter().map(|k| k.seq).ne(ids)
        {
            return Err(Error::Behind);
        }
        if mark.withdrawal != 0 || !retired.is_empty() {
            crate::mind::engine::link::Pairs::load(self.0.as_ref(), owner, mark, view)
                .await
                .map_err(|_| Error::Changed)?
                .mark(&mut claims);
        }
        // A journal edit can retire a claim or verdict without advancing
        // either seat cursor. Restart if the page spanned two projections.
        if view.mark(owner).await? != mark
            || view
                .retired_records(owner)
                .await?
                .into_iter()
                .collect::<std::collections::HashSet<_>>()
                != retired
        {
            return Err(Error::Changed);
        }
        Ok(Listing {
            through,
            after: rows.last().map_or(through, |r| r.seq),
            claims,
        })
    }

    pub(super) async fn original(&self, owner: &Owner, seq: u64) -> Result<Claim, Error> {
        let after = seq.checked_sub(1).ok_or(Error::Unavailable)?;
        let rows = self.0.read(NAME, owner, after, 1).await?;
        let row = rows
            .first()
            .filter(|r| {
                r.seq == seq
                    && r.proposal.kind == kind::CLAIM
                    && r.owner == *owner
                    && r.engine == NAME
            })
            .ok_or(Error::Unavailable)?;
        serde_json::from_str(&row.proposal.body.0).map_err(|_| Error::InvalidRecord)
    }

    // Only a receipt identifies the new claim across a restart. The target
    // lives in the version segment so form still recognizes the same chunk.
    pub(super) async fn receipt(&self, owner: &Owner, key: &StepKey) -> Result<Option<u64>, Error> {
        let (_, chunk) = key
            .0
            .strip_prefix("form/")
            .and_then(|s| s.split_once('/'))
            .ok_or(Error::InvalidRecord)?;
        let mut after = 0;
        loop {
            let rows = self.0.done(NAME, owner, after, PAGE).await?;
            if rows.is_empty() {
                return Ok(None);
            }
            for (seq, other) in rows {
                if seq <= after {
                    return Err(Error::InvalidRecord);
                }
                after = seq;
                if other == *key {
                    return Ok(Some(seq));
                }
                if other
                    .0
                    .strip_prefix("form/")
                    .and_then(|s| s.split_once('/'))
                    .is_some_and(|(_, subject)| subject == chunk)
                {
                    return Err(Error::Conflict);
                }
            }
        }
    }

    pub(super) async fn check(&self, owner: &Owner, edit: &Correction<'_>) -> Result<(), Error> {
        let target = record(edit.seq);
        let pending = format!("form/edit:{}:", edit.seq);
        let mut after = edit.seq;
        loop {
            let rows = self.0.read(NAME, owner, after, PAGE).await?;
            if rows.is_empty() {
                break;
            }
            for row in rows {
                if row.seq <= after {
                    return Err(Error::InvalidRecord);
                }
                after = row.seq;
                // A second editor must not take the gap between the writes.
                if row.key.0.starts_with(&pending) {
                    return Err(Error::Replaced);
                }
                if row.proposal.kind == kind::VERDICT {
                    let verdict: Verdict = serde_json::from_str(&row.proposal.body.0)
                        .map_err(|_| Error::InvalidRecord)?;
                    if verdict.earlier == Ref::from(&target)
                        && matches!(verdict.standing, Standing::Replaces(_))
                    {
                        return Err(Error::Replaced);
                    }
                }
            }
        }
        if !self.0.done(NAME, owner, edit.seen, 1).await?.is_empty()
            || !self.0.fallen(&[target]).await?.is_empty()
        {
            return Err(Error::Changed);
        }
        Ok(())
    }
}
