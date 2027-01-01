// SPDX-License-Identifier: AGPL-3.0-only
use crate::{Batch, Fault, Kept, Store};
use psys_outlets::{
    Cancel,
    corpus::{Corpus, Observation, Signal, Step},
};
use std::{
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::{sync::mpsc, time};

/// How much waits while the store is slow. More than that is left out and
/// counted. What stands in a journal or the ledger is not lost by that, because
/// it is read from there.
const WAITING: usize = 1024;
const TOGETHER: usize = 64;
/// A store that does not answer for this long counts as gone.
const ANSWER: Duration = Duration::from_secs(30);
const FIRST_PAUSE: Duration = Duration::from_secs(1);
const LAST_PAUSE: Duration = Duration::from_secs(60);

enum Item {
    Seen(Observation),
    Signal(Signal),
}

#[derive(Default)]
struct Counts {
    stored: AtomicU64,
    known: AtomicU64,
    differs: AtomicU64,
    dropped: AtomicU64,
    refused: AtomicU64,
    fault: Mutex<Option<String>>,
}

/// How the collection does. No number here is a reason to stop a conversation.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Health {
    pub waiting: usize,
    pub stored: u64,
    /// Arrived again and were there already.
    pub known: u64,
    /// Arrived again with other contents.
    pub differs: u64,
    /// Left out because too much was waiting.
    pub dropped: u64,
    /// The store will never take them.
    pub refused: u64,
    /// Why the store takes nothing right now.
    pub fault: Option<String>,
}

/// The port that a host hands out. Cloning it is cheap.
#[derive(Clone)]
pub struct Collector {
    queue: mpsc::Sender<Item>,
    counts: Arc<Counts>,
}

/// Brings what was collected to the store. The host runs it in the background.
pub struct Worker {
    queue: mpsc::Receiver<Item>,
    counts: Arc<Counts>,
}

impl Collector {
    #[must_use]
    pub fn new() -> (Self, Worker) {
        Self::holding(WAITING)
    }

    /// Like [`new`](Self::new), for a host that wants another size than usual.
    #[must_use]
    pub fn holding(most: usize) -> (Self, Worker) {
        let (send, queue) = mpsc::channel(most.max(1));
        let counts = Arc::<Counts>::default();
        let collector = Self {
            queue: send,
            counts: counts.clone(),
        };
        (collector, Worker { queue, counts })
    }

    #[must_use]
    pub fn health(&self) -> Health {
        let read = |count: &AtomicU64| count.load(Ordering::Relaxed);
        let fault = self.counts.fault.lock();
        Health {
            waiting: self.queue.max_capacity() - self.queue.capacity(),
            stored: read(&self.counts.stored),
            known: read(&self.counts.known),
            differs: read(&self.counts.differs),
            dropped: read(&self.counts.dropped),
            refused: read(&self.counts.refused),
            fault: fault.unwrap_or_else(PoisonError::into_inner).clone(),
        }
    }

    fn hand_over(&self, item: Item) {
        if self.queue.try_send(item).is_err() {
            self.counts.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Store a batch that was read from a record, and count it here. The caller
    /// keeps its place until this succeeds, so nothing is left out.
    ///
    /// # Errors
    /// [`Fault::Unavailable`] if the batch has to come again.
    pub async fn keep(&self, store: &dyn Store, batch: Batch) -> Result<(), Fault> {
        keep(store, batch, &self.counts).await
    }
}

impl Corpus for Collector {
    fn observe(&self, seen: Observation) {
        // Not a panic: the conversation goes on without it.
        if seen.steps.iter().all(Step::complete) {
            self.hand_over(Item::Seen(seen));
        } else {
            self.counts.refused.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn signal(&self, signal: Signal) {
        self.hand_over(Item::Signal(signal));
    }
}

async fn attempt(store: &dyn Store, batch: &Batch) -> Result<Kept, Fault> {
    let late = |_| Fault::Unavailable("the corpus store does not answer".into());
    time::timeout(ANSWER, store.keep(batch))
        .await
        .map_err(late)?
}

/// One bad row must not hold up the others, so a refused batch goes in one by
/// one. A store that is gone ends the attempt and leaves everything to come again.
async fn keep(store: &dyn Store, batch: Batch, counts: &Counts) -> Result<(), Fault> {
    let add = |count: &AtomicU64, more: u64| count.fetch_add(more, Ordering::Relaxed);
    let kept = |kept: Kept| {
        add(&counts.stored, kept.added);
        add(&counts.known, kept.known);
        add(&counts.differs, kept.differs);
    };
    let result = match attempt(store, &batch).await {
        Ok(all) => {
            kept(all);
            Ok(())
        }
        Err(Fault::Refused(_)) if batch.len() > 1 => {
            let mut result = Ok(());
            for one in singles(batch) {
                match attempt(store, &one).await {
                    Ok(one) => kept(one),
                    Err(Fault::Refused(_)) => _ = add(&counts.refused, 1),
                    Err(gone) => {
                        result = Err(gone);
                        break;
                    }
                }
            }
            result
        }
        Err(Fault::Refused(_)) => {
            add(&counts.refused, 1);
            Ok(())
        }
        Err(gone) => Err(gone),
    };
    let fault = match &result {
        Err(Fault::Unavailable(why) | Fault::Refused(why)) => Some(why.clone()),
        Ok(()) => None,
    };
    *counts.fault.lock().unwrap_or_else(PoisonError::into_inner) = fault;
    result
}

fn singles(batch: Batch) -> impl Iterator<Item = Batch> {
    let steps = batch.observations.into_iter().flat_map(|seen| {
        let Observation { episode, steps } = seen;
        steps.into_iter().map(move |step| Batch {
            observations: vec![Observation {
                episode: episode.clone(),
                steps: vec![step],
            }],
            signals: Vec::new(),
        })
    });
    let signals = batch.signals.into_iter().map(|signal| Batch {
        observations: Vec::new(),
        signals: vec![signal],
    });
    steps.chain(signals)
}

impl Worker {
    /// Runs until `cancel`, or until every [`Collector`] is gone. After that it
    /// tries once more to bring over what waits.
    pub async fn run(mut self, store: &dyn Store, cancel: &Cancel) {
        let mut pause = FIRST_PAUSE;
        let mut waiting = Batch::default();
        loop {
            if waiting.is_empty() {
                let mut items = Vec::with_capacity(TOGETHER);
                let more = tokio::select! {
                    () = cancel.cancelled() => break,
                    more = self.queue.recv_many(&mut items, TOGETHER) => more,
                };
                if more == 0 {
                    return;
                }
                waiting = gather(items);
            }
            let kept = tokio::select! {
                () = cancel.cancelled() => break,
                kept = keep(store, waiting.clone(), &self.counts) => kept,
            };
            if kept.is_ok() {
                waiting = Batch::default();
                pause = FIRST_PAUSE;
                continue;
            }
            tokio::select! {
                () = cancel.cancelled() => break,
                () = time::sleep(pause) => pause = (pause * 2).min(LAST_PAUSE),
            }
        }
        while let Ok(item) = self.queue.try_recv() {
            push(&mut waiting, item);
        }
        let left = waiting.len() as u64;
        if left > 0 && keep(store, waiting, &self.counts).await.is_err() {
            self.counts.dropped.fetch_add(left, Ordering::Relaxed);
        }
    }
}

fn push(batch: &mut Batch, item: Item) {
    match item {
        Item::Seen(seen) => batch.observations.push(seen),
        Item::Signal(signal) => batch.signals.push(signal),
    }
}

fn gather(items: Vec<Item>) -> Batch {
    let mut batch = Batch::default();
    items.into_iter().for_each(|item| push(&mut batch, item));
    batch
}
