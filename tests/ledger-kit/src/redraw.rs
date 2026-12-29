// SPDX-License-Identifier: AGPL-3.0-only
//! Synthetic h only. A fixture claim is a separately generated label, not
//! text recovered from a withdrawn line. Never copy a real fallen claim.
use crate::{
    Result, error,
    input::{Fixture, Group, LINE, Line, record, seq},
    ledger,
};
use psyche_cognition::mind::{
    claim::{Claim, Standing, Verdict, Why},
    engine::{NAME, kind},
    form,
    ports::Said,
};
use psyche_outlets::{
    Json, Owner,
    commit::{Commit, Proposal, Step, StepKey},
};
use std::collections::{BTreeMap, BTreeSet};

// h has no talk IDs. Use one ordered stretch per owner, with the original
// source position even when earlier lines are no longer visible.
fn draw(
    owner: &Owner,
    live: &[Said],
    label: &mut Claim,
    old: u64,
) -> Result<Vec<psyche_outlets::outlets::SourceRef>> {
    let first = live
        .iter()
        .position(|l| label.evidence.iter().any(|q| q.line == l.source))
        .ok_or("missing redraw line")?;
    let mut snapshot = live[first.saturating_sub(2)..first].to_vec();
    let start = snapshot.len();
    snapshot.extend(
        live[first..]
            .iter()
            .filter(|l| label.evidence.iter().any(|q| q.line == l.source))
            .cloned(),
    );
    let chunks = form::chunks(&snapshot, start, false);
    let [chunk] = chunks.as_slice() else {
        return Err("unexpected synthetic stretch".into());
    };
    let run = chunk.request(&form::Model {
        owner,
        profile: &psyche_outlets::run::CallProfile::new("fixture", "none"),
        layers: false,
    });
    let request: serde_json::Value = serde_json::from_str(&run.input)?;
    assert_eq!(
        request["context_only"].as_array().ok_or("context")?.len(),
        start
    );
    let targets = request["new"].as_array().ok_or("targets")?;
    assert_eq!(targets.len(), label.evidence.len());
    for (q, target) in label.evidence.iter_mut().zip(targets) {
        let line = &snapshot[usize::try_from(target["line"].as_u64().ok_or("position")?)? - 1];
        assert_eq!(q.line, line.source);
        assert_eq!(target["text"], line.text);
        q.start = 0;
        q.end = u32::try_from(line.text.len())?;
        println!(
            "DRAW_INPUT old={old} place={} context={:?}",
            line.place,
            snapshot[..start]
                .iter()
                .map(|s| s.place)
                .collect::<Vec<_>>()
        );
    }
    Ok(snapshot.iter().map(|l| (&l.source).into()).collect())
}

fn group(owner: &Owner, first: u64, records: Vec<Proposal>) -> Group {
    Group {
        first,
        records,
        step: Step {
            owner: owner.clone(),
            engine: NAME.into(),
            key: StepKey(format!("redraw/{first}")),
            basis: vec![],
            seen: None,
        },
    }
}

pub async fn prepare(seat: &dyn Commit, f: &mut Fixture, phase: &str) -> Result<()> {
    let fallen: BTreeSet<_> = seat
        .fallen_since(0, usize::MAX)
        .await
        .map_err(error)?
        .into_iter()
        .map(|(_, s)| s.id)
        .collect();
    for id in &f.withdraw {
        assert!(fallen.contains(id));
    }
    let original = f.groups.len();
    let mut next = f.groups.last().ok_or("empty fixture")?.last() + 1;
    let mut remap = BTreeMap::new();
    for owner in f.owners() {
        let mut live = vec![];
        for row in seat
            .read(NAME, &owner, 0, usize::MAX)
            .await
            .map_err(error)?
        {
            if row.proposal.kind == LINE {
                let l: Line = serde_json::from_str(&row.proposal.body.0)?;
                let said = l.said(owner.person())?;
                assert!(!fallen.contains(&said.source.id));
                live.push(said);
            }
        }
        let mut claims = vec![];
        let mut decisions = vec![];
        for g in f.groups[..original]
            .iter()
            .filter(|g| g.step.owner == owner)
        {
            for (old, p) in (g.first..).zip(&g.records) {
                if !fallen.contains(&record(old).id) {
                    continue;
                }
                if p.kind == kind::VERDICT {
                    decisions.push(p.clone());
                    continue;
                }
                let Some(&id) = f.ids.get(&old) else { continue };
                let mut label: Claim = serde_json::from_str(&p.body.0)?;
                if label.derived_from.iter().any(|r| fallen.contains(&r.id)) {
                    continue;
                }
                let before = label.evidence.len();
                label.evidence.retain(|q| !fallen.contains(&q.line.id));
                if label.evidence.is_empty() || label.evidence.len() == before {
                    continue;
                }
                let replacement = next + u64::try_from(claims.len())?;
                let basis = draw(&owner, &live, &mut label, old)?;
                assert!(remap.insert(old, replacement).is_none());
                assert!(f.ids.insert(replacement, id).is_none());
                let mut proposal = p.clone();
                proposal.made_from = label.rests_on();
                proposal.body = Json(serde_json::to_string(&label)?);
                println!("REDRAW {id} {old} {replacement} {:?}", proposal.made_from);
                let mut batch = group(&owner, replacement, vec![proposal]);
                batch.step.key = StepKey(format!("redraw/{old}/{}", label.evidence[0].line.id));
                batch.step.basis = basis;
                claims.push(batch);
            }
        }
        if claims.is_empty() {
            continue;
        }
        next += u64::try_from(claims.len())?;
        f.groups.extend(claims);
        // Reissue only original comparisons whose endpoints now both exist.
        let mut verdicts = vec![];
        for mut p in decisions {
            let mut v: Verdict = serde_json::from_str(&p.body.0)?;
            for r in [&mut v.earlier, &mut v.later] {
                if let Some(&n) = remap.get(&seq(r)?) {
                    *r = record(n);
                }
            }
            p.made_from = v.rests_on();
            if p.made_from.iter().any(|r| fallen.contains(&r.id)) {
                continue;
            }
            p.body = Json(serde_json::to_string(&v)?);
            verdicts.push(p);
        }
        if !verdicts.is_empty() {
            let batch = group(&owner, next, verdicts);
            next = batch.last() + 1;
            f.groups.push(batch);
        }
    }
    let direct_end = f.groups.len();
    let direct = remap.len();
    if phase.starts_with("derived") {
        // The original journal already orders every dependency before its child.
        // Separate commits also make new parents visible to seat validation.
        let (originals, _) = f.groups.split_at(original);
        let mut derived = vec![];
        for g in originals {
            for (old, p) in (g.first..).zip(&g.records) {
                let Some(&id) = f.ids.get(&old) else { continue };
                if remap.contains_key(&old) {
                    continue;
                }
                let mut label: Claim = serde_json::from_str(&p.body.0)?;
                if !fallen.contains(&record(old).id) {
                    // An intact successor still names the fallen record. Reissue
                    // only its explicit reread, without copying that successor.
                    if let Some(link) = label.replaces
                        && link.why == Why::Reread
                        && let Some(&fresh) = remap.get(&seq(&link.claim)?)
                    {
                        let v = Verdict {
                            earlier: record(fresh),
                            later: record(old),
                            standing: Standing::Replaces(link.why),
                            boundary: None,
                            learned_at: label.learned_at,
                        };
                        let proposal = Proposal {
                            kind: kind::VERDICT.into(),
                            at: p.at,
                            body: Json(serde_json::to_string(&v)?),
                            made_from: v.rests_on(),
                        };
                        println!("REREAD {id} {fresh} {old}");
                        derived.push(group(&g.step.owner, next, vec![proposal]));
                        next += 1;
                    }
                    continue;
                }
                if label.derived_from.is_empty() {
                    continue;
                }
                let before = label.evidence.len();
                label.evidence.retain(|q| !fallen.contains(&q.line.id));
                if before > 0 && label.evidence.is_empty() {
                    continue;
                }
                for parent in &mut label.derived_from {
                    let prior = seq(parent)?;
                    assert!(prior < old);
                    if let Some(&fresh) = remap.get(&prior) {
                        *parent = record(fresh);
                    }
                }
                if label.derived_from.iter().any(|r| fallen.contains(&r.id)) {
                    continue;
                }
                if let Some(link) = &mut label.replaces
                    && let Some(&fresh) = remap.get(&seq(&link.claim)?)
                {
                    link.claim = record(fresh);
                }
                let mut proposal = p.clone();
                proposal.made_from = label.rests_on();
                proposal.body = Json(serde_json::to_string(&label)?);
                println!("DERIVED {id} {old} {next} {:?}", proposal.made_from);
                assert!(remap.insert(old, next).is_none());
                assert!(f.ids.insert(next, id).is_none());
                derived.push(group(&g.step.owner, next, vec![proposal]));
                next += 1;
            }
        }
        f.groups.extend(derived);
    }
    for (index, g) in f.groups.iter().enumerate().skip(original) {
        let write = if index < direct_end {
            phase == "redraw"
        } else {
            phase == "derived"
        };
        if write {
            ledger::append(seat, g).await?;
        }
        let rows = seat
            .read(NAME, &g.step.owner, g.first - 1, g.records.len())
            .await
            .map_err(error)?;
        ledger::check(g, &rows);
    }
    println!(
        "REDRAW_CHECK phase={phase} direct={direct} derived={} groups={}",
        remap.len() - direct,
        f.groups.len() - original
    );
    Ok(())
}
