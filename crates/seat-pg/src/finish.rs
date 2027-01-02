// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use psys_outlets::{canon, stream::EngineId};
use std::collections::HashMap;

const PRECHECK_SQL: &str = "SELECT
    (SELECT receipt FROM psyche_seat.completions
     WHERE seat=$1 AND engine=$2 AND owner=$3 AND key=$4),
    (SELECT generation FROM psyche_seat.engines
     WHERE seat=$1 AND engine=$2 AND running),
    EXISTS (SELECT FROM psyche_seat.streaks
            WHERE seat=$1 AND engine=$2 AND owner=$3 AND cardinality(keys)=3),
    EXISTS (SELECT FROM psyche_seat.attempts
            WHERE seat=$1 AND engine=$2 AND owner=$3 AND key=$4
              AND generation=$5 AND fence=$6 AND fence<>0
              AND basis=$7 AND revisions=$8 AND seen IS NOT DISTINCT FROM $9),
    CASE WHEN $9 IS NULL THEN 0::bigint ELSE (
        SELECT coalesce(max(cursor), 0) FROM psyche_seat.completions
        WHERE seat=$1 AND engine=$2 AND owner=$3
          AND hashtext(engine)=hashtext($2)
          AND hashtext(owner[1])=hashtext(($3::text[])[1])
          AND hashtext(owner[2])=hashtext(($3::text[])[2])
          AND hashtext(owner[3])=hashtext(($3::text[])[3])
    ) END";

const COMMIT_BATCH_SQL: &str = "WITH bumped AS (
    UPDATE psyche_seat.seats SET last_record=last_record+greatest($5::bigint,1)
    WHERE id=$1 RETURNING last_record AS last_seq
),
input_edges AS (
    SELECT prop_ord, parent, rev, ord
    FROM unnest($9::bigint[], $10::text[], $11::bigint[])
         WITH ORDINALITY AS e(prop_ord, parent, rev, ord)
),
grouped_edges AS (
    SELECT prop_ord,
           array_agg(parent ORDER BY ord) AS parents,
           array_agg(rev ORDER BY ord) AS revisions
    FROM input_edges GROUP BY prop_ord
),
inserted_completions AS (
    INSERT INTO psyche_seat.completions(seat,engine,owner,key,cursor,receipt)
    SELECT $1,$2,$3,$4,b.last_seq,
           ARRAY(SELECT b.last_seq-$5+i FROM generate_series(1,$5) AS i)
    FROM bumped b
),
inserted_records AS (
    INSERT INTO psyche_seat.records
        (seat,seq,engine,owner,key,kind,at_ms,body,parents,revisions)
    SELECT $1,b.last_seq-$5+p.ord,$2,$3,$4,p.kind,p.at_ms,p.body,
           coalesce(g.parents,'{}'::text[]),coalesce(g.revisions,'{}'::bigint[])
    FROM bumped b
    CROSS JOIN unnest($6::text[],$7::bigint[],$8::text[]) WITH ORDINALITY AS p(kind,at_ms,body,ord)
    LEFT JOIN grouped_edges g ON g.prop_ord=p.ord
),
inserted_sources AS (
    INSERT INTO psyche_seat.sources(seat,id,revision)
    SELECT $1,'record:'||(b.last_seq-$5+i),1
    FROM bumped b CROSS JOIN generate_series(1,$5) AS i
),
inserted_edges AS (
    INSERT INTO psyche_seat.edges(seat,parent,child)
    SELECT DISTINCT $1,e.parent,b.last_seq-$5+e.prop_ord
    FROM bumped b CROSS JOIN input_edges e
),
deleted_attempts AS (
    DELETE FROM psyche_seat.attempts WHERE seat=$1 AND engine=$2 AND owner=$3 AND key=$4
)
SELECT last_seq FROM bumped";

impl PostgresSeat {
    async fn publish(
        &self,
        claim: Claim,
        proposals: Vec<Proposal>,
        how: Disposition,
    ) -> Result<Committed> {
        let step = claim.step();
        if invalid(step) {
            return Ok(Committed::Refused(Refusal::Invalid));
        }
        let who = owner(&step.owner);
        let allowed = proposals
            .iter()
            .all(|p| (self.allows)(&step.engine, &step.owner, &p.kind));
        let mut lease = self.connection().await?;
        let (tx, stmts) = self.writer(&mut lease).await?;
        let outcome = self
            .publish_in_tx(&tx, stmts, &claim, &who, &proposals, allowed, how)
            .await?;
        match outcome {
            // Never infer a successful outcome from an allocated cursor.
            Committed::Written(_) => tx.commit().await.map_err(db)?,
            Committed::Already(_) | Committed::Refused(_) => tx.rollback().await.map_err(db)?,
        }
        lease.keep();
        Ok(outcome)
    }

    #[allow(clippy::too_many_arguments)]
    async fn publish_in_tx(
        &self,
        tx: &Transaction<'_>,
        stmts: &mut Statements,
        claim: &Claim,
        who: &[&str; 3],
        proposals: &[Proposal],
        allowed: bool,
        how: Disposition,
    ) -> Result<Committed> {
        let step = claim.step();
        let (basis_ids, basis_revs) = refs(&step.basis);
        let row = stmts
            .query_one(
                tx,
                PRECHECK_SQL,
                &[
                    &self.id,
                    &step.engine,
                    &&who[..],
                    &step.key.0,
                    &bits(claim.generation()),
                    &bits(claim.fence()),
                    &basis_ids,
                    &basis_revs,
                    &step.seen.map(bits),
                ],
            )
            .await?;
        if let Some(receipt) = row.get::<_, Option<Vec<i64>>>(0) {
            return Ok(Committed::Already(
                receipt.into_iter().map(number).collect(),
            ));
        }
        if proposals.iter().any(|p| {
            p.kind.contains('\0')
                || p.body.0.contains('\0')
                || p.made_from.iter().any(|s| s.id.contains('\0'))
        }) {
            return Ok(Committed::Refused(Refusal::Invalid));
        }
        let Some(generation) = row.get::<_, Option<i64>>(1) else {
            return Ok(Committed::Refused(Refusal::Stopped));
        };
        if generation != bits(claim.generation()) {
            return Ok(Committed::Refused(Refusal::Stopped));
        }
        if !row.get::<_, bool>(3) {
            return Ok(Committed::Refused(Refusal::NotHeld));
        }
        let (halted, last_cursor): (bool, i64) = (row.get(2), row.get(4));
        let parents: Vec<_> = proposals.iter().flat_map(|p| &p.made_from).collect();
        let all: Vec<_> = step.basis.iter().chain(parents.iter().copied()).collect();
        if let Some(reason) = self.validate(tx, stmts, &all).await? {
            return Ok(Committed::Refused(reason));
        }
        if step.seen.is_some_and(|seen| number(last_cursor) != seen) {
            return Ok(Committed::Refused(Refusal::Changed));
        }
        if proposals.iter().any(|p| p.kind.trim().is_empty()) {
            return Ok(Committed::Refused(Refusal::Invalid));
        }
        if !allowed {
            return Ok(Committed::Refused(Refusal::NotAllowed));
        }
        if let Err(reason) = self.admit(tx, stmts, step, proposals).await? {
            return Ok(Committed::Refused(reason));
        }
        if halted {
            return Ok(Committed::Refused(Refusal::Stopped));
        }
        self.remember(tx, stmts, &parents).await?;
        let count = i64::try_from(proposals.len()).map_err(|_| Unsure("batch too large".into()))?;
        let (mut kinds, mut at_ms, mut bodies) = (
            Vec::with_capacity(proposals.len()),
            Vec::with_capacity(proposals.len()),
            Vec::with_capacity(proposals.len()),
        );
        let (mut edge_ords, mut edge_parents, mut edge_revs) = (
            Vec::with_capacity(parents.len()),
            Vec::with_capacity(parents.len()),
            Vec::with_capacity(parents.len()),
        );
        for (idx, p) in proposals.iter().enumerate() {
            let ord = i64::try_from(idx + 1).map_err(|_| Unsure("batch too large".into()))?;
            kinds.push(p.kind.as_str());
            at_ms.push(bits(p.at.0));
            bodies.push(p.body.0.as_str());
            for s in &p.made_from {
                edge_ords.push(ord);
                edge_parents.push(s.id.as_str());
                edge_revs.push(bits(s.revision));
            }
        }
        let last: i64 = stmts
            .query_one(
                tx,
                COMMIT_BATCH_SQL,
                &[
                    &self.id,
                    &step.engine,
                    &&who[..],
                    &step.key.0,
                    &count,
                    &kinds,
                    &at_ms,
                    &bodies,
                    &edge_ords,
                    &edge_parents,
                    &edge_revs,
                ],
            )
            .await?
            .get(0);
        self.disposition(tx, stmts, step, how).await?;
        Ok(Committed::Written(
            (last - count..last).map(|n| number(n + 1)).collect(),
        ))
    }

    async fn admit(
        &self,
        tx: &Transaction<'_>,
        stmts: &mut Statements,
        step: &Step,
        proposals: &[Proposal],
    ) -> Result<std::result::Result<(), Refusal>> {
        let mut engines = HashMap::new();
        if EngineId::writer(&step.engine).is_some() {
            let numbers: Vec<i64> = proposals
                .iter()
                .flat_map(|p| canon::record_numbers(&p.made_from))
                .map(bits)
                .collect();
            if !numbers.is_empty() {
                let rows = stmts
                    .query(
                        tx,
                        "SELECT seq,engine FROM psyche_seat.records WHERE seat=$1 AND seq=ANY($2)",
                        &[&self.id, &numbers],
                    )
                    .await?;
                engines.extend(rows.iter().map(|r| (number(r.get(0)), r.get(1))));
            }
        }
        let mut opened = None;
        if proposals.iter().any(|p| p.kind.starts_with(canon::SPACE)) {
            let who = owner(&step.owner);
            let row = stmts
                .query_opt(
                    tx,
                    "SELECT body FROM psyche_seat.records
                     WHERE seat=$1 AND engine=$2 AND owner=$3 AND kind=$4
                       AND hashtext(engine)=hashtext($2)
                       AND hashtext(owner[1])=hashtext(($3::text[])[1])
                       AND hashtext(owner[2])=hashtext(($3::text[])[2])
                       AND hashtext(owner[3])=hashtext(($3::text[])[3])
                     ORDER BY body='', seq DESC LIMIT 1",
                    &[&self.id, &step.engine, &&who[..], &canon::OPENED],
                )
                .await?;
            opened = row.map(|row| row.get::<_, String>(0));
        }
        let engine_of = |seq| engines.get(&seq).cloned();
        Ok(canon::admit(step, proposals, engine_of, opened.as_deref()))
    }

    async fn disposition(
        &self,
        tx: &Transaction<'_>,
        stmts: &mut Statements,
        s: &Step,
        how: Disposition,
    ) -> Result<()> {
        let who = owner(&s.owner);
        match how {
            Disposition::Ready => {}
            Disposition::Answer => self.clear(tx, stmts, &s.engine, &s.owner).await?,
            Disposition::GiveUp => {
                let row = stmts
                    .query_one(
                        tx,
                        "MERGE INTO psyche_seat.streaks t
                         USING (VALUES ($1::bigint,$2::text,$3::text[],ARRAY[$4::text])) v(s,e,o,k)
                         ON t.seat=v.s AND t.engine=v.e AND t.owner=v.o
                         WHEN MATCHED THEN UPDATE SET keys=t.keys||v.k
                         WHEN NOT MATCHED THEN INSERT VALUES (v.s,v.e,v.o,v.k)
                         RETURNING cardinality(t.keys)",
                        &[&self.id, &s.engine, &&who[..], &s.key.0],
                    )
                    .await?;
                if row.get::<_, i32>(0) == 3 {
                    stmts
                        .execute(
                            tx,
                            "DELETE FROM psyche_seat.attempts WHERE seat=$1 AND engine=$2 AND owner=$3",
                            &[&self.id, &s.engine, &&who[..]],
                        )
                        .await?;
                }
            }
        }
        Ok(())
    }

    async fn clear(
        &self,
        tx: &Transaction<'_>,
        stmts: &mut Statements,
        engine: &str,
        who: &Owner,
    ) -> Result<()> {
        stmts
            .execute(
                tx,
                "DELETE FROM psyche_seat.streaks WHERE seat=$1 AND engine=$2 AND owner=$3",
                &[&self.id, &engine, &&owner(who)[..]],
            )
            .await?;
        Ok(())
    }
}

impl DriverSeat for PostgresSeat {
    fn finish_step(
        &self,
        claim: Claim,
        proposals: Vec<Proposal>,
        how: Disposition,
    ) -> BoxFuture<'_, Result<Committed>> {
        Box::pin(self.publish(claim, proposals, how))
    }
    fn retry_allowed<'a>(&'a self, claim: &'a Claim) -> BoxFuture<'a, Result<bool>> {
        Box::pin(async move {
            let mut lease = self.connection().await?;
            let (tx, stmts) = self.writer(&mut lease).await?;
            let allowed = self.generation(&tx, stmts, claim.step()).await?
                == Some((bits(claim.generation()), false))
                && self.holds(&tx, stmts, claim).await?;
            tx.rollback().await.map_err(db)?;
            lease.keep();
            Ok(allowed)
        })
    }
    fn halted<'a>(
        &'a self,
        engine: &'a str,
        who: &'a Owner,
    ) -> BoxFuture<'a, Result<Option<[StepKey; 3]>>> {
        Box::pin(async move {
            let row = self
                .query_opt(
                    "SELECT keys[1],keys[2],keys[3] FROM psyche_seat.streaks
                     WHERE seat=$1 AND engine=$2 AND owner=$3 AND cardinality(keys)=3",
                    &[&self.id, &engine, &&owner(who)[..]],
                )
                .await?;
            Ok(row.map(|r| [0, 1, 2].map(|i| StepKey(r.get(i)))))
        })
    }
    fn give_ups<'a>(&'a self, engine: &'a str, who: &'a Owner) -> BoxFuture<'a, Result<u32>> {
        Box::pin(async move {
            let row = self
                .query_opt(
                    "SELECT cardinality(keys) FROM psyche_seat.streaks
                     WHERE seat=$1 AND engine=$2 AND owner=$3",
                    &[&self.id, &engine, &&owner(who)[..]],
                )
                .await?;
            let count: i32 = row.map_or(0, |r| r.get(0));
            Ok(count.try_into().unwrap_or_default())
        })
    }
    fn resume<'a>(&'a self, engine: &'a str, who: &'a Owner) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let mut lease = self.connection().await?;
            let (tx, stmts) = self.writer(&mut lease).await?;
            self.clear(&tx, stmts, engine, who).await?;
            tx.commit().await.map_err(db)?;
            lease.keep();
            Ok(())
        })
    }
}
