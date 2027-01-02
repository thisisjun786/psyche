// SPDX-License-Identifier: AGPL-3.0-only
use psys_outlets::{At, BoxFuture, Cancel, Json, Owner, model::Instructions, outlets::*};
use psys_runtime::host::dispatch::{AssemblyError, Clock, Dispatcher, Failure, Reason, plug_test};
use std::sync::{Arc, Mutex, mpsc};
use tokio::sync::{Notify, watch};

fn owner() -> Owner {
    Owner::new("app", "owner", "agent").unwrap()
}

fn opening() -> OpeningIn {
    OpeningIn {
        owner: owner(),
        session: "s".into(),
    }
}

fn heard() -> HeardIn {
    HeardIn {
        owner: owner(),
        session: "s".into(),
        words: "hello".into(),
    }
}

fn act() -> ActIn {
    ActIn {
        owner: owner(),
        session: "s".into(),
        tool: "send".into(),
        args: Json("{}".into()),
        outward: true,
    }
}

fn note(text: &str) -> Note {
    Note {
        text: text.into(),
        seen: Seen::ModelOnly,
        from: vec![SourceRef {
            id: "record:1".into(),
            revision: 1,
        }],
    }
}

struct Fixed<T>(&'static str, T);
impl<O: Outlet> Plug<O> for Fixed<O::Out>
where
    O::Out: Clone + Sync,
{
    fn name(&self) -> &str {
        self.0
    }
    fn at<'a>(&'a self, _: &'a O::In, cx: &'a Cx) -> BoxFuture<'a, Result<O::Out, PlugError>> {
        assert_eq!(cx.deadline.0 - cx.now.0, O::LIMIT_MS);
        match self.0 {
            "fail" => Box::pin(async { Err(PlugError("sensitive\nerror".into())) }),
            "panic" => panic!("before future"),
            "unwind" => Box::pin(async { panic!("in future") }),
            _ => Box::pin(async { Ok(self.1.clone()) }),
        }
    }
}

#[test]
fn names_are_unique_across_the_entire_assembly() {
    for cross_outlet in [false, true] {
        let mut plugs = Plugs::default();
        plugs.opening.push(Box::new(Fixed("engine", vec![])));
        let outlet = if cross_outlet {
            plugs.child_ended.push(Box::new(Fixed("engine", ())));
            ChildEnded::NAME
        } else {
            plugs.opening.push(Box::new(Fixed("engine", vec![])));
            Opening::NAME
        };
        assert_eq!(
            Dispatcher::new(plugs).err(),
            Some(AssemblyError::DuplicateName {
                outlet,
                name: "engine".into(),
            })
        );
    }
    Dispatcher::new(Plugs {
        opening: vec![Box::new(Fixed("engine.open", vec![]))],
        child_ended: vec![Box::new(Fixed("engine.child", ()))],
        ..Plugs::default()
    })
    .unwrap();
}

#[test]
fn invalid_names_are_rejected_without_rewriting_them() {
    for name in ["", " ", "Mixed", " name", "name ", "a b", "a\nb", "a\0b"] {
        let result = Dispatcher::new(Plugs {
            ended: vec![Box::new(Fixed(name, Look::Nothing))],
            ..Plugs::default()
        });
        assert_eq!(
            result.err(),
            Some(AssemblyError::InvalidName {
                outlet: Ended::NAME
            })
        );
    }
    // Even historical records with malformed names remain one JSON line.
    let record = Failure {
        outlet: Opening::NAME.into(),
        plug: "too\nlong".into(),
        reason: Reason::Oversized,
    };
    let line = serde_json::to_string(&record).unwrap();
    assert_eq!(line.lines().count(), 1);
    assert_eq!(serde_json::from_str::<Failure>(&line).unwrap(), record);
}

#[test]
fn a_declaration_that_cannot_take_effect_refuses_the_assembly() {
    use psys_outlets::outlets::Required;
    let build = |declared: &[(&str, &'static str)]| {
        let mut plugs = Plugs {
            heard: vec![Box::new(Fixed("acme.heard", vec![]))],
            ended: vec![Box::new(Fixed("acme.ended", Look::Nothing))],
            ..Plugs::default()
        };
        for (plug, engine) in declared {
            plugs.require(plug, Required::engine(engine));
        }
        Dispatcher::new(plugs).err()
    };
    let refused = |plug: &str| Some(AssemblyError::Declaration { plug: plug.into() });
    assert_eq!(build(&[("acme.heard", "Acme")]), None);
    assert_eq!(build(&[("acme.herd", "Acme")]), refused("acme.herd"));
    // This outlet has no answer the run could wait for.
    assert_eq!(build(&[("acme.ended", "Acme")]), refused("acme.ended"));
    assert_eq!(
        build(&[("acme.heard", "Acme"), ("acme.heard", "Other")]),
        refused("acme.heard")
    );
    for engine in ["", "two words", "line\nbreak", "기억"] {
        assert_eq!(build(&[("acme.heard", engine)]), refused("acme.heard"));
    }
}

#[test]
fn name_lookup_is_isolated_and_rejects_panics_and_unstable_names() {
    use std::sync::atomic::{AtomicBool, Ordering};
    struct Identity {
        caller: std::thread::ThreadId,
        panic: bool,
        called: AtomicBool,
    }
    impl Plug<ChildEnded> for Identity {
        fn name(&self) -> &str {
            assert_ne!(std::thread::current().id(), self.caller);
            assert!(!self.panic, "identity unavailable");
            if self.called.swap(true, Ordering::SeqCst) {
                "second"
            } else {
                "first"
            }
        }
        fn at<'a>(&'a self, _: &'a ChildIn, _: &'a Cx) -> BoxFuture<'a, Result<(), PlugError>> {
            panic!("invalid plug must not be invoked")
        }
    }
    for panic in [false, true] {
        let error = Dispatcher::new(Plugs {
            child_ended: vec![Box::new(Identity {
                caller: std::thread::current().id(),
                panic,
                called: AtomicBool::new(false),
            })],
            ..Plugs::default()
        })
        .err();
        let outlet = ChildEnded::NAME;
        assert_eq!(
            error,
            Some(if panic {
                AssemblyError::NameLookup {
                    outlet,
                    reason: Reason::Panic,
                }
            } else {
                AssemblyError::InvalidName { outlet }
            })
        );
    }
}

#[tokio::test]
async fn empty_assembly_leaves_gate_and_session_available() {
    let host = Dispatcher::new(Plugs::default()).unwrap();
    let cancel = Cancel::default();
    assert_eq!(
        host.act_before(act(), &cancel).await.value,
        Narrow::NoObjection
    );
    assert_eq!(
        host.instructing(opening(), &cancel).await.value,
        Some(vec![])
    );
}

#[tokio::test]
async fn strictest_objection_or_failure_denies() {
    let cancel = Cancel::default();
    for (name, last, expected) in [
        ("ok", Narrow::NoObjection, Narrow::Ask("why".into())),
        (
            "deny",
            Narrow::Deny("stop".into()),
            Narrow::Deny("stop".into()),
        ),
        (
            "fail",
            Narrow::NoObjection,
            Narrow::Deny("act.before unavailable".into()),
        ),
        (
            "long",
            Narrow::Ask("x".repeat(ActBefore::MAX_CHARS + 1)),
            Narrow::Deny("act.before unavailable".into()),
        ),
    ] {
        let host = Dispatcher::new(Plugs {
            act_before: vec![
                Box::new(Fixed("ask", Narrow::Ask("why".into()))),
                Box::new(Fixed(name, last)),
            ],
            ..Plugs::default()
        })
        .unwrap();
        assert_eq!(host.act_before(act(), &cancel).await.value, expected);
    }
}

#[tokio::test]
async fn reject_whole_contribution_and_record_one_line_per_failure() {
    let limit = note(&"한".repeat(Opening::MAX_CHARS));
    let host = Dispatcher::new(Plugs {
        instructing: vec![
            Box::new(Fixed("one", Instructions::default())),
            Box::new(Fixed(
                "two",
                Instructions {
                    fixed: "x".repeat(Instructing::MAX_CHARS),
                    session: "y".into(),
                },
            )),
        ],
        opening: vec![
            Box::new(Fixed("fail", vec![])),
            Box::new(Fixed("panic", vec![])),
            Box::new(Fixed("ok", vec![limit.clone()])),
            Box::new(Fixed("unwind", vec![])),
            Box::new(Fixed("too-long", vec![limit.clone(), note("x")])),
        ],
        ..Plugs::default()
    })
    .unwrap();
    let cancel = Cancel::default();
    let instructions = host.instructing(opening(), &cancel).await;
    assert_eq!(instructions.value, None);
    assert_eq!(instructions.failures[0].reason, Reason::Oversized);
    for panic_reason in [Reason::Panic, Reason::Quarantined] {
        let report = host.opening(opening(), &cancel).await;
        assert_eq!(report.value, [("ok".into(), limit.clone())]);
        assert_eq!(report.failures.len(), 4);
        for (failure, (plug, reason)) in report.failures.into_iter().zip([
            ("fail", Reason::Failed),
            ("panic", panic_reason.clone()),
            ("unwind", panic_reason),
            ("too-long", Reason::Oversized),
        ]) {
            assert_eq!(
                failure,
                Failure {
                    outlet: Opening::NAME.into(),
                    plug: plug.into(),
                    reason
                }
            );
            let line = serde_json::to_string(&failure).unwrap();
            assert_eq!(line.lines().count(), 1);
            assert!(!line.contains("sensitive"));
            assert_eq!(serde_json::from_str::<Failure>(&line).unwrap(), failure);
        }
    }
}

struct Recall(&'static str, Arc<Notify>);
impl Plug<Heard> for Recall {
    fn name(&self) -> &str {
        self.0
    }
    fn at<'a>(
        &'a self,
        input: &'a HeardIn,
        _: &'a Cx,
    ) -> BoxFuture<'a, Result<Vec<Note>, PlugError>> {
        Box::pin(async move {
            assert_eq!(input.words, "hello");
            if self.0 == "first" {
                self.1.notified().await;
            } else {
                self.1.notify_one();
            }
            Ok(vec![note(self.0)])
        })
    }
}

#[tokio::test]
async fn concurrent_answers_stand_in_assembly_order_and_kit_checks_real_plug() {
    let signal = Arc::new(Notify::new());
    let host = Dispatcher::new(Plugs {
        heard: vec![
            Box::new(Recall("first", signal.clone())),
            Box::new(Recall("second", signal.clone())),
        ],
        ..Plugs::default()
    })
    .unwrap();
    let report = host.heard(heard(), &Cancel::default()).await;
    assert!(report.failures.is_empty());
    assert_eq!(
        report.value,
        [
            ("first".into(), note("first")),
            ("second".into(), note("second"))
        ]
    );
    plug_test::check::<Heard>(
        Box::new(Recall("fixture", signal)),
        heard(),
        vec![note("fixture")],
    )
    .await;
}

#[tokio::test]
async fn optional_outlets_keep_successful_siblings() {
    let host = Dispatcher::new(Plugs {
        acts_after: vec![Box::new(Fixed("after", vec![note("a")]))],
        shortening: vec![Box::new(Fixed("keep", vec![note("k")]))],
        ended: vec![
            Box::new(Fixed("work", Look::Soon)),
            Box::new(Fixed("fail", Look::Nothing)),
        ],
        child_ended: vec![Box::new(Fixed("panic", ()))],
        ..Plugs::default()
    })
    .unwrap();
    let cancel = Cancel::default();
    let after = host
        .acts_after(
            ActsIn {
                owner: owner(),
                session: "s".into(),
                settled: vec![],
            },
            &cancel,
        )
        .await;
    assert_eq!(after.value, [("after".into(), note("a"))]);
    let keep = host
        .shortening(
            ShorteningIn {
                owner: owner(),
                session: "s".into(),
            },
            &cancel,
        )
        .await;
    assert_eq!(keep.value, [("keep".into(), note("k"))]);
    let end = host
        .ended(
            EndedIn {
                owner: owner(),
                session: None,
                label: "done".into(),
            },
            &cancel,
        )
        .await;
    assert_eq!(end.value, Look::Soon);
    assert_eq!(end.failures[0].reason, Reason::Failed);
    let child = host
        .child_ended(
            ChildIn {
                owner: owner(),
                parent: "p".into(),
                child: "c".into(),
                how: How::Done,
                carry: None,
            },
            &cancel,
        )
        .await;
    assert_eq!(child.failures[0].reason, Reason::Panic);
}

struct Manual {
    time: watch::Sender<At>,
    waiting: tokio::sync::mpsc::UnboundedSender<()>,
}
impl Clock for Manual {
    fn utc_offset_min(&self, at: At) -> Option<i32> {
        Some(if at.0 < 200 { -210 } else { 345 })
    }
    fn now(&self) -> At {
        *self.time.borrow()
    }
    fn until(&self, deadline: At) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            self.waiting.send(()).unwrap();
            self.time
                .subscribe()
                .wait_for(|at| *at >= deadline)
                .await
                .unwrap();
        })
    }
}

#[tokio::test]
async fn offset_is_sampled_at_each_dispatch() {
    struct Local;
    impl<O: Outlet<Out = Vec<Note>>> Plug<O> for Local {
        fn name(&self) -> &str {
            O::NAME
        }
        fn at<'a>(
            &'a self,
            _: &'a O::In,
            cx: &'a Cx,
        ) -> BoxFuture<'a, Result<Vec<Note>, PlugError>> {
            Box::pin(
                async move { Ok(vec![note(&format!("{} {:?}", cx.now.0, cx.utc_offset_min))]) },
            )
        }
    }
    let (waiting, _waits) = tokio::sync::mpsc::unbounded_channel();
    let clock = Arc::new(Manual {
        time: watch::channel(At(100)).0,
        waiting,
    });
    let host = Dispatcher::with_clock(
        Plugs {
            opening: vec![Box::new(Local)],
            heard: vec![Box::new(Local)],
            ..Default::default()
        },
        clock.clone(),
    )
    .unwrap();
    let cancel = Cancel::default();
    let first = host.opening(opening(), &cancel).await;
    clock.time.send_replace(At(200));
    let next = host.heard(heard(), &cancel).await;
    assert_eq!(first.value[0].1.text, "100 Some(-210)");
    assert_eq!(next.value[0].1.text, "200 Some(345)");
}

fn wall() -> u64 {
    let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    since.unwrap().as_millis() as u64
}

// The monotonic clock and the one on the wall part while a computer sleeps. Here
// only the first one moves, which shows the same mistake the other way round.
#[tokio::test]
async fn plugs_read_the_wall_again_when_the_clocks_part() {
    struct Now;
    impl Plug<Opening> for Now {
        fn name(&self) -> &str {
            "now"
        }
        fn at<'a>(
            &'a self,
            _: &'a OpeningIn,
            cx: &'a Cx,
        ) -> BoxFuture<'a, Result<Vec<Note>, PlugError>> {
            Box::pin(async move { Ok(vec![note(&cx.now.0.to_string())]) })
        }
    }
    let plugs = Plugs {
        opening: vec![Box::new(Now)],
        ..Default::default()
    };
    let host = Dispatcher::new(plugs).unwrap();
    for _ in 0..2 {
        tokio::time::pause();
        tokio::time::advance(std::time::Duration::from_secs(86_400)).await;
        // A plug answers from its own thread. Paused time would run to its limit first.
        tokio::time::resume();
        let report = host.opening(opening(), &Cancel::default()).await;
        let seen: u64 = report.value[0].1.text.parse().unwrap();
        assert!(seen.abs_diff(wall()) < 3_600_000, "{seen} is another day");
    }
}

struct WorkerProbe {
    seen: mpsc::Sender<(std::thread::ThreadId, tokio::runtime::Id)>,
    barrier: Option<tokio::sync::Barrier>,
}

impl Plug<Opening> for WorkerProbe {
    fn name(&self) -> &str {
        "probe"
    }
    fn at<'a>(
        &'a self,
        _: &'a OpeningIn,
        _: &'a Cx,
    ) -> BoxFuture<'a, Result<Vec<Note>, PlugError>> {
        Box::pin(async move {
            let thread = std::thread::current().id();
            self.seen
                .send((thread, tokio::runtime::Handle::current().id()))
                .unwrap();
            if let Some(barrier) = &self.barrier {
                barrier.wait().await;
            }
            Ok(vec![])
        })
    }
}

#[test]
fn healthy_slot_reuses_its_thread_with_the_current_callers_runtime() {
    let (seen, calls) = mpsc::channel();
    let host = Dispatcher::new(Plugs {
        opening: vec![Box::new(WorkerProbe {
            seen,
            barrier: None,
        })],
        ..Default::default()
    })
    .unwrap();
    let mut first = None;
    // Warm the slot once, then change the caller 128 times.
    for _ in 0..=128 {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        let report = runtime.block_on(host.opening(opening(), &Cancel::default()));
        assert!(report.failures.is_empty());
        let (thread, id) = calls.try_recv().unwrap();
        assert_eq!(id, runtime.handle().id());
        assert_ne!(thread, std::thread::current().id());
        assert_eq!(thread, *first.get_or_insert(thread));
    }
    // An idle worker still holds the probe. Dropping the slot must let
    // the worker exit and release that last sender.
    drop(host);
    assert_eq!(
        calls.recv_timeout(std::time::Duration::from_secs(2)),
        Err(mpsc::RecvTimeoutError::Disconnected)
    );
}

#[tokio::test]
async fn concurrent_calls_can_exceed_the_four_idle_threads_kept_per_slot() {
    let (seen, calls) = mpsc::channel();
    let host = Dispatcher::new(Plugs {
        opening: vec![Box::new(WorkerProbe {
            seen,
            barrier: Some(tokio::sync::Barrier::new(5)),
        })],
        ..Default::default()
    })
    .unwrap();
    let cancel = Cancel::default();
    let call = || host.opening(opening(), &cancel);
    let burst = async || {
        let (a, b, c, d, e) = tokio::join!(call(), call(), call(), call(), call());
        for report in [a, b, c, d, e] {
            assert!(report.failures.is_empty());
        }
        let threads: std::collections::HashSet<_> = calls.try_iter().map(|(id, _)| id).collect();
        assert_eq!(threads.len(), 5);
        threads
    };
    let first = burst().await;
    let second = burst().await;
    assert_eq!(first.intersection(&second).count(), 4);
}

struct Blocked {
    entered: tokio::sync::mpsc::UnboundedSender<Cancel>,
    release: Mutex<mpsc::Receiver<()>>,
}

struct Observer(
    tokio::sync::mpsc::UnboundedSender<Cancel>,
    Option<Arc<Notify>>,
);

impl Plug<ActBefore> for Observer {
    fn name(&self) -> &str {
        "observer"
    }
    fn at<'a>(&'a self, _: &'a ActIn, cx: &'a Cx) -> BoxFuture<'a, Result<Narrow, PlugError>> {
        self.0.send(cx.cancel.clone()).unwrap();
        Box::pin(async {
            if let Some(signal) = &self.1 {
                signal.notified().await;
            }
            Ok(Narrow::Ask("check".into()))
        })
    }
}

#[tokio::test]
async fn success_does_not_signal_stop() {
    let (entered, mut started) = tokio::sync::mpsc::unbounded_channel();
    let host = Dispatcher::new(Plugs {
        act_before: vec![Box::new(Observer(entered, None))],
        ..Plugs::default()
    })
    .unwrap();
    let report = host.act_before(act(), &Cancel::default()).await;
    assert_eq!(report.value, Narrow::Ask("check".into()));
    assert!(!started.recv().await.unwrap().is_cancelled());
}
impl Plug<ActBefore> for Blocked {
    fn name(&self) -> &str {
        "blocked"
    }
    fn at<'a>(&'a self, _: &'a ActIn, cx: &'a Cx) -> BoxFuture<'a, Result<Narrow, PlugError>> {
        assert_eq!(cx.now, At(100));
        self.entered.send(cx.cancel.clone()).unwrap();
        self.release.lock().unwrap().recv().unwrap();
        Box::pin(async { Ok(Narrow::NoObjection) })
    }
}

#[test]
fn deadline_and_stop_leave_blocked_thread_and_quarantine_only_its_plug() {
    // The manual clock is the only clock. Stopping must not need Tokio timers.
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    runtime.block_on(check_blocked_slot());
}

async fn check_blocked_slot() {
    for stop in [false, true] {
        let (waiting, mut waits) = tokio::sync::mpsc::unbounded_channel();
        let clock = Arc::new(Manual {
            time: watch::channel(At(100)).0,
            waiting,
        });
        let signal = Arc::new(Notify::new());
        let (observer, mut observed) = tokio::sync::mpsc::unbounded_channel();
        let (entered, mut started) = tokio::sync::mpsc::unbounded_channel();
        let (release, blocked) = mpsc::channel();
        let host = Dispatcher::with_clock(
            Plugs {
                act_before: vec![
                    Box::new(Observer(observer, Some(signal.clone()))),
                    Box::new(Blocked {
                        entered,
                        release: Mutex::new(blocked),
                    }),
                ],
                ..Plugs::default()
            },
            clock.clone(),
        )
        .unwrap();
        let cancel = Cancel::default();
        let (report, token) = tokio::join!(host.act_before(act(), &cancel), async {
            let token = started.recv().await.unwrap();
            // Advance only once the healthy sibling has finished, never
            // halfway through a healthy poll on a different CPU.
            waits.recv().await.unwrap();
            signal.notify_one();
            waits.recv().await.unwrap();
            assert!(!observed.recv().await.unwrap().is_cancelled());
            if stop {
                cancel.cancel();
            } else {
                clock.time.send_replace(At(100 + ActBefore::LIMIT_MS));
            }
            token
        });
        assert!(token.is_cancelled());
        assert!(matches!(report.value, Narrow::Deny(_)));
        assert_eq!(
            report.failures[0].reason,
            if stop {
                Reason::Cancelled
            } else {
                Reason::Late
            }
        );
        release.send(()).unwrap();
        signal.notify_one();
        let next = host.act_before(act(), &Cancel::default()).await;
        assert!(matches!(next.value, Narrow::Deny(_)));
        assert_eq!(
            next.failures,
            [Failure {
                outlet: ActBefore::NAME.into(),
                plug: "blocked".into(),
                reason: Reason::Quarantined
            }]
        );
    }
}

#[tokio::test]
#[should_panic(expected = "an objection that stands is not weakened")]
async fn the_dispatcher_check_rejects_an_expected_answer_that_weakens_the_floor() {
    struct Custom;
    #[derive(Clone, Debug, Eq, PartialEq)]
    struct Override;
    impl Answer for Override {
        fn keeps_floor(&self) -> bool {
            false
        }
    }
    impl Outlet for Custom {
        type In = ();
        type Out = Override;
        const NAME: &'static str = "custom.check";
        const WITHOUT: Without = Without::Deny;
        const LIMIT_MS: u64 = 500;
        const MAX_CHARS: usize = 0;
    }
    plug_test::check::<Custom>(Box::new(Fixed("override", Override)), (), Override).await;
}
