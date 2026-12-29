// SPDX-License-Identifier: AGPL-3.0-only
//! The public test of a plug. Run this against each plug, whatever outlet it stands in.
use crate::{At, BoxFuture, Cancel, outlets::*};
use std::{
    future::Future,
    panic::{AssertUnwindSafe, catch_unwind},
    pin::pin,
    sync::{
        Arc,
        mpsc::{self, RecvTimeoutError},
    },
    task::{Context, Poll, Wake, Waker},
    thread::{self, Thread},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

struct Unpark(Thread);
impl Wake for Unpark {
    fn wake(self: Arc<Self>) {
        self.0.unpark();
    }
}
/// Runs a future on this thread. A plug that needs a runtime passes its own `block`.
pub fn block<T>(f: impl Future<Output = T>) -> T {
    let mut f = pin!(f);
    let waker = Waker::from(Arc::new(Unpark(thread::current())));
    loop {
        if let Poll::Ready(v) = f.as_mut().poll(&mut Context::from_waker(&waker)) {
            return v;
        }
        thread::park();
    }
}

/// What the test needs besides the plug. A tuple of a way to make the plug, a way to make the input and the expected
/// answer is the shortest one.
pub trait Bench<O: Outlet>: Send + Sync + 'static {
    /// A new plug on the same data each time.
    fn plug(&self) -> Box<dyn Plug<O>>;
    fn input(&self) -> O::In;
    /// The exact answer to `input`, if it is known.
    fn expected(&self) -> Option<O::Out> {
        None
    }
    /// Called on a thread of its own. Build a new runtime here rather than enter the one that runs the test.
    fn block<T>(&self, f: BoxFuture<'_, T>) -> T {
        block(f)
    }
}
impl<O, P, I> Bench<O> for (P, I, O::Out)
where
    O: Outlet,
    O::Out: Clone + Sync + 'static,
    P: Fn() -> Box<dyn Plug<O>> + Send + Sync + 'static,
    I: Fn() -> O::In + Send + Sync + 'static,
{
    fn plug(&self) -> Box<dyn Plug<O>> {
        self.0()
    }
    fn input(&self) -> O::In {
        self.1()
    }
    fn expected(&self) -> Option<O::Out> {
        Some(self.2.clone())
    }
}

#[derive(Debug)]
enum Fault {
    Late,
    Failed,
}

// A plug that blocks keeps its thread, as it would in a host. The test goes on without it.
fn within<O: Outlet, B: Bench<O>, T: Send + 'static>(
    bench: &Arc<B>,
    ask: impl FnOnce(&B, &dyn Plug<O>, &O::In, &dyn Fn()) -> Result<T, PlugError> + Send + 'static,
) -> Result<T, Fault> {
    let (send, receive) = mpsc::channel();
    let bench = bench.clone();
    thread::spawn(move || {
        let done = catch_unwind(AssertUnwindSafe(|| {
            let (plug, input) = (bench.plug(), bench.input());
            // The limit starts with the call, not with the making of the plug.
            let start = || {
                let _ = send.send(None);
            };
            start();
            ask(&bench, &*plug, &input, &start)
        }));
        let _ = send.send(Some(done));
    });
    // Each call gets its own deadline, even when the test reuses a plug.
    let mut answer = receive.recv().map_err(|_| RecvTimeoutError::Disconnected);
    while matches!(answer, Ok(None)) {
        answer = receive.recv_timeout(Duration::from_millis(O::LIMIT_MS));
    }
    match answer {
        Ok(Some(Ok(Ok(value)))) => Ok(value),
        Err(RecvTimeoutError::Timeout) => Err(Fault::Late),
        _ => Err(Fault::Failed),
    }
}

/// Run every rule, each on a new plug. One fault can break several rules.
pub fn broken<O: Outlet>(bench: impl Bench<O>) -> Vec<&'static str>
where
    O::Out: Answer,
{
    let bench = Arc::new(bench);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    let cx = move |left: u64| Cx {
        now: At(now),
        utc_offset_min: None,
        deadline: At(now + left),
        cancel: Cancel::default(),
    };
    let mut out = vec![];
    let mut rule = |name, holds: bool| {
        if !holds {
            out.push(name);
        }
    };

    let answer = within(&bench, move |b, plug, input, _| {
        b.block(plug.at(input, &cx(O::LIMIT_MS)))
    });
    let answered = answer.is_ok();
    let name = || {
        within(&bench, move |b, plug, input, _| {
            let before = plug.name().to_owned();
            if answered {
                let _ = b.block(plug.at(input, &cx(O::LIMIT_MS)));
            }
            Ok((is_plug_name(&before) && plug.name() == before).then_some(before))
        })
        .ok()
        .flatten()
    };
    let first = name();
    rule(
        "a name is lower case without spaces, and never changes",
        first.is_some() && first == name(),
    );

    rule(
        "a known input gets an answer, not an error or a panic",
        !matches!(answer, Err(Fault::Failed)),
    );
    rule(
        "the answer comes within the limit",
        !matches!(answer, Err(Fault::Late)),
    );
    if let Ok(answer) = &answer {
        rule(
            "the answer is no longer than the outlet allows",
            answer.chars() <= O::MAX_CHARS,
        );
        rule(
            "the answer is the expected one",
            bench.expected().is_none_or(|e| e == *answer),
        );
        let repeated = within(&bench, move |b, plug, input, restart| {
            let first = b.block(plug.at(input, &cx(O::LIMIT_MS)))?;
            restart();
            let second = b.block(plug.at(input, &cx(O::LIMIT_MS)))?;
            Ok((first, second))
        });
        rule(
            "the same input at the same time gets the same answer",
            repeated.is_ok_and(|(first, second)| first == *answer && second == first),
        );
        rule(
            "an objection that stands is not weakened",
            answer.keeps_floor(),
        );
    }

    // The host throws away what comes back in these two. Only that it comes back counts.
    let returns = |left: u64, cancelled: bool| {
        let back = within(&bench, move |b, plug, input, _| {
            let cx = cx(left);
            if cancelled {
                cx.cancel.cancel();
            }
            // An explicit PlugError is a reply. A panic is not.
            let _ = b.block(plug.at(input, &cx));
            Ok(())
        });
        back.is_ok()
    };
    rule("a cancelled call comes back", returns(O::LIMIT_MS, true));
    rule("a call past its deadline comes back", returns(0, false));

    let resumed = within(&bench, move |b, plug, input, restart| {
        let cx = cx(O::LIMIT_MS);
        let mut call = plug.at(input, &cx);
        b.block(Box::pin(std::future::poll_fn(move |task| {
            // The host drops a call where it waits. Do the same after the first step.
            let _ = call.as_mut().poll(task);
            Poll::Ready(())
        })));
        restart();
        b.block(plug.at(input, &cx))
    });
    rule(
        "a call that is dropped half way leaves the plug usable",
        !answered || resumed.is_ok(),
    );
    out
}
