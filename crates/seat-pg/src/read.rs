// SPDX-License-Identifier: MIT
use super::*;
use std::collections::HashSet;

fn bound(n: u64) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}

fn page(n: usize) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}

impl Commit for PostgresSeat {
    fn claim(&self, step: Step, now: At, hold: u64, tries: u8) -> BoxFuture<'_, Result<Claimed>> {
        Box::pin(self.acquire(step, now, hold, tries))
    }
    fn release(&self, claim: Claim) -> BoxFuture<'_, Result<()>> {
        Box::pin(self.yield_claim(claim))
    }
    fn commit(&self, claim: Claim, proposals: Vec<Proposal>) -> BoxFuture<'_, Result<Committed>> {
        self.finish_step(claim, proposals, Disposition::Ready)
    }

    fn read<'a>(
        &'a self,
        engine: &'a str,
        who: &'a Owner,
        after: u64,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<Record>>> {
        Box::pin(async move {
            let rows = self
                .connection()
                .await?
                .query(
                    "SELECT r.seq,r.key,r.kind,r.at_ms,r.body,r.parents,r.revisions
                 FROM psyche_seat.records r JOIN psyche_seat.sources s
                   ON s.seat=r.seat AND s.id='record:'||r.seq
                 WHERE r.seat=$1 AND r.engine=$2 AND r.owner=$3 AND r.seq>$4
                   AND s.fallen IS NULL ORDER BY r.seq LIMIT $5",
                    &[
                        &self.id,
                        &engine,
                        &&owner(who)[..],
                        &bound(after),
                        &page(limit),
                    ],
                )
                .await
                .map_err(db)?;
            Ok(rows
                .into_iter()
                .map(|r| {
                    let ids: Vec<String> = r.get(5);
                    let revisions: Vec<i64> = r.get(6);
                    Record {
                        seq: number(r.get(0)),
                        key: StepKey(r.get(1)),
                        engine: engine.into(),
                        owner: who.clone(),
                        proposal: Proposal {
                            kind: r.get(2),
                            at: At(number(r.get(3))),
                            body: Json(r.get(4)),
                            made_from: ids
                                .into_iter()
                                .zip(revisions)
                                .map(|(id, n)| SourceRef {
                                    id,
                                    revision: number(n),
                                })
                                .collect(),
                        },
                    }
                })
                .collect())
        })
    }

    fn done<'a>(
        &'a self,
        engine: &'a str,
        who: &'a Owner,
        after: u64,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<(u64, StepKey)>>> {
        Box::pin(async move {
            let rows = self
                .connection()
                .await?
                .query(
                    "SELECT cursor,key FROM psyche_seat.completions
                 WHERE seat=$1 AND engine=$2 AND owner=$3 AND cursor>$4 ORDER BY cursor LIMIT $5",
                    &[
                        &self.id,
                        &engine,
                        &&owner(who)[..],
                        &bound(after),
                        &page(limit),
                    ],
                )
                .await
                .map_err(db)?;
            Ok(rows
                .iter()
                .map(|r| (number(r.get(0)), StepKey(r.get(1))))
                .collect())
        })
    }

    fn fallen<'a>(&'a self, sources: &'a [SourceRef]) -> BoxFuture<'a, Result<Vec<SourceRef>>> {
        Box::pin(async move {
            let (ids, _) = refs(sources);
            let fallen: HashSet<String> = self
                .connection()
                .await?
                .query(
                    "SELECT x.id FROM unnest($2::text[]) x(id) LEFT JOIN psyche_seat.sources s
                 ON s.seat=$1 AND s.id=x.id WHERE s.fallen IS NOT NULL
                 OR (s.id IS NULL AND x.id LIKE 'record:%')",
                    &[&self.id, &ids],
                )
                .await
                .map_err(db)?
                .iter()
                .map(|r| r.get(0))
                .collect();
            Ok(sources
                .iter()
                .filter(|s| fallen.contains(&s.id))
                .cloned()
                .collect())
        })
    }

    fn fallen_since(
        &self,
        after: u64,
        limit: usize,
    ) -> BoxFuture<'_, Result<Vec<(u64, SourceRef)>>> {
        Box::pin(async move {
            let rows = self
                .connection()
                .await?
                .query(
                    "SELECT fallen,id,revision FROM psyche_seat.sources WHERE seat=$1
                 AND fallen>$2 ORDER BY fallen LIMIT $3",
                    &[&self.id, &bound(after), &page(limit)],
                )
                .await
                .map_err(db)?;
            Ok(rows
                .iter()
                .map(|r| {
                    (
                        number(r.get(0)),
                        SourceRef {
                            id: r.get(1),
                            revision: number(r.get(2)),
                        },
                    )
                })
                .collect())
        })
    }

    fn start<'a>(&'a self, engine: &'a str) -> BoxFuture<'a, Result<u64>> {
        Box::pin(self.switch(engine, true))
    }
    fn stop<'a>(&'a self, engine: &'a str) -> BoxFuture<'a, Result<u64>> {
        Box::pin(self.switch(engine, false))
    }
}
