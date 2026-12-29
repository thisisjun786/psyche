// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
impl RecordReader for Seat {
    fn read<'a>(
        &'a self,
        e: &'a str,
        w: &'a Owner,
        after: u64,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<Record>, Unsure>> {
        self.apply(move |d| {
            let scope = scope(e, w);
            d.rows
                .iter()
                .filter(|r| {
                    r.seq > after
                        && r.scope == scope
                        && !matches!(d.sources.get(&format!("record:{}", r.seq)), Some(None))
                        && r.sources.iter().all(|(k, v)| d.check(k, *v).is_ok())
                })
                .take(limit)
                .map(|r| Record {
                    engine: e.into(),
                    owner: w.clone(),
                    key: StepKey(r.key.clone()),
                    seq: r.seq,
                    proposal: Proposal {
                        kind: r.kind.clone(),
                        at: At(r.at),
                        body: Json(r.body.clone()),
                        made_from: r
                            .sources
                            .iter()
                            .map(|(k, v)| SourceRef {
                                id: k.clone(),
                                revision: *v,
                            })
                            .collect(),
                    },
                })
                .collect()
        })
    }
    fn done<'a>(
        &'a self,
        e: &'a str,
        w: &'a Owner,
        after: u64,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<(u64, StepKey)>, Unsure>> {
        self.apply(move |d| {
            let scope = scope(e, w);
            d.done
                .iter()
                .filter(|(seq, owner, _)| *seq > after && *owner == scope)
                .take(limit)
                .map(|(seq, _, key)| (*seq, StepKey(key.clone())))
                .collect()
        })
    }
    fn fallen<'a>(&'a self, all: &'a [SourceRef]) -> BoxFuture<'a, Result<Vec<SourceRef>, Unsure>> {
        self.apply(move |d| {
            all.iter()
                .filter(|r| d.check(&r.id, r.revision).is_err())
                .cloned()
                .collect()
        })
    }
    fn fallen_since<'a>(
        &'a self,
        after: u64,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<(u64, SourceRef)>, Unsure>> {
        self.apply(move |d| {
            (1u64..)
                .zip(&d.withdrawals)
                .filter(|(seq, _)| *seq > after)
                .take(limit)
                .map(|(seq, (id, revision))| {
                    (
                        seq,
                        SourceRef {
                            id: id.clone(),
                            revision: *revision,
                        },
                    )
                })
                .collect()
        })
    }
}

impl Commit for Seat {
    fn start<'a>(&'a self, e: &'a str) -> BoxFuture<'a, Result<u64, Unsure>> {
        self.switch(e, true)
    }
    fn stop<'a>(&'a self, e: &'a str) -> BoxFuture<'a, Result<u64, Unsure>> {
        self.switch(e, false)
    }
    fn claim<'a>(
        &'a self,
        s: Step,
        now: At,
        hold: u64,
        max: u8,
    ) -> BoxFuture<'a, Result<Claimed, Unsure>> {
        self.apply(move |d| {
            let key = id(&s);
            let Some(&(true, generation)) = d.engines.get(&s.engine) else {
                return Claimed::No(Refusal::Stopped);
            };
            if d.done
                .iter()
                .any(|(_, owner, key)| *key == s.key.0 && *owner == scope(&s.engine, &s.owner))
            {
                return Claimed::Already;
            }
            for src in &s.basis {
                d.observe(&src.id, src.revision);
            }
            for src in &s.basis {
                if let Err(r) = d.check(&src.id, src.revision) {
                    return Claimed::No(r);
                }
            }
            if let Some(h) = d.held.get(&key)
                && h.generation == generation
                && h.until > now.0
                && h.until - now.0 <= hold.saturating_mul(2)
            {
                return Claimed::Held(At(h.until));
            }
            d.fence += 1;
            let tries = d.tries.entry(key.clone()).or_default();
            let spent = *tries >= max;
            *tries = tries.saturating_add(1);
            d.held.insert(
                key,
                Lease {
                    generation,
                    fence: d.fence,
                    until: now.0.saturating_add(hold),
                    seen: s.seen,
                    basis: refs(&s.basis),
                },
            );
            let c = Claim::issue(s, generation, d.fence);
            if spent {
                Claimed::GiveUp(c)
            } else {
                Claimed::Yours(c)
            }
        })
    }
    fn release<'a>(&'a self, c: Claim) -> BoxFuture<'a, Result<(), Unsure>> {
        self.apply(move |d| {
            if d.live(&c) {
                let key = id(c.step());
                d.held.remove(&key);
                *d.tries.get_mut(&key).unwrap() -= 1;
            }
        })
    }
    fn commit<'a>(
        &'a self,
        c: Claim,
        proposals: Vec<Proposal>,
    ) -> BoxFuture<'a, Result<Committed, Unsure>> {
        self.apply(move |d| d.accept(c, proposals))
    }
}
