// SPDX-License-Identifier: AGPL-3.0-only
//! Share a few blocking workers across journals, independent of the host executor.
use super::{Journal, StoreError, unsure};
use std::future::poll_fn;
use std::io;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Mutex, mpsc};
use std::task::{Poll, Waker};

type Job = Box<dyn FnOnce() + Send>;

fn pool() -> io::Result<mpsc::Sender<Job>> {
    static POOL: Mutex<Option<mpsc::Sender<Job>>> = Mutex::new(None);
    let mut pool = POOL.lock().unwrap();
    if let Some(sender) = &*pool {
        return Ok(sender.clone());
    }
    let (sender, receiver) = mpsc::channel::<Job>();
    let queue = Arc::new(Mutex::new(receiver));
    for i in 0..4 {
        let queue = queue.clone();
        let worker = std::thread::Builder::new()
            .name("psyche-journal".into())
            .spawn(move || {
                loop {
                    // Release the queue before doing any work on a journal.
                    let Ok(job) = queue.lock().unwrap().recv() else {
                        break;
                    };
                    job();
                }
            });
        if let Err(error) = worker {
            if i == 0 {
                return Err(error);
            }
            break;
        }
    }
    *pool = Some(sender.clone());
    Ok(sender)
}

struct Reply<T> {
    result: Option<Result<T, StoreError>>,
    waker: Option<Waker>,
}

// Once submitted, a write can finish even if the caller stops waiting.
// Session marks the write uncertain until it receives our acknowledgement.
pub(super) async fn run<T: Send + 'static>(
    journal: Arc<Mutex<Journal>>,
    work: impl FnOnce(&mut Journal) -> Result<T, StoreError> + Send + 'static,
) -> Result<T, StoreError> {
    // This takes the journal with it. An immediate reopen after the reply must
    // not see our old file lock.
    submit(move |wanted| {
        let mut locked = journal.lock().map_err(unsure)?;
        // A queued open must not revoke a newer writer after the caller
        // stopped waiting. Once started, finish the operation under lock.
        wanted()?;
        work(&mut locked)
    })
    .await
}

/// Work on files that belongs to no open journal.
pub(crate) async fn files<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, StoreError> + Send + 'static,
) -> Result<T, StoreError> {
    submit(move |wanted| {
        wanted()?;
        work()
    })
    .await
}

/// The work can ask whether its caller still waits.
async fn submit<T: Send + 'static>(
    work: impl FnOnce(&dyn Fn() -> Result<(), StoreError>) -> Result<T, StoreError> + Send + 'static,
) -> Result<T, StoreError> {
    let pool = pool().map_err(unsure)?;
    let reply = Arc::new(Mutex::new(Reply {
        result: None,
        waker: None,
    }));
    let worker = Arc::downgrade(&reply);
    pool.send(Box::new(move || {
        let wanted = || match worker.strong_count() {
            0 => Err(unsure("Session file operation cancelled.")),
            _ => Ok(()),
        };
        let result = catch_unwind(AssertUnwindSafe(|| work(&wanted)))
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
