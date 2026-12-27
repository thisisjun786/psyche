// SPDX-License-Identifier: MIT
use super::{AssemblyError, Failure, Reason, Report, plug_test::Answer};
use psyche_outlets::{At, BoxFuture, Cancel, outlets::*};
use std::{
    future::poll_fn,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU8, Ordering::SeqCst},
        mpsc,
    },
    task::Poll,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::{runtime::Handle, sync::oneshot};

/// Both readings and deadline notifications must use the same timeline.
pub trait Clock: Send + Sync + 'static {
    fn now(&self) -> At;
    fn utc_offset_min(&self, at: At) -> Option<i32> {
        psyche_record::utc_offset_min(at)
    }
    fn until(&self, deadline: At) -> BoxFuture<'_, ()>;
}

/// Give plugs epoch milliseconds while measuring elapsed time monotonically.
pub struct SystemClock {
    epoch: u64,
    start: Instant,
}

impl Default for SystemClock {
    fn default() -> Self {
        Self {
            epoch: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as u64,
            start: Instant::now(),
        }
    }
}

impl Clock for SystemClock {
    fn now(&self) -> At {
        At(self
            .epoch
            .saturating_add(self.start.elapsed().as_millis() as u64))
    }

    fn until(&self, deadline: At) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            while self.now() < deadline {
                tokio::time::sleep(Duration::from_millis(
                    deadline.0.saturating_sub(self.now().0),
                ))
                .await;
            }
        })
    }
}

pub(super) struct Slot<O: Outlet> {
    plug: Arc<dyn Plug<O>>,
    pub(super) name: String,
    quarantined: AtomicBool,
}

impl<O: Outlet> Slot<O> {
    pub(super) fn new(plug: Box<dyn Plug<O>>) -> Result<Self, AssemblyError> {
        let plug: Arc<dyn Plug<O>> = plug.into();
        let name = Self::lookup(plug.clone())?;
        Ok(Self {
            name,
            plug,
            quarantined: AtomicBool::new(false),
        })
    }

    // Assembly happens before dispatch and can run without an async runtime.
    // A broken identity callback gets at most the outlet's own time budget.
    fn lookup(plug: Arc<dyn Plug<O>>) -> Result<String, AssemblyError> {
        let failure = |reason| AssemblyError::NameLookup {
            outlet: O::NAME,
            reason,
        };
        let (tx, rx) = mpsc::channel();
        std::thread::Builder::new()
            .spawn(move || {
                let name = plug.name().to_owned();
                let valid = !name.is_empty()
                    && !name.chars().any(|c| c.is_control() || c.is_whitespace())
                    && name.to_lowercase() == name
                    && plug.name() == name;
                let _ = tx.send(valid.then_some(name));
            })
            .map_err(|_| failure(Reason::Unavailable))?;
        rx.recv_timeout(Duration::from_millis(O::LIMIT_MS))
            .map_err(|error| {
                failure(match error {
                    mpsc::RecvTimeoutError::Timeout => Reason::Late,
                    mpsc::RecvTimeoutError::Disconnected => Reason::Panic,
                })
            })?
            .ok_or(AssemblyError::InvalidName { outlet: O::NAME })
    }

    pub(super) fn check_name(&self) -> Result<String, AssemblyError> {
        Self::lookup(self.plug.clone())
    }
}

// A pending future can be dropped. A poll that has not returned may own
// its thread forever. The stop transition also fences off a later poll.
const WAITING: u8 = 0;
const POLLING: u8 = 1;
const STOPPED: u8 = 2;
const FINISHED: u8 = 3;

struct Call<'a, T> {
    reply: oneshot::Receiver<Result<T, Reason>>,
    cancel: Cancel,
    state: Arc<AtomicU8>,
    quarantined: &'a AtomicBool,
}

impl<T> Drop for Call<'_, T> {
    fn drop(&mut self) {
        match self.state.swap(STOPPED, SeqCst) {
            FINISHED => return,
            POLLING => self.quarantined.store(true, SeqCst),
            _ => {}
        }
        self.cancel.cancel();
        // Dropping the receiver wakes a pending worker via Sender::closed.
    }
}

fn start<O: Outlet>(
    slot: &Slot<O>,
    input: Arc<O::In>,
    now: At,
    deadline: At,
    clock: Arc<dyn Clock>,
) -> Result<Call<'_, O::Out>, Reason>
where
    O::Out: Answer,
{
    if slot.quarantined.load(SeqCst) {
        return Err(Reason::Quarantined);
    }
    let (mut sender, reply) = oneshot::channel();
    let state = Arc::new(AtomicU8::new(WAITING));
    let cx = Cx {
        utc_offset_min: clock.utc_offset_min(now),
        now,
        deadline,
        cancel: Cancel::default(),
    };
    let call = Call {
        reply,
        cancel: cx.cancel.clone(),
        state: state.clone(),
        quarantined: &slot.quarantined,
    };
    let plug = slot.plug.clone();
    let runtime = Handle::current();
    // A detached thread cannot starve the host executor or hold its shutdown
    // open. Even constructing the plug future may block or panic.
    std::thread::Builder::new()
        .spawn(move || {
            let result = runtime.block_on(async {
                let mut answer = std::pin::pin!(async {
                    let value = plug.at(&input, &cx).await.map_err(|_| Reason::Failed)?;
                    if value.chars() > O::MAX_CHARS {
                        return Err(Reason::Oversized);
                    }
                    Ok(value)
                });
                let guarded = poll_fn(|context| {
                    if state
                        .compare_exchange(WAITING, POLLING, SeqCst, SeqCst)
                        .is_err()
                    {
                        return Poll::Pending;
                    }
                    let result = if clock.now() >= deadline {
                        Poll::Ready(Err(Reason::Late))
                    } else {
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            answer.as_mut().poll(context)
                        }))
                        .unwrap_or(Poll::Ready(Err(Reason::Panic)))
                    };
                    state
                        .compare_exchange(POLLING, WAITING, SeqCst, SeqCst)
                        .ok();
                    result
                });
                tokio::select! {
                    biased;
                    _ = sender.closed() => None,
                    result = guarded => Some(result),
                }
            });
            if let Some(result) = result {
                let _ = sender.send(if clock.now() >= deadline {
                    Err(Reason::Late)
                } else {
                    result
                });
            }
        })
        .map_err(|_| Reason::Unavailable)?;
    Ok(call)
}

// The contract's Cancel is a flag without a waker. Check it independently
// of the deadline clock, including when that clock is held still in a test.
async fn cancelled(cancel: &Cancel) {
    while !cancel.is_cancelled() {
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
}

pub(super) async fn dispatch<O: Outlet>(
    slots: &[Slot<O>],
    input: Arc<O::In>,
    cancel: &Cancel,
    clock: &Arc<dyn Clock>,
) -> Report<Vec<(String, O::Out)>>
where
    O::Out: Answer,
{
    let now = clock.now();
    let deadline = At(now.0.saturating_add(O::LIMIT_MS));
    let calls: Vec<_> = slots
        .iter()
        .map(|slot| {
            if cancel.is_cancelled() {
                Err(Reason::Cancelled)
            } else {
                start(slot, input.clone(), now, deadline, clock.clone())
            }
        })
        .collect();

    // All calls are live before the first await. A ready reply from a later
    // slot still counts if it arrived before the shared cutoff.
    let mut value = Vec::new();
    let mut failures = Vec::new();
    for (slot, call) in slots.iter().zip(calls) {
        let result = match call {
            Err(reason) => Err(reason),
            Ok(mut call) => tokio::select! {
                biased;
                _ = cancelled(cancel) => Err(Reason::Cancelled),
                result = &mut call.reply => {
                    let answer = result.unwrap_or(Err(Reason::Panic));
                    if answer != Err(Reason::Late) {
                        call.state.store(FINISHED, SeqCst);
                    }
                    answer
                },
                _ = clock.until(deadline) => Err(Reason::Late),
            },
        };
        match result {
            Ok(answer) => value.push((slot.name.clone(), answer)),
            Err(reason) => failures.push(Failure {
                outlet: O::NAME.into(),
                plug: slot.name.clone(),
                reason,
            }),
        }
    }
    if cancel.is_cancelled() {
        value.clear();
        failures = slots
            .iter()
            .map(|slot| Failure {
                outlet: O::NAME.into(),
                plug: slot.name.clone(),
                reason: Reason::Cancelled,
            })
            .collect();
    }
    Report { value, failures }
}
