// SPDX-License-Identifier: AGPL-3.0-only
//! Test-only Commit implementation. Each operation holds the same file lock across
//! the read and atomic snapshot replacement, including when run by another process.
use psys_outlets::{At, BoxFuture, Json, Owner, commit::*, outlets::SourceRef, seat_test::Bench};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{self, Write},
    path::PathBuf,
};

#[derive(Clone)]
pub struct Seat(pub PathBuf);

type Refs = Vec<(String, u64)>;
fn refs(all: &[SourceRef]) -> Refs {
    all.iter().map(|s| (s.id.clone(), s.revision)).collect()
}
#[derive(Serialize, Deserialize)]
struct Row {
    seq: u64,
    scope: String,
    key: String,
    kind: String,
    at: u64,
    body: String,
    sources: Refs,
}
#[derive(Serialize, Deserialize)]
struct Lease {
    generation: u64,
    fence: u64,
    until: u64,
    seen: Option<u64>,
    basis: Refs,
}
#[derive(Default, Serialize, Deserialize)]
struct State {
    engines: BTreeMap<String, (bool, u64)>,
    tries: BTreeMap<String, u8>,
    held: BTreeMap<String, Lease>,
    // Missing means unseen. A stored None is a permanent withdrawal.
    sources: BTreeMap<String, Option<u64>>,
    rows: Vec<Row>,
    done: Vec<(u64, String, String)>, // Last sequence, scope, step key.
    withdrawals: Refs,
    fence: u64,
}
fn scope(engine: &str, owner: &Owner) -> String {
    serde_json::to_string(&(engine, owner.product(), owner.person(), owner.agent())).unwrap()
}
fn id(s: &Step) -> String {
    format!("{}/{}", scope(&s.engine, &s.owner), s.key.0)
}
impl State {
    fn record(&self, number: &str) -> Option<&Row> {
        let seq = number.parse::<u64>().ok()?;
        let index = self.rows.binary_search_by_key(&seq, |r| r.seq).ok()?;
        let row = self.rows.get(index)?;
        (row.seq.to_string() == number).then_some(row)
    }

    fn observe(&mut self, source: &str, revision: u64) {
        if !source.starts_with("record:")
            && let Some(known) = self.sources.entry(source.into()).or_insert(Some(revision))
        {
            *known = (*known).max(revision);
        }
    }

    fn check(&self, source: &str, revision: u64) -> Result<(), Refusal> {
        match self.sources.get(source) {
            Some(None) => return Err(Refusal::Withdrawn),
            Some(Some(known)) if revision < *known => return Err(Refusal::Changed),
            _ => {}
        }
        if let Some(n) = source.strip_prefix("record:") {
            let row = self.record(n).ok_or(Refusal::Withdrawn)?;
            if revision != 1 {
                return Err(Refusal::Changed);
            }
            for (key, rev) in &row.sources {
                self.check(key, *rev)?;
            }
        }
        Ok(())
    }
    fn live(&self, c: &Claim) -> bool {
        self.held.get(&id(c.step())).is_some_and(|h| {
            h.fence == c.fence()
                && h.generation == c.generation()
                && h.seen == c.step().seen
                && h.basis == refs(&c.step().basis)
        })
    }
    fn accept(&mut self, c: Claim, proposals: Vec<Proposal>) -> Committed {
        let s = c.step();
        let scope = scope(&s.engine, &s.owner);
        if self.engines.get(&s.engine) != Some(&(true, c.generation())) {
            return Committed::Refused(Refusal::Stopped);
        }
        if self
            .done
            .iter()
            .any(|(_, owner, key)| *owner == scope && *key == s.key.0)
        {
            return Committed::Already(
                self.rows
                    .iter()
                    .filter(|row| row.scope == scope && row.key == s.key.0)
                    .map(|row| row.seq)
                    .collect(),
            );
        }
        if !self.live(&c) {
            return Committed::Refused(Refusal::NotHeld);
        }
        if s.engine == "world"
            && proposals.iter().any(|p| {
                !p.kind.starts_with("life_")
                    && !matches!(
                        p.kind.as_str(),
                        "world_open"
                            | "world_event"
                            | "world_views"
                            | "world_day"
                            | "world_day_close"
                            | "world_gap"
                            | "world_absent"
                            | "world_skipped"
                            | "world_give_up"
                    )
            })
        {
            return Committed::Refused(Refusal::NotAllowed);
        }
        let last = self
            .done
            .iter()
            .rev()
            .find(|(_, owner, _)| *owner == scope)
            .map_or(0, |(seq, ..)| *seq);
        if s.seen.is_some_and(|seq| seq != last) {
            return Committed::Refused(Refusal::Changed);
        }
        let prior = self.sources.clone();
        let sources = || proposals.iter().flat_map(|p| &p.made_from);
        for source in sources() {
            self.observe(&source.id, source.revision);
        }
        for source in sources().chain(&s.basis) {
            if let Err(r) = self.check(&source.id, source.revision) {
                self.sources = prior;
                return Committed::Refused(r);
            }
            if let Some(n) = source.id.strip_prefix("record:")
                && self.record(n).is_none_or(|row| row.scope != scope)
            {
                self.sources = prior;
                return Committed::Refused(Refusal::NotAllowed);
            }
        }
        let mut seq = self.done.last().map_or(0, |(seq, ..)| *seq);
        self.held.remove(&id(s));
        let mut numbers = Vec::with_capacity(proposals.len());
        if proposals.is_empty() {
            seq = seq.checked_add(1).unwrap();
        }
        for p in proposals {
            seq = seq.checked_add(1).unwrap();
            numbers.push(seq);
            let mut sources = refs(&p.made_from);
            sources.sort();
            sources.dedup();
            self.rows.push(Row {
                seq,
                scope: scope.clone(),
                key: s.key.0.clone(),
                kind: p.kind,
                at: p.at.0,
                body: p.body.0,
                sources,
            });
            self.sources
                .entry(format!("record:{seq}"))
                .or_insert(Some(1));
        }
        self.done.push((seq, scope, s.key.0.clone()));
        Committed::Written(numbers)
    }
}

impl Seat {
    fn locked<T>(&self, f: impl FnOnce(&mut State) -> T) -> io::Result<T> {
        let lock = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.0.join("lock"))?;
        lock.lock()?;
        let path = self.0.join("seat");
        let mut state = match File::open(&path) {
            Ok(file) => serde_json::from_reader(file)?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => State::default(),
            Err(e) => return Err(e),
        };
        let result = f(&mut state);
        let tmp = self.0.join("pending");
        let mut file = File::create(&tmp)?;
        file.write_all(&serde_json::to_vec(&state)?)?;
        // Tests kill the writer process. Atomic rename suffices for readers that survive it.
        fs::rename(tmp, path)?;
        Ok(result)
    }
    fn apply<'a, T: Send + 'a>(
        &'a self,
        f: impl FnOnce(&mut State) -> T + Send + 'a,
    ) -> BoxFuture<'a, Result<T, Unsure>> {
        Box::pin(async move { self.locked(f).map_err(|e| Unsure(e.to_string())) })
    }
    fn switch<'a>(&'a self, engine: &'a str, on: bool) -> BoxFuture<'a, Result<u64, Unsure>> {
        self.apply(move |d| {
            let e = d.engines.entry(engine.into()).or_default();
            e.0 = on;
            e.1 += 1;
            e.1
        })
    }
}
mod commit;
pub struct Place(pub tempfile::TempDir, pub Seat);
impl Place {
    pub fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let seat = Seat(dir.path().into());
        Self(dir, seat)
    }
}
impl Bench for Place {
    fn seat(&self) -> &dyn Commit {
        &self.1
    }
    fn reopen(&mut self) {
        self.1 = Seat(self.0.path().into());
    }
    fn put(&self, s: &SourceRef) {
        self.1.locked(|d| d.observe(&s.id, s.revision)).unwrap();
    }
    fn withdraw(&self, id: &str) {
        self.1
            .locked(|d| {
                let revision = match d.sources.insert(id.into(), None) {
                    Some(None) => return,
                    Some(Some(revision)) => revision,
                    None => 0,
                };
                d.withdrawals.push((id.into(), revision));
                // Parents precede their descendants in the journal.
                for row in &d.rows {
                    if row
                        .sources
                        .iter()
                        .any(|(key, _)| d.sources.get(key) == Some(&None))
                    {
                        let record = format!("record:{}", row.seq);
                        if d.sources.insert(record.clone(), None) != Some(None) {
                            d.withdrawals.push((record, 1));
                        }
                    }
                }
            })
            .unwrap();
    }
}
