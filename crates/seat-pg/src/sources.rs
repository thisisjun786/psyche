// SPDX-License-Identifier: MIT
use super::*;
use std::collections::HashMap;

impl PostgresSeat {
    // The caller holds the seat lock. Check the entire set before advancing
    // any revision, including conflicting revisions in different proposals.
    pub(super) async fn validate(
        &self,
        tx: &Transaction<'_>,
        sources: &[&SourceRef],
    ) -> Result<Option<Refusal>> {
        if sources.is_empty() {
            return Ok(None);
        }
        let ids: Vec<_> = sources.iter().map(|s| s.id.as_str()).collect();
        let known: HashMap<String, Option<u64>> = tx
            .query(
                "SELECT id, CASE WHEN fallen IS NULL THEN revision END FROM psyche_seat.sources
             WHERE seat=$1 AND id=ANY($2)",
                &[&self.id, &ids],
            )
            .await
            .map_err(db)?
            .into_iter()
            .map(|row| (row.get(0), row.get::<_, Option<i64>>(1).map(number)))
            .collect();
        let mut seen = HashMap::new();
        for s in sources {
            let record = s.id.starts_with("record:");
            match known.get(&s.id) {
                Some(None) => return Ok(Some(Refusal::Withdrawn)),
                None if record => return Ok(Some(Refusal::Withdrawn)),
                Some(Some(n)) if s.revision < *n || (record && s.revision != *n) => {
                    return Ok(Some(Refusal::Changed));
                }
                _ => {}
            }
            if seen
                .insert(&s.id, s.revision)
                .is_some_and(|old| old != s.revision)
            {
                return Ok(Some(Refusal::Changed));
            }
        }
        Ok(None)
    }

    pub(super) async fn remember(
        &self,
        tx: &Transaction<'_>,
        sources: &[&SourceRef],
    ) -> Result<()> {
        if sources.is_empty() {
            return Ok(());
        }
        let (ids, revisions): (Vec<_>, Vec<_>) = sources
            .iter()
            .map(|s| (s.id.as_str(), bits(s.revision)))
            .unzip();
        tx.execute(
            "INSERT INTO psyche_seat.sources AS s (seat,id,revision)
             SELECT DISTINCT $1::bigint,id,revision FROM unnest($2::text[], $3::bigint[]) x(id,revision)
             ON CONFLICT(seat,id) DO UPDATE SET revision=excluded.revision
             WHERE s.revision <> excluded.revision",
            &[&self.id, &ids, &revisions],
        ).await.map_err(db)?;
        Ok(())
    }

    /// Check an outside source even when its step has already finished.
    pub async fn register_source(&self, source: &SourceRef) -> Result<()> {
        let mut client = self.connection().await?;
        let tx = self.writer(&mut client).await?;
        if source.id.starts_with("record:") || self.validate(&tx, &[source]).await?.is_some() {
            return Err(Unsure("reserved, withdrawn or stale source".into()));
        }
        self.remember(&tx, &[source]).await?;
        tx.commit().await.map_err(db)
    }

    /// Tombstone the root and every descendant, preserving first withdrawal order.
    pub async fn withdraw(&self, id: &str) -> Result<()> {
        let mut client = self.connection().await?;
        let tx = self.writer(&mut client).await?;
        if id.starts_with("record:") {
            if tx
                .query_opt(
                    "SELECT 1 FROM psyche_seat.sources WHERE seat=$1 AND id=$2",
                    &[&self.id, &id],
                )
                .await
                .map_err(db)?
                .is_none()
            {
                return Err(Unsure("unknown record".into()));
            }
        } else {
            tx.execute(
                "INSERT INTO psyche_seat.sources(seat,id,revision) VALUES($1,$2,0)
                        ON CONFLICT DO NOTHING",
                &[&self.id, &id],
            )
            .await
            .map_err(db)?;
        }
        tx.execute(include_str!("withdraw.sql"), &[&self.id, &id])
            .await
            .map_err(db)?;
        tx.commit().await.map_err(db)
    }
}

impl SessionSeat for PostgresSeat {
    fn withdraw_source<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<()>> {
        Box::pin(self.withdraw(id))
    }
}
