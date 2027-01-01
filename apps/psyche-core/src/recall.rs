// SPDX-License-Identifier: AGPL-3.0-only
//! The recall index that a folder keeps beside its PostgreSQL seat. The seat
//! and the journals stay the only sources: the index can always be built again.
use crate::{cli::Exit, models::RecallModels, program::Failure};
use deadpool_postgres::{Hook, HookError, Manager, Pool, Runtime};
use psys_cognition::mind::{
    claim::Ref,
    engine::Engine,
    ports::{Embed, EmbeddingSpace, Mark, View},
};
use psys_outlets::{commit::Commit, embed::Space, past::Past, run::WorkerError};
use psys_recall_pg::PgView;
use psys_session_journal::Sessions;
use psys_storage::schema::SHADOW_DIMS;
use psys_types::{Owner, Unsure};
use std::{fs::File, sync::Arc, time::Duration};
use tokio_postgres::{Config, NoTls};

const WAIT: Duration = Duration::from_secs(8);
/// A lookup searches by meaning, words, links and time at once.
const CONNECTIONS: usize = 4;
/// The width of the default model. A folder's first vector can still settle on another.
const WIDTH: i32 = 384;

/// Where this folder's durable memories are. The number scopes every query and
/// grants nothing by itself.
#[derive(Clone)]
pub(crate) struct MemoryStore {
    pub pool: Pool,
    pub seat: i64,
}

pub(crate) struct RecallIndex {
    pool: Pool,
    seat: i64,
    journal: String,
    /// Shared while a session uses the index. Starting it over needs it alone.
    gate: File,
}

const UNAVAILABLE: &str = "the PostgreSQL recall index is not available";
pub(crate) const IN_USE: &str =
    "another session uses the PostgreSQL recall index with another model";

fn unavailable(_: impl Sized) -> &'static str {
    UNAVAILABLE
}

/// Whether the index refuses a line that the journals hold. Withdrawn lines and
/// earlier revisions are never among them.
async fn returned(past: &Sessions, owner: &Owner, view: &PgView) -> Result<bool, Unsure> {
    let ended = past.ended(owner).await?;
    let sources: Vec<_> = ended.into_iter().map(|(source, _)| source).collect();
    let lines: Vec<Ref> = past
        .stretches(owner, &sources)
        .await?
        .iter()
        .flat_map(|stretch| &stretch.lines)
        .map(|line| Ref::from(&line.source))
        .collect();
    view.has_retired(owner, &lines).await
}

impl RecallIndex {
    pub fn new(
        mut config: Config,
        journal: String,
        seat: i64,
        gate: File,
    ) -> Result<Self, Failure> {
        config
            .connect_timeout(WAIT)
            .keepalives(true)
            .keepalives_idle(Duration::from_secs(10))
            .tcp_user_timeout(Duration::from_secs(20));
        let pool = Pool::builder(Manager::new(config, NoTls))
            .max_size(CONNECTIONS)
            .runtime(Runtime::Tokio1)
            .wait_timeout(Some(WAIT))
            .create_timeout(Some(WAIT))
            .post_create(Hook::async_fn(|client, _| {
                Box::pin(async move {
                    client
                        .batch_execute(
                            "SET lock_timeout='3s'; SET idle_in_transaction_session_timeout='30s'",
                        )
                        .await
                        .map_err(HookError::Backend)
                })
            }))
            .build()
            .map_err(|_| Failure::new(Exit::Session, UNAVAILABLE))?;
        Ok(Self {
            pool,
            seat,
            journal,
            gate,
        })
    }

    pub fn memories(&self) -> MemoryStore {
        MemoryStore {
            pool: self.pool.clone(),
            seat: self.seat,
        }
    }

    async fn view(&self, dims: i32) -> Result<PgView, Unsure> {
        Ok(PgView::new(self.pool.clone(), dims)
            .await?
            .with_journal(self.journal.clone()))
    }

    /// The model that this folder's vectors come from. `None` also if the index
    /// cannot tell.
    pub async fn space(&self, owner: &Owner) -> Option<Space> {
        let dims = PgView::installed(&self.pool).await.ok()??;
        self.view(dims).await.ok()?.bound(owner).await.ok()?
    }

    /// Open the index for recall with these models, or say why it cannot serve.
    /// The models come back in the parts that they have to take in this index.
    pub async fn attach(
        &self,
        owner: &Owner,
        models: &RecallModels,
    ) -> Result<(Arc<PgView>, RecallModels), &'static str> {
        let opened = self.open(owner, models.clone()).await;
        if opened.is_err() {
            // This session goes on without the index.
            let _ = self.gate.unlock();
        }
        opened
    }

    async fn open(
        &self,
        owner: &Owner,
        mut models: RecallModels,
    ) -> Result<(Arc<PgView>, RecallModels), &'static str> {
        self.gate.try_lock_shared().map_err(|_| IN_USE)?;
        let stored = PgView::installed(&self.pool).await.map_err(unavailable)?;
        let dims = match &models.embed {
            Some(embed) => i32::try_from(embed.dims()).map_err(unavailable)?,
            None => stored.unwrap_or(WIDTH),
        };
        let view = self.view(dims).await.map_err(unavailable)?;
        if let Some(embed) = models.embed.clone() {
            let bound = view.bind_embedding(owner, embed.name(), embed.dims());
            if bound.await.map_err(unavailable)? == EmbeddingSpace::RebuildRequired {
                let held = view.bound(owner).await.map_err(unavailable)?;
                let remote = held.is_some_and(|space| space.dims != SHADOW_DIMS);
                if remote && models.shadow.is_none() && embed.dims() == SHADOW_DIMS {
                    // The service that made the main index is not in use now,
                    // such as without its key. Its vectors wait for it.
                    models.shadow = models.embed.take();
                } else {
                    // Vectors of two models cannot be compared. The texts stay,
                    // and so do the vectors of a model that stands in from now on.
                    let shadow = models.shadow.as_ref().map(|shadow| shadow.space());
                    self.alone(view.replace_model(owner, embed.name(), shadow.as_ref()))
                        .await?;
                }
            }
        }
        if let Some(shadow) = models.shadow.clone()
            && let Err(cause) = self.stand_in(owner, &view, &*shadow).await
        {
            if models.embed.is_none() {
                return Err(cause);
            }
            models.shadow = None;
        }
        self.warm().await;
        Ok((Arc::new(view), models))
    }

    /// Make the shadow index ready for this model.
    async fn stand_in(
        &self,
        owner: &Owner,
        view: &PgView,
        shadow: &dyn Embed,
    ) -> Result<(), &'static str> {
        let bound = view.bind_shadow(owner, shadow.name(), shadow.dims());
        if bound.await.map_err(unavailable)? == EmbeddingSpace::Compatible {
            return Ok(());
        }
        if shadow.dims() != SHADOW_DIMS {
            return Err(UNAVAILABLE);
        }
        self.alone(view.replace_shadow(owner, shadow.name())).await
    }

    /// Connect now, outside the short time limit of the first lookup. A
    /// connection that fails here is opened again when it is needed.
    async fn warm(&self) {
        let mut opening = tokio::task::JoinSet::new();
        for _ in 0..CONNECTIONS {
            let pool = self.pool.clone();
            opening.spawn(async move { pool.get().await });
        }
        // Hold every connection until the last one is open.
        drop(opening.join_all().await);
    }

    async fn reset(&self, owner: &Owner, view: &PgView) -> Result<(), &'static str> {
        self.alone(view.clear(owner)).await
    }

    /// Change the index while no other session uses it.
    async fn alone(
        &self,
        change: impl Future<Output = Result<(), Unsure>>,
    ) -> Result<(), &'static str> {
        if self.gate.try_lock().is_err() {
            // The failed attempt may have dropped the shared lock.
            let _ = self.gate.try_lock_shared();
            return Err(IN_USE);
        }
        let changed = change.await.map_err(unavailable);
        self.gate.try_lock_shared().map_err(|_| IN_USE)?;
        changed
    }

    /// Bring the index up to date. It starts over if this folder no longer
    /// matches it: an older copy of the sessions was restored, or a session
    /// that could not be read, and so left the index, is back.
    pub async fn follow(
        &self,
        engine: &Engine,
        past: &Sessions,
        owner: &Owner,
        view: &PgView,
    ) -> Result<(), WorkerError> {
        let cancel = Default::default();
        let differs = match engine.follow(owner, &cancel).await {
            Ok(_) => returned(past, owner, view)
                .await
                .map_err(|error| WorkerError(error.0))?,
            Err(error) if error.0 == "journal behind view" => true,
            Err(error) => return Err(error),
        };
        if differs {
            self.reset(owner, view)
                .await
                .map_err(|cause| WorkerError(cause.into()))?;
            engine.follow(owner, &cancel).await?;
        }
        Ok(())
    }

    /// Remove withdrawn words, and the copies that left the journal with them,
    /// even if this session does not use memory. Never starts an index.
    pub async fn erase(
        &self,
        owner: &Owner,
        seat: Arc<dyn Commit>,
        past: Sessions,
    ) -> Result<(), psys_runtime::Error> {
        let failed = |_| psys_runtime::Error::Failure(UNAVAILABLE.into());
        let Some(dims) = PgView::installed(&self.pool).await.map_err(failed)? else {
            return Ok(());
        };
        let view = Arc::new(self.view(dims).await.map_err(failed)?);
        if view.mark(owner).await.map_err(failed)? == Mark::default()
            && view.indexed_lines(owner).await.map_err(failed)?.is_empty()
        {
            return Ok(());
        }
        let engine = Engine::new(seat, Arc::new(past.clone()), view.clone(), String::new());
        self.follow(&engine, &past, owner, &view)
            .await
            .map_err(|_| psys_runtime::Error::Failure(UNAVAILABLE.into()))
    }
}
