// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use crate::live::Journal;
use psys_outlets::{
    BoxFuture,
    store::{Opened, Writer},
};
use psys_permission::{Decision, Gate, Rules};
use psys_session_journal::tools::{Gone, Pending, Release, Running, Survivors};
use psys_types::{Call, Kind, Owner};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::SeqCst};

type Found = Result<Vec<(usize, Launched)>, StoreError>;

const RUN: RunId = RunId(2);

fn key() -> SessionKey {
    SessionKey {
        owner: Owner::new("app", "person", "agent").unwrap(),
        name: "session".into(),
    }
}

fn owner(name: &str) -> Value {
    json!({"product": "app", "person": "person", "agent": "agent", "name": name})
}

fn act(id: u64) -> Act {
    Act {
        id,
        rev: 1,
        kind: Kind::Read,
    }
}

fn receipt(run: u64, act: u64, pid: u32) -> Launched {
    Launched {
        run: RunId(run),
        act,
        revision: 1,
        identity: Identity {
            pid,
            start_time: 9,
            launch_id: [7; 16],
        },
    }
}

fn launched(name: &str, receipt: &Launched) -> Json {
    Json(json!({"session": owner(name), "launched": receipt, "at": 0}).to_string())
}

fn note(name: &str, run: u64, text: &str) -> Json {
    Json(json!({"session": owner(name), "run": run, "note": text}).to_string())
}

// The scan this index replaced, kept whole as the reference. It parses
// from the first line for every question.
enum Scope<'a> {
    Acts(&'a [Act]),
    Unconfirmed(&'a mut HashSet<usize>),
}

fn fresh(run: RunId, lines: &[Json], mut scope: Scope<'_>) -> Found {
    let owner = owner("session");
    let mut found: Vec<(usize, Launched)> = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        let damaged = || StoreError::Damaged {
            seq: index as u64 + 1,
        };
        let mut entry: Value = serde_json::from_str(&line.0).map_err(|_| damaged())?;
        let Some(raw) = entry.get_mut("launched") else {
            if let Scope::Unconfirmed(watched) = &mut scope
                && entry["session"] == owner
            {
                match entry["note"].as_str() {
                    Some("workers gone") => {
                        found.clear();
                        watched.clear();
                    }
                    Some(note) if note.starts_with("survivor ") => {
                        watched.insert(note["survivor ".len()..].parse().map_err(|_| damaged())?);
                    }
                    Some("parked") => {
                        found.retain(|(i, r)| watched.contains(i) || entry["run"] != r.run.0)
                    }
                    _ => {}
                }
            }
            continue;
        };
        let receipt: Launched = serde_json::from_value(raw.take()).map_err(|_| damaged())?;
        if entry["session"] != owner {
            return Err(damaged());
        }
        if let Scope::Acts(acts) = scope
            && (receipt.run != run
                || !acts
                    .iter()
                    .any(|a| a.id == receipt.act && a.rev == receipt.revision))
        {
            continue;
        }
        found.push((index, receipt));
    }
    Ok(found)
}

fn fresh_open(run: RunId, lines: &[Json]) -> Result<Open, StoreError> {
    let mut watched = HashSet::new();
    fresh(run, lines, Scope::Unconfirmed(&mut watched)).map(|found| (found, watched))
}

fn agree(index: &mut LaunchIndex, run: RunId, lines: &[Json], context: &dyn std::fmt::Debug) {
    let scan = index.scan(&key(), run, lines);
    for acts in [&[act(1)][..], &[act(1), act(2)]] {
        assert_eq!(
            scan.clone().map(|()| index.matching(run, acts)),
            fresh(run, lines, Scope::Acts(acts)),
            "acts {acts:?} after {context:?}"
        );
    }
    assert_eq!(
        index.recovery(scan),
        fresh_open(run, lines),
        "recovery after {context:?}"
    );
}

#[test]
fn every_short_journal_matches_a_fresh_scan_at_each_append() {
    let mut revised = receipt(2, 1, 13);
    revised.revision = 2;
    let kinds = [
        launched("session", &receipt(1, 1, 10)),
        launched("session", &receipt(2, 1, 11)),
        launched("session", &receipt(2, 2, 12)),
        launched("session", &revised),
        note("session", 2, "survivor 0"),
        note("session", 2, "survivor 1"),
        note("session", 1, "parked"),
        note("session", 2, "parked"),
        note("session", 2, "workers gone"),
        // Copied or unrelated lines never settle this session's workers.
        note("other", 2, "workers gone"),
        note("session", 2, "survivor x"),
        launched("other", &receipt(2, 1, 14)),
        Json(r#"{"launched":{"run":2}}"#.into()),
        Json("not json".into()),
    ];
    grow(&kinds, &LaunchIndex::default(), &mut Vec::new(), 4);
}

// Visit each distinct journal once, continuing from its prefix's index.
fn grow(kinds: &[Json], index: &LaunchIndex, lines: &mut Vec<Json>, left: usize) {
    for kind in kinds {
        lines.push(kind.clone());
        let mut next = index.clone();
        agree(&mut next, RUN, lines, &lines);
        if next.scanned < lines.len() {
            // Damage stays at its own line when more lines follow.
            lines.push(kinds[0].clone());
            agree(&mut next, RUN, lines, &lines);
            lines.pop();
        } else if left > 1 {
            grow(kinds, &next, lines, left - 1);
        }
        lines.pop();
    }
}

#[test]
fn scanned_lines_are_never_parsed_again() {
    let mut lines = vec![
        launched("session", &receipt(2, 1, 11)),
        note("session", 2, "survivor 0"),
        launched("session", &receipt(2, 2, 12)),
    ];
    let mut index = LaunchIndex::default();
    index.scan(&key(), RUN, &lines).unwrap();
    let mut expected = lines.clone();
    // Reading any earlier line again would now report damage.
    lines.fill(Json("not json".into()));
    for added in [
        note("session", 2, "parked"),
        launched("session", &receipt(2, 1, 13)),
    ] {
        lines.push(added.clone());
        expected.push(added);
        let scan = index.scan(&key(), RUN, &lines);
        assert_eq!(scan, Ok(()));
        assert_eq!(index.scanned, lines.len());
        assert_eq!(
            index.matching(RUN, &[act(1)]),
            fresh(RUN, &expected, Scope::Acts(&[act(1)])).unwrap()
        );
        assert_eq!(index.recovery(scan), fresh_open(RUN, &expected));
    }
}

#[test]
fn benchmark_incremental_recovery() {
    let key = key();
    let tail = [
        note("session", RUN.0, "survivor 0"),
        note("session", RUN.0, "parked"),
        launched("session", &receipt(RUN.0, 3, 13)),
        launched("session", &receipt(RUN.0, 4, 14)),
    ];
    for prefix in [32, 1_024, 8_192] {
        let mut lines = vec![note("session", RUN.0, "progress"); prefix];
        // Parking must keep the first launch and settle the second.
        lines[0] = launched("session", &receipt(RUN.0, 1, 11));
        lines[prefix - 1] = launched("session", &receipt(RUN.0, 2, 12));
        lines.extend_from_slice(&tail);
        let expected = fresh_open(RUN, &lines).unwrap();

        let measure = |index: &mut LaunchIndex, lines: &[Json]| {
            let before = index.scanned;
            let start = std::time::Instant::now();
            let scan = index.scan(&key, RUN, lines);
            let elapsed = start.elapsed().as_nanos();
            assert_eq!(index.recovery(scan).unwrap(), expected, "prefix {prefix}");
            (index.scanned - before, elapsed)
        };
        let (cold_lines, cold) = measure(&mut LaunchIndex::default(), &lines);
        assert_eq!(cold_lines, lines.len());

        let mut index = LaunchIndex::default();
        index.scan(&key, RUN, &lines[..prefix]).unwrap();
        assert_eq!(index.scanned, prefix);
        // A rescan must fail even if it advances the cursor to the same end.
        lines[..prefix].fill(Json("not json".into()));
        assert_eq!(
            LaunchIndex::default().scan(&key, RUN, &lines),
            Err(StoreError::Damaged { seq: 1 })
        );
        let (new_lines, incremental) = measure(&mut index, &lines);
        assert_eq!(new_lines, tail.len());
        eprintln!(
            "launch_scan prefix={prefix} cold_lines={cold_lines} cold_ns={cold} \
             incremental_lines={new_lines} incremental_ns={incremental}"
        );
    }
}

#[test]
fn a_cached_launch_is_never_reused_for_another_owner_or_a_shorter_journal() {
    let lines = [launched("session", &receipt(2, 1, 11))];
    let mut index = LaunchIndex::default();
    index.scan(&key(), RUN, &lines).unwrap();
    let mut other = key();
    other.owner = Owner::new("app", "another", "agent").unwrap();
    assert_eq!(
        index.scan(&other, RUN, &lines),
        Err(StoreError::Damaged { seq: 1 })
    );
    index.scan(&key(), RUN, &lines).unwrap();
    index.scan(&key(), RUN, &[]).unwrap();
    assert!(index.matching(RUN, &[act(1)]).is_empty());
}

#[test]
fn another_run_rereads_a_journal_whose_tail_was_replaced() {
    let mut lines = vec![
        launched("session", &receipt(1, 1, 10)),
        launched("session", &receipt(1, 2, 11)),
        note("session", 1, "workers gone"),
    ];
    let mut index = LaunchIndex::default();
    agree(&mut index, RunId(1), &lines, &"the first run");
    // Reopening lost the last two lines, then a new worker took a place
    // which the first run had already read.
    lines.truncate(1);
    lines.push(launched("session", &receipt(2, 1, 12)));
    agree(&mut index, RUN, &lines, &"a shorter journal");
    lines.push(note("session", 2, "survivor 1"));
    agree(&mut index, RUN, &lines, &"an equally long journal");
}

#[derive(Default)]
struct Fake {
    gone: AtomicBool,
    pid: AtomicU32,
    asked: AtomicU32,
}

struct Held(Identity);

impl Pending for Held {
    fn identity(&self) -> Identity {
        self.0.clone()
    }
    // The receipt is durable, but delivery of the release is uncertain.
    fn release(self: Box<Self>, _: Release<'_>) -> Option<Box<dyn Running>> {
        None
    }
}

impl Tools for Fake {
    fn launch(&self, _: Begun) -> BoxFuture<'_, Result<Box<dyn Pending>, String>> {
        Box::pin(async {
            let pid = 100 + self.pid.fetch_add(1, SeqCst);
            Ok(Box::new(Held(receipt(2, 0, pid).identity)) as Box<dyn Pending>)
        })
    }
    fn reopen<'a>(&'a self, _: &'a Identity) -> BoxFuture<'a, Reopened> {
        Box::pin(async {
            self.asked.fetch_add(1, SeqCst);
            if self.gone.load(SeqCst) {
                Reopened::Gone
            } else {
                Reopened::CannotTell
            }
        })
    }
    fn survivors<'a>(&'a self, identity: &'a Identity) -> BoxFuture<'a, Survivors> {
        Box::pin(async {
            self.asked.fetch_add(1, SeqCst);
            Some(if self.gone.load(SeqCst) {
                vec![]
            } else {
                vec![(identity.pid, "sh".into())]
            })
        })
    }
    fn check<'a>(&'a self, act: Gone<'a>) -> BoxFuture<'a, Effect> {
        assert_eq!(act.receipt().run, RUN);
        Box::pin(async { Effect::Happened })
    }
}

impl Rules for Fake {
    fn may(&self, _: &SessionKey, _: &Call, _: bool) -> Option<bool> {
        Some(true)
    }
}

struct Saved(Vec<Json>);

impl Store for Saved {
    fn open(&self, key: SessionKey) -> BoxFuture<'_, Result<Opened, StoreError>> {
        Box::pin(async {
            Ok(Opened {
                writer: Writer::issue(key, 1),
                lines: self.0.clone(),
                torn: false,
            })
        })
    }
    fn append<'a>(
        &'a self,
        _: &'a mut Writer,
        _: u64,
        _: &'a [Json],
    ) -> BoxFuture<'a, Result<u64, StoreError>> {
        unreachable!("the opening batch stays staged in Journal")
    }
}

async fn open(lines: Vec<Json>) -> (Gate, Session<Journal>) {
    let gate = Gate::new(Box::new(Fake::default()));
    let session = Session::open(key(), RUN, &gate, Journal::new(Saved(lines)))
        .await
        .unwrap();
    (gate, session)
}

async fn launch(gate: &Gate, session: &mut Session<Journal>, workers: &mut Workers, act: Act) {
    let call = Call {
        act,
        tool: "read".into(),
        args: "{}".into(),
    };
    let Decision::Allowed(token) = gate.decide(&key(), RUN, call, None) else {
        panic!("expected permission")
    };
    let begun = session.begin(vec![token]).await.unwrap().pop().unwrap();
    assert!(matches!(
        workers
            .launch(
                session,
                begun,
                &crate::RunHealth::new([]),
                &Default::default(),
                None,
                None,
            )
            .await,
        Err(LaunchError::Unknown(_))
    ));
}

fn last(session: &Session<Journal>) -> Value {
    serde_json::from_str(&session.read().last().unwrap().0).unwrap()
}

#[tokio::test]
async fn workers_reuse_one_index_from_launch_to_recovery() {
    let old = receipt(1, 1, 10);
    let (gate, mut session) = open(vec![
        launched("session", &old),
        note("session", 1, "survivor 0"),
        launched("session", &receipt(1, 2, 11)),
        note("session", 1, "parked"),
    ])
    .await;
    let fake = Arc::new(Fake::default());
    let mut workers = Workers::new(fake.clone(), None);

    // The park settled the second launch, but not the watched survivor.
    let left = settle(&mut session, &[], Some(&mut workers), false).await;
    assert_eq!(left, Ok(vec![old]));
    assert_eq!(workers.launches.scanned, 4);
    assert_eq!(session.read().len(), 4);

    launch(&gate, &mut session, &mut workers, act(1)).await;
    let index = session.read().len() - 1;
    workers
        .guard_unconfirmed(&mut session, &[act(1)])
        .await
        .unwrap();
    assert_eq!(last(&session)["note"], format!("survivor {index}"));
    assert!(workers.uncertain.is_empty());
    assert_eq!(workers.left.receipts().len(), 2);
    // The mark written by the guard itself is read by the next query.
    assert_eq!(workers.launches.scanned, index + 1);

    launch(&gate, &mut session, &mut workers, act(2)).await;
    assert_eq!(workers.reconcile(&session, &[act(2)]).await, Ok(false));
    assert_eq!(workers.uncertain.len(), 1);
    agree(&mut workers.launches, RUN, session.read(), &"reconcile");
    fake.gone.store(true, SeqCst);
    assert_eq!(workers.reconcile(&session, &[act(2)]).await, Ok(true));

    let effect = workers.check(&mut session, act(2)).await;
    assert_eq!(effect, Ok(Effect::Happened));
    let effect = workers.check(&mut session, act(9)).await;
    assert_eq!(effect, Ok(Effect::DidNotHappen));

    let left = settle(&mut session, &[], Some(&mut workers), false).await;
    assert_eq!(left, Ok(vec![]));
    assert_eq!(last(&session)["note"], "workers gone");
    agree(&mut workers.launches, RUN, session.read(), &"settle");
    // Settled launches are not asked about or recorded a second time.
    let (lines, asked) = (session.read().len(), fake.asked.load(SeqCst));
    let left = settle(&mut session, &[], Some(&mut workers), false).await;
    assert_eq!(left, Ok(vec![]));
    assert_eq!(session.read().len(), lines);
    assert_eq!(fake.asked.load(SeqCst), asked);
}

#[tokio::test]
async fn damage_repeats_at_its_line_before_any_adapter_call() {
    let damaged = |seq| StoreError::Damaged { seq };
    let (_, mut session) = open(vec![
        launched("session", &receipt(2, 1, 10)),
        launched("other", &receipt(2, 1, 11)),
    ])
    .await;
    let fake = Arc::new(Fake::default());
    let mut workers = Workers::new(fake.clone(), None);
    for _ in 0..2 {
        let reconciled = workers.reconcile(&session, &[act(1)]).await;
        assert_eq!(reconciled, Err(damaged(2)));
        let checked = workers.check(&mut session, act(1)).await;
        assert_eq!(checked, Err(damaged(2)));
        let guarded = workers.guard_unconfirmed(&mut session, &[act(1)]).await;
        assert_eq!(guarded, Err(damaged(2).into()));
        let settled = settle(&mut session, &[], Some(&mut workers), false).await;
        assert_eq!(settled, Err(damaged(2).into()));
    }
    assert!(!workers.unconfirmed());

    // Only recovery reads survivor marks.
    let (_, mut session) = open(vec![note("session", 2, "survivor x")]).await;
    let mut workers = Workers::new(fake.clone(), None);
    for _ in 0..2 {
        assert_eq!(workers.reconcile(&session, &[act(1)]).await, Ok(true));
        let settled = settle(&mut session, &[], Some(&mut workers), false).await;
        assert_eq!(settled, Err(damaged(1).into()));
    }
    assert_eq!(fake.asked.load(SeqCst), 0);

    // An open launch without an adapter is still found and refused.
    let (_, mut session) = open(vec![launched("session", &receipt(2, 1, 10))]).await;
    let settled = settle(&mut session, &[], None, false).await;
    assert_eq!(
        settled,
        Err(super::super::Error::Invalid("missing recovery adapter"))
    );
}
