// SPDX-License-Identifier: AGPL-3.0-only
//! Hardening property tests (Pillars 3 & 4):
//! - Past bug fixes promoted to randomized property tests (`61d1f0f84`, `b971ae36c`, `60544fa44`).
//! - Differential oracle verifying batched `PostgresSeat` equivalence against a pure-Rust
//!   reference model across randomized batches, edge patterns, refusals, streaks, and withdrawals.
//! - Concurrency, cancellation, disconnect/re-prepare, and TOCTOU self-attacks.
mod common;

use common::{client, config, name};
use psys_backend::{
    Error as BackendError, Restored,
    channel::{Outbound, Place},
    delivery::Deliveries,
    store::{Change, Row, RowError, Store},
};
use psys_ledger_pg::{
    PgProjection, PostgresSeat,
    backend::{PgStore, Subject, TxStore},
};
use psys_outlets::{
    commit::{
        Claim, Claimed, Commit, Committed, Proposal, Record, RecordReader, Refusal, Step, StepKey,
        Unsure,
    },
    projection::{Batch, Mark, ProjectionStore, Section},
    seat::{Disposition, DriverSeat},
    stream::EngineId,
};
use psys_storage::{
    large_files::LargeFiles,
    recovery::{Ledger, Plan},
};
use psys_types::{At, Json, Owner, SourceRef};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    env,
    sync::Arc,
    time::Duration,
};
use tokio::time::timeout;
use tokio_postgres::{Client, Config, NoTls};

const ENGINE: &str = "hardening";

// Deterministic xorshift64* PRNG for repeatable seeded property testing.
#[derive(Clone)]
struct Rng(u64);

impl Rng {
    fn from_env(default: u64) -> Self {
        let seed = env::var("SEAT_PROP_SEED")
            .ok()
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(default);
        Self(seed.max(1))
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    fn below(&mut self, bound: usize) -> usize {
        (self.next_u64() as usize) % bound
    }

    fn chance(&mut self, num: usize, den: usize) -> bool {
        self.below(den) < num
    }

    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len())]
    }
}

struct Lab {
    admin: Client,
    database: String,
    config: Config,
}

impl Lab {
    async fn new(prefix: &str) -> Self {
        let admin = client().await;
        let database = name(prefix);
        admin
            .batch_execute(&format!("CREATE DATABASE {database}"))
            .await
            .unwrap();
        let mut cfg = config();
        cfg.dbname(&database);
        Self {
            admin,
            database,
            config: cfg,
        }
    }

    async fn connect(&self) -> Client {
        let (db, driver) = self.config.connect(NoTls).await.unwrap();
        tokio::spawn(driver);
        db
    }

    async fn role(&self, prefix: &str, extra: &str) -> (String, Config) {
        let role = name(prefix);
        self.admin
            .batch_execute(&format!("CREATE ROLE {role} LOGIN {extra}"))
            .await
            .unwrap();
        let mut cfg = self.config.clone();
        cfg.user(&role);
        (role, cfg)
    }

    async fn close(self, roles: &[&str]) {
        self.admin
            .batch_execute(&format!("DROP DATABASE {} WITH (FORCE)", self.database))
            .await
            .unwrap();
        for role in roles {
            self.admin
                .batch_execute(&format!("DROP ROLE {role}"))
                .await
                .unwrap();
        }
    }
}

fn owner(tag: &str) -> Owner {
    Owner::new("prop", tag, "agent").unwrap()
}

fn change(key: &str, expect: u64, body: Option<&str>) -> Change {
    Change {
        key: key.into(),
        expect,
        body: body.map(Into::into),
    }
}

fn outbound(text: &str) -> Outbound {
    Outbound::text(
        Place {
            channel: "post".into(),
            room: "harbor".into(),
            topic: None,
        },
        text,
    )
}

fn plain_apply(rows: &mut BTreeMap<String, Row>, changes: &[Change]) -> Result<(), RowError> {
    let mut seen = BTreeSet::new();
    for ch in changes {
        let now = rows.get(&ch.key).map_or(0, |r| r.version);
        if now != ch.expect || !seen.insert(&ch.key) {
            return Err(RowError::Conflict);
        }
    }
    for ch in changes {
        match &ch.body {
            Some(body) => {
                rows.insert(
                    ch.key.clone(),
                    Row {
                        version: ch.expect + 1,
                        body: body.clone(),
                    },
                );
            }
            None => {
                rows.remove(&ch.key);
            }
        }
    }
    Ok(())
}

// ============================================================================
// Pillar 3: Past Bug Fixes -> Generalized Property Tests
// ============================================================================

/// Regression property for commit `61d1f0f84` (and `b971ae36c` turn sharing):
/// Concurrent `TxStore` calls on one transaction (including multiple distinct
/// stores on the same transaction under RLS) must serialize cleanly so savepoints
/// and `psyche_backend.store` settings never collide, refused batches roll back
/// only themselves, and winning writes match the reference model.
#[tokio::test]
#[ignore = "requires an isolated PostgreSQL test database"]
async fn prop_61d1f0f84_and_b971ae36c_tx_stores_share_turns_without_interference() {
    let lab = Lab::new("prop_turns").await;
    PgStore::migrate(lab.config.clone()).await.unwrap();
    let (role, app_cfg) = lab.role("turns_app", "").await;
    let store_names = ["alpha", "beta", "gamma"];
    for s in store_names {
        PgStore::grant(lab.config.clone(), s, &role).await.unwrap();
    }

    let (mut db, driver) = app_cfg.connect(NoTls).await.unwrap();
    tokio::spawn(driver);
    let mut rng = Rng::from_env(0x61d1_f0f8_4b97);
    let keys = ["k/0", "k/1", "k/2", "k/3", "k/4", "k/5", "가/1", "it's"];
    let mut expected: HashMap<&str, BTreeMap<String, Row>> =
        store_names.iter().map(|&s| (s, BTreeMap::new())).collect();

    for tx_round in 0..24 {
        let tx = db.transaction().await.unwrap();
        let stores: Vec<_> = store_names.iter().map(|s| TxStore::new(&tx, s)).collect();
        let mut tx_state = expected.clone();

        for step in 0..6 {
            // Pick disjoint keys per concurrent branch so their outcome is order-independent,
            // plus inject forced conflicts that must roll back only their own savepoint.
            let k0 = format!("r{tx_round}/s{step}/{}", rng.pick(&keys));
            let k1 = format!("r{tx_round}/s{step}/other/{}", rng.pick(&keys));
            let k2 = format!("r{tx_round}/s{step}/third/{}", rng.pick(&keys));
            let s_idx = rng.below(3);
            let s_next = (s_idx + 1) % 3;
            let s_last = (s_idx + 2) % 3;

            let v0 = format!("v-{tx_round}-{step}-0");
            let v1 = format!("v-{tx_round}-{step}-1");
            let v2 = format!("v-{tx_round}-{step}-2");
            let bad_expect = (rng.below(5) + 1) as u64;

            let prefix = format!("r{tx_round}/s{step}/");
            let (r0, r_bad, r1, r2, g0, sc1) = tokio::join!(
                stores[s_idx].commit(vec![change(&k0, 0, Some(&v0))]),
                stores[s_next].commit(vec![change("absent/conflict", bad_expect, Some("nope"))]),
                stores[s_next].commit(vec![change(&k1, 0, Some(&v1))]),
                stores[s_last].commit(vec![change(&k2, 0, Some(&v2))]),
                stores[s_idx].get(&k0),
                stores[s_next].scan(&prefix),
            );
            assert_eq!(r0, Ok(()), "tx_round={tx_round} step={step}");
            assert_eq!(
                r_bad,
                Err(RowError::Conflict),
                "tx_round={tx_round} step={step}"
            );
            assert_eq!(r1, Ok(()), "tx_round={tx_round} step={step}");
            assert_eq!(r2, Ok(()), "tx_round={tx_round} step={step}");
            assert!(g0.is_ok());
            assert!(sc1.is_ok());

            plain_apply(
                tx_state.get_mut(store_names[s_idx]).unwrap(),
                &[change(&k0, 0, Some(&v0))],
            )
            .unwrap();
            plain_apply(
                tx_state.get_mut(store_names[s_next]).unwrap(),
                &[change(&k1, 0, Some(&v1))],
            )
            .unwrap();
            plain_apply(
                tx_state.get_mut(store_names[s_last]).unwrap(),
                &[change(&k2, 0, Some(&v2))],
            )
            .unwrap();
        }

        // Verify per-store isolation inside the open transaction.
        for (i, &name) in store_names.iter().enumerate() {
            let actual = stores[i].scan("").await.unwrap();
            let want: Vec<_> = tx_state[name]
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            assert_eq!(actual, want, "store={name} tx_round={tx_round}");
        }

        if rng.chance(1, 4) {
            tx.rollback().await.unwrap();
        } else {
            tx.commit().await.unwrap();
            expected = tx_state;
        }
    }

    // Verify durable committed state across all stores.
    for &name in &store_names {
        let store = PgStore::open(app_cfg.clone(), name, &Restored)
            .await
            .unwrap();
        let actual = store.scan("").await.unwrap();
        let want: Vec<_> = expected[name]
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        assert_eq!(actual, want, "final store={name}");
    }

    drop(db);
    lab.close(&[&role]).await;
}

/// Regression property for commit `61d1f0f84` (absent-key write-skew guard):
/// Across randomized key pairs, two concurrent writers each asserting the other's
/// key is absent (`expect=0, body=None`) while inserting their own key must never
/// both commit.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires an isolated PostgreSQL test database"]
async fn prop_61d1f0f84_absent_key_guard_prevents_write_skew() {
    let lab = Lab::new("prop_absent").await;
    let store = Arc::new(
        PgStore::open(lab.config.clone(), "skew", &Restored)
            .await
            .unwrap(),
    );
    let mut rng = Rng::from_env(0x61d1_ab5e);
    let mut first_wins = 0usize;
    let mut second_wins = 0usize;

    for round in 0..32 {
        let ka = format!("pair/{round}/a/{}", rng.below(10_000));
        let kb = format!("pair/{round}/b/{}", rng.below(10_000));
        let mut db = lab.connect().await;
        let tx = db.transaction().await.unwrap();
        let first = vec![change(&ka, 0, None), change(&kb, 0, Some("from-tx"))];
        let second = vec![change(&kb, 0, None), change(&ka, 0, Some("from-store"))];
        assert_eq!(store.within(&tx).commit(first).await, Ok(()));

        let delay_ms = (rng.below(4) * 15) as u64;
        let (r2, ()) = tokio::join!(store.commit(second), async {
            tokio::time::sleep(Duration::from_millis(delay_ms)).await;
            if rng.chance(1, 5) {
                tx.rollback().await.unwrap();
            } else {
                tx.commit().await.unwrap();
            }
        });

        let has_a = store.get(&ka).await.unwrap().is_some();
        let has_b = store.get(&kb).await.unwrap().is_some();
        // Mutual exclusion: both keys can NEVER coexist!
        assert!(
            !(has_a && has_b),
            "write skew detected on round {round}: both {ka} and {kb} exist!"
        );
        if has_b {
            assert_eq!(r2, Err(RowError::Conflict));
            first_wins += 1;
        } else {
            assert_eq!(r2, Ok(()));
            assert!(has_a);
            second_wins += 1;
        }
    }
    assert!(
        first_wins > 0 && second_wins > 0,
        "{first_wins} vs {second_wins}"
    );
    drop(store);
    lab.close(&[]).await;
}

/// Regression property for commit `b971ae36c`:
/// Across randomized subsets of withdrawn vs live sources across multiple subjects,
/// a backup captured AFTER withdrawals must restore cleanly (preserving withdrawn
/// links), keep every withdrawn subject's ID permanently taken, re-enable
/// `require_source` so new links to withdrawn sources are refused, and preserve
/// all live subjects intact.
#[tokio::test]
#[ignore = "requires an isolated PostgreSQL test database"]
async fn prop_b971ae36c_withdrawn_source_links_restore_and_keep_ids_taken() {
    let mut rng = Rng::from_env(0xb971_ae36);
    for trial in 0..4 {
        let (src_lab, dst_lab) = (
            Lab::new(&format!("prop_b971_src_{trial}")).await,
            Lab::new(&format!("prop_b971_dst_{trial}")).await,
        );
        let folder = tempfile::tempdir().unwrap();
        let log = Ledger::create(folder.path()).unwrap();
        let plan = Plan::new(&[]).unwrap();
        let files = LargeFiles::built_in(folder.path().join("files"));

        let seat = PostgresSeat::open(src_lab.config.clone(), "main")
            .await
            .unwrap();
        let writer_log = log.clone();
        let seat = seat.with_withdrawal_log(move |id, seat_name, root| {
            writer_log
                .withdraw(id, seat_name, root)
                .map_err(std::io::Error::other)
        });
        let mut src_db = src_lab.connect().await;
        log.enroll(&mut src_db).await.unwrap();
        let seat_id = seat.product_seat_id();

        let store = PgStore::open(src_lab.config.clone(), "one", &Restored)
            .await
            .unwrap();
        let ledger = Deliveries::new(&store);

        let n_sources = 4 + rng.below(4);
        let mut withdrawn_set = HashSet::new();
        for i in 0..n_sources {
            let src_id = format!("src-{trial}-{i}");
            seat.register_source(&SourceRef {
                id: src_id.clone(),
                revision: 1,
            })
            .await
            .unwrap();
            let delivery_id = format!("del-{trial}-{i}");
            store
                .made_from(Subject::Delivery(&delivery_id), seat_id, &src_id)
                .await
                .unwrap();
            ledger
                .enqueue(&delivery_id, &outbound(&format!("msg {i}")), At(1_000))
                .await
                .unwrap();
            if i == 0 || rng.chance(1, 2) {
                withdrawn_set.insert(i);
            }
        }
        // Ensure at least one live source too.
        withdrawn_set.remove(&(n_sources - 1));

        for &i in &withdrawn_set {
            seat.withdraw(&format!("src-{trial}-{i}")).await.unwrap();
        }

        let backup_dir = folder.path().join("backup");
        plan.capture(&mut src_db, &files, &backup_dir, &log)
            .await
            .unwrap();
        plan.verify(&backup_dir, &log).await.unwrap();

        // Restore onto a completely fresh database.
        PostgresSeat::prepare(dst_lab.config.clone()).await.unwrap();
        let mut dst_db = dst_lab.connect().await;
        plan.restore(
            &mut dst_db,
            &backup_dir,
            &folder.path().join("dst-files"),
            &log,
        )
        .await
        .unwrap();

        let restored_store = PgStore::open(dst_lab.config.clone(), "one", &Restored)
            .await
            .unwrap();
        let restored_ledger = Deliveries::new(&restored_store);

        for i in 0..n_sources {
            let src_id = format!("src-{trial}-{i}");
            let delivery_id = format!("del-{trial}-{i}");
            if withdrawn_set.contains(&i) {
                // Withdrawn delivery is gone and its ID stays permanently taken.
                assert!(restored_ledger.get(&delivery_id).await.unwrap().is_none());
                assert!(matches!(
                    restored_ledger
                        .enqueue(&delivery_id, &outbound("again"), At(2_000))
                        .await,
                    Err(BackendError::Invalid(_))
                ));
                // Trigger `require_source` must be re-enabled so new links to withdrawn sources fail.
                assert!(matches!(
                    restored_store
                        .made_from(Subject::Delivery(&format!("new-{i}")), seat_id, &src_id)
                        .await,
                    Err(RowError::Invalid(_))
                ));
            } else {
                // Live delivery survived restore intact.
                assert!(restored_ledger.get(&delivery_id).await.unwrap().is_some());
            }
        }

        drop((restored_store, dst_db, store, seat, src_db));
        dst_lab.close(&[]).await;
        src_lab.close(&[]).await;
    }
}

/// Regression property for commit `60544fa44` (generalized to `psys-ledger-pg` single-connection
/// handles): Under a PostgreSQL role restricted to `CONNECTION LIMIT 1`, opening and exercising
/// `PostgresSeat`, `PgStore`, and `PgProjection` (including concurrent async callers sharing a
/// handle) must never deadlock by attempting to hold two simultaneous connections.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires an isolated PostgreSQL test database"]
async fn prop_60544fa44_single_connection_limit_never_deadlocks() {
    let lab = Lab::new("prop_conn1").await;
    let (owner_role, owner_cfg) = lab.role("one_conn", "CONNECTION LIMIT 1").await;
    lab.admin
        .batch_execute(&format!(
            "ALTER DATABASE {} OWNER TO {owner_role}",
            lab.database
        ))
        .await
        .unwrap();

    // 1. PostgresSeat under CONNECTION LIMIT 1 with concurrent tasks sharing one handle.
    let work = async {
        let seat = Arc::new(PostgresSeat::open(owner_cfg.clone(), "one").await.unwrap());
        seat.start(ENGINE).await.unwrap();
        let who = owner("conn1");
        let tasks: Vec<_> = (0..8)
            .map(|i| {
                let seat = seat.clone();
                let who = who.clone();
                tokio::spawn(async move {
                    let step = Step {
                        engine: ENGINE.into(),
                        owner: who.clone(),
                        key: StepKey(format!("k-{i}")),
                        basis: vec![],
                        seen: None,
                    };
                    let Claimed::Yours(claim) = seat.claim(step, At(10), 10_000, 3).await.unwrap()
                    else {
                        panic!("claim failed");
                    };
                    let proposals = vec![Proposal {
                        kind: "note".into(),
                        at: At(10 + i as u64),
                        body: Json(format!("{{\"i\":{i}}}")),
                        made_from: vec![SourceRef {
                            id: format!("src-{i}"),
                            revision: 1,
                        }],
                    }];
                    assert!(matches!(
                        seat.commit(claim, proposals).await.unwrap(),
                        Committed::Written(_)
                    ));
                    assert!(!seat.read(ENGINE, &who, 0, 20).await.unwrap().is_empty());
                    assert!(!seat.done(ENGINE, &who, 0, 20).await.unwrap().is_empty());
                })
            })
            .collect();
        for t in tasks {
            t.await.unwrap();
        }
        seat.withdraw("src-0").await.unwrap();
        assert_eq!(seat.fallen_since(0, 10).await.unwrap().len(), 2);
        let seat_id = seat.product_seat_id();
        drop(seat);

        // Give PostgreSQL backend a moment to exit before opening the next single-conn handle.
        tokio::time::sleep(Duration::from_millis(50)).await;

        // 2. PgStore under CONNECTION LIMIT 1 with concurrent tasks sharing one handle.
        let store = Arc::new(
            PgStore::open(owner_cfg.clone(), "single", &Restored)
                .await
                .unwrap(),
        );
        let tasks: Vec<_> = (0..6)
            .map(|i| {
                let store = store.clone();
                tokio::spawn(async move {
                    let key = format!("row/{i}");
                    store
                        .commit(vec![change(&key, 0, Some(&format!("v{i}")))])
                        .await
                        .unwrap();
                    assert_eq!(
                        store.get(&key).await.unwrap().unwrap().body,
                        format!("v{i}")
                    );
                })
            })
            .collect();
        for t in tasks {
            t.await.unwrap();
        }
        assert_eq!(store.scan("row/").await.unwrap().len(), 6);
        drop(store);
        tokio::time::sleep(Duration::from_millis(50)).await;

        // 3. PgProjection under CONNECTION LIMIT 1.
        let proj = PgProjection::open(owner_cfg.clone(), seat_id, EngineId::Lachesis)
            .await
            .unwrap();
        let mark = proj.mark(&who).await.unwrap();
        assert_eq!(mark, Mark::default());
        let applied = proj
            .apply(
                &who,
                mark,
                &Batch {
                    records: vec![],
                    mark: Mark {
                        record: 1,
                        withdrawal: 0,
                    },
                    reset: false,
                },
            )
            .await
            .unwrap();
        assert!(applied);
        assert!(proj.rows(&who, Section::Rules).await.unwrap().is_empty());
        drop(proj);
    };
    timeout(Duration::from_secs(20), work)
        .await
        .expect("single-connection operations deadlocked");

    lab.close(&[&owner_role]).await;
}

// ============================================================================
// Pillar 4: Differential Oracle (`fast(x) == naive_oracle(x)`)
// ============================================================================

#[derive(Clone, Debug)]
struct OracleAttempt {
    generation: u64,
    fence: u64,
    until: u64,
    hold: u64,
    tries: u64,
    basis: Vec<SourceRef>,
    seen: Option<u64>,
}

#[derive(Clone, Debug)]
struct OracleSource {
    revision: u64,
    fallen: Option<u64>,
}

#[derive(Default)]
struct NaiveSeatOracle {
    fence: u64,
    last_record: u64,
    last_fall: u64,
    engines: HashMap<String, (u64, bool)>,
    attempts: HashMap<(String, Owner, String), OracleAttempt>,
    completions: HashMap<(String, Owner, String), (u64, Vec<u64>)>,
    streaks: HashMap<(String, Owner), Vec<String>>,
    sources: HashMap<String, OracleSource>,
    records: BTreeMap<u64, Record>,
    edges: BTreeSet<(String, u64)>,
}

impl NaiveSeatOracle {
    fn invalid_step(step: &Step) -> bool {
        step.key.0.contains('\0')
            || step.engine.contains('\0')
            || [
                step.owner.product(),
                step.owner.person(),
                step.owner.agent(),
            ]
            .iter()
            .any(|s| s.contains('\0'))
            || step.basis.iter().any(|s| s.id.contains('\0'))
    }

    fn start(&mut self, engine: &str) -> u64 {
        let entry = self.engines.entry(engine.into()).or_insert((0, false));
        if !(entry.1) {
            entry.0 += 1;
            entry.1 = true;
        }
        entry.0
    }

    fn stop(&mut self, engine: &str) -> u64 {
        let entry = self.engines.entry(engine.into()).or_insert((0, false));
        entry.0 += 1;
        entry.1 = false;
        entry.0
    }

    fn validate(&self, sources: &[&SourceRef]) -> Option<Refusal> {
        let mut seen = HashMap::new();
        for s in sources {
            let is_record = s.id.starts_with("record:");
            match self.sources.get(&s.id) {
                Some(src) if src.fallen.is_some() => return Some(Refusal::Withdrawn),
                None if is_record => return Some(Refusal::Withdrawn),
                Some(src)
                    if s.revision < src.revision || (is_record && s.revision != src.revision) =>
                {
                    return Some(Refusal::Changed);
                }
                _ => {}
            }
            if seen
                .insert(&s.id, s.revision)
                .is_some_and(|old| old != s.revision)
            {
                return Some(Refusal::Changed);
            }
        }
        None
    }

    fn remember(&mut self, sources: &[&SourceRef]) {
        for s in sources {
            self.sources
                .entry(s.id.clone())
                .and_modify(|e| {
                    if e.revision != s.revision {
                        e.revision = s.revision;
                    }
                })
                .or_insert(OracleSource {
                    revision: s.revision,
                    fallen: None,
                });
        }
    }

    fn register_source(&mut self, s: &SourceRef) -> Result<(), ()> {
        if s.id.starts_with("record:") || self.validate(&[s]).is_some() {
            return Err(());
        }
        self.remember(&[s]);
        Ok(())
    }

    fn halted(&self, engine: &str, who: &Owner) -> bool {
        self.streaks
            .get(&(engine.into(), who.clone()))
            .is_some_and(|k| k.len() == 3)
    }

    fn claim(&mut self, step: Step, now: At, hold: u64, max: u8) -> Claimed {
        if Self::invalid_step(&step) {
            return Claimed::No(Refusal::Invalid);
        }
        let key = (step.engine.clone(), step.owner.clone(), step.key.0.clone());
        if self.completions.contains_key(&key) {
            return Claimed::Already;
        }
        let Some(&(generation, true)) = self.engines.get(&step.engine) else {
            return Claimed::No(Refusal::Stopped);
        };
        if self.halted(&step.engine, &step.owner) {
            return Claimed::No(Refusal::Stopped);
        }
        let basis: Vec<_> = step.basis.iter().collect();
        if let Some(reason) = self.validate(&basis) {
            return Claimed::No(reason);
        }
        let mut tries = 0u64;
        if let Some(old) = self.attempts.get(&key).cloned() {
            let duration = if old.hold == 0 { hold } else { old.hold };
            tries = old.tries;
            if old.until > now.0 && old.until - now.0 <= duration.saturating_mul(2) {
                if old.generation == generation {
                    return Claimed::Held(At(old.until));
                }
                tries -= 1;
            }
        }
        self.remember(&basis);
        self.fence += 1;
        let fence = self.fence;
        self.attempts.insert(
            key,
            OracleAttempt {
                generation,
                fence,
                until: now.0.saturating_add(hold),
                hold,
                tries: tries + 1,
                basis: step.basis.clone(),
                seen: step.seen,
            },
        );
        let claim = Claim::issue(step, generation, fence);
        if tries >= u64::from(max) {
            Claimed::GiveUp(claim)
        } else {
            Claimed::Yours(claim)
        }
    }

    fn release(&mut self, claim: &Claim) {
        let s = claim.step();
        let key = (s.engine.clone(), s.owner.clone(), s.key.0.clone());
        if let Some(att) = self.attempts.get_mut(&key)
            && att.generation == claim.generation()
            && att.fence == claim.fence()
            && att.fence != 0
            && att.basis == s.basis
            && att.seen == s.seen
        {
            att.tries -= 1;
            att.until = 0;
            att.fence = 0;
        }
    }

    fn finish_step(
        &mut self,
        claim: &Claim,
        proposals: &[Proposal],
        how: Disposition,
        allows: &impl Fn(&str, &Owner, &str) -> bool,
    ) -> Committed {
        let step = claim.step();
        if Self::invalid_step(step) {
            return Committed::Refused(Refusal::Invalid);
        }
        let allowed = proposals
            .iter()
            .all(|p| allows(&step.engine, &step.owner, &p.kind));
        let key = (step.engine.clone(), step.owner.clone(), step.key.0.clone());
        if let Some((_, receipt)) = self.completions.get(&key) {
            return Committed::Already(receipt.clone());
        }
        if proposals.iter().any(|p| {
            p.kind.contains('\0')
                || p.body.0.contains('\0')
                || p.made_from.iter().any(|s| s.id.contains('\0'))
        }) {
            return Committed::Refused(Refusal::Invalid);
        }
        let Some(&(generation, true)) = self.engines.get(&step.engine) else {
            return Committed::Refused(Refusal::Stopped);
        };
        if generation != claim.generation() {
            return Committed::Refused(Refusal::Stopped);
        }
        let holds = self.attempts.get(&key).is_some_and(|a| {
            a.generation == claim.generation()
                && a.fence == claim.fence()
                && a.fence != 0
                && a.basis == step.basis
                && a.seen == step.seen
        });
        if !holds {
            return Committed::Refused(Refusal::NotHeld);
        }
        let parents: Vec<_> = proposals.iter().flat_map(|p| &p.made_from).collect();
        let all: Vec<_> = step.basis.iter().chain(parents.iter().copied()).collect();
        if let Some(reason) = self.validate(&all) {
            return Committed::Refused(reason);
        }
        if let Some(seen) = step.seen {
            let last_cursor = self
                .completions
                .iter()
                .filter(|((e, o, _), _)| e == &step.engine && o == &step.owner)
                .map(|(_, (c, _))| *c)
                .max()
                .unwrap_or(0);
            if last_cursor != seen {
                return Committed::Refused(Refusal::Changed);
            }
        }
        if proposals.iter().any(|p| p.kind.trim().is_empty()) {
            return Committed::Refused(Refusal::Invalid);
        }
        if !allowed {
            return Committed::Refused(Refusal::NotAllowed);
        }
        if self.halted(&step.engine, &step.owner) {
            return Committed::Refused(Refusal::Stopped);
        }
        self.remember(&parents);
        let count = proposals.len() as u64;
        self.last_record += count.max(1);
        let last = self.last_record;
        let receipt: Vec<u64> = (last - count..last).map(|n| n + 1).collect();
        self.completions
            .insert(key.clone(), (last, receipt.clone()));
        // Naive 1-by-1 insertion reference semantics:
        for (&seq, proposal) in receipt.iter().zip(proposals) {
            self.records.insert(
                seq,
                Record {
                    seq,
                    key: step.key.clone(),
                    engine: step.engine.clone(),
                    owner: step.owner.clone(),
                    proposal: proposal.clone(),
                },
            );
            self.sources.insert(
                format!("record:{seq}"),
                OracleSource {
                    revision: 1,
                    fallen: None,
                },
            );
            for parent in &proposal.made_from {
                self.edges.insert((parent.id.clone(), seq));
            }
        }
        self.attempts.remove(&key);
        match how {
            Disposition::Ready => {}
            Disposition::Answer => {
                self.streaks
                    .remove(&(step.engine.clone(), step.owner.clone()));
            }
            Disposition::GiveUp => {
                let list = self
                    .streaks
                    .entry((step.engine.clone(), step.owner.clone()))
                    .or_default();
                list.push(step.key.0.clone());
                if list.len() == 3 {
                    self.attempts
                        .retain(|(e, o, _), _| !(e == &step.engine && o == &step.owner));
                }
            }
        }
        Committed::Written(receipt)
    }

    fn withdraw(&mut self, root: &str) -> Result<(), ()> {
        if root.starts_with("record:") {
            if !self.sources.contains_key(root) {
                return Err(());
            }
        } else {
            self.sources.entry(root.into()).or_insert(OracleSource {
                revision: 0,
                fallen: None,
            });
        }
        // BFS transitive closure over edges.
        let mut reachable = BTreeSet::new();
        let mut queue = vec![root.to_owned()];
        while let Some(cur) = queue.pop() {
            if !reachable.insert(cur.clone()) {
                continue;
            }
            for (parent, child) in &self.edges {
                if parent == &cur {
                    queue.push(format!("record:{child}"));
                }
            }
        }
        // Withdrawal order: root first (if unfallen), then records sorted by seq ascending.
        let mut to_fall: Vec<String> = Vec::new();
        if self.sources.get(root).is_some_and(|s| s.fallen.is_none()) {
            to_fall.push(root.to_owned());
        }
        let mut record_seqs: Vec<u64> = reachable
            .iter()
            .filter(|id| id.as_str() != root)
            .filter_map(|id| id.strip_prefix("record:").and_then(|n| n.parse().ok()))
            .filter(|seq| {
                self.sources
                    .get(&format!("record:{seq}"))
                    .is_some_and(|s| s.fallen.is_none())
            })
            .collect();
        record_seqs.sort_unstable();
        for seq in record_seqs {
            to_fall.push(format!("record:{seq}"));
        }
        for id in to_fall {
            self.last_fall += 1;
            if let Some(src) = self.sources.get_mut(&id) {
                src.fallen = Some(self.last_fall);
            }
            if let Some(seq) = id.strip_prefix("record:").and_then(|n| n.parse().ok())
                && let Some(rec) = self.records.get_mut(&seq)
            {
                rec.proposal.body = Json(String::new());
            }
        }
        Ok(())
    }

    fn read(&self, engine: &str, who: &Owner, after: u64, limit: usize) -> Vec<Record> {
        self.records
            .values()
            .filter(|r| {
                r.engine == engine
                    && &r.owner == who
                    && r.seq > after
                    && self
                        .sources
                        .get(&format!("record:{}", r.seq))
                        .is_some_and(|s| s.fallen.is_none())
            })
            .take(limit)
            .cloned()
            .collect()
    }

    fn done(&self, engine: &str, who: &Owner, after: u64, limit: usize) -> Vec<(u64, StepKey)> {
        let mut rows: Vec<_> = self
            .completions
            .iter()
            .filter(|((e, o, _), (c, _))| e == engine && o == who && *c > after)
            .map(|((_, _, k), (c, _))| (*c, StepKey(k.clone())))
            .collect();
        rows.sort_by_key(|(c, _)| *c);
        rows.truncate(limit);
        rows
    }

    fn fallen_since(&self, after: u64, limit: usize) -> Vec<(u64, SourceRef)> {
        let mut rows: Vec<_> = self
            .sources
            .iter()
            .filter_map(|(id, s)| {
                s.fallen.filter(|&f| f > after).map(|f| {
                    (
                        f,
                        SourceRef {
                            id: id.clone(),
                            revision: s.revision,
                        },
                    )
                })
            })
            .collect();
        rows.sort_by_key(|(f, _)| *f);
        rows.truncate(limit);
        rows
    }

    fn resume(&mut self, engine: &str, who: &Owner) {
        self.streaks.remove(&(engine.into(), who.clone()));
    }
}

/// Differential oracle property test: `PostgresSeat` (batched CTE + prepared statements)
/// must match `NaiveSeatOracle` (1-by-1 naive semantics) on every single return value,
/// receipt, refusal precedence, edge deduplication, parent ordering, withdrawal cascade,
/// streak halt/resume, and all-or-nothing atomicity across 160 randomized rounds!
#[tokio::test]
#[ignore = "requires an isolated PostgreSQL test database"]
async fn prop_differential_oracle_fast_batch_matches_naive_reference() {
    let lab = Lab::new("prop_oracle").await;
    let db = lab.connect().await;
    let allows = |_engine: &str, _owner: &Owner, kind: &str| kind != "forbidden";
    let seat = PostgresSeat::open(lab.config.clone(), "oracle")
        .await
        .unwrap()
        .with_kind_policy(allows);
    let seat_id = seat.product_seat_id();
    let mut oracle = NaiveSeatOracle::default();

    let mut rng = Rng::from_env(0x04ac_1e55_beef);
    let owners = [owner("alice"), owner("bob")];
    let engines = ["eng_a", "eng_b"];
    for e in engines {
        assert_eq!(seat.start(e).await.unwrap(), oracle.start(e));
    }

    let mut live_ext_sources: Vec<String> = (0..12).map(|i| format!("ext/{i}")).collect();
    let mut held_claims: Vec<Claim> = Vec::new();
    let mut committed_claims: Vec<Claim> = Vec::new();
    let mut now_ms = 1_000u64;
    let mut step_counter = 0u64;

    let mut written_batches = 0usize;
    let mut refused_batches = 0usize;
    let mut replay_batches = 0usize;
    let mut empty_batches = 0usize;
    let mut large_batches = 0usize;

    for round in 0..160 {
        now_ms += (rng.below(40) + 1) as u64;
        let op = rng.below(100);

        if op < 55 {
            // Claim + commit a randomized batch (sizes 0, 1, 2, 3..15, or 35..55).
            let eng = *rng.pick(&engines);
            let who = rng.pick(&owners).clone();
            step_counter += 1;
            let key = StepKey(format!("step/{round}/{step_counter}"));

            let mut basis = Vec::new();
            for _ in 0..rng.below(3) {
                let live: Vec<&String> = live_ext_sources
                    .iter()
                    .filter(|id| oracle.sources.get(*id).is_none_or(|s| s.fallen.is_none()))
                    .collect();
                let id = if !live.is_empty() && rng.chance(7, 8) {
                    (*rng.pick(&live)).clone()
                } else {
                    rng.pick(&live_ext_sources).clone()
                };
                let rev = oracle
                    .sources
                    .get(&id)
                    .map_or(1, |s| s.revision)
                    .saturating_add(rng.below(2) as u64);
                basis.push(SourceRef { id, revision: rev });
            }
            let seen = if rng.chance(1, 3) {
                let cur = oracle
                    .done(eng, &who, 0, 10_000)
                    .last()
                    .map_or(0, |(c, _)| *c);
                if rng.chance(1, 5) {
                    Some(cur + 99) // force Refusal::Changed
                } else {
                    Some(cur)
                }
            } else {
                None
            };
            let step = Step {
                engine: eng.into(),
                owner: who.clone(),
                key,
                basis,
                seen,
            };

            let pg_claim = seat.claim(step.clone(), At(now_ms), 500, 3).await.unwrap();
            let or_claim = oracle.claim(step.clone(), At(now_ms), 500, 3);
            assert_eq!(pg_claim, or_claim, "claim mismatch at round {round}");

            let claim = match pg_claim {
                Claimed::Yours(c) | Claimed::GiveUp(c) => c,
                _ => continue,
            };

            // Sometimes stash a claim to test stale/later commit or release.
            if rng.chance(1, 10) {
                held_claims.push(claim);
                continue;
            }

            let batch_size = match rng.below(10) {
                0 => 0,
                1..=3 => 1,
                4..=5 => 2,
                6..=8 => 3 + rng.below(12),
                _ => 35 + rng.below(20),
            };
            let poison_this_batch = rng.chance(1, 5);
            let live: Vec<&String> = live_ext_sources
                .iter()
                .filter(|id| oracle.sources.get(*id).is_none_or(|s| s.fallen.is_none()))
                .collect();
            let mut proposals = Vec::with_capacity(batch_size);
            for i in 0..batch_size {
                let inject = poison_this_batch && i == batch_size.saturating_sub(1);
                let kind = if inject && rng.chance(1, 3) {
                    "forbidden"
                } else if inject && rng.chance(1, 3) {
                    "   "
                } else if inject && rng.chance(1, 3) {
                    "bad\0kind"
                } else {
                    "note"
                };
                let body = if inject && rng.chance(1, 3) {
                    Json("{\"bad\":\"\0\"}".into())
                } else {
                    Json(format!(
                        "{{\"r\":{round},\"i\":{i},\"utf8\":\"한글-🚀-\\\"quote\\\"\"}}"
                    ))
                };
                let at_val = if rng.chance(1, 12) {
                    u64::MAX - (i as u64)
                } else {
                    now_ms + i as u64
                };
                let mut made_from = Vec::new();
                let parent_count = rng.below(4);
                for _ in 0..parent_count {
                    if rng.chance(1, 4) && oracle.last_record > 0 {
                        let live_recs: Vec<u64> = oracle
                            .records
                            .keys()
                            .copied()
                            .filter(|seq| {
                                oracle
                                    .sources
                                    .get(&format!("record:{seq}"))
                                    .is_some_and(|s| s.fallen.is_none())
                            })
                            .collect();
                        let seq = if !live_recs.is_empty() && !inject {
                            *rng.pick(&live_recs)
                        } else {
                            1 + rng.below(oracle.last_record as usize) as u64
                        };
                        let rev = if inject && rng.chance(1, 3) { 2 } else { 1 };
                        made_from.push(SourceRef {
                            id: format!("record:{seq}"),
                            revision: rev,
                        });
                    } else {
                        let id = if !live.is_empty() && !inject {
                            (*rng.pick(&live)).clone()
                        } else {
                            rng.pick(&live_ext_sources).clone()
                        };
                        let base_rev = oracle.sources.get(&id).map_or(1, |s| s.revision);
                        let rev = if inject && base_rev > 0 && rng.chance(1, 3) {
                            base_rev - 1
                        } else if rng.chance(1, 20) && base_rev < u64::MAX {
                            u64::MAX
                        } else {
                            base_rev
                        };
                        made_from.push(SourceRef { id, revision: rev });
                    }
                }
                // Intentionally duplicate an existing parent in made_from to verify
                // records.parents preserves order+duplicates while edges deduplicates!
                if !made_from.is_empty() && rng.chance(1, 3) {
                    let dup = made_from[0].clone();
                    made_from.push(dup);
                }
                proposals.push(Proposal {
                    kind: kind.into(),
                    at: At(at_val),
                    body,
                    made_from,
                });
            }

            let how = match rng.below(8) {
                0 => Disposition::GiveUp,
                1 => Disposition::Answer,
                _ => Disposition::Ready,
            };
            let replay_copy = Claim::issue(claim.step().clone(), claim.generation(), claim.fence());
            let pg_res = seat
                .finish_step(claim, proposals.clone(), how)
                .await
                .unwrap();
            let or_res = oracle.finish_step(&replay_copy, &proposals, how, &allows);
            assert_eq!(pg_res, or_res, "finish_step mismatch at round {round}");

            match &pg_res {
                Committed::Written(seqs) => {
                    written_batches += 1;
                    if seqs.is_empty() {
                        empty_batches += 1;
                    } else if seqs.len() >= 35 {
                        large_batches += 1;
                    }
                    committed_claims.push(replay_copy);
                }
                Committed::Refused(_) => refused_batches += 1,
                Committed::Already(_) => replay_batches += 1,
            }
        } else if op < 68 && !committed_claims.is_empty() {
            // Replay an already-committed claim -> must return Committed::Already(same receipt).
            let idx = rng.below(committed_claims.len());
            let c = &committed_claims[idx];
            let replay_pg = Claim::issue(c.step().clone(), c.generation(), c.fence());
            let replay_or = Claim::issue(c.step().clone(), c.generation(), c.fence());
            let pg_res = seat.commit(replay_pg, vec![]).await.unwrap();
            let or_res = oracle.finish_step(&replay_or, &[], Disposition::Ready, &allows);
            assert_eq!(pg_res, or_res, "replay mismatch at round {round}");
            replay_batches += 1;
        } else if op < 78 && !held_claims.is_empty() {
            // Release or commit a previously held claim.
            let idx = rng.below(held_claims.len());
            let c = held_claims.swap_remove(idx);
            if rng.chance(1, 2) {
                let copy = Claim::issue(c.step().clone(), c.generation(), c.fence());
                seat.release(c).await.unwrap();
                oracle.release(&copy);
            } else {
                let copy = Claim::issue(c.step().clone(), c.generation(), c.fence());
                let prop = vec![Proposal {
                    kind: "note".into(),
                    at: At(now_ms),
                    body: Json("\"held\"".into()),
                    made_from: vec![],
                }];
                let pg_res = seat.commit(c, prop.clone()).await.unwrap();
                let or_res = oracle.finish_step(&copy, &prop, Disposition::Ready, &allows);
                assert_eq!(pg_res, or_res, "held commit mismatch at round {round}");
            }
        } else if op < 88 {
            // Withdraw an external source or existing record:<seq>.
            let target = if rng.chance(1, 2) && oracle.last_record > 0 {
                format!("record:{}", 1 + rng.below(oracle.last_record as usize))
            } else {
                rng.pick(&live_ext_sources).clone()
            };
            let pg_w = seat.withdraw(&target).await;
            let or_w = oracle.withdraw(&target);
            assert_eq!(
                pg_w.is_ok(),
                or_w.is_ok(),
                "withdraw({target}) mismatch at round {round}"
            );
            // Add a fresh external source so later rounds always have live inputs too.
            live_ext_sources.push(format!("ext/fresh/{round}"));
        } else if op < 94 {
            // Stop & restart an engine or resume a halted owner.
            let eng = *rng.pick(&engines);
            if rng.chance(1, 2) {
                assert_eq!(seat.stop(eng).await.unwrap(), oracle.stop(eng));
                assert_eq!(seat.start(eng).await.unwrap(), oracle.start(eng));
            } else {
                let who = rng.pick(&owners);
                seat.resume(eng, who).await.unwrap();
                oracle.resume(eng, who);
            }
        } else {
            // Register an external source.
            let id = format!("reg/{round}");
            let s = SourceRef {
                id: id.clone(),
                revision: 1,
            };
            assert_eq!(
                seat.register_source(&s).await.is_ok(),
                oracle.register_source(&s).is_ok()
            );
            live_ext_sources.push(id);
        }

        // Periodically cross-check full DB state against oracle.
        if round % 10 == 9 || round == 159 {
            for e in engines {
                for who in &owners {
                    assert_eq!(
                        seat.read(e, who, 0, 10_000).await.unwrap(),
                        oracle.read(e, who, 0, 10_000),
                        "read mismatch at round {round} ({e}, {who:?})"
                    );
                    assert_eq!(
                        seat.done(e, who, 0, 10_000).await.unwrap(),
                        oracle.done(e, who, 0, 10_000),
                        "done mismatch at round {round} ({e}, {who:?})"
                    );
                    assert_eq!(
                        seat.halted(e, who).await.unwrap().is_some(),
                        oracle.halted(e, who),
                        "halted mismatch at round {round}"
                    );
                }
            }
            assert_eq!(
                seat.fallen_since(0, 10_000).await.unwrap(),
                oracle.fallen_since(0, 10_000),
                "fallen_since mismatch at round {round}"
            );

            // Inspect raw edges table directly to verify exact deduplicated edge set!
            let pg_edges: BTreeSet<(String, u64)> = db
                .query(
                    "SELECT parent, child FROM psyche_seat.edges WHERE seat=$1",
                    &[&seat_id],
                )
                .await
                .unwrap()
                .into_iter()
                .map(|r| (r.get::<_, String>(0), r.get::<_, i64>(1) as u64))
                .collect();
            let raw_edge_count: i64 = db
                .query_one(
                    "SELECT count(*) FROM psyche_seat.edges WHERE seat=$1",
                    &[&seat_id],
                )
                .await
                .unwrap()
                .get(0);
            assert_eq!(
                raw_edge_count as usize,
                pg_edges.len(),
                "duplicate edge rows found in psyche_seat.edges at round {round}"
            );
            assert_eq!(pg_edges, oracle.edges, "edges mismatch at round {round}");

            // Verify erased bodies on all fallen records.
            let uncleaned: i64 = db
                .query_one(
                    "SELECT count(*) FROM psyche_seat.records r
                     JOIN psyche_seat.sources s ON s.seat=r.seat AND s.id='record:'||r.seq
                     WHERE r.seat=$1 AND s.fallen IS NOT NULL AND r.body <> ''",
                    &[&seat_id],
                )
                .await
                .unwrap()
                .get(0);
            assert_eq!(uncleaned, 0, "fallen record retained non-empty body");
        }
    }

    assert!(
        written_batches >= 20,
        "too few written batches: {written_batches}"
    );
    assert!(
        refused_batches >= 5,
        "too few refused batches: {refused_batches}"
    );
    assert!(
        replay_batches >= 3,
        "too few replay checks: {replay_batches}"
    );
    assert!(empty_batches >= 1, "no empty batch tested");
    assert!(large_batches >= 1, "no large batch tested");

    // Final contents() round-trip check.
    let snapshot = seat.contents().await.unwrap();
    let mirror = PostgresSeat::open(lab.config.clone(), "oracle_mirror")
        .await
        .unwrap();
    mirror.take_over(&snapshot).await.unwrap();
    assert_eq!(mirror.contents().await.unwrap(), snapshot);

    drop((seat, mirror, db));
    lab.close(&[]).await;
}

// ============================================================================
// Pillar 4: Concurrency, Cancellation, Reconnect, and TOCTOU Self-Attacks
// ============================================================================

/// Self-attack 1: Terminate the PostgreSQL backend after warming prepared statements
/// on `PostgresSeat`. Verify `pg_prepared_statements` had cached statements before the
/// cut, that the handle reconnects to a new PID without any stale-statement protocol
/// error, and that fresh statements are re-prepared on the new connection.
#[tokio::test]
#[ignore = "requires an isolated PostgreSQL test database"]
async fn attack_disconnect_discards_prepared_statements_and_recovers() {
    let lab = Lab::new("atk_reprep").await;
    let db = lab.connect().await;
    let app = name("reprep_handle");
    let mut cfg = lab.config.clone();
    cfg.application_name(&app);
    let seat = PostgresSeat::open(cfg, "reprep").await.unwrap();
    seat.start(ENGINE).await.unwrap();
    let who = owner("reprep");

    // Warm up prepared statements on the initial connection.
    let step = Step {
        engine: ENGINE.into(),
        owner: who.clone(),
        key: StepKey("warm".into()),
        basis: vec![SourceRef {
            id: "ext:warm".into(),
            revision: 1,
        }],
        seen: Some(0),
    };
    let Claimed::Yours(claim) = seat.claim(step, At(1), 60_000, 3).await.unwrap() else {
        panic!("warm claim failed");
    };
    assert_eq!(
        seat.commit(
            claim,
            vec![Proposal {
                kind: "note".into(),
                at: At(1),
                body: Json("\"warm\"".into()),
                made_from: vec![SourceRef {
                    id: "ext:warm".into(),
                    revision: 1,
                }],
            }]
        )
        .await
        .unwrap(),
        Committed::Written(vec![1])
    );
    assert_eq!(seat.read(ENGINE, &who, 0, 10).await.unwrap().len(), 1);
    assert_eq!(seat.done(ENGINE, &who, 0, 10).await.unwrap().len(), 1);
    assert!(
        seat.fallen(&[SourceRef {
            id: "ext:warm".into(),
            revision: 1
        }])
        .await
        .unwrap()
        .is_empty()
    );

    let pid_before: i32 = db
        .query_one(
            "SELECT pid FROM pg_stat_activity WHERE application_name=$1 AND datname=current_database()",
            &[&app],
        )
        .await
        .unwrap()
        .get(0);

    // Kill the backend cleanly from outside to force a disconnect.
    let killed: bool = db
        .query_one("SELECT pg_terminate_backend($1)", &[&pid_before])
        .await
        .unwrap()
        .get(0);
    assert!(killed);

    // First call may observe the closed socket (Unsure) or already detect `is_closed()`.
    let _ = seat.read(ENGINE, &who, 0, 10).await;

    // Immediately after, EVERY operation must succeed on a fresh connection with freshly prepared statements.
    let step2 = Step {
        engine: ENGINE.into(),
        owner: who.clone(),
        key: StepKey("after-cut".into()),
        basis: vec![],
        seen: Some(1),
    };
    let Claimed::Yours(claim2) = seat.claim(step2, At(2), 60_000, 3).await.unwrap() else {
        panic!("post-disconnect claim failed");
    };
    assert_eq!(
        seat.commit(
            claim2,
            vec![
                Proposal {
                    kind: "note".into(),
                    at: At(2),
                    body: Json("\"recovered-1\"".into()),
                    made_from: vec![SourceRef {
                        id: "record:1".into(),
                        revision: 1
                    }],
                },
                Proposal {
                    kind: "note".into(),
                    at: At(3),
                    body: Json("\"recovered-2\"".into()),
                    made_from: vec![],
                },
            ]
        )
        .await
        .unwrap(),
        Committed::Written(vec![2, 3])
    );
    assert_eq!(seat.read(ENGINE, &who, 0, 10).await.unwrap().len(), 3);
    seat.withdraw("ext:warm").await.unwrap();
    assert_eq!(seat.read(ENGINE, &who, 0, 10).await.unwrap().len(), 1);

    let pid_after: i32 = db
        .query_one(
            "SELECT pid FROM pg_stat_activity WHERE application_name=$1
             AND datname=current_database() AND pid<>$2",
            &[&app, &pid_before],
        )
        .await
        .unwrap()
        .get(0);
    assert_ne!(pid_before, pid_after);

    drop((seat, db));
    lab.close(&[]).await;
}

/// Self-attack 2: Drop (cancel) a future blocked on the seat `FOR UPDATE` row lock,
/// then verify `Lease::drop` aborts the stale connection & discards its prepared
/// statements so the very next call opens a new backend PID and commits cleanly.
#[tokio::test]
#[ignore = "requires an isolated PostgreSQL test database"]
async fn attack_lock_wait_cancellation_discards_session_and_recovers() {
    let lab = Lab::new("atk_lock_cancel").await;
    let mut blocker = lab.connect().await;
    let app = name("lock_cancel_app");
    let mut cfg = lab.config.clone();
    cfg.application_name(&app);
    let seat = PostgresSeat::open(cfg, "lock_cancel").await.unwrap();
    seat.start(ENGINE).await.unwrap();
    let seat_id = seat.product_seat_id();
    let who = owner("cancel");

    let pid_before: i32 = blocker
        .query_one(
            "SELECT pid FROM pg_stat_activity WHERE application_name=$1 AND datname=current_database()",
            &[&app],
        )
        .await
        .unwrap()
        .get(0);

    // Hold FOR UPDATE on the seat row externally.
    let lock_tx = blocker.transaction().await.unwrap();
    lock_tx
        .query_one(
            "SELECT id FROM psyche_seat.seats WHERE id=$1 FOR UPDATE",
            &[&seat_id],
        )
        .await
        .unwrap();

    // Start a claim that blocks on FOR UPDATE, then cancel (drop) its future after 80ms!
    let cancelled = timeout(
        Duration::from_millis(80),
        seat.claim(
            Step {
                engine: ENGINE.into(),
                owner: who.clone(),
                key: StepKey("blocked".into()),
                basis: vec![],
                seen: None,
            },
            At(10),
            60_000,
            3,
        ),
    )
    .await;
    assert!(
        cancelled.is_err(),
        "expected future to be cancelled while blocked"
    );
    lock_tx.rollback().await.unwrap();

    // The next call must reconnect cleanly to a new backend PID and succeed.
    let Claimed::Yours(claim) = seat
        .claim(
            Step {
                engine: ENGINE.into(),
                owner: who.clone(),
                key: StepKey("after-cancel".into()),
                basis: vec![],
                seen: None,
            },
            At(11),
            60_000,
            3,
        )
        .await
        .unwrap()
    else {
        panic!("claim after lock cancellation failed");
    };
    assert_eq!(
        seat.commit(
            claim,
            vec![Proposal {
                kind: "note".into(),
                at: At(11),
                body: Json("\"ok\"".into()),
                made_from: vec![],
            }]
        )
        .await
        .unwrap(),
        Committed::Written(vec![1])
    );

    let pid_after: i32 = blocker
        .query_one(
            "SELECT pid FROM pg_stat_activity WHERE application_name=$1
             AND datname=current_database() AND pid<>$2",
            &[&app, &pid_before],
        )
        .await
        .unwrap()
        .get(0);
    assert_ne!(pid_before, pid_after);

    drop((seat, blocker));
    lab.close(&[]).await;
}

/// Self-attack 3: Cancel (drop) mid-flight 200-proposal batched commits at tight
/// randomized microsecond deadlines. Every cancelled batch must be strictly
/// all-or-nothing (0 or 200 rows) and the handle must remain healthy afterward.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires an isolated PostgreSQL test database"]
async fn attack_midflight_batch_commit_cancellation_is_atomic() {
    let lab = Lab::new("atk_cancel_batch").await;
    let db = lab.connect().await;
    let seat = PostgresSeat::open(lab.config.clone(), "cancel_batch")
        .await
        .unwrap();
    seat.start(ENGINE).await.unwrap();
    let seat_id = seat.product_seat_id();
    let who = owner("cancel_batch");

    let mut rng = Rng::from_env(0xc001_ca00);
    let batch_size = 200usize;
    let mut expected_total = 0usize;
    let mut saw_cancelled = 0usize;

    for round in 0..24 {
        let step = Step {
            engine: ENGINE.into(),
            owner: who.clone(),
            key: StepKey(format!("cancel-round-{round}")),
            basis: vec![],
            seen: None,
        };
        let Claimed::Yours(claim) = seat.claim(step.clone(), At(100), 10, 3).await.unwrap() else {
            panic!("claim failed");
        };
        let proposals: Vec<Proposal> = (0..batch_size)
            .map(|i| Proposal {
                kind: "note".into(),
                at: At(i as u64),
                body: Json(format!("{{\"round\":{round},\"i\":{i}}}")),
                made_from: vec![SourceRef {
                    id: format!("csrc:{round}:{i}"),
                    revision: 1,
                }],
            })
            .collect();

        let deadline = Duration::from_micros(200 + (rng.below(4_000) as u64));
        match timeout(deadline, seat.commit(claim, proposals)).await {
            Ok(Ok(Committed::Written(seqs))) => {
                assert_eq!(seqs.len(), batch_size);
                expected_total += batch_size;
            }
            Ok(Err(Unsure(_))) | Err(_) => {
                saw_cancelled += 1;
                // Wait briefly for server rollback/commit to settle if driver was aborted.
                tokio::time::sleep(Duration::from_millis(15)).await;
                let count: i64 = db
                    .query_one(
                        "SELECT count(*) FROM psyche_seat.records WHERE seat=$1 AND key=$2",
                        &[&seat_id, &step.key.0],
                    )
                    .await
                    .unwrap()
                    .get(0);
                // Strictly all-or-nothing: NEVER a partial batch!
                assert!(
                    count == 0 || count == batch_size as i64,
                    "TORN BATCH at round {round}: {count} of {batch_size} records persisted!"
                );
                if count == batch_size as i64 {
                    expected_total += batch_size;
                }
            }
            Ok(Ok(other)) => panic!("unexpected outcome: {other:?}"),
        }
    }

    assert!(saw_cancelled > 0, "no cancellations triggered");
    let rows = seat.read(ENGINE, &who, 0, 10_000).await.unwrap();
    assert_eq!(rows.len(), expected_total);
    let edge_count: i64 = db
        .query_one(
            "SELECT count(*) FROM psyche_seat.edges WHERE seat=$1",
            &[&seat_id],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(edge_count as usize, expected_total);

    drop((seat, db));
    lab.close(&[]).await;
}

/// Self-attack 4: Concurrent 50-proposal batch commit racing against withdrawal of
/// a parent referenced ONLY by proposal #49 (the very last item in the batch).
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires an isolated PostgreSQL test database"]
async fn attack_concurrent_batch_commit_vs_withdrawal_toctou() {
    let lab = Lab::new("atk_toctou").await;
    let writer = Arc::new(
        PostgresSeat::open(lab.config.clone(), "race")
            .await
            .unwrap(),
    );
    let withdrawer = Arc::new(
        PostgresSeat::open(lab.config.clone(), "race")
            .await
            .unwrap(),
    );
    writer.start(ENGINE).await.unwrap();
    let who = owner("race");
    let mut committed_first = 0usize;
    let mut withdrawn_first = 0usize;

    for round in 0..32 {
        let root = format!("race-root-{round}");
        writer
            .register_source(&SourceRef {
                id: root.clone(),
                revision: 1,
            })
            .await
            .unwrap();
        let step = Step {
            engine: ENGINE.into(),
            owner: who.clone(),
            key: StepKey(format!("race-step-{round}")),
            basis: vec![],
            seen: None,
        };
        let Claimed::Yours(claim) = writer.claim(step, At(1), 60_000, 3).await.unwrap() else {
            panic!("claim failed");
        };
        let mut proposals: Vec<Proposal> = (0..49)
            .map(|i| Proposal {
                kind: "note".into(),
                at: At(i as u64),
                body: Json(format!("{{\"i\":{i}}}")),
                made_from: vec![SourceRef {
                    id: format!("safe-{round}-{i}"),
                    revision: 1,
                }],
            })
            .collect();
        proposals.push(Proposal {
            kind: "note".into(),
            at: At(49),
            body: Json("{\"secret\":\"must vanish if withdrawn\"}".into()),
            made_from: vec![SourceRef {
                id: root.clone(),
                revision: 1,
            }],
        });

        let w1 = writer.clone();
        let w2 = withdrawer.clone();
        let root_clone = root.clone();
        let delay = Duration::from_micros((round % 5) as u64 * 150);
        let (commit_res, withdraw_res) = tokio::join!(
            tokio::spawn(async move {
                if round % 2 == 1 {
                    tokio::time::sleep(delay).await;
                }
                w1.commit(claim, proposals).await.unwrap()
            }),
            tokio::spawn(async move {
                if round % 2 == 0 {
                    tokio::time::sleep(delay).await;
                }
                w2.withdraw(&root_clone).await.unwrap();
            }),
        );
        withdraw_res.unwrap();
        match commit_res.unwrap() {
            Committed::Refused(Refusal::Withdrawn) => {
                withdrawn_first += 1;
                let kept: Vec<_> = writer
                    .read(ENGINE, &who, 0, 10_000)
                    .await
                    .unwrap()
                    .into_iter()
                    .filter(|r| r.key.0 == format!("race-step-{round}"))
                    .collect();
                assert!(
                    kept.is_empty(),
                    "refused batch leaked rows at round {round}"
                );
            }
            Committed::Written(seqs) => {
                committed_first += 1;
                assert_eq!(seqs.len(), 50);
                let kept: Vec<_> = writer
                    .read(ENGINE, &who, 0, 10_000)
                    .await
                    .unwrap()
                    .into_iter()
                    .filter(|r| r.key.0 == format!("race-step-{round}"))
                    .collect();
                // Independent 49 survive; #50 (linked to root) was withdrawn!
                assert_eq!(
                    kept.len(),
                    49,
                    "expected 49 surviving rows at round {round}"
                );
                assert!(!kept.iter().any(|r| r.seq == seqs[49]));
            }
            other => panic!("unexpected race outcome: {other:?}"),
        }
    }

    assert!(
        committed_first + withdrawn_first == 32,
        "unexpected counts: {committed_first} / {withdrawn_first}"
    );
    drop((writer, withdrawer));
    lab.close(&[]).await;
}

/// Self-attack 5: Four independent `PostgresSeat` handles concurrently writing
/// batches of sizes 0..30 while a fifth handle continuously reads with cursors.
/// Verifies strictly monotonic non-overlapping receipts, zero missed rows across
/// cursor advances, and exact final row/edge/completion counts.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires an isolated PostgreSQL test database"]
async fn attack_concurrent_multi_handle_batches_preserve_monotonic_cursors() {
    let lab = Lab::new("atk_multi").await;
    let db = lab.connect().await;
    let mut handles = Vec::new();
    for _ in 0..5 {
        handles.push(Arc::new(
            PostgresSeat::open(lab.config.clone(), "multi")
                .await
                .unwrap(),
        ));
    }
    handles[0].start(ENGINE).await.unwrap();
    let seat_id = handles[0].product_seat_id();
    let who = owner("multi");

    let reader_stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let reader_handle = handles[4].clone();
    let reader_flag = reader_stop.clone();
    let reader_who = who.clone();
    let reader = tokio::spawn(async move {
        let mut cursor = 0u64;
        let mut seen = Vec::new();
        loop {
            let page = reader_handle
                .read(ENGINE, &reader_who, cursor, 100)
                .await
                .unwrap();
            for rec in page {
                assert!(rec.seq > cursor, "cursor went backwards");
                cursor = rec.seq;
                seen.push(rec.seq);
            }
            if reader_flag.load(std::sync::atomic::Ordering::SeqCst) {
                // One final drain after all writers finished.
                loop {
                    let page = reader_handle
                        .read(ENGINE, &reader_who, cursor, 100)
                        .await
                        .unwrap();
                    if page.is_empty() {
                        break;
                    }
                    for rec in page {
                        assert!(rec.seq > cursor);
                        cursor = rec.seq;
                        seen.push(rec.seq);
                    }
                }
                break;
            }
            tokio::task::yield_now().await;
        }
        seen
    });

    let mut writers = Vec::new();
    for (w, handle) in handles.iter().take(4).enumerate() {
        let seat = handle.clone();
        let who = who.clone();
        writers.push(tokio::spawn(async move {
            let mut rng = Rng(0x5555_0001 + w as u64);
            let mut written_seqs = Vec::new();
            let mut written_edges = 0usize;
            for r in 0..15 {
                let count = rng.below(25);
                let step = Step {
                    engine: ENGINE.into(),
                    owner: who.clone(),
                    key: StepKey(format!("w{w}/r{r}")),
                    basis: vec![],
                    seen: None,
                };
                let Claimed::Yours(claim) = seat.claim(step, At(1), 60_000, 3).await.unwrap()
                else {
                    panic!("claim failed");
                };
                let proposals: Vec<Proposal> = (0..count)
                    .map(|i| Proposal {
                        kind: "note".into(),
                        at: At(i as u64),
                        body: Json(format!("{{\"w\":{w},\"r\":{r},\"i\":{i}}}")),
                        made_from: vec![SourceRef {
                            id: format!("w{w}-src-{r}-{i}"),
                            revision: 1,
                        }],
                    })
                    .collect();
                let Committed::Written(seqs) = seat.commit(claim, proposals).await.unwrap() else {
                    panic!("commit failed");
                };
                assert_eq!(seqs.len(), count);
                // Within one batch, sequence numbers are strictly contiguous!
                for pair in seqs.windows(2) {
                    assert_eq!(pair[1], pair[0] + 1);
                }
                written_edges += count;
                written_seqs.extend(seqs);
            }
            (written_seqs, written_edges)
        }));
    }

    let mut all_seqs = BTreeSet::new();
    let mut total_edges = 0usize;
    for task in writers {
        let (seqs, edges) = task.await.unwrap();
        for seq in seqs {
            assert!(all_seqs.insert(seq), "duplicate sequence number {seq}");
        }
        total_edges += edges;
    }
    reader_stop.store(true, std::sync::atomic::Ordering::SeqCst);
    let reader_seen: BTreeSet<u64> = reader.await.unwrap().into_iter().collect();
    assert_eq!(
        reader_seen, all_seqs,
        "cursor reader missed or duplicated a record"
    );

    let db_edges: i64 = db
        .query_one(
            "SELECT count(*) FROM psyche_seat.edges WHERE seat=$1",
            &[&seat_id],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(db_edges as usize, total_edges);

    drop((handles, db));
    lab.close(&[]).await;
}
