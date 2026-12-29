// SPDX-License-Identifier: AGPL-3.0-only
use crate::Ledger;
use anyhow::{Context, Result, ensure};
use psyche_cognition::mind::{claim::Ref, engine::kind};
use psyche_outlets::commit::{Proposal, Step};
use rusqlite::{Connection, Transaction, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeSet;

#[derive(Deserialize)]
struct Form {
    ids: Vec<Ref>,
    partial: Option<usize>,
    undrawn: Vec<Ref>,
    dropped: Vec<DropItem<Ref>>,
}

#[derive(Deserialize, Serialize)]
struct DropItem<T> {
    item: usize,
    line: Option<T>,
    reason: String,
}

#[derive(Deserialize, Serialize)]
struct Report {
    sources: Vec<String>,
    undrawn: Vec<i64>,
    dropped: Vec<DropItem<i64>>,
    unreviewed: Vec<Value>,
}

fn line(db: &Connection, source: &Ref) -> Result<i64> {
    // Ledger::lines orders live sources by rowid, with gaps after withdrawals.
    Ok(db.query_row(
        "SELECT (SELECT count(*) FROM sources WHERE rowid<=s.rowid) FROM sources s WHERE id=?1",
        [&source.id],
        |r| r.get(0),
    )?)
}

fn form_step(db: &Connection, ids: &str) -> Result<i64> {
    // Legacy check receipts refer to doubts from exactly one form.
    let seq = ids
        .split(',')
        .next()
        .context("missing doubt")?
        .parse::<i64>()?;
    let sql = "SELECT end FROM worker_records WHERE seq=?1";
    Ok(db.query_row(sql, [seq], |r| r.get(0))?)
}

fn load<T: serde::de::DeserializeOwned>(db: &Connection, step: i64) -> Result<T> {
    let body: String = db.query_row("SELECT report FROM coverage WHERE step=?1", [step], |r| {
        r.get(0)
    })?;
    Ok(serde_json::from_str(&body)?)
}

pub fn coverage(tx: &Transaction<'_>, step: &Step, proposals: &[Proposal], end: i64) -> Result<()> {
    if step.key.0.starts_with("form/") {
        let body = &proposals
            .iter()
            .find(|p| p.kind == kind::LEFT_OUT)
            .context("missing form coverage")?
            .body
            .0;
        let form: Form =
            serde_json::from_str(body).map_err(|_| anyhow::anyhow!("invalid form coverage"))?;
        ensure!(!form.ids.is_empty(), "empty form");
        let mut report = Report {
            sources: form.ids.into_iter().map(|s| s.id).collect(),
            undrawn: form
                .undrawn
                .iter()
                .map(|s| line(tx, s))
                .collect::<Result<_>>()?,
            dropped: vec![],
            unreviewed: vec![],
        };
        for d in form.dropped {
            report.dropped.push(DropItem {
                item: d.item,
                line: d.line.as_ref().map(|s| line(tx, s)).transpose()?,
                reason: d.reason,
            });
        }
        tx.execute(
            "INSERT INTO coverage(step,report) VALUES(?1,?2)",
            params![end, serde_json::to_string(&report)?],
        )?;
        if form.partial.is_some() {
            return Ok(());
        }
        for id in report.sources {
            ensure!(
                tx.execute(
                    "UPDATE sources SET done=?2 WHERE id=?1 AND done IS NULL",
                    params![id, end],
                )? == 1,
                "source already committed or withdrawn"
            );
        }
    }
    Ok(())
}

pub fn reports(ledger: &Ledger, after: u64) -> Result<Vec<Value>> {
    let db = &ledger.db;
    let after = i64::try_from(after)?;
    let mut forms = db.prepare("SELECT step FROM coverage WHERE step>?1")?;
    let mut steps = forms
        .query_map([after], |r| r.get::<_, i64>(0))?
        .collect::<rusqlite::Result<BTreeSet<_>>>()?;
    let mut done = db.prepare("SELECT k FROM worker_done WHERE end>?1 AND k GLOB 'check/2/*'")?;
    for key in done.query_map([after], |r| r.get::<_, String>(0))? {
        if let Some(ids) = key?.strip_prefix("check/2/") {
            steps.insert(form_step(db, ids)?);
        }
    }
    steps.into_iter().map(|step| load(db, step)).collect()
}

pub fn thought(report: &mut Value, step: &Step, asked: bool, proposals: &[Proposal]) {
    let Some((name, _)) = step
        .key
        .0
        .strip_prefix("think/1/")
        .or_else(|| step.key.0.strip_prefix("turn/2/"))
        .and_then(|s| s.split_once('/'))
    else {
        return;
    };
    if !matches!(
        name,
        "duplicate" | "period" | "concept" | "reading" | "page"
    ) {
        return;
    }
    let phase = &mut report[name];
    if phase.is_null() {
        *phase = json!({"asked":0,"claims":0,"verdicts":0,"left_out":0,"pending":[]});
    }
    let mut add = |field: &str, n: u64| {
        phase[field] = json!(phase[field].as_u64().unwrap_or_default() + n);
    };
    add("asked", u64::from(asked));
    for p in proposals {
        match p.kind.as_str() {
            kind::CLAIM => add("claims", 1),
            kind::VERDICT => add("verdicts", 1),
            kind::LEFT_OUT => {
                if let Ok(body) = serde_json::from_str::<Value>(&p.body.0)
                    && let Some(items) = body["items"].as_array()
                    && let Ok(count) = u64::try_from(items.len())
                {
                    add("left_out", count);
                }
            }
            _ => {}
        }
    }
}
