// SPDX-License-Identifier: AGPL-3.0-only
//! Check a thought's evidence against the host journal, including when
//! resuming a frozen turn. A page or reading may cite only parent records.
use super::{Engine, error, kind, ledger::Ledger};
use crate::mind::{
    claim::{Claim, Ref},
    thought::Material,
};
use psys_outlets::{Owner, outlets::SourceRef, run::WorkerError};
use std::collections::{HashMap, HashSet};

impl Engine {
    pub(super) async fn recheck(
        &self,
        owner: &Owner,
        ledger: &Ledger,
        material: &Material,
    ) -> Result<Vec<SourceRef>, WorkerError> {
        let mut pending: Vec<_> = material
            .fresh
            .iter()
            .chain(&material.near)
            .map(|k| k.seq)
            .chain(material.verdicts.iter().map(|(seq, _)| *seq))
            .collect();
        let mut seen = HashSet::new();
        let mut quotes = Vec::new();
        while let Some(seq) = pending.pop() {
            if !seen.insert(seq) {
                continue;
            }
            let i = ledger
                .rows
                .binary_search_by_key(&seq, |r| r.seq)
                .map_err(|_| error("missing reflection parent"))?;
            let proposal = &ledger.rows[i].proposal;
            if proposal.kind == kind::CLAIM {
                let claim: Claim = serde_json::from_str(&proposal.body.0)
                    .map_err(|_| error("invalid reflection parent"))?;
                quotes.extend(claim.evidence);
            }
            for source in &proposal.made_from {
                if let Some(id) = source.id.strip_prefix("record:") {
                    pending.push(
                        id.parse()
                            .map_err(|_| error("invalid reflection reference"))?,
                    );
                }
            }
        }
        let mut refs: Vec<_> = quotes.iter().map(|q| q.line.clone()).collect();
        refs.sort();
        refs.dedup();
        let originals = self.originals(owner, &refs).await?;
        let mut indexed: HashMap<_, _> = material.said.iter().map(|l| (&l.source, l)).collect();
        let missing: Vec<Ref> = refs
            .iter()
            .filter(|r| !indexed.contains_key(*r))
            .cloned()
            .collect();
        let parents;
        if !missing.is_empty() {
            parents = self
                .view
                .lines(owner, &missing, 0)
                .await
                .map_err(|e| WorkerError(e.0))?;
            indexed.extend(parents.iter().map(|l| (&l.source, l)));
        }
        for quote in quotes {
            let Some(line) = originals.get(&quote.line) else {
                return Err(error("missing original"));
            };
            let Some(saved) = indexed.get(&quote.line) else {
                return Err(error("missing indexed source"));
            };
            if saved.text != line.text
                || saved.session != line.session
                || saved.person != line.person
                // The person can have another label since the line was indexed.
                || (!line.person && saved.speaker != line.speaker)
                || saved.of != line.of
                || saved.at != line.at
                || saved.utc_offset_min != line.utc_offset_min
                || line.passage(&quote).is_none()
            {
                return Err(error("reflection evidence changed"));
            }
        }
        Ok(refs.iter().map(SourceRef::from).collect())
    }
}
