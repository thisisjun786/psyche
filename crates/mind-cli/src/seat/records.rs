// SPDX-License-Identifier: MIT
use crate::{ledger, report};
use anyhow::{Result, ensure};
use psyche_cognition::mind::{
    claim::{Claim, Ref, Verdict},
    engine::{NAME, kind},
};
use psyche_outlets::{
    At, Json, Owner,
    commit::{Proposal, Record, Step, StepKey},
    outlets::SourceRef,
};
use rusqlite::{Connection, Transaction, params};

pub(super) fn store(tx: &Transaction<'_>, step: &Step, proposals: &[Proposal]) -> Result<Vec<u64>> {
    let mut ids = Vec::new();
    let mut end = 0;
    if proposals.is_empty() {
        end = ledger::write(tx, &[], &[])?;
    }
    for p in proposals {
        end = match p.kind.as_str() {
            kind::CLAIM => {
                let c: Claim = serde_json::from_str(&p.body.0)?;
                ensure!(c.rests_on() == p.made_from, "claim basis mismatch");
                ledger::write(tx, &[c], &[])?
            }
            kind::VERDICT => {
                let v: Verdict = serde_json::from_str(&p.body.0)?;
                ensure!(v.rests_on() == p.made_from, "verdict basis mismatch");
                ledger::write(tx, &[], &[v])?
            }
            kind::DOUBT | kind::LEFT_OUT | kind::TURN_INPUT | kind::LINK => {
                ledger::write(tx, &[], &[])?
            }
            _ => anyhow::bail!("unknown engine record"),
        };
        ids.push(u64::try_from(end)?);
    }
    for (seq, p) in ids.iter().zip(proposals) {
        let extra = (!matches!(p.kind.as_str(), kind::CLAIM | kind::VERDICT)).then_some(&p.body.0);
        let parents =
            serde_json::to_string(&p.made_from.iter().map(Ref::from).collect::<Vec<_>>())?;
        tx.execute(
            "INSERT INTO worker_records VALUES(?1,?2,?3,?4,?5,?6)",
            params![
                i64::try_from(*seq)?,
                end,
                p.kind,
                i64::try_from(p.at.0)?,
                parents,
                extra
            ],
        )?;
    }
    tx.execute(
        "INSERT INTO worker_done VALUES(?1,?2,?3)",
        params![step.key.0, end, i64::try_from(ids.len())?],
    )?;
    report::coverage(tx, step, proposals, end)?;
    Ok(ids)
}

pub(super) fn read(
    db: &Connection,
    owner: &Owner,
    after: u64,
    limit: usize,
) -> Result<Vec<Record>> {
    let mut q = db.prepare_cached(
        "SELECT w.seq,d.k,w.kind,w.at,w.parents,coalesce(e.body,v.body,w.extra)
         FROM worker_records w JOIN worker_done d USING(end)
         JOIN entries e USING(seq) LEFT JOIN verdicts v USING(seq)
         WHERE w.seq>?1 AND coalesce(e.body,v.body,w.extra) IS NOT NULL
         ORDER BY w.seq LIMIT ?2",
    )?;
    let mut rows = q.query(params![i64::try_from(after)?, i64::try_from(limit)?])?;
    let mut result = vec![];
    while let Some(row) = rows.next()? {
        let kind: String = row.get(2)?;
        let body = Json(row.get(5)?);
        let made_from = if kind == kind::CLAIM {
            serde_json::from_str::<Claim>(&body.0)?.rests_on()
        } else {
            serde_json::from_str::<Vec<Ref>>(&row.get::<_, String>(4)?)?
                .iter()
                .map(SourceRef::from)
                .collect()
        };
        result.push(Record {
            seq: ledger::number(row, 0)?,
            engine: NAME.into(),
            owner: owner.clone(),
            key: StepKey(row.get(1)?),
            proposal: Proposal {
                kind,
                at: At(ledger::number(row, 3)?),
                body,
                made_from,
            },
        });
    }
    Ok(result)
}
