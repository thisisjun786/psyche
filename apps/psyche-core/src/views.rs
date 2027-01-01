// SPDX-License-Identifier: AGPL-3.0-only
//! The views of Lachesis and Clotho beside the seat that this process uses. They stand in
//! PostgreSQL if the ledger does and in memory otherwise, and both hold the same rows.
use psys_ledger_pg::PgProjection;
use psys_outlets::{
    BoxFuture, Cancel, Owner,
    commit::{RecordReader, Unsure},
    projection::{self, Batch, Mark, MemoryProjection, ProjectionStore, Section},
    stream::{EngineId, Scope, StreamKind},
};
use std::{sync::Arc, time::Duration};
use tokio::sync::{OnceCell, watch};
use tokio_postgres::Config;

#[derive(Clone)]
pub(crate) struct Views {
    pub lachesis: Arc<dyn ProjectionStore>,
    pub clotho: Arc<dyn ProjectionStore>,
    /// They outlive the process, so others can read them.
    pub durable: bool,
}

impl Views {
    pub fn memory() -> Self {
        let of = |engine| Arc::new(MemoryProjection::new(engine));
        Self {
            lachesis: of(EngineId::Lachesis),
            clotho: of(EngineId::Clotho),
            durable: false,
        }
    }

    /// Nothing connects before the first use.
    pub fn postgres(config: &Config, seat: i64) -> Self {
        let of = |engine| {
            Arc::new(Opened {
                config: config.clone(),
                seat,
                engine,
                store: OnceCell::new(),
            })
        };
        Self {
            lachesis: of(EngineId::Lachesis),
            clotho: of(EngineId::Clotho),
            durable: true,
        }
    }

    /// Bring these streams up to the ledger. Each goes on without the others.
    pub async fn follow(&self, seat: &dyn RecordReader, owners: &[Owner]) -> Result<(), Unsure> {
        let mut done = Ok(());
        for owner in owners {
            let store = match StreamKind::of(owner) {
                Some(StreamKind::Space) => &self.clotho,
                _ => &self.lachesis,
            };
            let synced = projection::sync(seat, store.as_ref(), owner).await;
            done = done.and(synced.map(drop));
        }
        done
    }

    /// Keep these streams up to the ledger until `cancel`: at the start, after every turn and
    /// now and then for what a worker or another process wrote. A view is rebuilt from the
    /// ledger at any time, so a failure is said once and never holds up a conversation.
    pub async fn keep(
        self,
        seat: Arc<dyn RecordReader>,
        owners: Vec<Owner>,
        mut wakes: watch::Receiver<()>,
        cancel: Cancel,
    ) {
        let mut said = false;
        loop {
            let done = self.follow(seat.as_ref(), &owners);
            let done = tokio::select! {
                () = cancel.cancelled() => break,
                done = done => done,
            };
            if let Err(cause) = &done
                && !said
            {
                crate::report()(&format!("the engine views are behind ({})", cause.0));
            }
            said = done.is_err();
            tokio::select! {
                () = cancel.cancelled() => break,
                woken = wakes.changed() => if woken.is_err() { break },
                () = tokio::time::sleep(EVERY) => {}
            }
        }
        // The conversation ends. Its last turn belongs in the views too.
        let last = self.follow(seat.as_ref(), &owners);
        let _ = tokio::time::timeout(LAST, last).await;
    }
}

const EVERY: Duration = Duration::from_secs(60);
const LAST: Duration = Duration::from_secs(2);

/// The streams of one conversation: how the agent behaves, the project it works in, its contact
/// with the person, how close the two are, and each space that runs.
pub(crate) fn owners(
    home: &Owner,
    agent: &str,
    project: Option<&str>,
    spaces: &[String],
) -> Vec<Owner> {
    let own = [
        Scope::Conversation { agent },
        Scope::Contact,
        Scope::Relation {
            observer: agent,
            target: home.person(),
        },
    ];
    let project = project.map(|project| Scope::Project { project });
    let spaces = spaces.iter().map(|space| Scope::Space { space });
    let all = own.into_iter().chain(project).chain(spaces);
    all.filter_map(|scope| scope.owner(home.product(), home.person()))
        .collect()
}

struct Opened {
    config: Config,
    seat: i64,
    engine: EngineId,
    store: OnceCell<PgProjection>,
}

impl Opened {
    async fn store(&self) -> Result<&PgProjection, Unsure> {
        let open = || PgProjection::open(self.config.clone(), self.seat, self.engine);
        self.store.get_or_try_init(open).await
    }
}

impl ProjectionStore for Opened {
    fn engine(&self) -> EngineId {
        self.engine
    }

    fn mark<'a>(&'a self, owner: &'a Owner) -> BoxFuture<'a, Result<Mark, Unsure>> {
        Box::pin(async move { self.store().await?.mark(owner).await })
    }

    fn apply<'a>(
        &'a self,
        owner: &'a Owner,
        expected: Mark,
        batch: &'a Batch,
    ) -> BoxFuture<'a, Result<bool, Unsure>> {
        Box::pin(async move { self.store().await?.apply(owner, expected, batch).await })
    }

    fn rows<'a>(
        &'a self,
        owner: &'a Owner,
        section: Section,
    ) -> BoxFuture<'a, Result<Vec<(String, serde_json::Value)>, Unsure>> {
        Box::pin(async move { self.store().await?.rows(owner, section).await })
    }
}
