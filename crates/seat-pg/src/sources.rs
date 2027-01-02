// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use std::collections::HashMap;

impl PostgresSeat {
    // The caller holds the seat lock. Check the entire set before advancing
    // any revision, including conflicting revisions in different proposals.
    pub(super) async fn validate(
        &self,
        tx: &Transaction<'_>,
        stmts: &mut Statements,
        sources: &[&SourceRef],
    ) -> Result<Option<Refusal>> {
        if sources.is_empty() {
            return Ok(None);
        }
        let ids: Vec<_> = sources.iter().map(|s| s.id.as_str()).collect();
        let known: HashMap<String, Option<u64>> = stmts
            .query(
                tx,
                "SELECT id, CASE WHEN fallen IS NULL THEN revision END FROM psyche_seat.sources
                 WHERE seat=$1 AND id=ANY($2)",
                &[&self.id, &ids],
            )
            .await?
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
        stmts: &mut Statements,
        sources: &[&SourceRef],
    ) -> Result<()> {
        if sources.is_empty() {
            return Ok(());
        }
        let (ids, revisions): (Vec<_>, Vec<_>) = sources
            .iter()
            .map(|s| (s.id.as_str(), bits(s.revision)))
            .unzip();
        stmts
            .execute(
                tx,
                "MERGE INTO psyche_seat.sources s USING
                 (SELECT DISTINCT id,revision FROM unnest($2::text[], $3::bigint[]) x(id,revision)) v
                 ON s.seat=$1 AND s.id=v.id
                 WHEN MATCHED AND s.revision<>v.revision THEN UPDATE SET revision=v.revision
                 WHEN NOT MATCHED THEN INSERT (seat,id,revision) VALUES ($1,v.id,v.revision)",
                &[&self.id, &ids, &revisions],
            )
            .await?;
        Ok(())
    }

    /// Check an outside source even when its step has already finished.
    pub async fn register_source(&self, source: &SourceRef) -> Result<()> {
        let mut lease = self.connection().await?;
        let (tx, stmts) = self.writer(&mut lease).await?;
        if source.id.starts_with("record:") || self.validate(&tx, stmts, &[source]).await?.is_some()
        {
            tx.rollback().await.map_err(db)?;
            lease.keep();
            return Err(Unsure("reserved, withdrawn or stale source".into()));
        }
        self.remember(&tx, stmts, &[source]).await?;
        tx.commit().await.map_err(db)?;
        lease.keep();
        Ok(())
    }

    /// Tombstone the root and every descendant, preserving first withdrawal order.
    pub async fn withdraw(&self, id: &str) -> Result<()> {
        let mut lease = self.connection().await?;
        let (tx, stmts) = self
            .lock_writer(&mut lease, WriteLock::RecoveryThenSeat)
            .await?;
        if id.starts_with("record:") {
            if stmts
                .query_opt(
                    &tx,
                    "SELECT 1 FROM psyche_seat.sources WHERE seat=$1 AND id=$2",
                    &[&self.id, &id],
                )
                .await?
                .is_none()
            {
                tx.rollback().await.map_err(db)?;
                lease.keep();
                return Err(Unsure("unknown record".into()));
            }
        } else {
            stmts
                .execute(
                    &tx,
                    "INSERT INTO psyche_seat.sources(seat,id,revision) SELECT $1::bigint,$2::text,0
                     WHERE NOT EXISTS (SELECT FROM psyche_seat.sources WHERE seat=$1 AND id=$2)",
                    &[&self.id, &id],
                )
                .await?;
        }
        self.log_withdrawal(&tx, stmts, id).await?;
        let withdrawn: i64 = stmts
            .query_one(&tx, schema::WITHDRAW, &[&self.id, &id])
            .await?
            .get(0);
        schema::withdraw_browser(&tx, self.id, id)
            .await
            .map_err(db)?;
        tx.commit().await.map_err(db)?;
        lease.keep();
        drop(lease);
        if withdrawn > 0 {
            self.shorten_wal().await;
        }
        Ok(())
    }

    // The withdrawal has committed. Nothing here may fail or hold it up. A
    // checkpoint can take long, so it has a connection of its own.
    async fn shorten_wal(&self) {
        self.checkpoint.due.store(true, Ordering::SeqCst);
        let (config, checkpoint) = (self.config.clone(), self.checkpoint.clone());
        let task = tokio::spawn(async move {
            let _one = checkpoint.running.lock().await;
            if checkpoint.due.swap(false, Ordering::SeqCst)
                && let Ok(session) = connect(&config).await
            {
                wal::nudge(&session).await;
            }
        });
        let _ = timeout(CHECKPOINT_WAIT, task).await;
    }

    async fn log_withdrawal(
        &self,
        tx: &Transaction<'_>,
        stmts: &mut Statements,
        id: &str,
    ) -> Result<()> {
        let binding = stmts
            .query_opt(
                tx,
                "SELECT r.ledger::text, s.name FROM psyche_seat.recovery r
                 CROSS JOIN psyche_seat.seats s WHERE s.id=$1",
                &[&self.id],
            )
            .await?;
        let Some(binding) = binding else {
            return Ok(());
        };
        let unavailable = || Unsure("withdrawal log unavailable".into());
        let log = self.withdrawal_log.clone().ok_or_else(unavailable)?;
        let root = id.to_owned();
        tokio::task::spawn_blocking(move || log(binding.get(0), binding.get(1), &root))
            .await
            .map_err(|_| unavailable())?
            .map_err(|_| unavailable())
    }
}

impl SourceSeat for PostgresSeat {
    fn register_source<'a>(&'a self, source: &'a SourceRef) -> BoxFuture<'a, Result<()>> {
        Box::pin(PostgresSeat::register_source(self, source))
    }
}

impl SessionSeat for PostgresSeat {
    fn withdraw_source<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<()>> {
        Box::pin(self.withdraw(id))
    }
}
