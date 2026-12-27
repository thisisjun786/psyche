// SPDX-License-Identifier: MIT
use super::{Batch, Mark, PgView, Row, Said, Unsure, number, unsure};
use psyche_outlets::past::Of;
use serde_json::{Value, json};

pub(super) const LOCK: &str = "INSERT INTO psyche_recall.marks(owner) VALUES($1)
    ON CONFLICT(owner) DO UPDATE SET owner=excluded.owner RETURNING record,withdrawal";

pub(super) fn line(l: &Said) -> Value {
    let mut body = json!({"source":l.source,"session":l.session,"place":l.place,
           "speaker":l.speaker,"at":l.at,"text":l.text});
    if l.person {
        body["person"] = json!(true);
    }
    if let Some(offset) = l.utc_offset_min {
        body["utc_offset_min"] = json!(offset);
    }
    if let Some(of) = &l.of {
        let (kind, source) = match of {
            Of::Copy(s) => ("copy", s),
            Of::Relay(s) => ("relay", s),
        };
        body["of"] = json!({"kind":kind,"source":super::Ref::from(source)});
    }
    body
}

pub(super) fn record(seq: u64) -> Value {
    json!({"id":format!("record:{seq}"),"revision":1})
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

    fn encode(&self, b: &Batch) -> Result<(Value, Vec<f32>), Unsure> {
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
            rows.push(json!({"r":l.source,"pos":position(v)?,"b":line(l)}));
        }
        for (n, c, v) in &b.claims {
            if *n > b.upto.record {
                return Err(unsure("claim beyond batch mark"));
            }
            rows.push(json!({"r":record(*n),"pos":position(v)?,"n":n,"b":c}));
        }
        Ok((Value::Array(rows), vectors))
    }

    pub(super) async fn store(&self, owner: String, b: &Batch) -> Result<(), Unsure> {
        let mut client = self.pool.get().await.map_err(unsure)?;
        let tx = client.transaction().await.map_err(unsure)?;
        let row = tx.query_one(LOCK, &[&owner]).await.map_err(unsure)?;
        let old = mark(&row)?;
        if old == b.upto || old.record > b.upto.record || old.withdrawal > b.upto.withdrawal {
            return tx.rollback().await.map_err(unsure);
        }
        let (docs, vectors) = self.encode(b)?;
        tx.execute(
            &*include_str!("insert.sql").replace("@vector@", &self.vector_schema),
            &[&owner, &docs, &vectors, &self.dims],
        )
        .await
        .map_err(unsure)?;
        if !b.verdicts.is_empty() {
            let mut decisions = Vec::with_capacity(b.verdicts.len());
            for (seq, v) in &b.verdicts {
                if *seq > b.upto.record {
                    return Err(unsure("verdict beyond batch mark"));
                }
                decisions.push(json!({"ref":record(*seq),"value":v}));
            }
            tx.execute("INSERT INTO psyche_recall.verdicts
                SELECT $1,ref,value->'earlier',value->'later',value->'standing',(value->>'boundary')::bigint,
                       (value->>'learned_at')::bigint
                FROM jsonb_to_recordset($2) AS rows(ref jsonb,value jsonb) ON CONFLICT DO NOTHING",
                &[&owner,&Value::Array(decisions)]).await.map_err(unsure)?;
        }
        let state=tx.query_one(
            "SELECT EXISTS(SELECT FROM psyche_recall.falls WHERE owner=$1),
                    EXISTS(SELECT FROM psyche_recall.docs WHERE owner=$1 AND body->>'fiction'='true'),
                    EXISTS(SELECT FROM psyche_recall.docs WHERE owner=$1 AND replaces IS NOT NULL)
                    OR EXISTS(SELECT FROM psyche_recall.verdicts WHERE owner=$1)",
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
        let mut predecessors = Vec::new();
        if falls {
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
            let mut inserted = touched.clone();
            inserted.extend(b.said.iter().map(|(line, _)| json!(line.source)));
            let rows = tx
                .query(
                    include_str!("propagate.sql"),
                    &[&owner, &inserted, &withdrawn],
                )
                .await
                .map_err(unsure)?;
            touched.extend(withdrawn);
            touched.extend(rows.iter().map(|r| r.get::<_, Value>(0)));
            predecessors.extend(rows.iter().filter_map(|r| r.get::<_, Option<Value>>(1)));
        }
        if has_edges {
            touched.extend(b.verdicts.iter().map(|(n, _)| record(*n)));
            refresh(&tx, &owner, &touched, &predecessors).await?;
            if falls {
                tx.execute(
                    "SELECT psyche_recall.erase_verdicts($1,$2)",
                    &[&owner, &touched],
                )
                .await
                .map_err(unsure)?;
            }
        }
        tx.execute(
            "UPDATE psyche_recall.marks SET record=$2,withdrawal=$3 WHERE owner=$1",
            &[&owner, &number(b.upto.record)?, &number(b.upto.withdrawal)?],
        )
        .await
        .map_err(unsure)?;
        tx.commit().await.map_err(unsure)
    }
}
