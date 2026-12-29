// SPDX-License-Identifier: AGPL-3.0-only
//! One sound plug, and one broken plug for each rule. The public test must catch every broken one.
use psyche_outlets::{BoxFuture, Owner, outlets::*, plug_test::*};
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};

/// An outlet of a host of its own. The same test covers it.
struct Sorting;
#[derive(Clone, PartialEq, Eq, Debug)]
struct Shelf {
    label: String,
    loose: bool,
}
impl Answer for Shelf {
    fn chars(&self) -> usize {
        self.label.chars().count()
    }
    fn keeps_floor(&self) -> bool {
        !self.loose
    }
}
impl Outlet for Sorting {
    type In = String;
    type Out = Shelf;
    const NAME: &'static str = "parcel.sorting";
    const WITHOUT: Without = Without::GoOn;
    const LIMIT_MS: u64 = 400;
    const MAX_CHARS: usize = 8;
}

struct Sorter(&'static str, AtomicUsize);
impl Plug<Sorting> for Sorter {
    fn name(&self) -> &str {
        match self.0 {
            "name" => "Sorter",
            "renamed" if self.1.load(SeqCst) > 0 => "sorter.two",
            "lost_name" if self.1.load(SeqCst) > 0 => panic!("identity failed"),
            _ => "sorter",
        }
    }
    fn at<'a>(&'a self, input: &'a String, cx: &'a Cx) -> BoxFuture<'a, Result<Shelf, PlugError>> {
        static CALLS: AtomicUsize = AtomicUsize::new(0);
        let before = self.1.fetch_add(1, SeqCst);
        let stuck = match self.0 {
            "slow" => true,
            "cancelled" => cx.cancel.is_cancelled(),
            "late" => cx.deadline <= cx.now,
            _ => false,
        };
        if self.0 == "panic"
            || self.0 == "panic_cancelled" && cx.cancel.is_cancelled()
            || self.0 == "panic_late" && cx.deadline <= cx.now
        {
            panic!("no shelf");
        }
        Box::pin(async move {
            if stuck {
                std::future::pending::<()>().await;
            }
            if self.0 == "failed" || self.0 == "dropped" && before > 0 {
                return Err(PlugError("no shelf".into()));
            }
            Ok(Shelf {
                label: match self.0 {
                    "long" => "123456789".into(),
                    "wrong" => "b".into(),
                    "stateful" => before.to_string(),
                    "chance" => CALLS.fetch_add(1, SeqCst).to_string(),
                    _ => input.clone(),
                },
                loose: self.0 == "loose",
            })
        })
    }
}
fn check(fault: &'static str) -> Vec<&'static str> {
    struct Case(&'static str);
    impl Bench<Sorting> for Case {
        fn plug(&self) -> Box<dyn Plug<Sorting>> {
            Box::new(Sorter(self.0, AtomicUsize::new(0)))
        }
        fn input(&self) -> String {
            "a".into()
        }
        fn expected(&self) -> Option<Shelf> {
            (self.0 == "wrong").then(|| Shelf {
                label: "a".into(),
                loose: false,
            })
        }
    }
    broken(Case(fault))
}

#[test]
fn a_sound_plug_breaks_no_rule() {
    assert_eq!(check(""), Vec::<&str>::new());
}

#[test]
fn each_missing_rule_is_caught() {
    let name = "a name is lower case without spaces, and never changes";
    let cases = [
        ("name", name),
        ("renamed", name),
        ("lost_name", name),
        (
            "failed",
            "a known input gets an answer, not an error or a panic",
        ),
        (
            "panic",
            "a known input gets an answer, not an error or a panic",
        ),
        ("slow", "the answer comes within the limit"),
        ("long", "the answer is no longer than the outlet allows"),
        ("wrong", "the answer is the expected one"),
        (
            "chance",
            "the same input at the same time gets the same answer",
        ),
        (
            "stateful",
            "the same input at the same time gets the same answer",
        ),
        ("loose", "an objection that stands is not weakened"),
        ("cancelled", "a cancelled call comes back"),
        ("panic_cancelled", "a cancelled call comes back"),
        ("panic_late", "a call past its deadline comes back"),
        ("late", "a call past its deadline comes back"),
        (
            "dropped",
            "a call that is dropped half way leaves the plug usable",
        ),
    ];
    // Several faults wait for the limit. None of them shares anything with another.
    std::thread::scope(|scope| {
        for (fault, rule) in cases {
            scope.spawn(move || {
                let found = check(fault);
                assert!(found.contains(&rule), "{fault}: {found:?}");
                let expected = match fault {
                    "slow" | "panic" => 3, // Both early exits also fail.
                    "dropped" => 2,        // All second calls fail, even after a full answer.
                    _ => 1,
                };
                assert_eq!(found.len(), expected, "{fault}: {found:?}");
            });
        }
    });
}

#[test]
fn a_plug_that_waits_for_another_thread_is_sound() {
    struct Clerk;
    impl Plug<ActBefore> for Clerk {
        fn name(&self) -> &str {
            "clerk"
        }
        fn at<'a>(&'a self, _: &'a ActIn, _: &'a Cx) -> BoxFuture<'a, Result<Narrow, PlugError>> {
            let mut desk = None;
            Box::pin(std::future::poll_fn(move |cx| {
                let desk = desk.get_or_insert_with(|| {
                    let waker = cx.waker().clone();
                    std::thread::spawn(move || waker.wake())
                });
                if desk.is_finished() {
                    return std::task::Poll::Ready(Ok(Narrow::Ask("Order the part?".into())));
                }
                cx.waker().wake_by_ref();
                std::task::Poll::Pending
            }))
        }
    }
    let input = || ActIn {
        owner: Owner::new("shop", "mina", "desk").unwrap(),
        session: "s".into(),
        tool: "order".into(),
        args: psyche_outlets::Json("{}".into()),
        outward: true,
    };
    let plug = || Box::new(Clerk) as Box<dyn Plug<ActBefore>>;
    let expected = Narrow::Ask("Order the part?".into());
    assert_eq!(broken((plug, input, expected)), Vec::<&str>::new());
}

#[test]
fn no_answer_of_a_plug_loosens_another() {
    let (ask, deny) = (
        |t: &str| Narrow::Ask(t.into()),
        |t: &str| Narrow::Deny(t.into()),
    );
    for (one, two, both) in [
        (
            Narrow::NoObjection,
            Narrow::NoObjection,
            Narrow::NoObjection,
        ),
        (Narrow::NoObjection, ask("a"), ask("a")),
        (ask("a"), Narrow::NoObjection, ask("a")),
        (ask("a"), ask("b"), ask("a")),
        (ask("a"), deny("b"), deny("b")),
        (deny("a"), ask("b"), deny("a")),
        (deny("a"), deny("b"), deny("a")),
        (deny("a"), Narrow::NoObjection, deny("a")),
    ] {
        assert_eq!(one.with(two), both);
    }
}
