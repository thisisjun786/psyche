// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use psys_outlets::{canon, stream::EngineId};
use std::collections::HashMap;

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
        let mut client = self.connection().await?;
        let tx = self.writer(&mut client).await?;
        if let Some(receipt) = self.receipt(&tx, step).await? {
            return Ok(Committed::Already(receipt));
        }
        if proposals.iter().any(|p| {
            p.kind.contains('\0')
                || p.body.0.contains('\0')
                || p.made_from.iter().any(|s| s.id.contains('\0'))
        }) {
            return Ok(Committed::Refused(Refusal::Invalid));
        }
        let Some((generation, halted)) = self.generation(&tx, step).await? else {
            return Ok(Committed::Refused(Refusal::Stopped));
        };
        if generation != bits(claim.generation()) {
            return Ok(Committed::Refused(Refusal::Stopped));
        }
        if !self.holds(&tx, &claim).await? {
            return Ok(Committed::Refused(Refusal::NotHeld));
        }
        let parents: Vec<_> = proposals.iter().flat_map(|p| &p.made_from).collect();
        let all: Vec<_> = step.basis.iter().chain(parents.iter().copied()).collect();
        if let Some(reason) = self.validate(&tx, &all).await? {
            return Ok(Committed::Refused(reason));
        }
        if let Some(seen) = step.seen {
            let last = tx
                .query_one(
                    "SELECT coalesce(max(cursor),0) FROM psyche_seat.completions
                 WHERE seat=$1 AND engine=$2 AND owner=$3
                   AND hashtext(engine)=hashtext($2)
                   AND hashtext(owner[1])=hashtext(($3::text[])[1])
                   AND hashtext(owner[2])=hashtext(($3::text[])[2])
                   AND hashtext(owner[3])=hashtext(($3::text[])[3])",
                    &[&self.id, &step.engine, &&who[..]],
                )
                .await
                .map_err(db)?;
            if number(last.get(0)) != seen {
                return Ok(Committed::Refused(Refusal::Changed));
            }
        }
        if proposals.iter().any(|p| p.kind.trim().is_empty()) {
            return Ok(Committed::Refused(Refusal::Invalid));
        }
        if !allowed {
            return Ok(Committed::Refused(Refusal::NotAllowed));
        }
        if let Err(reason) = self.admit(&tx, step, &proposals).await? {
            return Ok(Committed::Refused(reason));
        }
        if halted {
            return Ok(Committed::Refused(Refusal::Stopped));
        }
        self.remember(&tx, &parents).await?;
        let count = i64::try_from(proposals.len()).map_err(|_| Unsure("batch too large".into()))?;
        let last: i64 = tx.query_one(
            "UPDATE psyche_seat.seats SET last_record=last_record+$2 WHERE id=$1 RETURNING last_record",
            &[&self.id,&count.max(1)]
        ).await.map_err(db)?.get(0);
        let receipt: Vec<i64> = (last - count..last).map(|n| n + 1).collect();
        tx.execute(
            "INSERT INTO psyche_seat.completions(seat,engine,owner,key,cursor,receipt)
             VALUES($1,$2,$3,$4,$5,$6)",
            &[
                &self.id,
                &step.engine,
                &&who[..],
                &step.key.0,
                &last,
                &receipt,
            ],
        )
        .await
        .map_err(db)?;
        for (seq, proposal) in receipt.iter().zip(&proposals) {
            self.insert(&tx, step, *seq, proposal).await?;
        }
        tx.execute(
            "DELETE FROM psyche_seat.attempts WHERE seat=$1 AND engine=$2 AND owner=$3 AND key=$4",
            &[&self.id, &step.engine, &&who[..], &step.key.0],
        )
        .await
        .map_err(db)?;
        self.disposition(&tx, step, how).await?;
        // Never infer a successful outcome from an allocated cursor.
        tx.commit().await.map_err(db)?;
        Ok(Committed::Written(
            receipt.into_iter().map(number).collect(),
        ))
    }

    async fn admit(
        &self,
        tx: &Transaction<'_>,
        step: &Step,
        proposals: &[Proposal],
    ) -> Result<std::result::Result<(), Refusal>> {
        let mut engines = HashMap::new();
        if EngineId::of(&step.engine).is_some() {
            let numbers: Vec<i64> = proposals
                .iter()
                .flat_map(|p| canon::record_numbers(&p.made_from))
                .map(bits)
                .collect();
            if !numbers.is_empty() {
                let sql =
                    "SELECT seq,engine FROM psyche_seat.records WHERE seat=$1 AND seq=ANY($2)";
                let rows = tx.query(sql, &[&self.id, &numbers]).await.map_err(db)?;
                engines.extend(rows.iter().map(|r| (number(r.get(0)), r.get(1))));
            }
        }
        let mut opened = None;
        if proposals
            .iter()
            .any(|p| p.kind.starts_with("clotho_space_"))
        {
            let sql = "SELECT body FROM psyche_seat.records
                 WHERE seat=$1 AND engine=$2 AND owner=$3 AND kind=$4 AND body<>''
                   AND hashtext(engine)=hashtext($2)
                   AND hashtext(owner[1])=hashtext(($3::text[])[1])
                   AND hashtext(owner[2])=hashtext(($3::text[])[2])
                   AND hashtext(owner[3])=hashtext(($3::text[])[3])
                 ORDER BY seq LIMIT 1";
            let who = owner(&step.owner);
            let row = tx
                .query_opt(sql, &[&self.id, &step.engine, &&who[..], &canon::OPENED])
                .await
                .map_err(db)?;
            opened = row.map(|row| row.get::<_, String>(0));
        }
        let engine_of = |seq| engines.get(&seq).cloned();
        Ok(canon::admit(step, proposals, engine_of, opened.as_deref()))
    }

    async fn insert(
        &self,
        tx: &Transaction<'_>,
        s: &Step,
        seq: i64,
        proposal: &Proposal,
    ) -> Result<()> {
        let (ids, revs) = refs(&proposal.made_from);
        tx.execute(
            "INSERT INTO psyche_seat.records
             (seat,seq,engine,owner,key,kind,at_ms,body,parents,revisions)
             VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)",
            &[
                &self.id,
                &seq,
                &s.engine,
                &&owner(&s.owner)[..],
                &s.key.0,
                &proposal.kind,
                &bits(proposal.at.0),
                &proposal.body.0,
                &ids,
                &revs,
            ],
        )
        .await
        .map_err(db)?;
        tx.execute(
            "INSERT INTO psyche_seat.sources(seat,id,revision) VALUES($1,$2,1)",
            &[&self.id, &format!("record:{seq}")],
        )
        .await
        .map_err(db)?;
        if !ids.is_empty() {
            tx.execute(
                "INSERT INTO psyche_seat.edges(seat,parent,child)
                 SELECT DISTINCT $1::bigint,id,$2::bigint FROM unnest($3::text[]) AS p(id)",
                &[&self.id, &seq, &ids],
            )
            .await
            .map_err(db)?;
        }
        Ok(())
    }

    async fn disposition(&self, tx: &Transaction<'_>, s: &Step, how: Disposition) -> Result<()> {
        let who = owner(&s.owner);
        match how {
            Disposition::Ready => {}
            Disposition::Answer => self.clear(tx, &s.engine, &s.owner).await?,
            Disposition::GiveUp => {
                let row = tx
                    .query_one(
                        "MERGE INTO psyche_seat.streaks t
                         USING (VALUES ($1::bigint,$2::text,$3::text[],ARRAY[$4::text])) v(s,e,o,k)
                         ON t.seat=v.s AND t.engine=v.e AND t.owner=v.o
                         WHEN MATCHED THEN UPDATE SET keys=t.keys||v.k
                         WHEN NOT MATCHED THEN INSERT VALUES (v.s,v.e,v.o,v.k)
                         RETURNING cardinality(t.keys)",
                        &[&self.id, &s.engine, &&who[..], &s.key.0],
                    )
                    .await
                    .map_err(db)?;
                if row.get::<_, i32>(0) == 3 {
                    tx.execute(
                        "DELETE FROM psyche_seat.attempts WHERE seat=$1 AND engine=$2 AND owner=$3",
                        &[&self.id, &s.engine, &&who[..]],
                    )
                    .await
                    .map_err(db)?;
                }
            }
        }
        Ok(())
    }

    async fn clear(&self, tx: &Transaction<'_>, engine: &str, who: &Owner) -> Result<()> {
        tx.execute(
            "DELETE FROM psyche_seat.streaks WHERE seat=$1 AND engine=$2 AND owner=$3",
            &[&self.id, &engine, &&owner(who)[..]],
        )
        .await
        .map_err(db)?;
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
            let mut client = self.connection().await?;
            let tx = self.writer(&mut client).await?;
            Ok(
                self.generation(&tx, claim.step()).await?
                    == Some((bits(claim.generation()), false))
                    && self.holds(&tx, claim).await?,
            )
        })
    }
    fn halted<'a>(
        &'a self,
        engine: &'a str,
        who: &'a Owner,
    ) -> BoxFuture<'a, Result<Option<[StepKey; 3]>>> {
        Box::pin(async move {
            let row = self
                .connection()
                .await?
                .query_opt(
                    "SELECT keys[1],keys[2],keys[3] FROM psyche_seat.streaks
                 WHERE seat=$1 AND engine=$2 AND owner=$3 AND cardinality(keys)=3",
                    &[&self.id, &engine, &&owner(who)[..]],
                )
                .await
                .map_err(db)?;
            Ok(row.map(|r| [0, 1, 2].map(|i| StepKey(r.get(i)))))
        })
    }
    fn give_ups<'a>(&'a self, engine: &'a str, who: &'a Owner) -> BoxFuture<'a, Result<u32>> {
        Box::pin(async move {
            let row = self
                .connection()
                .await?
                .query_opt(
                    "SELECT cardinality(keys) FROM psyche_seat.streaks
                 WHERE seat=$1 AND engine=$2 AND owner=$3",
                    &[&self.id, &engine, &&owner(who)[..]],
                )
                .await
                .map_err(db)?;
            let count: i32 = row.map_or(0, |r| r.get(0));
            Ok(count.try_into().unwrap_or_default())
        })
    }
    fn resume<'a>(&'a self, engine: &'a str, who: &'a Owner) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let mut client = self.connection().await?;
            let tx = self.writer(&mut client).await?;
            self.clear(&tx, engine, who).await?;
            tx.commit().await.map_err(db)
        })
    }
}
