// SPDX-License-Identifier: AGPL-3.0-only
//! Keep View futures on their caller's executor. Only synchronous in-memory
//! scans move to worker threads. A pending operation needs a deadline wake
//! even when the underlying port never wakes its caller.
use psys_outlets::commit::Unsure;
use std::{
    future::poll_fn,
    sync::{Arc, Mutex, mpsc},
    task::{Poll, Waker},
    thread,
    time::Instant,
};

pub(super) async fn compute<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, Unsure> {
    let (tx, rx) = mpsc::sync_channel(1);
    let notify = Arc::new(Mutex::new(None::<Waker>));
    let worker = notify.clone();
    thread::Builder::new()
        .spawn(move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(work))
                .map_err(|_| Unsure("scan panicked".into()));
            if tx.send(result).is_ok()
                && let Ok(mut slot) = worker.lock()
                && let Some(waker) = slot.take()
            {
                drop(slot);
                waker.wake();
            }
        })
        .map_err(|err| Unsure(err.to_string()))?;
    poll_fn(move |cx| {
        let mut slot = notify
            .lock()
            .map_err(|_| Unsure("scan interrupted".into()))?;
        match rx.try_recv() {
            Ok(value) => Poll::Ready(value),
            Err(mpsc::TryRecvError::Disconnected) => {
                Poll::Ready(Err(Unsure("scan stopped".into())))
            }
            Err(mpsc::TryRecvError::Empty) => {
                *slot = Some(cx.waker().clone());
                Poll::Pending
            }
        }
    })
    .await
}

/// Drive two futures at once and wait for the results of both.
pub(in crate::mind) async fn both<A: Future, B: Future>(a: A, b: B) -> (A::Output, B::Output) {
    let (mut a, mut b) = (std::pin::pin!(a), std::pin::pin!(b));
    let (mut first, mut second) = (None, None);
    poll_fn(|cx| {
        if first.is_none()
            && let Poll::Ready(value) = a.as_mut().poll(cx)
        {
            first = Some(value);
        }
        if second.is_none()
            && let Poll::Ready(value) = b.as_mut().poll(cx)
        {
            second = Some(value);
        }
        match (first.take(), second.take()) {
            (Some(a), Some(b)) => Poll::Ready((a, b)),
            rest => {
                (first, second) = rest;
                Poll::Pending
            }
        }
    })
    .await
}

/// The answer of `main`, or that of `spare` once `main` ends without one. Both
/// run from the start, so a main port that fails late costs no extra time.
pub(in crate::mind) async fn or_spare<A, B>(
    main: impl Future<Output = Option<A>>,
    spare: impl Future<Output = Option<B>>,
) -> Result<A, Option<B>> {
    let (mut main, mut spare) = (std::pin::pin!(main), std::pin::pin!(spare));
    let (mut failed, mut ready) = (false, None);
    poll_fn(|cx| {
        if !failed && let Poll::Ready(answer) = main.as_mut().poll(cx) {
            match answer {
                Some(answer) => return Poll::Ready(Ok(answer)),
                None => failed = true,
            }
        }
        if ready.is_none()
            && let Poll::Ready(answer) = spare.as_mut().poll(cx)
        {
            ready = Some(answer);
        }
        match ready.take_if(|_| failed) {
            Some(answer) => Poll::Ready(Err(answer)),
            None => Poll::Pending,
        }
    })
    .await
}

/// Dropping the sender stops the timer on completion or cancellation.
pub(in crate::mind) async fn until<F: Future>(deadline: Instant, future: F) -> Option<F::Output> {
    let mut future = std::pin::pin!(future);
    let mut timer = None;
    poll_fn(|cx| {
        if crate::mind::now() >= deadline {
            return Poll::Ready(None);
        }
        if let Poll::Ready(result) = future.as_mut().poll(cx) {
            return Poll::Ready((crate::mind::now() < deadline).then_some(result));
        }
        if timer
            .as_ref()
            .is_none_or(|(w, _): &(Waker, mpsc::Sender<()>)| !w.will_wake(cx.waker()))
        {
            let (tx, rx) = mpsc::channel();
            let waker = cx.waker().clone();
            if thread::Builder::new()
                .spawn(move || {
                    if let Err(mpsc::RecvTimeoutError::Timeout) =
                        rx.recv_timeout(deadline.saturating_duration_since(Instant::now()))
                    {
                        waker.wake();
                    }
                })
                .is_err()
            {
                return Poll::Ready(None);
            }
            timer = Some((cx.waker().clone(), tx));
        }
        Poll::Pending
    })
    .await
}
