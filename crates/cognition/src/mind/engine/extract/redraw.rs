// SPDX-License-Identifier: MIT
use super::*;
use crate::mind::{claim::Claim, engine::kind};

impl Coverage {
    pub(super) fn already_kept(&self, item: &Value) -> bool {
        self.kept.iter().any(|(source, text)| {
            item["text"].as_str().map(str::trim) == Some(text)
                && item["line"]
                    .as_u64()
                    .and_then(|n| usize::try_from(n).ok())
                    .and_then(|n| n.checked_sub(1))
                    .and_then(|i| self.snapshot.get(i))
                    .is_some_and(|line| &line.source == source)
        })
    }
}

pub(super) fn missing(
    ledger: &Ledger,
    id: &str,
    lines: &[Said],
) -> Result<Vec<(String, Coverage)>, WorkerError> {
    let mut draws = Vec::new();
    let mut settled = HashSet::new();
    let live: HashSet<_> = lines.iter().map(|line| &line.source).collect();
    // The newest coverage wins even if the redraw yielded nothing or gave up.
    for &i in ledger.forms.get(id).into_iter().flatten().rev() {
        let row = &ledger.rows[i];
        let report: Coverage =
            serde_json::from_str(&row.proposal.body.0).map_err(|_| error("invalid coverage"))?;
        let lost = |r: &Ref| !live.contains(r);
        if !report.ids.iter().any(lost) {
            settled.extend(report.ids);
            continue;
        }
        // Older reports have only ids and undrawn. A used line without
        // a standing claim or doubt in this step lost its observation.
        let standing = ledger.rows[..i]
            .iter()
            .rev()
            .take_while(|r| r.key == row.key);
        let mut accounted: HashSet<_> = report.undrawn.into_iter().collect();
        for r in standing.clone() {
            accounted.extend(r.proposal.made_from.iter().map(Ref::from));
        }
        for group in report.joint.iter().filter(|g| g.iter().any(lost)) {
            for source in group {
                accounted.remove(source);
            }
        }
        let mut positions = vec![];
        let mut targets = HashSet::new();
        for (n, source) in report.ids.into_iter().enumerate() {
            if settled.insert(source.clone())
                && live.contains(&source)
                && !accounted.contains(&source)
            {
                positions.push(n.to_string());
                targets.insert(source);
            }
        }
        let Some(first) = lines.iter().position(|l| targets.contains(&l.source)) else {
            continue;
        };
        let mut kept = vec![];
        for r in standing.filter(|r| r.proposal.kind == kind::CLAIM) {
            let claim: Claim = serde_json::from_str(&r.proposal.body.0)
                .map_err(|_| error("invalid standing claim"))?;
            for q in claim.evidence {
                if targets.contains(&q.line) {
                    kept.push((q.line, claim.text.clone()));
                }
            }
        }
        let mut snapshot = Vec::new();
        if let Some(background) = lines[..first.saturating_sub(2)]
            .iter()
            .rev()
            .find(|l| l.speaker.is_empty())
        {
            snapshot.push(background.clone());
        }
        snapshot.extend_from_slice(&lines[first.saturating_sub(2)..first]);
        let start = snapshot.len();
        snapshot.extend(
            lines[first..]
                .iter()
                .filter(|l| targets.contains(&l.source))
                .cloned(),
        );
        let key = format!("{}/{}", row.seq, positions.join(","));
        draws.push((
            key,
            Coverage {
                snapshot: snapshot.into(),
                start,
                kept,
                ..Default::default()
            },
        ));
    }
    draws.reverse();
    Ok(draws)
}
