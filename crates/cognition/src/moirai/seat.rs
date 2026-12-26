// SPDX-License-Identifier: MIT

use psyche_outlets::{At, BoxFuture, Json, Owner, commit::*, outlets::SourceRef, seat_test::Bench};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{self, ErrorKind},
    path::{Path, PathBuf},
};

// The contract types do not implement serde. Keep proposal bodies as verbatim text.
type Sources = Vec<(String, u64)>;
type Key = (String, String, String, String, String);
type Lease = (u64, u64, u64, u64, Sources, Option<u64>); // generation, fence, expiry, hold, basis, seen
// key, kind, at, body, made_from, flattened dependencies
type Row = (Key, String, u64, String, Sources, Sources);
type State = (
    BTreeMap<String, (bool, u64)>,
    BTreeMap<String, Option<u64>>,
    BTreeMap<String, (u64, Option<Lease>)>,
    u64,
    Vec<Row>,
);

fn key(s: &Step) -> Key {
    (
        s.engine.clone(),
        s.owner.product().into(),
        s.owner.person().into(),
        s.owner.agent().into(),
        s.key.0.clone(),
    )
}

fn sources(refs: &[SourceRef]) -> Sources {
    refs.iter().map(|s| (s.id.clone(), s.revision)).collect()
}

fn rows<'a>(
    d: &'a State,
    engine: &'a str,
    owner: &'a Owner,
    after: u64,
) -> impl Iterator<Item = (u64, &'a Row)> + 'a {
    d.4.iter().enumerate().filter_map(move |(i, row)| {
        let seq = i as u64 + 1;
        let k = &row.0;
        (seq > after
            && k.0 == engine
            && k.1 == owner.product()
            && k.2 == owner.person()
            && k.3 == owner.agent())
        .then_some((seq, row))
    })
}

fn record<'a>(d: &'a State, number: &str) -> Option<&'a Row> {
    d.4.get(number.parse::<usize>().ok()?.checked_sub(1)?)
}

fn standing(d: &State, id: &str) -> bool {
    // A newer revision still stands. Flattened dependencies include intermediate records.
    let live = |id: &str| match d.1.get(id) {
        Some(revision) => revision.is_some(),
        None => !id.starts_with("record:"),
    };
    live(id)
        && id.strip_prefix("record:").is_none_or(|n| {
            record(d, n).is_some_and(|row| row.5.iter().all(|(source, _)| live(source)))
        })
}

fn check(d: &State, refs: &Sources) -> Result<(), Refusal> {
    for (id, revision) in refs {
        match d.1.get(id).copied().flatten() {
            None => return Err(Refusal::Withdrawn),
            Some(r) if r != *revision => return Err(Refusal::Changed),
            _ => {}
        }
    }
    Ok(())
}

// A prior record can itself be cited as record:<seq>, revision 1. Flatten its
// dependencies on write so withdrawal reaches descendants at any depth.
fn dependencies(d: &mut State, k: &Key, mut refs: Sources) -> Result<Sources, Refusal> {
    for i in 0..refs.len() {
        let Some(id) = refs[i].0.strip_prefix("record:") else {
            // Only direct observations can advance an external revision.
            // A tombstone is permanent, even before the first observation.
            let (id, revision) = &refs[i];
            if let Some(known) = d.1.entry(id.clone()).or_insert(Some(*revision)) {
                *known = (*known).max(*revision);
            }
            continue;
        };
        let parent = record(d, id).ok_or(Refusal::Withdrawn)?;
        let p = &parent.0;
        if p.1 != k.1 || p.2 != k.2 || p.3 != k.3 {
            return Err(Refusal::NotAllowed);
        }
        refs.extend_from_slice(&parent.5);
    }
    refs.sort_unstable();
    refs.dedup();
    check(d, &refs)?;
    Ok(refs)
}

fn holds(d: &State, id: &str, c: &Claim) -> bool {
    d.2.get(id)
        .and_then(|(_, lease)| lease.as_ref())
        .is_some_and(|(generation, fence, _, _, basis, seen)| {
            *generation == c.generation()
                && *fence == c.fence()
                && *seen == c.step().seen
                && *basis == sources(&c.step().basis)
        })
}

pub struct Seat {
    dir: PathBuf,
    pause: bool,
    pub pause_after_commit: bool,
    pub fallen_calls: std::sync::atomic::AtomicUsize,
    pub unavailable: std::sync::atomic::AtomicBool,
    pub pending_first: bool,
}

impl Seat {
    pub fn open(dir: &Path) -> Self {
        fs::create_dir_all(dir).unwrap();
        Self {
            dir: dir.into(),
            pause: false,
            pause_after_commit: false,
            fallen_calls: Default::default(),
            unavailable: Default::default(),
            pending_first: false,
        }
    }

    pub fn pause_before_publish(&mut self) {
        self.pause = true;
    }

    fn access<T>(&self, f: impl FnOnce(&mut State) -> T) -> Result<T, Unsure> {
        let run = || -> io::Result<T> {
            // Never rename the lock inode. A killed writer leaves only an ignored temp file.
            let lock = File::options()
                .create(true)
                .append(true)
                .open(self.dir.join("lock"))?;
            lock.lock()?;
            let path = self.dir.join("seat.json");
            let mut d: State = match File::open(&path) {
                Ok(file) => serde_json::from_reader(file)?,
                Err(e) if e.kind() == ErrorKind::NotFound => State::default(),
                Err(e) => return Err(e),
            };
            let before = d.clone();
            let result = f(&mut d);
            if d != before {
                let tmp = self.dir.join("seat.tmp");
                let file = File::create(&tmp)?;
                serde_json::to_writer(&file, &d)?;
                file.sync_all()?;
                if self.pause && d.4.len() > before.4.len() {
                    super::crash::pause(&self.dir);
                }
                let previous = if std::env::var_os("MOIRAI_CRASH_PROGRESS").is_some() {
                    Some(match fs::metadata(&path) {
                        Ok(meta) => meta.len(),
                        Err(e) if e.kind() == ErrorKind::NotFound => 0,
                        Err(e) => return Err(e),
                    })
                } else {
                    None
                };
                fs::rename(tmp, path)?;
                File::open(&self.dir)?.sync_all()?;
                if let Some(previous_bytes) = previous {
                    // Publishing adds a row but removes its lease, so the
                    // durable snapshot can get smaller even as records grow.
                    let bytes = file.metadata()?.len();
                    if bytes > previous_bytes || d.4.len() > before.4.len() {
                        println!("\nmoirai: {bytes} bytes, {} records", d.4.len());
                    }
                }
            }
            Ok(result)
        };
        run().map_err(|e| Unsure(e.to_string()))
    }

    pub fn put(&self, s: &SourceRef) {
        self.access(|d| {
            // A replayed input cannot undo a tombstone or roll back a revision.
            let current = d.1.entry(s.id.clone()).or_insert(Some(s.revision));
            if let Some(r) = current {
                *r = (*r).max(s.revision);
            }
        })
        .unwrap();
    }

    pub fn withdraw(&self, id: &str) {
        self.access(|d| {
            d.1.insert(id.into(), None);
        })
        .unwrap();
    }

    fn set<'a>(&'a self, engine: &'a str, on: bool) -> BoxFuture<'a, Result<u64, Unsure>> {
        Box::pin(async move {
            self.access(|d| {
                let (running, generation) = d.0.entry(engine.into()).or_default();
                if !on || !*running {
                    *generation += 1;
                }
                *running = on;
                *generation
            })
        })
    }
}

impl Bench for Seat {
    fn seat(&self) -> &dyn Commit {
        self
    }
    fn reopen(&mut self) {
        *self = Self::open(&self.dir);
    }
    fn put(&self, source: &SourceRef) {
        Seat::put(self, source);
    }
    fn withdraw(&self, id: &str) {
        Seat::withdraw(self, id);
    }
}

impl Commit for Seat {
    fn claim<'a>(
        &'a self,
        step: Step,
        now: At,
        hold_ms: u64,
        max_tries: u8,
    ) -> BoxFuture<'a, Result<Claimed, Unsure>> {
        Box::pin(async move {
            self.access(|d| {
                let k = key(&step);
                if d.4.iter().any(|row| row.0 == k) {
                    return Claimed::Already;
                }
                let Some(&(true, generation)) = d.0.get(&step.engine) else {
                    return Claimed::No(Refusal::Stopped);
                };
                let basis = sources(&step.basis);
                if let Err(r) = dependencies(d, &k, basis.clone()) {
                    return Claimed::No(r);
                }
                let id = serde_json::to_string(&k).unwrap();
                let (tries, lease) = d.2.entry(id).or_default();
                if let Some((g, _, until, duration, _, _)) = lease.as_ref()
                    && *g == generation
                    && *until > now.0
                    && *until - now.0 <= duration.saturating_mul(2)
                {
                    return Claimed::Held(At(*until));
                }
                d.3 += 1;
                *tries += 1;
                *lease = Some((
                    generation,
                    d.3,
                    now.0.saturating_add(hold_ms),
                    hold_ms,
                    basis,
                    step.seen,
                ));
                let c = Claim::issue(step, generation, d.3);
                if *tries > u64::from(max_tries) {
                    Claimed::GiveUp(c)
                } else {
                    Claimed::Yours(c)
                }
            })
        })
    }

    fn release<'a>(&'a self, claim: Claim) -> BoxFuture<'a, Result<(), Unsure>> {
        Box::pin(async move {
            self.access(|d| {
                let id = serde_json::to_string(&key(claim.step())).unwrap();
                if holds(d, &id, &claim) {
                    let (tries, lease) = d.2.get_mut(&id).unwrap();
                    *tries -= 1;
                    *lease = None;
                }
            })
        })
    }

    fn commit<'a>(&'a self, claim: Claim, p: Proposal) -> BoxFuture<'a, Result<Committed, Unsure>> {
        Box::pin(async move {
            let result = self.access(|d| {
                let s = claim.step();
                if d.0.get(&s.engine) != Some(&(true, claim.generation())) {
                    return Committed::Refused(Refusal::Stopped);
                }
                let k = key(s);
                let id = serde_json::to_string(&k).unwrap();
                if !holds(d, &id, &claim) {
                    return Committed::Refused(Refusal::NotHeld);
                }
                if s.seen
                    .is_some_and(|n| rows(d, &s.engine, &s.owner, n).next().is_some())
                {
                    return Committed::Refused(Refusal::Changed);
                }
                let from = sources(&p.made_from);
                // The stretch guards the write. Only cited lines support the
                // settled memory when a later edit changes the stretch.
                if let Err(reason) = dependencies(d, &k, sources(&s.basis)) {
                    return Committed::Refused(reason);
                }
                let deps = match dependencies(d, &k, from.clone()) {
                    Ok(deps) => deps,
                    Err(r) => return Committed::Refused(r),
                };
                // A proposal may also name a source from the claim at a
                // higher revision. Never commit against the old basis.
                if let Err(reason) = check(d, &sources(&s.basis)) {
                    return Committed::Refused(reason);
                }
                d.2.remove(&id);
                d.4.push((k, p.kind, p.at.0, p.body.0, from, deps));
                let seq = d.4.len() as u64;
                d.1.entry(format!("record:{seq}")).or_insert(Some(1));
                Committed::Written(seq)
            })?;
            if self.pause_after_commit && matches!(result, Committed::Written(_)) {
                super::crash::pause(&self.dir);
            }
            Ok(result)
        })
    }

    fn read<'a>(
        &'a self,
        engine: &'a str,
        owner: &'a Owner,
        after: u64,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<Record>, Unsure>> {
        Box::pin(async move {
            self.access(|d| {
                rows(d, engine, owner, after)
                    .filter_map(|(seq, (k, kind, at, body, from, deps))| {
                        if d.1.get(&format!("record:{seq}")) != Some(&Some(1))
                            || check(d, deps).is_err()
                        {
                            return None;
                        }
                        Some(Record {
                            seq,
                            engine: engine.into(),
                            owner: owner.clone(),
                            key: StepKey(k.4.clone()),
                            proposal: Proposal {
                                kind: kind.clone(),
                                at: At(*at),
                                body: Json(body.clone()),
                                made_from: from
                                    .iter()
                                    .map(|(id, revision)| SourceRef {
                                        id: id.clone(),
                                        revision: *revision,
                                    })
                                    .collect(),
                            },
                        })
                    })
                    .take(limit)
                    .collect()
            })
        })
    }

    fn done<'a>(
        &'a self,
        engine: &'a str,
        owner: &'a Owner,
        after: u64,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<(u64, StepKey)>, Unsure>> {
        Box::pin(async move {
            self.access(|d| {
                rows(d, engine, owner, after)
                    .take(limit)
                    .map(|(seq, (k, ..))| (seq, StepKey(k.4.clone())))
                    .collect()
            })
        })
    }

    fn fallen<'a>(
        &'a self,
        sources: &'a [SourceRef],
    ) -> BoxFuture<'a, Result<Vec<SourceRef>, Unsure>> {
        Box::pin(async move {
            use std::sync::atomic::Ordering::Relaxed;
            self.fallen_calls.fetch_add(1, Relaxed);
            if self.pending_first {
                let mut first = true;
                std::future::poll_fn(|cx| {
                    if std::mem::take(&mut first) {
                        cx.waker().wake_by_ref();
                        std::task::Poll::Pending
                    } else {
                        std::task::Poll::Ready(())
                    }
                })
                .await;
            }
            if self.unavailable.load(Relaxed) {
                return Err(Unsure("source check unavailable".into()));
            }
            self.access(|d| {
                sources
                    .iter()
                    .filter(|s| !standing(d, &s.id))
                    .cloned()
                    .collect()
            })
        })
    }

    fn stop<'a>(&'a self, engine: &'a str) -> BoxFuture<'a, Result<u64, Unsure>> {
        self.set(engine, false)
    }

    fn start<'a>(&'a self, engine: &'a str) -> BoxFuture<'a, Result<u64, Unsure>> {
        self.set(engine, true)
    }
}
