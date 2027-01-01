// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use crate::mind::{claim::Claim, engine::kind};

pub(super) fn missing(
    ledger: &Ledger,
    id: &str,
    lines: &[Said],
    elsewhere: &dyn Fn(&Ref) -> bool,
) -> Result<Vec<(String, Coverage)>, WorkerError> {
    let mut draws = Vec::new();
    let mut settled = HashSet::new();
    let mut resume = std::collections::HashMap::new();
    let live: HashSet<_> = lines.iter().map(|line| &line.source).collect();
    // The newest coverage wins even if the redraw yielded nothing or gave up.
    for &i in ledger.forms.get(id).into_iter().flatten().rev() {
        let row = &ledger.rows[i];
        let report: Coverage =
            serde_json::from_str(&row.proposal.body.0).map_err(|_| error("invalid coverage"))?;
        // A prefix is a checkpoint, not a settled line. Preserve the latest
        // offset across restarts and unrelated stretch revisions.
        if let (Some(end), [source]) = (report.partial, report.ids.as_slice()) {
            resume.entry(source.clone()).or_insert(end);
            continue;
        }
        // Lines of the runs that were read with this one are not in `lines`.
        let many = super::runs::together(&row.key, &row.proposal.body)?.is_some();
        let lost = |r: &Ref| !live.contains(r) && !(many && elsewhere(r));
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
                partial: resume.get(&lines[first].source).copied(),
                kept,
                ..Default::default()
            },
        ));
    }
    draws.reverse();
    Ok(draws)
}
