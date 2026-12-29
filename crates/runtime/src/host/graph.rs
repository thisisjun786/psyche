// SPDX-License-Identifier: AGPL-3.0-only
//! Optional graph maintenance for a required recall plug. Only the primary
//! supplies notes. Neither the query nor record bodies cross the graph boundary.

use psyche_outlets::{
    BoxFuture, Owner,
    commit::RecordReader,
    outlets::{Cx, Heard, HeardIn, Note, Plug, PlugError, SourceRef},
};
use std::{
    collections::HashSet,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{runtime::Handle, time::timeout};

const CHECK: Duration = Duration::from_millis(100);
const REBUILD: Duration = Duration::from_secs(5);
const MAX_JOBS: usize = 4;
const MAX_RECORDS: usize = 16_384;

#[derive(Debug, PartialEq, Eq)]
pub struct RecordLinks {
    pub record: SourceRef,
    pub from: Vec<SourceRef>,
}

/// Implementations must use nonblocking, cancellation-safe I/O. Bind each
/// index to one journal and engine, and partition its links by owner.
pub trait GraphIndex: Send + Sync {
    /// Return the linked source revisions in request order, or None for
    /// missing links or an unavailable index. No graph data can enter a note.
    fn revisions<'a>(
        &'a self,
        owner: &'a Owner,
        ids: &'a [&'a str],
    ) -> BoxFuture<'a, Option<Vec<u64>>>;

    /// Atomically replace this owner's links. A failed update can be retried
    /// after a later check. Never publish a partial replacement.
    fn rebuild<'a>(&'a self, owner: &'a Owner, links: Vec<RecordLinks>) -> BoxFuture<'a, ()>;
}

/// Keeps the primary's identity and result. The host schedules at most one
/// job per owner and four per adapter. Checks get 100 ms and repairs get
/// five seconds. A scan over 16,384 records leaves the existing index intact.
pub struct GraphRecall {
    primary: Box<dyn Plug<Heard>>,
    index: Arc<Index>,
}

struct Index {
    reader: Arc<dyn RecordReader>,
    engine: String,
    graph: Arc<dyn GraphIndex>,
    active: Mutex<HashSet<Owner>>,
}

impl GraphRecall {
    /// Wrap the primary only when a graph is configured. Use a separate
    /// read handle to the same journal so a scan cannot tie up recall's connection.
    pub fn new(
        primary: Box<dyn Plug<Heard>>,
        reader: Arc<dyn RecordReader>,
        engine: impl Into<String>,
        graph: Arc<dyn GraphIndex>,
    ) -> Self {
        Self {
            primary,
            index: Arc::new(Index {
                reader,
                engine: engine.into(),
                graph,
                active: Mutex::default(),
            }),
        }
    }

    fn schedule(&self, owner: &Owner, notes: &[Note]) {
        let Ok(runtime) = Handle::try_current() else {
            return;
        };
        {
            // No queue. Saturation defers optional work until a later recall.
            let mut active = self.index.active.lock().unwrap();
            if active.len() >= MAX_JOBS || !active.insert(owner.clone()) {
                return;
            }
        }
        let job = Job {
            index: self.index.clone(),
            owner: owner.clone(),
        };
        let sources = notes
            .iter()
            .flat_map(|note| note.from.iter().cloned())
            .collect();
        runtime.spawn(job.run(sources));
    }
}

impl Plug<Heard> for GraphRecall {
    fn name(&self) -> &str {
        self.primary.name()
    }

    fn at<'a>(
        &'a self,
        input: &'a HeardIn,
        cx: &'a Cx,
    ) -> BoxFuture<'a, Result<Vec<Note>, PlugError>> {
        Box::pin(async move {
            let notes = self.primary.at(input, cx).await?;
            if !cx.cancel.is_cancelled() && cx.now < cx.deadline {
                self.schedule(&input.owner, &notes);
            }
            Ok(notes)
        })
    }
}

struct Job {
    index: Arc<Index>,
    owner: Owner,
}

impl Drop for Job {
    fn drop(&mut self) {
        self.index.active.lock().unwrap().remove(&self.owner);
    }
}

impl Job {
    async fn run(self, sources: Vec<SourceRef>) {
        let ids: Vec<_> = sources.iter().map(|s| s.id.as_str()).collect();
        let check = self.index.graph.revisions(&self.owner, &ids);
        if let Ok(Some(revisions)) = timeout(CHECK, check).await
            && revisions.into_iter().eq(sources.iter().map(|s| s.revision))
        {
            return;
        }
        let _ = timeout(REBUILD, self.rebuild()).await;
    }

    async fn rebuild(&self) {
        let index = &self.index;
        let mut after = 0;
        let mut links = Vec::new();
        loop {
            let Ok(page) = index
                .reader
                .read(&index.engine, &self.owner, after, 128)
                .await
            else {
                return;
            };
            if page.is_empty() {
                index.graph.rebuild(&self.owner, links).await;
                return;
            }
            for row in page {
                // A truncated or invalid scan must never replace the index.
                if row.owner != self.owner
                    || row.engine != index.engine
                    || row.seq <= after
                    || links.len() == MAX_RECORDS
                {
                    return;
                }
                after = row.seq;
                links.push(RecordLinks {
                    record: SourceRef {
                        id: format!("record:{}", row.seq),
                        revision: 1,
                    },
                    from: row.proposal.made_from,
                });
            }
            tokio::task::yield_now().await;
        }
    }
}
