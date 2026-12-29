// SPDX-License-Identifier: AGPL-3.0-only
//! A process holds the space lock for its entire run. SQLite fences individual
//! claims within that lease, including after a crash and a new process lease.
mod past;
mod records;

use crate::{Ledger, ledger::number};
use anyhow::{Result, ensure};
use psyche_cognition::mind::{
    engine::{Engine, NAME},
    ports::View,
};
use psyche_outlets::{
    At, BoxFuture, Owner,
    commit::{
        Claim, Claimed, Commit, Committed, Proposal, Record, RecordReader, Refusal, Step, StepKey,
        Unsure,
    },
    outlets::SourceRef,
};
use rusqlite::{Connection, OptionalExtension, params};
use std::sync::{Arc, Mutex, MutexGuard};

pub struct Seat {
    pub owner: Owner,
    person_label: Option<String>,
    ledger: Mutex<Ledger>,
}

type Reply<'a, T> = BoxFuture<'a, Result<T, Unsure>>;

impl Seat {
    pub fn new(ledger: Ledger) -> Result<Self> {
        Ok(Self {
            owner: ledger.owner()?,
            person_label: ledger.person_label()?,
            ledger: Mutex::new(ledger),
        })
    }

    pub fn engine(self: &Arc<Self>, view: Arc<dyn View>, model: String) -> Engine {
        let engine =
            Engine::new(self.clone(), self.clone(), view, model).with_past_epoch(past::EPOCH);
        match &self.person_label {
            Some(label) => engine.with_person_label(self.owner.clone(), label.clone()),
            None => engine,
        }
    }

    pub fn lock(&self) -> Result<MutexGuard<'_, Ledger>, Unsure> {
        self.ledger
            .lock()
            .map_err(|_| Unsure("ledger unavailable".into()))
    }

    fn access<'a, T: Send + 'a>(
        &'a self,
        f: impl FnOnce(&mut Ledger) -> Result<T> + Send + 'a,
    ) -> Reply<'a, T> {
        Box::pin(async move {
            let mut ledger = self.lock()?;
            f(&mut ledger).map_err(|_| Unsure("SQLite seat operation failed".into()))
        })
    }

    fn check(&self, engine: &str, owner: &Owner) -> Result<()> {
        ensure!(engine == NAME && owner == &self.owner, "foreign stream");
        Ok(())
    }

    fn control<'a>(&'a self, engine: &'a str, stopped: bool) -> Reply<'a, u64> {
        self.access(move |ledger| {
            self.check(engine, &self.owner)?;
            let tx = ledger.db.transaction()?;
            let generation = tx.query_row(
                "UPDATE worker_state SET generation=generation+1,stopped=?1 RETURNING generation",
                [stopped],
                |r| number(r, 0),
            )?;
            tx.execute("UPDATE worker_tries SET until_ms=0", [])?;
            tx.commit()?;
            Ok(generation)
        })
    }
}

fn fallen(db: &Connection, sources: &[SourceRef]) -> Result<Vec<SourceRef>> {
    let mut q = db.prepare_cached("SELECT EXISTS(SELECT 1 FROM fallen WHERE id=?1)")?;
    let mut lost = vec![];
    for s in sources {
        if q.query_row([&s.id], |r| r.get::<_, bool>(0))? {
            lost.push(s.clone());
        }
    }
    Ok(lost)
}

fn validate(
    db: &Connection,
    step: &Step,
    records: &[Proposal],
    stretches: &[(SourceRef, At)],
) -> Result<Option<Refusal>> {
    if let Some(seen) = step.seen
        && seen
            != db.query_row("SELECT coalesce(max(end),0) FROM worker_done", [], |r| {
                number(r, 0)
            })?
    {
        return Ok(Some(Refusal::Changed));
    }
    let mut exists = db.prepare_cached("SELECT EXISTS(SELECT 1 FROM sources WHERE id=?1)")?;
    let mut record =
        db.prepare_cached("SELECT EXISTS(SELECT 1 FROM worker_records WHERE seq=?1)")?;
    for refs in std::iter::once(&step.basis).chain(records.iter().map(|p| &p.made_from)) {
        if !fallen(db, refs)?.is_empty() {
            return Ok(Some(Refusal::Withdrawn));
        }
        for r in refs {
            let ok = if r.id.starts_with("stretch:") {
                stretches.iter().any(|(id, _)| id == r)
            } else if let Some(seq) = r.id.strip_prefix("record:") {
                r.revision == 1 && record.query_row([seq.parse::<i64>()?], |row| row.get(0))?
            } else {
                r.revision == 1 && exists.query_row([&r.id], |row| row.get(0))?
            };
            if !ok {
                return Ok(Some(Refusal::Changed));
            }
        }
    }
    Ok(None)
}

fn receipt(db: &Connection, key: &StepKey) -> Result<Option<Vec<u64>>> {
    Ok(db
        .query_row(
            "SELECT end,count FROM worker_done WHERE k=?1",
            [&key.0],
            |r| {
                let end = number(r, 0)?;
                let count = number(r, 1)?;
                Ok((end + 1 - count..=end).collect())
            },
        )
        .optional()?)
}

impl RecordReader for Seat {
    fn read<'a>(
        &'a self,
        engine: &'a str,
        owner: &'a Owner,
        after: u64,
        limit: usize,
    ) -> Reply<'a, Vec<Record>> {
        self.access(move |ledger| {
            self.check(engine, owner)?;
            records::read(&ledger.db, owner, after, limit)
        })
    }

    fn done<'a>(
        &'a self,
        engine: &'a str,
        owner: &'a Owner,
        after: u64,
        limit: usize,
    ) -> Reply<'a, Vec<(u64, StepKey)>> {
        self.access(move |ledger| {
            self.check(engine, owner)?;
            let mut q = ledger
                .db
                .prepare("SELECT end,k FROM worker_done WHERE end>?1 ORDER BY end LIMIT ?2")?;
            Ok(
                q.query_map(params![i64::try_from(after)?, i64::try_from(limit)?], |r| {
                    Ok((number(r, 0)?, StepKey(r.get(1)?)))
                })?
                .collect::<rusqlite::Result<_>>()?,
            )
        })
    }

    fn fallen<'a>(&'a self, sources: &'a [SourceRef]) -> Reply<'a, Vec<SourceRef>> {
        self.access(move |ledger| fallen(&ledger.db, sources))
    }

    fn fallen_since<'a>(&'a self, after: u64, limit: usize) -> Reply<'a, Vec<(u64, SourceRef)>> {
        self.access(move |ledger| {
            let mut q = ledger
                .db
                .prepare("SELECT n,id FROM fallen WHERE n>?1 ORDER BY n LIMIT ?2")?;
            Ok(
                q.query_map(params![i64::try_from(after)?, i64::try_from(limit)?], |r| {
                    Ok((
                        number(r, 0)?,
                        SourceRef {
                            id: r.get(1)?,
                            revision: 1,
                        },
                    ))
                })?
                .collect::<rusqlite::Result<_>>()?,
            )
        })
    }
}

impl Commit for Seat {
    fn claim<'a>(&'a self, step: Step, now: At, hold_ms: u64, max_tries: u8) -> Reply<'a, Claimed> {
        self.access(move |ledger| {
            self.check(&step.engine, &step.owner)?;
            let stretches = past::stretches(ledger)?;
            let tx = ledger.db.transaction()?;
            if receipt(&tx, &step.key)?.is_some() {
                return Ok(Claimed::Already);
            }
            let (generation, stopped): (u64, bool) =
                tx.query_row("SELECT generation, stopped FROM worker_state", [], |r| {
                    Ok((number(r, 0)?, r.get(1)?))
                })?;
            if stopped {
                return Ok(Claimed::No(Refusal::Stopped));
            }
            if let Some(reason) = validate(&tx, &step, &[], &stretches)? {
                return Ok(Claimed::No(reason));
            }
            let k = &step.key.0;
            let (tries, until): (u64, u64) = tx
                .query_row(
                    "SELECT attempts,until_ms FROM worker_tries WHERE k=?1",
                    [k],
                    |r| Ok((number(r, 0)?, number(r, 1)?)),
                )
                .optional()?
                .unwrap_or_default();
            if until > now.0 {
                return Ok(Claimed::Held(At(until)));
            }
            let fence: u64 = tx.query_row(
                "UPDATE worker_state SET fence=fence+1 RETURNING fence",
                [],
                |r| number(r, 0),
            )?;
            tx.execute(
                "INSERT OR REPLACE INTO worker_tries VALUES(?1,?2,?3,?4)",
                params![
                    k,
                    i64::try_from(tries + 1)?,
                    i64::try_from(fence)?,
                    i64::try_from(now.0.saturating_add(hold_ms))?
                ],
            )?;
            tx.commit()?;
            let claim = Claim::issue(step, generation, fence);
            Ok(if tries >= u64::from(max_tries) {
                Claimed::GiveUp(claim)
            } else {
                Claimed::Yours(claim)
            })
        })
    }

    fn release<'a>(&'a self, claim: Claim) -> Reply<'a, ()> {
        self.access(move |ledger| {
            self.check(&claim.step().engine, &claim.step().owner)?;
            ledger.db.execute(
                "UPDATE worker_tries SET attempts=attempts-1,until_ms=0,fence=0
                 WHERE k=?1 AND fence=?2 AND until_ms>0",
                params![claim.step().key.0, i64::try_from(claim.fence())?],
            )?;
            Ok(())
        })
    }

    fn commit<'a>(&'a self, claim: Claim, proposals: Vec<Proposal>) -> Reply<'a, Committed> {
        self.access(move |ledger| {
            let step = claim.step();
            self.check(&step.engine, &step.owner)?;
            let stretches = past::stretches(ledger)?;
            let tx = ledger.db.transaction()?;
            if let Some(ids) = receipt(&tx, &step.key)? {
                return Ok(Committed::Already(ids));
            }
            let held: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM worker_tries t,worker_state s
                 WHERE t.k=?1 AND t.fence=?2 AND t.until_ms>0 AND s.generation=?3 AND NOT s.stopped)",
                params![
                    step.key.0,
                    i64::try_from(claim.fence())?,
                    i64::try_from(claim.generation())?
                ],
                |r| r.get(0),
            )?;
            if !held {
                return Ok(Committed::Refused(Refusal::NotHeld));
            }
            if let Some(reason) = validate(&tx, step, &proposals, &stretches)? {
                return Ok(Committed::Refused(reason));
            }
            let ids = records::store(&tx, step, &proposals)?;
            tx.execute("DELETE FROM worker_tries WHERE k=?1", [&step.key.0])?;
            tx.commit()?;
            Ok(Committed::Written(ids))
        })
    }

    fn stop<'a>(&'a self, engine: &'a str) -> Reply<'a, u64> {
        self.control(engine, true)
    }
    fn start<'a>(&'a self, engine: &'a str) -> Reply<'a, u64> {
        self.control(engine, false)
    }
}
