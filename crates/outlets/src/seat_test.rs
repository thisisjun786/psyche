// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The public test of a commit seat. The small seat of Icarus and the core's own seat both pass it.
use crate::{At, BoxFuture, Json, Owner, commit::*, outlets::SourceRef};
use std::{
    future::Future,
    pin::pin,
    task::{Context, Poll, Waker},
};

/// Runs a future that never waits for anything outside. A seat that needs a runtime passes its own `block`.
pub fn block<T>(f: impl Future<Output = T>) -> T {
    let mut f = pin!(f);
    loop {
        if let Poll::Ready(v) = f.as_mut().poll(&mut Context::from_waker(Waker::noop())) {
            return v;
        }
        std::thread::yield_now();
    }
}
/// What the test needs besides the seat. `reopen` is a new process on the same data.
pub trait Bench {
    fn seat(&self) -> &dyn Commit;
    fn reopen(&mut self);
    fn put(&self, source: &SourceRef);
    fn withdraw(&self, id: &str);
    fn block<T>(&self, f: BoxFuture<'_, T>) -> T {
        block(f)
    }
}
fn src(id: &str, revision: u64) -> SourceRef {
    SourceRef {
        id: id.into(),
        revision,
    }
}
fn who(person: &str) -> Owner {
    Owner::new("app", person, "a").unwrap()
}
fn step(key: &str, basis: &[SourceRef]) -> Step {
    Step {
        engine: "e".into(),
        owner: who("p"),
        key: StepKey(key.into()),
        basis: basis.to_vec(),
    }
}
fn says(body: &str, from: &[SourceRef]) -> Proposal {
    Proposal {
        kind: "k".into(),
        at: At(1),
        body: Json(body.into()),
        made_from: from.to_vec(),
    }
}

/// Every rule, each on a fresh bench. Returns the names of the rules that were broken.
pub fn broken<B: Bench>(fresh: impl Fn() -> B) -> Vec<&'static str> {
    const HOLD: u64 = 100;
    let claim = |b: &B, s: Step, now: u64| b.block(b.seat().claim(s, At(now), HOLD, 3)).unwrap();
    let yours = |b: &B, s: Step, now: u64| match claim(b, s, now) {
        Claimed::Yours(c) => Some(c),
        _ => None,
    };
    let commit = |b: &B, c: Claim, p: Proposal| b.block(b.seat().commit(c, p)).unwrap();
    let all = |b: &B, w: &Owner| b.block(b.seat().read("e", w, 0, 99)).unwrap();
    let mut out = vec![];
    let mut rule = |name: &'static str, f: &dyn Fn(&mut B) -> Option<bool>| {
        let mut b = fresh();
        b.block(b.seat().start("e")).unwrap();
        b.put(&src("s", 1));
        if f(&mut b) != Some(true) {
            out.push(name)
        }
    };
    let s1 = [src("s", 1)];
    rule("a step is committed and read back", &|b| {
        let c = yours(b, step("1", &s1), 0)?;
        let w = commit(b, c, says("x", &s1));
        Some(
            matches!(w, Committed::Written(_))
                && all(b, &who("p")).len() == 1
                && all(b, &who("q")).is_empty(),
        )
    });
    rule(
        "a committed step is not done again, also after a restart",
        &|b| {
            let c = yours(b, step("1", &s1), 0)?;
            commit(b, c, says("x", &s1));
            b.reopen();
            Some(claim(b, step("1", &s1), 999) == Claimed::Already && all(b, &who("p")).len() == 1)
        },
    );
    rule("two cannot hold one step", &|b| {
        let _c = yours(b, step("1", &s1), 0)?;
        Some(matches!(claim(b, step("1", &s1), 50), Claimed::Held(_)))
    });
    rule("a late holder cannot commit over the next one", &|b| {
        let old = yours(b, step("1", &s1), 0)?;
        let new = yours(b, step("1", &s1), 101)?;
        let late = commit(b, old, says("old", &s1));
        let w = commit(b, new, says("new", &s1));
        let r = all(b, &who("p"));
        Some(
            late == Committed::Refused(Refusal::NotHeld)
                && matches!(w, Committed::Written(_))
                && r.len() == 1
                && r[0].proposal.body.0 == "new",
        )
    });
    rule("a claim that was made up is refused", &|b| {
        Some(
            commit(b, Claim::issue(step("1", &s1), 1, 77), says("x", &s1))
                == Committed::Refused(Refusal::NotHeld)
                && all(b, &who("p")).is_empty(),
        )
    });
    rule(
        "what comes after a stop is not written, also when the engine runs again",
        &|b| {
            let c = yours(b, step("1", &s1), 0)?;
            let d = yours(b, step("2", &s1), 0)?;
            b.block(b.seat().stop("e")).unwrap();
            let x = commit(b, c, says("x", &s1));
            let no = claim(b, step("3", &s1), 0);
            b.block(b.seat().start("e")).unwrap();
            let y = commit(b, d, says("y", &s1));
            Some(
                x == Committed::Refused(Refusal::Stopped)
                    && y == Committed::Refused(Refusal::Stopped)
                    && no == Claimed::No(Refusal::Stopped)
                    && all(b, &who("p")).is_empty(),
            )
        },
    );
    rule("a stop is not forgotten by a restart", &|b| {
        b.block(b.seat().stop("e")).unwrap();
        b.reopen();
        Some(claim(b, step("1", &s1), 0) == Claimed::No(Refusal::Stopped))
    });
    rule("a source withdrawn meanwhile stops the commit", &|b| {
        let c = yours(b, step("1", &s1), 0)?;
        b.withdraw("s");
        let w = commit(b, c, says("x", &s1));
        Some(
            w == Committed::Refused(Refusal::Withdrawn)
                && claim(b, step("9", &s1), 0) == Claimed::No(Refusal::Withdrawn),
        )
    });
    rule("a source only the proposal names is checked too", &|b| {
        b.put(&src("t", 1));
        let c = yours(b, step("1", &s1), 0)?;
        b.withdraw("t");
        Some(
            commit(b, c, says("x", &[src("s", 1), src("t", 1)]))
                == Committed::Refused(Refusal::Withdrawn),
        )
    });
    rule("a source changed meanwhile stops the commit", &|b| {
        let c = yours(b, step("1", &s1), 0)?;
        b.put(&src("s", 2));
        Some(commit(b, c, says("x", &s1)) == Committed::Refused(Refusal::Changed))
    });
    rule("what was withdrawn is never read again", &|b| {
        let c = yours(b, step("1", &s1), 0)?;
        commit(b, c, says("x", &s1));
        b.withdraw("s");
        let now = all(b, &who("p")).is_empty();
        b.reopen();
        Some(now && all(b, &who("p")).is_empty())
    });
    rule("a step that keeps killing the process is given up", &|b| {
        for t in 0..3 {
            yours(b, step("1", &s1), t * 200)?;
            b.reopen();
        }
        let Claimed::GiveUp(c) = claim(b, step("1", &s1), 900) else {
            return Some(false);
        };
        Some(
            matches!(commit(b, c, says("none", &s1)), Committed::Written(_))
                && claim(b, step("1", &s1), 1900) == Claimed::Already,
        )
    });
    rule("yielding does not count as a try", &|b| {
        for t in 0..9 {
            let c = yours(b, step("1", &s1), t)?;
            b.block(b.seat().release(c)).unwrap();
        }
        Some(yours(b, step("1", &s1), 10).is_some())
    });
    out
}
