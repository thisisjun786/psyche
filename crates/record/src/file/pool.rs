// SPDX-License-Identifier: MIT
//! Share a few blocking workers across journals, independent of the host executor.
use super::{StoreError, unsure};
use std::future::poll_fn;
use std::io;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, LazyLock, Mutex, mpsc};
use std::task::{Poll, Waker};

type Job = Box<dyn FnOnce() + Send>;

static POOL: LazyLock<io::Result<mpsc::Sender<Job>>> = LazyLock::new(|| {
    let (sender, receiver) = mpsc::channel::<Job>();
    let queue = Arc::new(Mutex::new(receiver));
    for _ in 0..4 {
        let queue = queue.clone();
        std::thread::Builder::new()
            .name("psyche-journal".into())
            .spawn(move || {
                loop {
                    // Release the queue before doing any work on a journal.
                    let Ok(job) = queue.lock().unwrap().recv() else {
                        break;
                    };
                    job();
                }
            })?;
    }
    Ok(sender)
});

struct Reply<T> {
    result: Option<Result<T, StoreError>>,
    waker: Option<Waker>,
}

// Once submitted, a write can finish even if the caller stops waiting.
// Session marks the write uncertain until it receives our acknowledgement.
pub(super) async fn run<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, StoreError> + Send + 'static,
) -> Result<T, StoreError> {
    let pool = POOL.as_ref().map_err(unsure)?;
    let reply = Arc::new(Mutex::new(Reply {
        result: None,
        waker: None,
    }));
    let worker = Arc::downgrade(&reply);
    pool.send(Box::new(move || {
        let result = catch_unwind(AssertUnwindSafe(work))
            .unwrap_or_else(|_| Err(unsure("Session file operation panicked.")));
        let Some(worker) = worker.upgrade() else {
            return;
        };
        let waker = {
            let mut reply = worker.lock().unwrap();
            reply.result = Some(result);
            reply.waker.take()
        };
        if let Some(waker) = waker {
            waker.wake();
        }
    }))
    .map_err(|_| unsure("Journal workers unavailable."))?;

    poll_fn(|cx| {
        let mut reply = reply.lock().unwrap();
        if let Some(result) = reply.result.take() {
            return Poll::Ready(result);
        }
        reply.waker = Some(cx.waker().clone());
        Poll::Pending
    })
    .await
}
