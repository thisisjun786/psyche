// SPDX-License-Identifier: AGPL-3.0-only
use super::{AssemblyError, Failure, Reason, Report};
use psys_outlets::{At, BoxFuture, Cancel, outlets::*};
use std::{
    future::poll_fn,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicBool, AtomicU8, Ordering::SeqCst},
        mpsc,
    },
    task::Poll,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{runtime::Handle, sync::oneshot, time::Instant};

/// Both readings and deadline notifications must use the same timeline.
pub trait Clock: Send + Sync + 'static {
    fn now(&self) -> At;
    fn utc_offset_min(&self, at: At) -> Option<i32> {
        psys_session_journal::utc_offset_min(at)
    }
    fn until(&self, deadline: At) -> BoxFuture<'_, ()>;
}

/// Epoch milliseconds, read from the computer once and counted from there by the
/// monotonic clock, so that a correction cannot stretch or cut a time limit. That
/// clock stands still while the computer sleeps. Make a new one for each piece of
/// work instead of keeping one.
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
    quarantined: Arc<AtomicBool>,
    idle: Arc<Mutex<Vec<WorkerTx<O>>>>,
}

impl<O: Outlet> Slot<O> {
    pub(super) fn new(plug: Box<dyn Plug<O>>) -> Result<Self, AssemblyError> {
        let plug: Arc<dyn Plug<O>> = plug.into();
        let name = Self::lookup(plug.clone())?;
        Ok(Self {
            name,
            plug,
            quarantined: Arc::default(),
            idle: Arc::default(),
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
                let valid = is_plug_name(&name) && plug.name() == name;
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

    fn worker(&self) -> Result<WorkerTx<O>, Reason>
    where
        O::Out: Answer,
    {
        {
            let mut idle = self.idle.lock().unwrap();
            if self.quarantined.load(SeqCst) {
                return Err(Reason::Quarantined);
            }
            if let Some(worker) = idle.pop() {
                return Ok(worker);
            }
        }
        let (worker, jobs) = mpsc::channel();
        let plug = self.plug.clone();
        let quarantined = self.quarantined.clone();
        let idle = Arc::downgrade(&self.idle);
        // Even constructing a future can block. Detached threads cannot
        // starve the host executor or hold its shutdown open.
        std::thread::Builder::new()
            .spawn(move || Job::work(jobs, plug, quarantined, idle))
            .map_err(|_| Reason::Unavailable)?;
        Ok(worker)
    }
}

// A pending future can be dropped. A poll that has not returned may own
// its thread forever. The stop transition also fences off a later poll.
const WAITING: u8 = 0;
const POLLING: u8 = 1;
const STOPPED: u8 = 2;
const FINISHED: u8 = 3;

struct Call<'a, O: Outlet> {
    reply: oneshot::Receiver<Result<O::Out, Reason>>,
    cancel: Cancel,
    state: Arc<AtomicU8>,
    slot: &'a Slot<O>,
}

impl<O: Outlet> Drop for Call<'_, O> {
    fn drop(&mut self) {
        match self.state.swap(STOPPED, SeqCst) {
            FINISHED => return,
            POLLING => {
                self.slot.quarantined.store(true, SeqCst);
                self.slot.idle.lock().unwrap().clear();
            }
            _ => {}
        }
        self.cancel.cancel();
        // Dropping the receiver wakes a pending worker via Sender::closed.
    }
}

// Only idle threads are bounded. A busy slot always gets another isolated
// thread, so concurrent calls never queue behind a blocked plug.
const MAX_IDLE: usize = 4;
type WorkerTx<O> = mpsc::Sender<Job<O>>;

struct Job<O: Outlet> {
    runtime: Handle,
    input: Arc<O::In>,
    cx: Cx,
    clock: Arc<dyn Clock>,
    state: Arc<AtomicU8>,
    sender: oneshot::Sender<Result<O::Out, Reason>>,
    worker: WorkerTx<O>,
}

impl<O: Outlet> Job<O>
where
    O::Out: Answer,
{
    fn run(&mut self, plug: &dyn Plug<O>) -> Option<Result<O::Out, Reason>> {
        self.runtime.block_on(async {
            let mut answer = std::pin::pin!(async {
                let value = plug
                    .at(&self.input, &self.cx)
                    .await
                    .map_err(|_| Reason::Failed)?;
                if value.chars() > O::MAX_CHARS {
                    return Err(Reason::Oversized);
                }
                Ok(value)
            });
            let guarded = poll_fn(|context| {
                if self
                    .state
                    .compare_exchange(WAITING, POLLING, SeqCst, SeqCst)
                    .is_err()
                {
                    return Poll::Pending;
                }
                let result = if self.clock.now() >= self.cx.deadline {
                    Poll::Ready(Err(Reason::Late))
                } else {
                    answer.as_mut().poll(context)
                };
                self.state
                    .compare_exchange(POLLING, WAITING, SeqCst, SeqCst)
                    .ok();
                result
            });
            tokio::select! {
                biased;
                _ = self.sender.closed() => None,
                result = guarded => Some(result),
            }
        })
    }

    fn work(
        jobs: mpsc::Receiver<Self>,
        plug: Arc<dyn Plug<O>>,
        quarantined: Arc<AtomicBool>,
        idle: Weak<Mutex<Vec<WorkerTx<O>>>>,
    ) {
        // Neither a strong reference to the stack nor a sender survives
        // across recv(). Dropping the slot disconnects every idle thread.
        while let Ok(mut job) = jobs.recv() {
            let result = match catch_unwind(AssertUnwindSafe(|| job.run(&*plug))) {
                Ok(Some(result)) => result,
                Ok(None) => break,
                Err(_) => {
                    quarantined.store(true, SeqCst);
                    if let Some(idle) = idle.upgrade() {
                        idle.lock().unwrap().clear();
                    }
                    let _ = job.sender.send(Err(Reason::Panic));
                    break;
                }
            };
            if job.clock.now() >= job.cx.deadline {
                let _ = job.sender.send(Err(Reason::Late));
                break;
            }
            // Publish before replying so an immediate next call can reuse us.
            if let Some(idle) = idle.upgrade() {
                let mut stack = idle.lock().unwrap();
                if stack.len() < MAX_IDLE
                    && !quarantined.load(SeqCst)
                    && job.state.load(SeqCst) != STOPPED
                {
                    stack.push(job.worker);
                }
            }
            let _ = job.sender.send(result);
        }
    }
}

fn start<O: Outlet>(
    slot: &Slot<O>,
    input: Arc<O::In>,
    now: At,
    deadline: At,
    clock: Arc<dyn Clock>,
) -> Result<Call<'_, O>, Reason>
where
    O::Out: Answer,
{
    let worker = slot.worker()?;
    let (sender, reply) = oneshot::channel();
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
        slot,
    };
    worker
        .send(Job {
            runtime: Handle::current(),
            input,
            cx,
            clock,
            state,
            sender,
            worker: worker.clone(),
        })
        .map_err(|_| Reason::Unavailable)?;
    Ok(call)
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
    dispatch_if(slots, input, cancel, clock, |_| true).await
}

pub(super) async fn dispatch_if<O: Outlet>(
    slots: &[Slot<O>],
    input: Arc<O::In>,
    cancel: &Cancel,
    clock: &Arc<dyn Clock>,
    include: impl Fn(&str) -> bool + Send + Sync,
) -> Report<Vec<(String, O::Out)>>
where
    O::Out: Answer,
{
    let selected = || slots.iter().filter(|slot| include(&slot.name));
    let now = clock.now();
    let deadline = At(now.0.saturating_add(O::LIMIT_MS));
    let calls: Vec<_> = selected()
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
    for (slot, call) in selected().zip(calls) {
        let result = match call {
            Err(reason) => Err(reason),
            Ok(mut call) => tokio::select! {
                biased;
                _ = cancel.cancelled() => Err(Reason::Cancelled),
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
        failures = selected()
            .map(|slot| Failure {
                outlet: O::NAME.into(),
                plug: slot.name.clone(),
                reason: Reason::Cancelled,
            })
            .collect();
    }
    Report { value, failures }
}
