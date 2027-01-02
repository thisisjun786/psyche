// SPDX-License-Identifier: AGPL-3.0-only
use super::{
    Batch, Item, JournalDelta, Mark, Owner, PgView, Ref, Row, Said, Unsure, number, peers, unsure,
};
use deadpool_postgres::Transaction;
use psys_outlets::past::Of;
use serde_json::{Value, json};
use std::borrow::Cow;

pub(super) const LOCK: &str = "INSERT INTO psyche_atropos.marks(owner) VALUES($1)
    ON CONFLICT(owner) DO UPDATE SET owner=excluded.owner RETURNING record,withdrawal,has_peers";

/// PostgreSQL keeps no NUL, neither as text nor in JSON, and one alone would stop an
/// owner's view for good. A space is as long, so every quote stays where it was.
pub(super) fn storable(text: &str) -> Cow<'_, str> {
    if text.contains('\0') {
        Cow::Owned(text.replace('\0', " "))
    } else {
        Cow::Borrowed(text)
    }
}

fn clean(value: &mut Value) {
    match value {
        Value::String(text) if text.contains('\0') => *text = storable(text).into_owned(),
        Value::Array(items) => items.iter_mut().for_each(clean),
        Value::Object(fields) => fields.values_mut().for_each(clean),
        _ => {}
    }
}

pub(super) fn line(l: &Said) -> Value {
    let mut body = json!({"source":l.source,"session":l.session,"place":l.place,
           "speaker":l.speaker,"at":l.at,"text":l.text});
    if l.person {
        body["person"] = json!(true);
    }
    if l.other {
        body["other"] = json!(true);
    }
    if let Some(offset) = l.utc_offset_min {
        body["utc_offset_min"] = json!(offset);
    }
    if let Some(of) = &l.of {
        let (kind, source) = match of {
            Of::Copy(s) => ("copy", s),
            Of::Relay(s) => ("relay", s),
        };
        body["of"] = json!({"kind":kind,"source":Ref::from(source)});
    }
    clean(&mut body);
    body
}

pub(super) fn record(seq: u64) -> Value {
    json!({"id":format!("record:{seq}"),"revision":1})
}

pub(super) fn reference(item: &Item) -> Value {
    match item {
        Item::Claim(n) => record(*n),
        Item::Said(r) => json!(r),
    }
}

pub(super) fn mark(row: &Row) -> Result<Mark, Unsure> {
    Ok(Mark {
        record: row.get::<_, i64>(0).try_into().map_err(unsure)?,
        withdrawal: row.get::<_, i64>(1).try_into().map_err(unsure)?,
    })
}

pub(super) async fn refresh(
    tx: &deadpool_postgres::Transaction<'_>,
    owner: &str,
    touched: &[Value],
    predecessors: &[Value],
) -> Result<(), Unsure> {
    tx.execute(include_str!("orient.sql"), &[&owner, &touched])
        .await
        .map_err(unsure)?;
    tx.execute(
        include_str!("verdicts.sql"),
        &[&owner, &touched, &predecessors],
    )
    .await
    .map_err(unsure)?;
    Ok(())
}

impl PgView {
    pub(super) fn check(&self, v: &[f32]) -> Result<(), Unsure> {
        if v.len() != usize::try_from(self.dims).map_err(unsure)?
            || !v.iter().all(|x| x.is_finite())
        {
            return Err(unsure(
                "expected a finite vector of the configured dimension",
            ));
        }
        Ok(())
    }

    fn encode(
        &self,
        b: &Batch,
        journal: Option<&JournalDelta>,
    ) -> Result<(Value, Vec<f32>), Unsure> {
        let mut vectors = Vec::new();
        let mut position = |v: &[f32]| -> Result<usize, Unsure> {
            if v.is_empty() {
                return Ok(0);
            }
            self.check(v)?;
            if v.iter().all(|x| *x == 0.) {
                return Ok(0);
            }
            let pos = vectors.len() + 1;
            vectors.extend_from_slice(v);
            Ok(pos)
        };
        let mut rows = Vec::with_capacity(b.said.len() + b.claims.len());
        for (l, v) in &b.said {
            let mut body = line(l);
            if let Some(delta) = journal {
                body["stretch"] = json!(delta.origins[&l.source]);
            }
            rows.push(json!({"r":l.source,"pos":position(v)?,"b":body}));
        }
        for (n, c, v) in &b.claims {
            if *n > b.upto.record {
                return Err(unsure("claim beyond batch mark"));
            }
            let mut body = json!(c);
            clean(&mut body);
            rows.push(json!({"r":record(*n),"pos":position(v)?,"n":n,"b":body}));
        }
        Ok((Value::Array(rows), vectors))
    }

    pub(super) async fn store(
        &self,
        identity: &Owner,
        b: &Batch,
        journal: Option<&JournalDelta>,
    ) -> Result<bool, Unsure> {
        let owner = self.key(identity);
        let mut client = self.pool.get().await.map_err(unsure)?;
        let tx = client.transaction().await.map_err(unsure)?;
        let row = tx.query_one(LOCK, &[&owner]).await.map_err(unsure)?;
        let old = mark(&row)?;
        match b.can_apply(old, journal) {
            Ok(true) => {}
            outcome => {
                tx.rollback().await.map_err(unsure)?;
                return outcome;
            }
        }
        if let Some(delta) = journal {
            reconcile_stretches(&tx, &owner, delta).await?;
        }
        let (docs, vectors) = self.encode(b, journal)?;
        if !vectors.is_empty() {
            self.settle_width(&tx, &owner).await?;
        }
        tx.execute(
            &*self.qualified(include_str!("insert.sql")),
            &[&owner, &docs, &vectors, &self.dims],
        )
        .await
        .map_err(unsure)?;
        retire_older(&tx, &owner, b.said.iter().map(|(line, _)| line)).await?;
        if !b.verdicts.is_empty() {
            let mut decisions = Vec::with_capacity(b.verdicts.len());
            for (seq, v) in &b.verdicts {
                if *seq > b.upto.record {
                    return Err(unsure("verdict beyond batch mark"));
                }
                decisions.push(json!({"ref":record(*seq),"value":v}));
            }
            tx.execute("INSERT INTO psyche_atropos.verdicts
                SELECT $1,ref,value->'earlier',value->'later',value->'standing',(value->>'boundary')::bigint,
                       (value->>'learned_at')::bigint
                FROM jsonb_to_recordset($2) AS rows(ref jsonb,value jsonb) ON CONFLICT DO NOTHING",
                &[&owner,&Value::Array(decisions)]).await.map_err(unsure)?;
        }
        let state=tx.query_one(
            "SELECT EXISTS(SELECT FROM psyche_atropos.falls WHERE owner=$1),
                    EXISTS(SELECT FROM psyche_atropos.docs WHERE owner=$1 AND body->>'fiction'='true'),
                    EXISTS(SELECT FROM psyche_atropos.docs WHERE owner=$1 AND replaces IS NOT NULL)
                    OR EXISTS(SELECT FROM psyche_atropos.verdicts WHERE owner=$1)",
            &[&owner]).await.map_err(unsure)?;
        let falls = !b.fallen.is_empty() || state.get::<_, bool>(0);
        let fiction: bool = state.get(1);
        let has_edges: bool = state.get(2);
        let mut touched: Vec<_> = b.claims.iter().map(|(n, _, _)| record(*n)).collect();
        if fiction && !touched.is_empty() {
            let rows = tx
                .query(include_str!("fiction.sql"), &[&owner, &touched])
                .await
                .map_err(unsure)?;
            touched.extend(rows.iter().map(|r| r.get::<_, Value>(0)));
        }
        touched.extend(b.verdicts.iter().map(|(n, _)| record(*n)));
        let withdrawn = if falls {
            let requested: Vec<_> = b.fallen.iter().map(|r| json!(r)).collect();
            let originals: Vec<_> = b
                .said
                .iter()
                .map(|(l, _)| json!(l.source))
                .chain(
                    b.claims
                        .iter()
                        .flat_map(|(_, c, _)| c.evidence.iter().map(|q| json!(q.line))),
                )
                .collect();
            let withdrawn: Vec<Value> = tx
                .query(
                    include_str!("withdraw.sql"),
                    &[&owner, &requested, &originals],
                )
                .await
                .map_err(unsure)?
                .iter()
                .map(|r| r.get(0))
                .collect();
            touched.extend(b.said.iter().map(|(line, _)| json!(line.source)));
            Some(withdrawn)
        } else {
            None
        };
        reconcile(&tx, &owner, touched, withdrawn, has_edges).await?;
        let incoming = journal.map_or(&[][..], |delta| delta.peers.as_slice());
        peers::reconcile(
            &tx,
            &owner,
            identity,
            falls && row.get(2),
            incoming,
            b.upto.record,
        )
        .await?;
        tx.execute(
            "UPDATE psyche_atropos.marks SET record=$2,withdrawal=$3,has_peers=has_peers OR $4 WHERE owner=$1",
            &[&owner, &number(b.upto.record)?, &number(b.upto.withdrawal)?, &!incoming.is_empty()],
        )
        .await
        .map_err(unsure)?;
        tx.commit().await.map_err(unsure)?;
        Ok(true)
    }

    pub(super) async fn retire_sources(
        &self,
        identity: &Owner,
        expected: Mark,
        sources: &[Ref],
    ) -> Result<bool, Unsure> {
        let owner = self.key(identity);
        let mut client = self.pool.get().await.map_err(unsure)?;
        let tx = client.transaction().await.map_err(unsure)?;
        let row = tx.query_one(LOCK, &[&owner]).await.map_err(unsure)?;
        if mark(&row)? != expected {
            tx.rollback().await.map_err(unsure)?;
            return Ok(false);
        }
        let mut originals = Vec::new();
        let mut records = Vec::new();
        for source in sources {
            let r = json!(source);
            if let Some(n) = source
                .id
                .strip_prefix("record:")
                .and_then(|s| s.parse().ok())
                && record(n) == r
            {
                records.push(r);
            } else {
                originals.push(r);
            }
        }
        retire(&tx, &owner, originals, records).await?;
        if row.get(2) {
            peers::purge(&tx, &owner, identity.agent()).await?;
        }
        tx.commit().await.map_err(unsure)?;
        Ok(true)
    }
}

async fn reconcile_stretches(
    tx: &Transaction<'_>,
    owner: &str,
    delta: &JournalDelta,
) -> Result<(), Unsure> {
    let behind: bool = tx
        .query_one(
            include_str!("journal.sql"),
            &[&owner, &json!(delta.revisions)],
        )
        .await
        .map_err(unsure)?
        .get(0);
    if behind {
        return Err(unsure("journal behind view"));
    }
    let ids: Vec<_> = delta.revisions.keys().collect();
    let lines: Vec<_> = delta.origins.keys().map(|line| json!(line)).collect();
    let rows = tx
        .query(
            "SELECT ref,body->'stretch' FROM psyche_atropos.docs
         WHERE owner=$1 AND seq IS NULL AND NOT fallen AND
             (body#>>'{stretch,id}'=ANY($2) OR (NOT body ? 'stretch' AND ref=ANY($3)))",
            &[&owner, &ids, &lines],
        )
        .await
        .map_err(unsure)?;
    let mut retired = Vec::new();
    let mut kept = Vec::new();
    for row in rows {
        let line: Ref = serde_json::from_value(row.get(0)).map_err(unsure)?;
        let stretch: Option<Ref> = row
            .get::<_, Option<Value>>(1)
            .map(serde_json::from_value)
            .transpose()
            .map_err(unsure)?;
        if let Some(previous) = &stretch
            && delta.superseded(&line, previous)?
        {
            retired.push(json!(line));
        } else if let Some(current) = delta.origins.get(&line)
            && Some(current) != stretch.as_ref()
        {
            kept.push(json!({"line":line,"stretch":current}));
        }
    }
    if !retired.is_empty() {
        retire(tx, owner, retired, vec![]).await?;
    }
    if !kept.is_empty() {
        tx.execute(
            "UPDATE psyche_atropos.docs d SET body=jsonb_set(d.body,'{stretch}',s.stretch)
             FROM jsonb_to_recordset($2) AS s(line jsonb,stretch jsonb)
             WHERE d.owner=$1 AND d.ref=s.line AND NOT d.fallen",
            &[&owner, &Value::Array(kept)],
        )
        .await
        .map_err(unsure)?;
    }
    Ok(())
}

// A stale follower may have read the journal before another writer delivered
// a higher revision. Compare under the owner lock, including equal-mark fills.
pub(super) async fn retire_older<'a>(
    tx: &Transaction<'_>,
    owner: &str,
    lines: impl Iterator<Item = &'a Said>,
) -> Result<bool, Unsure> {
    let ids: Vec<_> = lines.map(|line| &line.source.id).collect();
    if ids.is_empty() {
        return Ok(false);
    }
    let rows = tx.query(
        "SELECT ref FROM (
             SELECT ref, row_number() OVER (PARTITION BY ref->>'id' ORDER BY ref->'revision' DESC) AS rank
             FROM psyche_atropos.docs
             WHERE owner=$1 AND seq IS NULL AND NOT fallen AND ref->>'id'=ANY($2)
         ) revisions WHERE rank > 1", &[&owner, &ids]
    ).await.map_err(unsure)?;
    if !rows.is_empty() {
        retire(tx, owner, rows.iter().map(|r| r.get(0)).collect(), vec![]).await?;
    }
    Ok(!rows.is_empty())
}

async fn retire(
    tx: &Transaction<'_>,
    owner: &str,
    originals: Vec<Value>,
    mut records: Vec<Value>,
) -> Result<(), Unsure> {
    if !originals.is_empty() {
        let cited = tx
            .query(include_str!("retire.sql"), &[&owner, &originals])
            .await
            .map_err(unsure)?;
        records.extend(cited.iter().map(|r| r.get::<_, Value>(0)));
    }
    if !records.is_empty() {
        reconcile(tx, owner, Vec::new(), Some(records), true).await?;
    }
    Ok(())
}

// Refresh surviving endpoints before erasing comparisons. Even an empty
// withdrawal delta must check new rows against earlier losses.
async fn reconcile(
    tx: &Transaction<'_>,
    owner: &str,
    mut touched: Vec<Value>,
    withdrawn: Option<Vec<Value>>,
    has_edges: bool,
) -> Result<(), Unsure> {
    let mut predecessors = Vec::new();
    let falls = withdrawn.is_some();
    if let Some(withdrawn) = withdrawn {
        let rows = tx
            .query(
                include_str!("propagate.sql"),
                &[&owner, &touched, &withdrawn],
            )
            .await
            .map_err(unsure)?;
        touched.extend(withdrawn);
        touched.extend(rows.iter().map(|r| r.get::<_, Value>(0)));
        predecessors.extend(rows.iter().filter_map(|r| r.get::<_, Option<Value>>(1)));
    }
    if has_edges {
        refresh(tx, owner, &touched, &predecessors).await?;
        if falls {
            tx.execute(
                "SELECT psyche_atropos.erase_verdicts($1,$2)",
                &[&owner, &touched],
            )
            .await
            .map_err(unsure)?;
        }
    }
    Ok(())
}
