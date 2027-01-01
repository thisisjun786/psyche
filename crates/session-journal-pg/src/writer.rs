// SPDX-License-Identifier: AGPL-3.0-only
//! The right to write one session: a lock on a connection of its own, and a
//! number in the row that every later writer raises.
use crate::{Inner, LINES, Result, bodies, find, in_order, link, link::Link, missing, purge};
use link::{failed, ours};
use psys_outlets::{
    BoxFuture, Store,
    media::Attachment,
    store::{Files, Opened, StoreError, Stored, Writer},
};
use psys_session_journal::Originals;
use psys_types::{FileRef, Json, SessionKey};
use serde_json::value::RawValue;
use std::{
    sync::{Arc, Weak, mpsc},
    time::Duration,
};
use tokio::sync::Mutex;

pub(crate) struct PgStore {
    inner: Arc<Inner>,
    state: Arc<Mutex<State>>,
}

pub(crate) struct State {
    pub key: SessionKey,
    /// Holds the lock while `id` is set.
    pub link: Option<Link>,
    pub id: i64,
    pub fence: Option<u64>,
    pub after: u64,
    /// Of the rows this writer has read or written. Another one is in the
    /// database once someone deleted text.
    pub edition: i64,
}

impl PgStore {
    pub fn new(inner: Arc<Inner>, key: SessionKey) -> Self {
        let state = State {
            key,
            link: None,
            id: 0,
            fence: None,
            after: 0,
            edition: 0,
        };
        Self {
            inner,
            state: Arc::new(Mutex::new(state)),
        }
    }

    /// Once submitted, the work ends even if the caller stops waiting.
    async fn run<T: Send + 'static>(
        &self,
        work: impl Future<Output = Result<T>> + Send + 'static,
    ) -> Result<T> {
        let work = self.inner.handle()?.spawn(work);
        work.await.unwrap_or_else(|_| Err(ours()))
    }
}

impl Drop for PgStore {
    fn drop(&mut self) {
        // Closing the connection frees the lock some time later. Say so now, so
        // that the session can be opened again at once.
        let state = self.state.clone();
        let (done, freed) = mpsc::sync_channel::<()>(1);
        let Ok(handle) = self.inner.handle() else {
            return;
        };
        handle.spawn(async move {
            let mut state = state.lock().await;
            state.fence = None;
            if let Some(link) = state.link.take() {
                let sql = "SELECT pg_advisory_unlock_all()";
                let _ = link.client.batch_execute(sql).await;
            }
            drop(done);
        });
        let _ = freed.recv_timeout(Duration::from_secs(2));
    }
}

impl State {
    pub fn writes(&self, writer: &Writer, after: u64) -> bool {
        self.fence == Some(writer.fence()) && &self.key == writer.key() && self.after == after
    }

    async fn open(&mut self, inner: &Inner) -> Result<(u64, Vec<Json>, Option<u64>)> {
        self.fence = None;
        if self
            .link
            .as_ref()
            .is_none_or(|link| link.client.is_closed())
        {
            self.link = None;
            let mut link = Link::connect(inner).await?;
            link.of(&self.key.owner).await?;
            let found = find(&link.client, &inner.store, &self.key).await?;
            self.id = found.ok_or_else(missing)?.id;
            let sql = "SELECT pg_try_advisory_lock(hashtextextended($1,0))";
            let row = link
                .client
                .query_one(sql, &[&link::lock_name(self.id)])
                .await
                .map_err(failed)?;
            if !row.get::<_, bool>(0) {
                return Err(StoreError::Taken);
            }
            self.link = Some(link);
        }
        let link = self.link.as_mut().ok_or_else(ours)?;
        let tx = link.client.transaction().await.map_err(failed)?;
        let sql = "UPDATE psyche_session.sessions SET fence=fence+1 WHERE id=$1
            RETURNING fence,last,doubtful_tail,edition";
        let row = tx.query_opt(sql, &[&self.id]).await.map_err(failed)?;
        let row = row.ok_or_else(missing)?;
        let lines = in_order(&tx.query(LINES, &[&self.id]).await.map_err(failed)?)?;
        tx.commit().await.map_err(failed)?;
        let after = lines.len() as u64;
        if row.get::<_, i64>(1) != after as i64 {
            return Err(StoreError::Damaged { seq: after + 1 });
        }
        let fence = row.get::<_, i64>(0) as u64;
        self.fence = Some(fence);
        self.after = after;
        self.edition = row.get(3);
        Ok((fence, lines, row.get::<_, Option<i64>>(2).map(|n| n as u64)))
    }

    /// The lines, if the rows changed without this writer.
    pub async fn edited(&mut self) -> Result<Option<Vec<Json>>> {
        let link = self.link.as_ref().ok_or_else(ours)?;
        // Read the edition first. A change after it shows at the next look.
        let sql = "SELECT edition FROM psyche_session.sessions WHERE id=$1";
        let row = link.client.query_opt(sql, &[&self.id]).await;
        let edition = row.map_err(failed)?.ok_or_else(missing)?.get(0);
        if edition == self.edition {
            return Ok(None);
        }
        let rows = link.client.query(LINES, &[&self.id]).await;
        let lines = in_order(&rows.map_err(failed)?)?;
        self.edition = edition;
        Ok(Some(lines))
    }

    async fn append(&mut self, lines: &[Json]) -> Result<u64> {
        for line in lines {
            serde_json::from_str::<&RawValue>(&line.0)
                .map_err(|e| StoreError::Unsure(e.to_string()))?;
        }
        // Until the commit is known any failure ends this writer.
        let fence = self.fence.take().ok_or(StoreError::Taken)?;
        let end = self.after + lines.len() as u64;
        let sql = "WITH moved AS (
                UPDATE psyche_session.sessions SET last=$4,edition=edition+1
                WHERE id=$1 AND fence=$2 AND last=$3 RETURNING id)
            INSERT INTO psyche_session.lines(session,seq,body)
            SELECT moved.id,$3+n,body FROM moved,unnest($5::text[]) WITH ORDINALITY t(body,n)";
        let link = self.link.as_ref().ok_or_else(ours)?;
        let (fenced, after, last) = (fence as i64, self.after as i64, end as i64);
        let added = link
            .client
            .execute(sql, &[&self.id, &fenced, &after, &last, &bodies(lines)])
            .await
            .map_err(failed)?;
        if added != lines.len() as u64 {
            return Err(StoreError::Taken);
        }
        self.after = end;
        self.edition += 1;
        self.fence = Some(fence);
        Ok(end)
    }
}

impl Store for PgStore {
    fn open(&self, key: SessionKey) -> BoxFuture<'_, Result<Opened>> {
        let (inner, state) = (self.inner.clone(), self.state.clone());
        Box::pin(self.run(async move {
            let weak = Arc::downgrade(&state);
            let mut state = state.lock().await;
            if state.key != key {
                return Err(StoreError::Taken);
            }
            let (fence, lines, tail) = state.open(&inner).await?;
            purge::settle(&inner, &mut state).await;
            let eraser = purge::Eraser {
                inner: Arc::downgrade(&inner),
                state: weak.clone(),
            };
            let shelf = Shelf {
                inner: Arc::downgrade(&inner),
                state: weak,
                originals: Arc::new(Originals::of(&inner.folder, &key.owner)),
            };
            let writer = Writer::issue(key, fence)
                .with_doubtful_tail(tail)
                .with_purge(Arc::new(eraser))
                .with_files(Arc::new(shelf));
            Ok(Opened {
                writer,
                lines,
                torn: false,
            })
        }))
    }

    fn append<'a>(
        &'a self,
        writer: &'a mut Writer,
        after: u64,
        lines: &'a [Json],
    ) -> BoxFuture<'a, Result<u64>> {
        let state = self.state.clone();
        let mine = Writer::issue(writer.key().clone(), writer.fence());
        let lines = lines.to_vec();
        Box::pin(self.run(async move {
            let mut state = state.lock().await;
            if !state.writes(&mine, after) {
                return Err(StoreError::Taken);
            }
            if lines.is_empty() {
                return Ok(after);
            }
            state.append(&lines).await
        }))
    }
}

struct Shelf {
    inner: Weak<Inner>,
    state: Weak<Mutex<State>>,
    originals: Arc<Originals>,
}

impl std::fmt::Debug for Shelf {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Shelf")
    }
}

impl Files for Shelf {
    fn put(&self, files: Vec<Attachment>) -> BoxFuture<'_, Result<Stored>> {
        Box::pin(async move {
            let inner = self.inner.upgrade().ok_or(StoreError::Taken)?;
            let state = self.state.upgrade().ok_or(StoreError::Taken)?;
            // A message needs the writer, and so do its files.
            if state.lock().await.fence.is_none() {
                return Err(StoreError::Unsure(
                    "The session is not open for writing.".into(),
                ));
            }
            let originals = self.originals.clone();
            let work = inner.handle()?.spawn_blocking(move || originals.put(files));
            work.await.unwrap_or_else(|_| Err(ours()))
        })
    }

    fn load<'a>(&'a self, file: &'a FileRef) -> BoxFuture<'a, Result<Option<Arc<str>>>> {
        Box::pin(async move {
            let inner = self.inner.upgrade().ok_or(StoreError::Taken)?;
            let (originals, file) = (self.originals.clone(), file.clone());
            let work = inner
                .handle()?
                .spawn_blocking(move || originals.load(&file));
            work.await.unwrap_or_else(|_| Err(ours()))
        })
    }
}
