// SPDX-License-Identifier: AGPL-3.0-only
use super::{Owner, PeerEntry, PgView, Unsure, unsure, write};
use deadpool_postgres::Transaction;
use serde_json::json;

// Only the host's authenticated owner supplies the observer. Never take
// either session setting from an incoming peer entry.
async fn scope(tx: &Transaction<'_>, owner: &str, observer: &str) -> Result<(), Unsure> {
    tx.query_one(
        "SELECT set_config('psyche_atropos.owner',$1,true),
                set_config('psyche_atropos.observer',$2,true)",
        &[&owner, &observer],
    )
    .await
    .map_err(unsure)?;
    Ok(())
}

impl PgView {
    pub(super) async fn peers(
        &self,
        identity: &Owner,
        target: &str,
    ) -> Result<Option<Vec<(u64, PeerEntry)>>, Unsure> {
        let owner = self.key(identity);
        let observer = identity.agent();
        let mut client = self.pool.get().await.map_err(unsure)?;
        let tx = client.transaction().await.map_err(unsure)?;
        scope(&tx, &owner, observer).await?;
        // Rows of retired kinds can remain from an earlier version.
        let rows = tx
            .query(
                "SELECT seq,to_jsonb(p) - ARRAY['owner','seq','sources']
                 FROM psyche_atropos.peer_entries p
                 WHERE owner=$1 AND observer=$2 AND target=$3 AND target<>observer
                       AND kind IN ('trait','taste') ORDER BY seq",
                &[&owner, &observer, &target],
            )
            .await
            .map_err(unsure)?;
        tx.commit().await.map_err(unsure)?;
        rows.into_iter()
            .map(|row| {
                let seq = u64::try_from(row.get::<_, i64>(0)).map_err(unsure)?;
                Ok((seq, serde_json::from_value(row.get(1)).map_err(unsure)?))
            })
            .collect::<Result<Vec<_>, _>>()
            .map(Some)
    }

    pub(super) async fn clear_owner(&self, identity: &Owner) -> Result<(), Unsure> {
        let owner = self.key(identity);
        let mut client = self.pool.get().await.map_err(unsure)?;
        let tx = client.transaction().await.map_err(unsure)?;
        let row = tx.query_one(write::LOCK, &[&owner]).await.map_err(unsure)?;
        if row.get(2) {
            scope(&tx, &owner, identity.agent()).await?;
            tx.execute(
                "DELETE FROM psyche_atropos.peer_entries WHERE owner=$1",
                &[&owner],
            )
            .await
            .map_err(unsure)?;
        }
        tx.execute("DELETE FROM psyche_atropos.marks WHERE owner=$1", &[&owner])
            .await
            .map_err(unsure)?;
        tx.commit().await.map_err(unsure)
    }
}

// Run after all direct and transitive losses, still under the owner lock.
// Check incoming rows separately so even delayed records never store lost text.
pub(super) async fn reconcile(
    tx: &Transaction<'_>,
    owner: &str,
    identity: &Owner,
    losses: bool,
    incoming: &[(u64, PeerEntry)],
    upto: u64,
) -> Result<(), Unsure> {
    let observer = identity.agent();
    if losses {
        purge(tx, owner, observer).await?;
    }
    if incoming.is_empty() {
        return Ok(());
    }
    if !losses {
        scope(tx, owner, observer).await?;
    }
    let mut rows = Vec::with_capacity(incoming.len());
    for (seq, entry) in incoming {
        if *seq > upto
            || !entry.valid_for(identity)
            || entry.evidence.iter().any(|e| e.deduction >= *seq)
        {
            return Err(unsure("invalid peer entry or sequence"));
        }
        let mut refs: Vec<_> = entry.sources().into_iter().map(|r| json!(r)).collect();
        refs.push(write::record(*seq));
        rows.push(json!({"seq":seq,"entry":entry,"sources":refs}));
    }
    tx.execute(
        "INSERT INTO psyche_atropos.peer_entries
                (owner,seq,observer,target,kind,topic,text,confidence,learned_at,evidence,sources)
             SELECT $1,seq,entry->>'observer',entry->>'target',entry->>'kind',entry->>'topic',
                    entry->>'text',entry->>'confidence',(entry->>'learned_at')::bigint,
                    entry->'evidence',sources
             FROM jsonb_to_recordset($2) AS r(seq bigint,entry jsonb,sources jsonb[])
             WHERE NOT psyche_atropos.peer_lost($1,sources)
             ON CONFLICT (owner,seq) DO NOTHING",
        &[&owner, &serde_json::Value::Array(rows)],
    )
    .await
    .map_err(unsure)?;
    Ok(())
}

pub(super) async fn purge(tx: &Transaction<'_>, owner: &str, observer: &str) -> Result<(), Unsure> {
    scope(tx, owner, observer).await?;
    tx.execute(
        "DELETE FROM psyche_atropos.peer_entries
         WHERE owner=$1 AND psyche_atropos.peer_lost(owner,sources)",
        &[&owner],
    )
    .await
    .map_err(unsure)?;
    Ok(())
}
