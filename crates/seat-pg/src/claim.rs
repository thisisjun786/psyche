// SPDX-License-Identifier: AGPL-3.0-only
use super::*;

impl PostgresSeat {
    pub(super) async fn switch(&self, engine: &str, running: bool) -> Result<u64> {
        let mut client = self.connection().await?;
        let tx = self.writer(&mut client).await?;
        let row = tx
            .query_one(
                "MERGE INTO psyche_seat.engines e USING (VALUES ($1::bigint,$2::text,$3::boolean)) v(s,k,r)
                 ON e.seat=v.s AND e.engine=v.k
                 WHEN MATCHED THEN UPDATE SET running=v.r,
                    generation=e.generation + CASE WHEN e.running AND v.r THEN 0 ELSE 1 END
                 WHEN NOT MATCHED THEN INSERT VALUES (v.s,v.k,1,v.r)
                 RETURNING e.generation",
                &[&self.id, &engine, &running],
            )
            .await
            .map_err(db)?;
        tx.commit().await.map_err(db)?;
        Ok(number(row.get(0)))
    }

    pub(super) async fn receipt(
        &self,
        tx: &Transaction<'_>,
        step: &Step,
    ) -> Result<Option<Vec<u64>>> {
        let row = tx.query_opt(
            "SELECT receipt FROM psyche_seat.completions WHERE seat=$1 AND engine=$2 AND owner=$3 AND key=$4",
            &[&self.id,&step.engine,&&owner(&step.owner)[..],&step.key.0]
        ).await.map_err(db)?;
        Ok(row.map(|r| r.get::<_, Vec<i64>>(0).into_iter().map(number).collect()))
    }

    pub(super) async fn generation(
        &self,
        tx: &Transaction<'_>,
        step: &Step,
    ) -> Result<Option<(i64, bool)>> {
        let row = tx.query_opt(
            "SELECT generation, EXISTS (SELECT FROM psyche_seat.streaks WHERE seat=$1 AND engine=$2
                             AND owner=$3 AND cardinality(keys)=3)
             FROM psyche_seat.engines WHERE seat=$1 AND engine=$2 AND running",
            &[&self.id,&step.engine,&&owner(&step.owner)[..]]
        ).await.map_err(db)?;
        Ok(row.map(|r| (r.get(0), r.get(1))))
    }

    pub(super) async fn acquire(&self, step: Step, now: At, hold: u64, max: u8) -> Result<Claimed> {
        if invalid(&step) {
            return Ok(Claimed::No(Refusal::Invalid));
        }
        let mut client = self.connection().await?;
        let tx = self.writer(&mut client).await?;
        if self.receipt(&tx, &step).await?.is_some() {
            return Ok(Claimed::Already);
        }
        let Some((generation, false)) = self.generation(&tx, &step).await? else {
            return Ok(Claimed::No(Refusal::Stopped));
        };
        let basis: Vec<_> = step.basis.iter().collect();
        if let Some(reason) = self.validate(&tx, &basis).await? {
            return Ok(Claimed::No(reason));
        }
        let who = owner(&step.owner);
        let mut tries = 0_i64;
        if let Some(old) = tx
            .query_opt(
                "DELETE FROM psyche_seat.attempts
             WHERE seat=$1 AND engine=$2 AND owner=$3 AND key=$4
             RETURNING generation,until_ms,hold_ms,tries",
                &[&self.id, &step.engine, &&who[..], &step.key.0],
            )
            .await
            .map_err(db)?
        {
            let until = number(old.get(1));
            let duration = match number(old.get(2)) {
                0 => hold,
                n => n,
            };
            tries = old.get(3);
            if until > now.0 && until - now.0 <= duration.saturating_mul(2) {
                if old.get::<_, i64>(0) == generation {
                    tx.rollback().await.map_err(db)?;
                    return Ok(Claimed::Held(At(until)));
                }
                // A stop cancelled the live attempt. Refund it once.
                tries -= 1;
            }
        }
        self.remember(&tx, &basis).await?;
        let fence: i64 = tx
            .query_one(
                "UPDATE psyche_seat.seats SET fence=fence+1 WHERE id=$1 RETURNING fence",
                &[&self.id],
            )
            .await
            .map_err(db)?
            .get(0);
        let (ids, revs) = refs(&step.basis);
        tx.execute(
            "INSERT INTO psyche_seat.attempts
             (seat,engine,owner,key,generation,fence,until_ms,hold_ms,tries,basis,revisions,seen)
             VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9::bigint+1,$10,$11,$12)",
            &[
                &self.id,
                &step.engine,
                &&who[..],
                &step.key.0,
                &generation,
                &fence,
                &bits(now.0.saturating_add(hold)),
                &bits(hold),
                &tries,
                &ids,
                &revs,
                &step.seen.map(bits),
            ],
        )
        .await
        .map_err(db)?;
        tx.commit().await.map_err(db)?;
        let claim = Claim::issue(step, number(generation), number(fence));
        Ok(if tries >= i64::from(max) {
            Claimed::GiveUp(claim)
        } else {
            Claimed::Yours(claim)
        })
    }

    pub(super) async fn holds(&self, tx: &Transaction<'_>, claim: &Claim) -> Result<bool> {
        let step = claim.step();
        let (ids, revs) = refs(&step.basis);
        Ok(tx.query_opt(
            "SELECT FROM psyche_seat.attempts WHERE seat=$1 AND engine=$2 AND owner=$3 AND key=$4
             AND generation=$5 AND fence=$6 AND fence<>0 AND basis=$7 AND revisions=$8
             AND seen IS NOT DISTINCT FROM $9",
            &[&self.id,&step.engine,&&owner(&step.owner)[..],&step.key.0,&bits(claim.generation()),
              &bits(claim.fence()),&ids,&revs,&step.seen.map(bits)]
        ).await.map_err(db)?.is_some())
    }

    pub(super) async fn yield_claim(&self, claim: Claim) -> Result<()> {
        let mut client = self.connection().await?;
        let tx = self.writer(&mut client).await?;
        if self.holds(&tx, &claim).await? {
            let s = claim.step();
            tx.execute(
                "UPDATE psyche_seat.attempts SET tries=tries-1, until_ms=0, fence=0
                        WHERE seat=$1 AND engine=$2 AND owner=$3 AND key=$4",
                &[&self.id, &s.engine, &&owner(&s.owner)[..], &s.key.0],
            )
            .await
            .map_err(db)?;
        }
        tx.commit().await.map_err(db)
    }
}
