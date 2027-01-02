// SPDX-License-Identifier: AGPL-3.0-only
//! Confirmed withdrawals in every journal of an owner, in one transaction.
use crate::{Inner, Result, alone, link, rewrite, writer::State};
use link::{failed, ours};
use psys_outlets::{
    BoxFuture,
    store::{Purge, StoreError, Writer},
};
use psys_session_journal::sweep;
use psys_types::{At, Json, Owner, SessionKey, SourceRef};
use std::{collections::HashMap, sync::Weak};
use tokio::{sync::Mutex, task::block_in_place};
use tokio_postgres::GenericClient;

pub(crate) struct Eraser {
    pub inner: Weak<Inner>,
    pub state: Weak<Mutex<State>>,
}

impl std::fmt::Debug for Eraser {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Eraser")
    }
}

struct Journal {
    id: i64,
    edition: i64,
    key: SessionKey,
    lines: Vec<Json>,
}

/// Every journal of the owner with its lines. A gap is damage.
async fn journals(db: &impl GenericClient, store: &str, owner: &Owner) -> Result<Vec<Journal>> {
    let digest = link::digest(owner);
    let sql = "SELECT id,edition,name FROM psyche_session.sessions
        WHERE store=$1 AND owner=$2 ORDER BY name";
    let rows = db.query(sql, &[&store, &digest]).await.map_err(failed)?;
    let mut found: Vec<Journal> = rows
        .iter()
        .map(|row| Journal {
            id: row.get(0),
            edition: row.get(1),
            key: SessionKey {
                owner: owner.clone(),
                name: row.get(2),
            },
            lines: vec![],
        })
        .collect();
    let places: HashMap<i64, usize> = found.iter().enumerate().map(|(i, j)| (j.id, i)).collect();
    let ids: Vec<i64> = found.iter().map(|journal| journal.id).collect();
    let sql = "SELECT session,seq,body FROM psyche_session.lines
        WHERE session=ANY($1) ORDER BY session,seq";
    for row in db.query(sql, &[&ids]).await.map_err(failed)? {
        let Some(journal) = places
            .get(&row.get::<_, i64>(0))
            .and_then(|i| found.get_mut(*i))
        else {
            continue;
        };
        let next = journal.lines.len() as u64 + 1;
        if row.get::<_, i64>(1) != next as i64 {
            return Err(StoreError::Damaged { seq: next });
        }
        journal.lines.push(Json(row.get(2)));
    }
    Ok(found)
}

/// Delete the files that an interrupted message or withdrawal left behind. This
/// session does not depend on it, and the next opening tries again.
pub(crate) async fn settle(inner: &Inner, state: &mut State) {
    let originals = state.originals.clone();
    if !block_in_place(|| originals.unsettled()) {
        return;
    }
    let Ok(Some(leftovers)) = block_in_place(|| originals.leftovers()) else {
        return;
    };
    let Some(link) = &state.link else { return };
    if let Ok(all) = journals(&link.client, &inner.store, &state.key.owner).await {
        let lines = all.iter().map(|journal| (&journal.key, &journal.lines[..]));
        let _ = block_in_place(|| leftovers.clear(lines));
    }
}

impl Purge for Eraser {
    fn purge<'a>(
        &'a self,
        writer: &'a Writer,
        after: u64,
        fallen: &'a [SourceRef],
        at: At,
    ) -> BoxFuture<'a, Result<Vec<Json>>> {
        Box::pin(async move {
            let inner = self.inner.upgrade().ok_or(StoreError::Taken)?;
            let state = self.state.upgrade().ok_or(StoreError::Taken)?;
            let mine = Writer::issue(writer.key().clone(), writer.fence());
            let fallen = fallen.to_vec();
            let work = inner.handle()?.spawn(async move {
                let mut state = state.lock().await;
                if !state.writes(&mine, after) {
                    return Err(StoreError::Taken);
                }
                let fence = state.fence.take();
                let lines = purge(&inner, &mut state, &fallen, at).await?;
                state.fence = fence;
                state.after = lines.len() as u64;
                Ok(lines)
            });
            work.await.unwrap_or_else(|_| Err(ours()))
        })
    }

    fn edited<'a>(&'a self, writer: &'a Writer) -> BoxFuture<'a, Result<Option<Vec<Json>>>> {
        Box::pin(async move {
            let inner = self.inner.upgrade().ok_or(StoreError::Taken)?;
            let state = self.state.upgrade().ok_or(StoreError::Taken)?;
            let mine = Writer::issue(writer.key().clone(), writer.fence());
            let work = inner.handle()?.spawn(async move {
                let mut state = state.lock().await;
                let after = state.after;
                if !state.writes(&mine, after) {
                    return Err(StoreError::Taken);
                }
                state.edited().await
            });
            work.await.unwrap_or_else(|_| Err(ours()))
        })
    }
}

async fn purge(
    inner: &Inner,
    state: &mut State,
    fallen: &[SourceRef],
    at: At,
) -> Result<Vec<Json>> {
    let owner = state.key.owner.clone();
    // No message can bring a new original from here on, so the journals read
    // below name all that stay.
    let originals = state.originals.clone();
    let leftovers = block_in_place(|| originals.leftovers())?;
    let (main, after) = (state.id, state.after);
    let link = state.link.as_mut().ok_or_else(ours)?;
    let tx = link.client.transaction().await.map_err(failed)?;
    alone(&tx, &inner.store, &owner).await?;
    let mut all = journals(&tx, &inner.store, &owner).await?;
    let place = all.iter().position(|journal| journal.id == main);
    all.swap(0, place.ok_or(StoreError::Taken)?);
    if all[0].lines.len() as u64 != after {
        return Err(StoreError::Taken);
    }
    let given = all.iter().map(|j| (j.key.clone(), j.lines.clone()));
    let given = given.collect();
    for swept in block_in_place(|| sweep(given, fallen, at))? {
        let journal = &mut all[swept.journal];
        if swept.journal != 0 {
            // Do not change a session under its writer.
            let sql = "SELECT pg_try_advisory_xact_lock(hashtextextended($1,0))";
            let name = link::lock_name(journal.id);
            let free = tx.query_one(sql, &[&name]).await.map_err(failed)?;
            if !free.get::<_, bool>(0) {
                return Err(StoreError::Taken);
            }
        }
        let sql = "UPDATE psyche_session.sessions SET last=$3,edition=edition+1
            WHERE id=$1 AND edition=$2";
        let last = swept.lines.len() as i64;
        let moved = tx
            .execute(sql, &[&journal.id, &journal.edition, &last])
            .await
            .map_err(failed)?;
        if moved != 1 || swept.lines.len() < journal.lines.len() {
            return Err(StoreError::Taken);
        }
        let (kept, added) = swept.lines.split_at(journal.lines.len());
        let changes: Vec<_> = (1..)
            .zip(journal.lines.iter().zip(kept))
            .filter(|(_, (old, new))| old != new)
            .map(|(seq, (_, new))| (seq, new))
            .collect();
        rewrite(&tx, journal.id, &changes).await?;
        let sql = "INSERT INTO psyche_session.lines(session,seq,body)
            SELECT $1,$2+n,body FROM unnest($3::text[]) WITH ORDINALITY t(body,n)";
        let texts = crate::bodies(added);
        tx.execute(sql, &[&journal.id, &(journal.lines.len() as i64), &texts])
            .await
            .map_err(failed)?;
        journal.edition += 1;
        journal.lines = swept.lines;
    }
    if let Some(leftovers) = &leftovers {
        block_in_place(|| leftovers.announce())?;
    }
    tx.commit().await.map_err(failed)?;
    // Every record is clean and on disk. Only now may an original go.
    if let Some(leftovers) = leftovers {
        let lines = all.iter().map(|journal| (&journal.key, &journal.lines[..]));
        block_in_place(|| leftovers.clear(lines))?;
    }
    let own = all.swap_remove(0);
    state.edition = own.edition;
    Ok(own.lines)
}
