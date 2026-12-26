// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use psyche_outlets::{
    At, Json, Owner,
    commit::*,
    outlets::SourceRef,
    seat_test::{Bench, block, broken},
};
use psyche_runtime::drive::seat::FileSeat;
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

impl psyche_runtime::drive::seat_test::Bench for Proof {
    fn seat(&self) -> &dyn psyche_runtime::drive::DriverSeat {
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
    psyche_runtime::drive::seat_test::check(fresh()).await;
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
        block(seat.commit(forged, proposal())).unwrap(),
        Committed::Refused(Refusal::NotHeld)
    );
    let mut denied = proposal();
    denied.kind = "other".into();
    assert_eq!(
        block(seat.commit(c, denied)).unwrap(),
        Committed::Refused(Refusal::NotAllowed)
    );
    let c = claim(&seat, step("two"));
    let released = Claim::issue(c.step().clone(), c.generation(), 0);
    block(seat.release(c)).unwrap();
    assert_eq!(
        block(seat.commit(released, proposal())).unwrap(),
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
            Proposal {
                made_from,
                ..proposal()
            },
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
        Committed::Written(1)
    );
    assert_eq!(
        write(&p.seat, "raise", vec![line(4)]),
        Committed::Written(2)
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
        block(p.seat.commit(c, proposal())).unwrap(),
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
        block(p.seat.commit(c, proposal())).unwrap(),
        Committed::Written(1)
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
        panic!("writer survived: {:?}", block(seat.commit(c, large)));
    }

    let mut p = fresh();
    block(p.seat.start("proof")).unwrap();
    let c = claim(&p.seat, step("first"));
    assert_eq!(
        block(p.seat.commit(c, proposal())).unwrap(),
        Committed::Written(1)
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
        block(p.seat.commit(c, proposal())).unwrap(),
        Committed::Written(2)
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
