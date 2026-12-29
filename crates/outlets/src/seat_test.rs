// SPDX-License-Identifier: AGPL-3.0-only
//! The public test of a commit seat. Run this against each implementation.
mod batch;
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
    /// Drop the write at its first suspension. Synchronous seats finish on the
    /// first poll. Override to interrupt inside storage before `reopen`.
    fn interrupt(&mut self, claim: Claim, proposals: Vec<Proposal>) -> Result<Committed, Unsure> {
        let mut write = self.seat().commit(claim, proposals);
        self.block(Box::pin(std::future::poll_fn(move |cx| {
            Poll::Ready(match write.as_mut().poll(cx) {
                Poll::Pending => Err(Unsure("interrupted".into())),
                Poll::Ready(result) => result,
            })
        })))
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
        seen: None,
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

const HOLD: u64 = 100;
fn claim(b: &impl Bench, s: Step, now: u64) -> Claimed {
    b.block(b.seat().claim(s, At(now), HOLD, 3)).unwrap()
}
fn yours(b: &impl Bench, s: Step, now: u64) -> Option<Claim> {
    match claim(b, s, now) {
        Claimed::Yours(c) => Some(c),
        Claimed::Already | Claimed::Held(_) | Claimed::GiveUp(_) | Claimed::No(_) => None,
    }
}
fn commit(b: &impl Bench, c: Claim, p: Proposal) -> Committed {
    b.block(b.seat().commit(c, vec![p])).unwrap()
}
fn single(result: Committed) -> Option<u64> {
    let Committed::Written(numbers) = result else {
        return None;
    };
    let [seq] = numbers.as_slice() else {
        return None;
    };
    Some(*seq)
}
fn all(b: &impl Bench, w: &Owner) -> Vec<Record> {
    b.block(b.seat().read("e", w, 0, 99)).unwrap()
}

/// Run 31 rules, each on a fresh bench. One fault can break several rules.
pub fn broken<B: Bench>(fresh: impl Fn() -> B) -> Vec<&'static str> {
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
    rule("a first claim registers an outside source", &|b| {
        let fresh = [src("stretch", 3)];
        let c = yours(b, step("first", &fresh), 0)?;
        b.reopen();
        Some(
            claim(b, step("older", &[src("stretch", 2)]), 1) == Claimed::No(Refusal::Changed)
                && matches!(commit(b, c, says("x", &fresh)), Committed::Written(_)),
        )
    });
    rule("a higher revision fences an earlier claim", &|b| {
        let old = yours(b, step("old", &s1), 0)?;
        b.reopen();
        let raised = [src("s", 2)];
        let new = yours(b, step("new", &raised), 1)?;
        b.reopen();
        Some(
            commit(b, old, says("x", &s1)) == Committed::Refused(Refusal::Changed)
                && matches!(commit(b, new, says("y", &raised)), Committed::Written(_)),
        )
    });
    rule("a lower revision after commit is changed", &|b| {
        let c = yours(b, step("first", &s1), 0)?;
        if !matches!(
            commit(b, c, says("x", &[src("line", 7)])),
            Committed::Written(_)
        ) {
            return None;
        }
        b.reopen();
        let stale = [src("line", 6)];
        let c = yours(b, step("second", &s1), 1)?;
        Some(
            claim(b, step("stale", &stale), 1) == Claimed::No(Refusal::Changed)
                && commit(b, c, says("y", &stale)) == Committed::Refused(Refusal::Changed),
        )
    });
    rule("withdrawal before first sight is permanent", &|b| {
        b.withdraw("gone");
        b.reopen();
        let gone = src("gone", 9);
        let asked = [gone.clone(), src("unseen", 9), src("record:99", 1)];
        let denied = claim(b, step("gone", &asked[..1]), 0);
        let c = yours(b, step("other", &s1), 1)?;
        Some(
            denied == Claimed::No(Refusal::Withdrawn)
                && commit(b, c, says("x", &[src("gone", 10)]))
                    == Committed::Refused(Refusal::Withdrawn)
                && b.block(b.seat().fallen(&asked)).unwrap() == [gone, asked[2].clone()]
                && claim(b, step("fake", &asked[2..]), 2) == Claimed::No(Refusal::Withdrawn),
        )
    });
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
        Some(claim(b, step("1", &s1), 50) == Claimed::Held(At(HOLD)))
    });
    rule("a clock that went back does not keep a step held", &|b| {
        let old = yours(b, step("1", &s1), 1_000_000)?;
        b.reopen();
        // Exactly two holds still counts. One millisecond further back does not.
        if claim(b, step("1", &s1), 999_900) != Claimed::Held(At(1_000_100)) {
            return None;
        }
        let new = yours(b, step("1", &s1), 999_899)?;
        Some(
            commit(b, old, says("old", &s1)) == Committed::Refused(Refusal::NotHeld)
                && matches!(commit(b, new, says("new", &s1)), Committed::Written(_)),
        )
    });
    rule("made-up and superseded claims are refused", &|b| {
        let old = yours(b, step("1", &s1), 0)?;
        let forged = Claim::issue(step("unclaimed", &s1), old.generation(), 77);
        let refused = commit(b, forged, says("x", &s1));
        let empty = all(b, &who("p")).is_empty();
        let new = yours(b, step("1", &s1), 101)?;
        let late = commit(b, old, says("old", &s1));
        let w = commit(b, new, says("new", &s1));
        let r = all(b, &who("p"));
        Some(
            refused == Committed::Refused(Refusal::NotHeld)
                && empty
                && late == Committed::Refused(Refusal::NotHeld)
                && matches!(w, Committed::Written(_))
                && r.len() == 1
                && r[0].proposal.body.0 == "new",
        )
    });
    rule("a stopped engine refuses new claims", &|b| {
        b.block(b.seat().stop("e")).unwrap();
        Some(claim(b, step("3", &s1), 0) == Claimed::No(Refusal::Stopped))
    });
    rule("what comes after a stop is not written", &|b| {
        let c = yours(b, step("1", &s1), 0)?;
        b.block(b.seat().stop("e")).unwrap();
        Some(
            commit(b, c, says("x", &s1)) == Committed::Refused(Refusal::Stopped)
                && all(b, &who("p")).is_empty(),
        )
    });
    rule(
        "what comes after a stop is not written, also when the engine runs again",
        &|b| {
            let d = yours(b, step("2", &s1), 0)?;
            let generation = b.block(b.seat().stop("e")).unwrap();
            b.block(b.seat().start("e")).unwrap();
            let raised = generation > d.generation();
            let y = commit(b, d, says("y", &s1));
            Some(
                raised && y == Committed::Refused(Refusal::Stopped) && all(b, &who("p")).is_empty(),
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
    let withdraw_hint = |b: &mut B| {
        b.put(&src("hint", 1));
        let c = yours(b, step("1", &[src("hint", 1)]), 0)?;
        let n = single(commit(b, c, says("x", &s1)))?;
        b.withdraw("hint");
        b.reopen();
        Some(src(&format!("record:{n}"), 1))
    };
    rule("a basis-only withdrawal leaves the record readable", &|b| {
        withdraw_hint(b)?;
        Some(all(b, &who("p")).len() == 1)
    });
    rule("a basis-only withdrawal leaves the record usable", &|b| {
        let record = [withdraw_hint(b)?];
        Some(
            b.block(b.seat().fallen(&record)).unwrap().is_empty()
                && yours(b, step("2", &record), 0).is_some(),
        )
    });
    rule(
        "a finished step stays finished when its content was withdrawn",
        &|b| {
            let c = yours(b, step("1", &s1), 0)?;
            commit(b, c, says("x", &s1));
            b.withdraw("s");
            b.reopen();
            let d = b.block(b.seat().done("e", &who("p"), 0, 99)).unwrap();
            let other = b.block(b.seat().done("e", &who("q"), 0, 99)).unwrap();
            Some(d.len() == 1 && d[0].1 == StepKey("1".into()) && other.is_empty())
        },
    );
    rule(
        "a session can ask what has fallen, also after a restart",
        &|b| {
            let c = yours(b, step("1", &s1), 0)?;
            let n = single(commit(b, c, says("x", &s1)))?;
            b.put(&src("t", 1));
            let asked = [src("t", 1), src(&format!("record:{n}"), 1)];
            let ask = |b: &B| b.block(b.seat().fallen(&asked)).unwrap();
            let before = ask(b);
            b.withdraw("s");
            b.reopen();
            Some(before.is_empty() && ask(b) == [asked[1].clone()])
        },
    );
    rule(
        "two different steps cannot take the same place in an order",
        &|b| {
            let at = |k: &str, n: u64| Step {
                seen: Some(n),
                ..step(k, &s1)
            };
            let (x, y) = (yours(b, at("gap", 0), 0)?, yours(b, at("meet", 0), 0)?);
            let n = single(commit(b, x, says("x", &s1)))?;
            let second = commit(b, y, says("y", &s1));
            let z = yours(b, at("next", n), 0)?;
            Some(
                second == Committed::Refused(Refusal::Changed)
                    && matches!(commit(b, z, says("z", &s1)), Committed::Written(_)),
            )
        },
    );
    rule(
        "a withdrawal reaches what was made from a record, through every step",
        &|b| {
            let c = yours(b, step("1", &s1), 0)?;
            let one = single(commit(b, c, says("x", &s1)))?;
            let two = [src(&format!("record:{one}"), 1)];
            let c = yours(b, step("2", &two), 0)?;
            let n = single(commit(b, c, says("y", &two)))?;
            let three = [src(&format!("record:{n}"), 1)];
            let c = yours(b, step("3", &three), 0)?;
            let before = all(b, &who("p")).len();
            b.withdraw("s");
            Some(
                before == 2
                    && all(b, &who("p")).is_empty()
                    && commit(b, c, says("z", &three)) == Committed::Refused(Refusal::Withdrawn),
            )
        },
    );
    rule("claims count before the model answers", &|b| {
        for t in 0..3 {
            yours(b, step("1", &s1), t * 200)?;
        }
        Some(matches!(claim(b, step("1", &s1), 900), Claimed::GiveUp(_)))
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
    rule(
        "only the dependent record falls in a batch",
        &batch::withdraw,
    );
    rule(
        "a withdrawal crosses a diamond once and preserves standing relatives",
        &batch::diamond,
    );
    rule("one refused proposal leaves no batch", &batch::refuse);
    rule("an interrupted batch is all or nothing", &batch::interrupt);
    rule(
        "an empty step finishes once and advances seen",
        &batch::empty,
    );
    out
}
