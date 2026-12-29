// SPDX-License-Identifier: AGPL-3.0-only
//! Disposable, typed reverse links for migration 0415. Use a trusted owner
//! connection and the authenticated agent and holder. The projection never
//! grants access, stores descriptions or determines whether to send a reminder.
//!
//! Writers in 0415 serialize on graph_scopes. Take that same row before
//! examining a cursor, changing edges, switching generations or retiring them.
//! A snapshot, each audit and the switch are separate restartable transactions.

use tokio_postgres::{Client, Error as PgError, Row, Transaction};
use uuid::Uuid;

#[derive(Clone, Copy)]
pub struct Scope<'a> {
    pub agent: &'a str,
    pub holder: &'a str,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Dependency {
    pub dep_id: Uuid,
    pub input_kind: String,
    /// A description binding is resolved only by PostgreSQL.
    pub input_id: Option<Uuid>,
    pub consumer_kind: String,
    pub consumer_id: Uuid,
    pub field: String,
}

pub struct Trace {
    pub sequence: i64,
    pub dependencies: Vec<Dependency>,
    /// Only identified links can come from the projection.
    pub projected: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Postgres(#[from] PgError),
    #[error("dependency history or projection differs from the current scope")]
    Mismatch,
    #[error("dependency build retired or scope absent")]
    Retired,
}

/// An opaque staging handle. A replacement attempt always gets a new id.
pub struct Build<'a> {
    scope: Scope<'a>,
    id: Uuid,
}

struct Head {
    seq: i64,
    quarantined: bool,
}

async fn prepare(tx: &Transaction<'_>) -> Result<(), PgError> {
    if tx
        .query_one(
            "SELECT to_regclass('psyche_links.generations') IS NULL
                 OR to_regclass('psyche_links.edges') IS NULL",
            &[],
        )
        .await?
        .get::<_, bool>(0)
    {
        tx.batch_execute(
            "SELECT pg_advisory_xact_lock(hashtextextended('psyche_links.install',0))",
        )
        .await?;
        tx.batch_execute(include_str!("schema.sql")).await?;
    }
    Ok(())
}

impl<'a> Scope<'a> {
    async fn lock(self, tx: &Transaction<'_>) -> Result<Head, Error> {
        let row = tx
            .query_opt(
                "SELECT last_seq, quarantined_at IS NOT NULL FROM memory.graph_scopes
             WHERE agent_id=$1 AND holder=$2 FOR UPDATE",
                &[&self.agent, &self.holder],
            )
            .await?
            .ok_or(Error::Retired)?;
        Ok(Head {
            seq: row.get(0),
            quarantined: row.get(1),
        })
    }

    async fn quarantine(self, tx: &Transaction<'_>) -> Result<(), PgError> {
        tx.execute(
            "UPDATE memory.graph_scopes SET quarantined_at=clock_timestamp()
             WHERE agent_id=$1 AND holder=$2 AND quarantined_at IS NULL",
            &[&self.agent, &self.holder],
        )
        .await?;
        Ok(())
    }

    // Under the scope lock. Drop an interrupted candidate, never the selected graph.
    async fn stage(self, tx: &Transaction<'_>) -> Result<Build<'a>, PgError> {
        tx.execute(
            "DELETE FROM psyche_links.generations g USING memory.graph_scopes s
             WHERE s.agent_id=$1 AND s.holder=$2 AND g.agent_id=s.agent_id AND g.holder=s.holder
             AND g.epoch=s.epoch AND g.generation>s.generation",
            &[&self.agent, &self.holder],
        )
        .await?;
        let id: Uuid = tx
            .query_one(
                "INSERT INTO psyche_links.generations(agent_id,holder,epoch,generation,seq)
             SELECT agent_id,holder,epoch,generation+1,last_seq FROM memory.graph_scopes
             WHERE agent_id=$1 AND holder=$2 RETURNING id",
                &[&self.agent, &self.holder],
            )
            .await?
            .get(0);
        tx.execute(
            "INSERT INTO psyche_links.edges
             SELECT $3,dep_id,input_kind,input_id,consumer_kind,consumer_id,field
             FROM memory.dependencies WHERE agent_id=$1 AND holder=$2
             AND ended_seq IS NULL AND input_id IS NOT NULL",
            &[&self.agent, &self.holder, &id],
        )
        .await?;
        Ok(Build { scope: self, id })
    }

    /// Take a consistent inventory without changing the selected generation.
    pub async fn snapshot(self, db: &mut Client) -> Result<Build<'a>, Error> {
        let tx = db.transaction().await?;
        self.lock(&tx).await?;
        prepare(&tx).await?;
        let build = self.stage(&tx).await?;
        tx.commit().await?;
        Ok(build)
    }

    pub async fn rebuild(self, db: &mut Client) -> Result<(), Error> {
        let build = self.snapshot(db).await?;
        build.audit(db).await?;
        build.publish(db).await?;
        self.cleanup(db).await?;
        Ok(())
    }

    /// Safe to repeat after an interrupted switch. A newer pending build
    /// belongs to a different worker and is left for it or the next snapshot.
    pub async fn cleanup(self, db: &mut Client) -> Result<u64, Error> {
        let tx = db.transaction().await?;
        self.lock(&tx).await?;
        let removed = tx
            .execute(
                "DELETE FROM psyche_links.generations g USING memory.graph_scopes s
             WHERE s.agent_id=$1 AND s.holder=$2 AND g.agent_id=s.agent_id AND g.holder=s.holder
             AND (g.epoch<>s.epoch OR g.generation<s.generation)",
                &[&self.agent, &self.holder],
            )
            .await?;
        tx.commit().await?;
        Ok(removed)
    }

    async fn projected(
        self,
        tx: &Transaction<'_>,
        seq: i64,
        kind: &str,
        id: Uuid,
    ) -> Result<Option<Vec<Dependency>>, PgError> {
        prepare(tx).await?;
        let row = tx
            .query_one(
                "SELECT g.id,g.seq,s.generation=1 AND NOT EXISTS (
                SELECT FROM psyche_links.generations p WHERE p.agent_id=s.agent_id
                AND p.holder=s.holder AND p.epoch=s.epoch)
             FROM memory.graph_scopes s LEFT JOIN psyche_links.generations g
             USING(agent_id,holder,epoch,generation) WHERE s.agent_id=$1 AND s.holder=$2",
                &[&self.agent, &self.holder],
            )
            .await?;
        let build = if let Some(key) = row.get(0) {
            let build = Build {
                scope: self,
                id: key,
            };
            if !build.advance(tx, row.get(1), seq, false).await? {
                return Ok(None);
            }
            build
        } else if row.get(2) {
            // A pristine scope can be initialized within the read transaction.
            let build = self.stage(tx).await?;
            if !build.verify(tx, seq, seq, true).await? {
                return Ok(None);
            }
            build
        } else {
            return Ok(None);
        };
        let rows = tx
            .query(include_str!("trace.sql"), &[&build.id, &kind, &id])
            .await?;
        Ok(Some(decode(rows)))
    }

    /// Compare the complete typed walk at the same sequence. Even if several
    /// uses lead to the same task, retain each dependency exactly once.
    pub async fn trace(self, db: &mut Client, kind: &str, id: Uuid) -> Result<Trace, Error> {
        let mut tx = db.transaction().await?;
        let head = self.lock(&tx).await?;
        let params: &[&(dyn tokio_postgres::types::ToSql + Sync)] =
            &[&self.agent, &self.holder, &kind, &id];
        let rows = tx
            .query(
                "SELECT d.dep_id,d.input_kind,d.input_id,d.consumer_kind,d.consumer_id,d.field
             FROM memory.dependents($1,$2,$3,$4) w JOIN memory.dependencies d USING(dep_id)
             WHERE d.agent_id=$1 AND d.holder=$2 ORDER BY d.dep_id",
                params,
            )
            .await?;
        let mut dependencies = decode(rows);
        let mut projected = false;
        if !head.quarantined {
            // Failure of a disposable table must not abort the original read.
            // Discard partial replay before recording a durable quarantine.
            let check = tx.transaction().await?;
            match self.projected(&check, head.seq, kind, id).await {
                Ok(Some(candidate)) if candidate == dependencies => {
                    check.commit().await?;
                    dependencies = candidate;
                    projected = true;
                }
                _ => {
                    check.rollback().await?;
                    self.quarantine(&tx).await?;
                }
            }
        }
        // Description bindings and their downstream uses are deliberately
        // outside the graph. Merge overlapping paths by dependency id.
        let described = tx
            .query(
                "SELECT d.dep_id,d.input_kind,d.input_id,d.consumer_kind,d.consumer_id,d.field
                 FROM memory.described_dependents($1,$2,$3,$4) w
                 JOIN memory.dependencies d USING(dep_id) WHERE d.agent_id=$1 AND d.holder=$2",
                params,
            )
            .await?;
        dependencies.extend(decode(described));
        dependencies.sort_unstable_by_key(|d| d.dep_id);
        dependencies.dedup_by_key(|d| d.dep_id);
        tx.commit().await?;
        Ok(Trace {
            dependencies,
            projected,
            sequence: head.seq,
        })
    }
}

fn decode(rows: Vec<Row>) -> Vec<Dependency> {
    rows.into_iter()
        .map(|r| Dependency {
            dep_id: r.get(0),
            input_kind: r.get(1),
            input_id: r.get(2),
            consumer_kind: r.get(3),
            consumer_id: r.get(4),
            field: r.get(5),
        })
        .collect()
}

impl Build<'_> {
    /// The cursor and its changes commit together. Validate even historical
    /// events during a rebuild, including links now absent from the inventory.
    async fn advance(
        &self,
        tx: &Transaction<'_>,
        from: i64,
        to: i64,
        full: bool,
    ) -> Result<bool, PgError> {
        if from > to {
            return Ok(false);
        }
        if from == to && !full {
            return Ok(true);
        }
        let Scope { agent, holder } = self.scope;
        let start = if full { 0 } else { from };
        if !tx
            .query_one(include_str!("events.sql"), &[&agent, &holder, &start, &to])
            .await?
            .get::<_, bool>(0)
        {
            return Ok(false);
        }
        if from == to {
            return Ok(true);
        }
        let replay = tx.prepare(include_str!("replay.sql")).await?;
        for seq in from..to {
            if !tx
                .query_one(&replay, &[&agent, &holder, &(seq + 1), &self.id])
                .await?
                .get::<_, bool>(0)
            {
                return Ok(false);
            }
        }
        tx.execute(
            "UPDATE psyche_links.generations SET seq=$2 WHERE id=$1",
            &[&self.id, &to],
        )
        .await?;
        Ok(true)
    }

    async fn verify(
        &self,
        tx: &Transaction<'_>,
        from: i64,
        to: i64,
        publish: bool,
    ) -> Result<bool, PgError> {
        let Scope { agent, holder } = self.scope;
        if !self.advance(tx, from, to, true).await?
            || !tx
                .query_one(include_str!("inventory.sql"), &[&agent, &holder, &self.id])
                .await?
                .get::<_, bool>(0)
        {
            self.scope.quarantine(tx).await?;
            return Ok(false);
        }
        if publish {
            tx.execute(
                "UPDATE memory.graph_scopes SET generation=generation+1, quarantined_at=NULL
                WHERE agent_id=$1 AND holder=$2",
                &[&agent, &holder],
            )
            .await?;
        }
        Ok(true)
    }

    async fn finish(&self, db: &mut Client, publish: bool) -> Result<i64, Error> {
        let tx = db.transaction().await?;
        let head = self.scope.lock(&tx).await?;
        let from = tx
            .query_opt(
                "SELECT g.seq FROM psyche_links.generations g
                 JOIN memory.graph_scopes s USING(agent_id,holder,epoch)
                 WHERE s.agent_id=$1 AND s.holder=$2 AND g.id=$3 AND g.generation=s.generation+1",
                &[&self.scope.agent, &self.scope.holder, &self.id],
            )
            .await?
            .ok_or(Error::Retired)?
            .get(0);
        let valid = self.verify(&tx, from, head.seq, publish).await?;
        tx.commit().await?;
        if valid {
            Ok(head.seq)
        } else {
            Err(Error::Mismatch)
        }
    }

    pub async fn audit(&self, db: &mut Client) -> Result<i64, Error> {
        self.finish(db, false).await
    }

    /// Recheck under the writer lock, replaying any changes since audit.
    /// A crash leaves either the previous pointer or the audited one.
    pub async fn publish(&self, db: &mut Client) -> Result<i64, Error> {
        self.finish(db, true).await
    }
}

/// Run after import, before opening the target. An inconsistent event history
/// leaves that scope quarantined and readable only from its original records.
pub async fn restore_dependencies(tx: &Transaction<'_>) -> Result<(), PgError> {
    if tx
        .query_one("SELECT to_regclass('memory.graph_scopes') IS NULL", &[])
        .await?
        .get::<_, bool>(0)
    {
        return Ok(());
    }
    prepare(tx).await?;
    let rows = tx
        .query(
            "UPDATE memory.graph_scopes SET epoch=gen_random_uuid(), quarantined_at=clock_timestamp()
             RETURNING agent_id,holder,last_seq",
            &[],
        )
        .await?;
    for row in rows {
        let scope = Scope {
            agent: row.get(0),
            holder: row.get(1),
        };
        let seq = row.get(2);
        let build = scope.stage(tx).await?;
        build.verify(tx, seq, seq, true).await?;
    }
    Ok(())
}
