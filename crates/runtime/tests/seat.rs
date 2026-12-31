// SPDX-License-Identifier: AGPL-3.0-only
use psys_outlets::{
    At, Json, Owner,
    commit::*,
    outlets::SourceRef,
    seat_test::{Bench, block, broken},
};
use psys_runtime::drive::seat::FileSeat;
use std::fs;
use tempfile::TempDir;

struct Proof {
    dir: TempDir,
    seat: FileSeat,
}

fn fresh() -> Proof {
    let dir = tempfile::tempdir().unwrap();
    let seat = FileSeat::open(dir.path().join("seat")).unwrap();
    Proof { dir, seat }
}

impl Bench for Proof {
    fn seat(&self) -> &dyn Commit {
        &self.seat
    }

    fn reopen(&mut self) {
        self.seat = FileSeat::open(self.dir.path().join("seat")).unwrap();
    }

    fn put(&self, source: &SourceRef) {
        self.seat.put(source).unwrap();
    }

    fn withdraw(&self, id: &str) {
        self.seat.withdraw(id).unwrap();
    }
}

#[test]
fn public_kit() {
    assert_eq!(broken(fresh), Vec::<&str>::new());
}

#[test]
fn has_state_ignores_stages_and_never_creates_a_seat() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("missing/seat");
    assert!(!FileSeat::has_state(&path).unwrap());
    assert!(!path.parent().unwrap().exists());

    let path = dir.path().join("seat");
    let stage = path.with_added_extension("pending");
    fs::write(&stage, b"{").unwrap();
    assert!(!FileSeat::has_state(&path).unwrap());
    assert!(!path.exists());
    let legacy = include_bytes!("legacy-seat.json");
    fs::write(&path, legacy).unwrap();
    assert!(FileSeat::has_state(&path).unwrap());
    assert_eq!(fs::read(&path).unwrap(), legacy.as_slice());
    assert_eq!(fs::read(stage).unwrap(), b"{");
}

#[test]
fn has_state_counts_even_a_stopped_engine() {
    let p = fresh();
    let path = p.dir.path().join("seat");
    assert!(!FileSeat::has_state(&path).unwrap());
    block(p.seat.start("proof")).unwrap();
    assert!(FileSeat::has_state(&path).unwrap());
    block(p.seat.stop("proof")).unwrap();
    assert!(FileSeat::has_state(&path).unwrap());
}

#[test]
fn has_state_counts_each_persisted_field_in_isolation() {
    use serde_json::{Value, json};

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("seat");
    let legacy: Value = serde_json::from_slice(include_bytes!("legacy-seat.json")).unwrap();
    let empty = json!({"engines": {}, "sources": {}, "fence": 0, "pending": [], "records": []});
    fs::write(&path, empty.to_string()).unwrap();
    assert!(!FileSeat::has_state(&path).unwrap());
    let work = &legacy["pending"][0]["work"];
    for (field, value) in [
        ("sources", json!({"hidden": null})),
        ("fence", json!(1)),
        ("pending", legacy["pending"].clone()),
        ("records", legacy["records"].clone()),
        (
            "completed",
            json!([{"last": 1, "work": work, "records": []}]),
        ),
        ("withdrawals", json!([["hidden", 0]])),
    ] {
        let mut state = empty.clone();
        state[field] = value;
        fs::write(&path, state.to_string()).unwrap();
        assert!(FileSeat::has_state(&path).unwrap(), "{field}");
    }
}

#[test]
fn has_state_refuses_malformed_snapshots_without_repair() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("seat");
    for malformed in ["", "{", "{}"] {
        fs::write(&path, malformed).unwrap();
        assert!(FileSeat::has_state(&path).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), malformed);
    }
}

impl psys_runtime::drive::seat_test::Bench for Proof {
    fn seat(&self) -> &dyn psys_runtime::drive::DriverSeat {
        &self.seat
    }
    fn reopen(&mut self) {
        Bench::reopen(self)
    }
    fn withdraw(&self, id: &str) {
        Bench::withdraw(self, id)
    }
}

#[tokio::test]
async fn driver_seat_kit() {
    psys_runtime::drive::seat_test::check(fresh()).await;
}

fn step(key: &str) -> Step {
    Step {
        engine: "proof".into(),
        owner: Owner::new("product", "person", "agent").unwrap(),
        key: StepKey(key.into()),
        basis: Vec::new(),
        seen: None,
    }
}

fn proposal() -> Proposal {
    Proposal {
        kind: "note".into(),
        at: At(0),
        body: Json("{ \"a\": 1 }\n".into()),
        made_from: Vec::new(),
    }
}

fn claim(seat: &FileSeat, step: Step) -> Claim {
    let Claimed::Yours(c) = block(seat.claim(step, At(0), 10, 1)).unwrap() else {
        panic!("expected a fresh claim");
    };
    c
}

#[test]
fn policy_and_exact_claim_are_checked() {
    let p = fresh();
    let seat = p.seat.with_kind_policy(|engine, owner, kind| {
        engine == "proof" && owner.agent() == "agent" && kind == "note"
    });
    block(seat.start("proof")).unwrap();
    let c = claim(&seat, step("one"));
    let mut changed = c.step().clone();
    changed.seen = Some(0);
    let forged = Claim::issue(changed, c.generation(), c.fence());
    assert_eq!(
        block(seat.commit(forged, vec![proposal()])).unwrap(),
        Committed::Refused(Refusal::NotHeld)
    );
    let mut denied = proposal();
    denied.kind = "other".into();
    assert_eq!(
        block(seat.commit(c, vec![proposal(), denied])).unwrap(),
        Committed::Refused(Refusal::NotAllowed)
    );
    let c = claim(&seat, step("two"));
    let released = Claim::issue(c.step().clone(), c.generation(), 0);
    block(seat.release(c)).unwrap();
    assert_eq!(
        block(seat.commit(released, vec![proposal()])).unwrap(),
        Committed::Refused(Refusal::NotHeld)
    );
    assert!(
        block(seat.done("proof", &step("").owner, 0, 9))
            .unwrap()
            .is_empty()
    );
}

#[test]
fn only_accepted_proposals_advance_outside_revisions() {
    let mut p = fresh();
    block(p.seat.start("proof")).unwrap();
    let line = |revision| SourceRef {
        id: "line".into(),
        revision,
    };
    let record = |revision| SourceRef {
        id: "record:1".into(),
        revision,
    };
    let write = |seat: &FileSeat, key, made_from| {
        let c = claim(seat, step(key));
        block(seat.commit(
            c,
            vec![Proposal {
                made_from,
                ..proposal()
            }],
        ))
        .unwrap()
    };
    assert_eq!(
        write(&p.seat, "fake", vec![line(8), record(1)]),
        Committed::Refused(Refusal::Withdrawn)
    );
    p.reopen();
    assert_eq!(
        write(&p.seat, "first", vec![line(1)]),
        Committed::Written(vec![1])
    );
    assert_eq!(
        write(&p.seat, "raise", vec![line(4)]),
        Committed::Written(vec![2])
    );
    p.reopen();
    assert!(p.seat.put(&line(2)).is_err());
    assert_eq!(
        write(&p.seat, "stale", vec![line(3)]),
        Committed::Refused(Refusal::Changed)
    );
    assert_eq!(
        write(&p.seat, "invalid", vec![record(2)]),
        Committed::Refused(Refusal::Changed)
    );
    assert!(
        block(p.seat.fallen(&[line(1), record(1)]))
            .unwrap()
            .is_empty()
    );
    p.withdraw("line");
    p.reopen();
    assert_eq!(
        block(p.seat.fallen(&[line(5), record(1)])).unwrap(),
        [line(5), record(1)]
    );
}

#[test]
fn withdrawal_of_basis_before_commit_refuses_the_claim() {
    let p = fresh();
    block(p.seat.start("proof")).unwrap();
    let mut s = step("one");
    let source = SourceRef {
        id: "stretch".into(),
        revision: 1,
    };
    p.put(&source);
    s.basis.push(source);
    let c = claim(&p.seat, s.clone());
    p.withdraw("stretch");
    assert_eq!(
        block(p.seat.commit(c, vec![proposal()])).unwrap(),
        Committed::Refused(Refusal::Withdrawn)
    );
    assert!(
        block(p.seat.done("proof", &s.owner, 0, 1))
            .unwrap()
            .is_empty()
    );
}

#[test]
fn withdrawal_of_basis_after_commit_preserves_independent_records() {
    let p = fresh();
    block(p.seat.start("proof")).unwrap();
    let mut s = step("one");
    let source = SourceRef {
        id: "s".into(),
        revision: 1,
    };
    p.put(&source);
    s.basis.push(source.clone());
    let c = claim(&p.seat, s.clone());
    assert_eq!(
        block(p.seat.commit(c, vec![proposal()])).unwrap(),
        Committed::Written(vec![1])
    );
    let other = FileSeat::open(p.dir.path().join("seat")).unwrap();
    other.withdraw("s").unwrap();
    assert!(p.seat.put(&source).is_err());
    let records = block(p.seat.read("proof", &s.owner, 0, 1)).unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].proposal, proposal());
    assert_eq!(
        block(p.seat.done("proof", &s.owner, 0, 1)).unwrap(),
        [(1, s.key)]
    );
}

#[test]
fn stop_refunds_live_claim_once_before_late_release() {
    let p = fresh();
    block(p.seat.start("proof")).unwrap();
    let s = step("interrupted");
    let old = claim(&p.seat, s.clone());
    block(p.seat.stop("proof")).unwrap();
    block(p.seat.start("proof")).unwrap();
    let _replacement = claim(&p.seat, s.clone());
    block(p.seat.release(old)).unwrap();
    assert_eq!(
        block(p.seat.claim(s.clone(), At(1), 10, 1)).unwrap(),
        Claimed::Held(At(10))
    );
    assert!(matches!(
        block(p.seat.claim(s, At(10), 10, 1)).unwrap(),
        Claimed::GiveUp(_)
    ));
}

#[cfg(target_os = "linux")]
#[test]
fn killed_during_commit() {
    use std::{env, fs, os::unix::process::ExitStatusExt, process::Command};

    const CHILD: &str = "FILE_SEAT_CRASH_CHILD";
    if let Some(path) = env::var_os(CHILD) {
        let seat = FileSeat::open(path).unwrap();
        let c = claim(&seat, step("interrupted"));
        let mut large = proposal();
        large.body = Json(format!("\"{}\"", "x".repeat(65536)));
        panic!(
            "writer survived: {:?}",
            block(seat.commit(c, vec![proposal(), large]))
        );
    }

    let mut p = fresh();
    block(p.seat.start("proof")).unwrap();
    let c = claim(&p.seat, step("first"));
    assert_eq!(
        block(p.seat.commit(c, vec![proposal()])).unwrap(),
        Committed::Written(vec![1])
    );
    let path = p.dir.path().join("seat");
    // The kernel delivers SIGXFSZ on the next write after a partial write.
    // The claim fits in the limit, but the new record does not.
    // A redirected test log can itself be past the child's size limit.
    // Capture the harness output in pipes so only the snapshot hits SIGXFSZ.
    let child = Command::new("bash")
        .args([
            "-c",
            "ulimit -f 8 && exec \"$1\" --exact killed_during_commit",
            "seat",
        ])
        .arg(env::current_exe().unwrap())
        .env(CHILD, &path)
        .output()
        .unwrap();
    assert_eq!(child.status.signal(), Some(25), "{child:?}"); // Linux SIGXFSZ
    assert_eq!(
        fs::metadata(path.with_added_extension("pending"))
            .unwrap()
            .len(),
        8192
    );

    p.reopen();
    let s = step("interrupted");
    let records = block(p.seat.read("proof", &s.owner, 0, 9)).unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].proposal, proposal());
    assert_eq!(
        block(p.seat.claim(s.clone(), At(1), 10, 1)).unwrap(),
        Claimed::Held(At(10))
    );
    let Claimed::GiveUp(c) = block(p.seat.claim(s.clone(), At(10), 10, 1)).unwrap() else {
        panic!("lost the counted try");
    };
    assert_eq!(
        block(p.seat.commit(c, vec![proposal()])).unwrap(),
        Committed::Written(vec![2])
    );
    p.reopen();
    assert_eq!(
        block(p.seat.claim(s.clone(), At(20), 10, 1)).unwrap(),
        Claimed::Already
    );
    assert_eq!(
        block(p.seat.done("proof", &s.owner, 1, 1)).unwrap(),
        [(2, s.key)]
    );
}

#[test]
fn upgrades_c68cdbc7e_without_losing_claims_records_or_tombstones() {
    let mut p = fresh();
    std::fs::write(
        p.dir.path().join("seat"),
        include_bytes!("legacy-seat.json"),
    )
    .unwrap();
    p.reopen();
    let upgraded: serde_json::Value =
        serde_json::from_slice(&fs::read(p.dir.path().join("seat")).unwrap()).unwrap();
    assert_eq!(upgraded["version"], 1);
    let owner = step("").owner;
    let old = block(p.seat.fallen_since(0, 9)).unwrap();
    assert_eq!(old, [(1, source("hidden", 0)), (2, source("record:2", 1))]);
    assert_eq!(
        block(p.seat.claim(step("pending"), At(1), 10, 1)).unwrap(),
        Claimed::Held(At(10))
    );
    assert_eq!(
        block(p.seat.claim(step("hidden"), At(1), 10, 1)).unwrap(),
        Claimed::Already
    );
    assert!(p.seat.put(&source("kept", 3)).is_err());
    let c = claim(&p.seat, step("next"));
    assert_eq!(
        block(p.seat.commit(c, vec![proposal()])).unwrap(),
        Committed::Written(vec![3])
    );
    p.reopen();
    let rows = block(p.seat.read("proof", &owner, 0, 9)).unwrap();
    assert_eq!(rows.iter().map(|r| r.seq).collect::<Vec<_>>(), [1, 3]);
    assert_eq!(
        rows[0].proposal,
        Proposal {
            kind: "note".into(),
            at: At(7),
            body: Json("\"kept\"".into()),
            made_from: vec![source("kept", 4)]
        }
    );
    assert_eq!(
        block(p.seat.done("proof", &owner, 0, 9)).unwrap(),
        [
            (1, step("kept").key),
            (2, step("hidden").key),
            (3, step("next").key)
        ]
    );
    assert_eq!(block(p.seat.fallen_since(0, 9)).unwrap(), old);
}

fn source(id: &str, revision: u64) -> SourceRef {
    SourceRef {
        id: id.into(),
        revision,
    }
}

#[test]
fn conflicting_revisions_refuse_without_opening_a_write() {
    let p = fresh();
    block(p.seat.start("proof")).unwrap();
    let c = claim(&p.seat, step("conflict"));
    let pending = p.dir.path().join("seat.pending");
    std::fs::create_dir(&pending).unwrap();
    let pair = [7, 8].map(|revision| Proposal {
        made_from: vec![source("line", revision)],
        ..proposal()
    });
    assert_eq!(
        block(p.seat.commit(c, pair.into())).unwrap(),
        Committed::Refused(Refusal::Changed)
    );
    std::fs::remove_dir(pending).unwrap();
    p.seat.put(&source("line", 1)).unwrap();
    assert!(
        block(p.seat.done("proof", &step("").owner, 0, 1))
            .unwrap()
            .is_empty()
    );
}

#[test]
fn withdrawal_pages_survive_repeats_and_restart() {
    let mut p = fresh();
    block(p.seat.start("proof")).unwrap();
    let from = |s| Proposal {
        made_from: vec![s],
        ..proposal()
    };
    let c = claim(&p.seat, step("pair"));
    let pair = vec![from(source("z", 7)), from(source("a", 4))];
    assert_eq!(
        block(p.seat.commit(c, pair)).unwrap(),
        Committed::Written(vec![1, 2])
    );
    let c = claim(&p.seat, step("child"));
    assert_eq!(
        block(p.seat.commit(c, vec![from(source("record:1", 1))])).unwrap(),
        Committed::Written(vec![3])
    );
    p.withdraw("z");
    let page = block(p.seat.fallen_since(0, 2)).unwrap();
    assert_eq!(page, [(1, source("z", 7)), (2, source("record:1", 1))]);
    p.reopen();
    p.withdraw("z");
    p.withdraw("record:3");
    p.withdraw("unknown");
    p.withdraw("a");
    p.reopen();
    assert_eq!(block(p.seat.fallen_since(0, 2)).unwrap(), page);
    assert_eq!(
        block(p.seat.fallen_since(2, 9)).unwrap(),
        [
            (3, source("record:3", 1)),
            (4, source("unknown", 0)),
            (5, source("a", 4)),
            (6, source("record:2", 1))
        ]
    );
    assert!(block(p.seat.fallen_since(0, 0)).unwrap().is_empty());
    assert!(block(p.seat.fallen_since(u64::MAX, 1)).unwrap().is_empty());
}

#[test]
fn newer_snapshots_are_never_rewritten_even_by_an_open_seat() {
    let p = fresh();
    let path = p.dir.path().join("seat");
    let mut state: serde_json::Value =
        serde_json::from_slice(include_bytes!("legacy-seat.json")).unwrap();
    state["version"] = 99.into();
    let bytes = serde_json::to_vec(&state).unwrap();
    fs::write(&path, &bytes).unwrap();
    for error in [
        FileSeat::has_state(&path).unwrap_err(),
        FileSeat::open(&path)
            .err()
            .expect("accepted future snapshot"),
        block(p.seat.start("proof")).unwrap_err(),
    ] {
        assert!(
            error.0.contains("snapshot") && error.0.contains("99"),
            "{error:?}"
        );
    }
    assert_eq!(fs::read(path).unwrap(), bytes);
}

#[test]
fn a_file_seat_holds_the_same_projections_as_postgresql() {
    use psys_outlets::projection_test::{EXPECTED, admitted, ledger, snapshot};
    use psys_outlets::{projection::MemoryProjection, stream::EngineId};

    let views = || [EngineId::Lachesis, EngineId::Clotho].map(MemoryProjection::new);
    let mut proof = fresh();
    let [lachesis, clotho] = views();
    assert_eq!(ledger(&proof, &lachesis, &clotho), EXPECTED);
    // A new process starts with empty views and the same file.
    proof.reopen();
    let [lachesis, clotho] = views();
    assert_eq!(snapshot(&proof, &lachesis, &clotho), EXPECTED);
    assert_eq!(admitted(&fresh()), Vec::<&str>::new());
}

/// Hands out pages and, after the first one, lets the seat change underneath.
struct Changing<'a> {
    bench: &'a Proof,
    change: std::sync::Mutex<Option<Box<dyn FnOnce() + Send + 'a>>>,
}

impl RecordReader for Changing<'_> {
    fn read<'a>(
        &'a self,
        engine: &'a str,
        owner: &'a Owner,
        after: u64,
        limit: usize,
    ) -> psys_outlets::BoxFuture<'a, Result<Vec<Record>, Unsure>> {
        let page = block(self.bench.seat.read(engine, owner, after, limit));
        if let Some(change) = self.change.lock().unwrap().take() {
            change();
        }
        Box::pin(async move { page })
    }
    fn done<'a>(
        &'a self,
        engine: &'a str,
        owner: &'a Owner,
        after: u64,
        limit: usize,
    ) -> psys_outlets::BoxFuture<'a, Result<Vec<(u64, StepKey)>, Unsure>> {
        self.bench.seat.done(engine, owner, after, limit)
    }
    fn fallen<'a>(
        &'a self,
        sources: &'a [SourceRef],
    ) -> psys_outlets::BoxFuture<'a, Result<Vec<SourceRef>, Unsure>> {
        self.bench.seat.fallen(sources)
    }
    fn fallen_since<'a>(
        &'a self,
        after: u64,
        limit: usize,
    ) -> psys_outlets::BoxFuture<'a, Result<Vec<(u64, SourceRef)>, Unsure>> {
        self.bench.seat.fallen_since(after, limit)
    }
}

#[test]
fn a_view_never_shows_newer_records_beside_a_withdrawn_one() {
    use psys_outlets::canon::{Aspect, Event, Growth};
    use psys_outlets::projection::{MemoryProjection, persona, sync};
    use psys_outlets::{projection_test::write, stream::EngineId};

    let bench = fresh();
    block(bench.seat.start("lachesis")).unwrap();
    let talk = SourceRef {
        id: "talk".into(),
        revision: 1,
    };
    bench.put(&talk);
    let owner = Owner::new("app", "user", "mara").unwrap();
    let grown = |aspect, text: &str, from: Vec<SourceRef>| {
        let growth = Growth {
            aspect,
            topic: String::new(),
            text: text.into(),
            basis: vec![],
        };
        Event::Growth(growth).derived(At(1), from)
    };
    // One full page, and the tone in it comes from the talk.
    let mut page = vec![grown(Aspect::Tone, "Formal", vec![talk])];
    page.extend((1..256).map(|n| grown(Aspect::Personality, &format!("{n}"), vec![])));
    let done = write(&bench, "lachesis", &owner, "page", page);
    assert!(matches!(done, Committed::Written(_)));
    let reader = Changing {
        bench: &bench,
        change: std::sync::Mutex::new(Some(Box::new(|| {
            bench.withdraw("talk");
            let name = vec![grown(Aspect::Name, "Mar", vec![])];
            write(&bench, "lachesis", &owner, "name", name);
        }))),
    };
    let store = MemoryProjection::new(EngineId::Lachesis);
    block(sync(&reader, &store, &owner)).unwrap();
    let shown = block(persona(&store, &owner)).unwrap();
    assert_eq!(shown["name"], "Mar");
    assert_eq!(shown.get("tone"), None);
}
