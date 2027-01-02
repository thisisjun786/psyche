// SPDX-License-Identifier: AGPL-3.0-only
#![forbid(unsafe_code)]
//! The hub's ledger in PostgreSQL, next to the journal of the product.
//!
//! A transition of a job and the product's own record of it must not come
//! apart when a process dies between the two. There are three ways to keep
//! them together:
//!
//! 1. The product gives [`FleetLedger::with_journal`] a [`Journal`]. Every
//!    transition, also one that a worker caused, then commits in one
//!    transaction with what the journal writes.
//! 2. The product has a transaction open already, for example to accept a goal.
//!    It calls [`apply_in`] there to assign the job.
//! 3. The product keeps its journal in another database. It takes receipts
//!    from [`psys_fleet::hub::Hub::deliver`] and remembers their IDs.
use psys_fleet::{
    Applied, BoxFuture, Change, Contents, Error, Ledger, Rows, apply, ledger::Kind,
    records::Receipt,
};
use psys_storage::{
    pg::{Session, Unavailable, begin, connect},
    schema,
};
use std::sync::Arc;
use tokio::sync::Mutex;
use tokio_postgres::{Config, Transaction};

fn failed(error: tokio_postgres::Error) -> Error {
    store(error.into())
}

fn store(error: Unavailable) -> Error {
    Error::Store(error.0)
}

/// What the product writes in the transaction of a transition.
pub trait Journal: Send + Sync {
    /// Called once for each new receipt, before the commit. The product owns
    /// the receipt from then on, so it is not kept for `Hub::deliver`. An error
    /// takes the transition back.
    ///
    /// The hub's lock is held. Use only `tx`, and wait for nothing else.
    fn record<'a>(
        &'a self,
        tx: &'a Transaction<'_>,
        receipt: &'a Receipt,
    ) -> BoxFuture<'a, Result<(), Error>>;
}

/// Bring the ledger's tables up to this version, in the caller's transaction.
///
/// # Errors
/// Fails if a newer version made the tables or PostgreSQL refuses.
pub async fn install(tx: &Transaction<'_>) -> Result<(), Error> {
    schema::install_fleet(tx)
        .await
        .map_err(|error| match error {
            schema::Error::Database(error) => failed(error),
            error => Error::Store(error.to_string()),
        })
}

/// Run one command inside a transaction that the caller opened with the
/// `READ COMMITTED` level and will commit. `hub` names the ledger. One database
/// can hold several.
///
/// This locks the hub until the transaction ends, and workers wait that long.
/// Take the hub before other locks that a [`Journal`] also needs.
///
/// # Errors
/// After any error, roll the transaction back.
pub async fn apply_in(tx: &Transaction<'_>, hub: &str, change: &Change) -> Result<Applied, Error> {
    lock(tx, hub).await?;
    apply(&mut PostgresRows { tx, hub }, change).await
}

async fn lock(tx: &Transaction<'_>, hub: &str) -> Result<(), Error> {
    let lock = "SELECT FROM psyche_fleet.hubs WHERE name=$1 FOR UPDATE";
    if tx.query_opt(lock, &[&hub]).await.map_err(failed)?.is_none() {
        tx.execute(
            "INSERT INTO psyche_fleet.hubs VALUES ($1) ON CONFLICT DO NOTHING",
            &[&hub],
        )
        .await
        .map_err(failed)?;
        tx.query_one(lock, &[&hub]).await.map_err(failed)?;
    }
    Ok(())
}

/// The ledger of one hub, with a connection of its own.
pub struct FleetLedger {
    config: Config,
    hub: String,
    session: Mutex<Option<Session>>,
    journal: Option<Arc<dyn Journal>>,
}

impl FleetLedger {
    /// Connect and bring the tables up to this version.
    ///
    /// # Errors
    /// Fails if PostgreSQL cannot be reached or a newer version made the tables.
    pub async fn open(config: Config, hub: &str) -> Result<Self, Error> {
        let mut session = connect(&config).await.map_err(store)?;
        let tx = begin(&mut session.client).await.map_err(store)?;
        install(&tx).await?;
        tx.commit().await.map_err(failed)?;
        Ok(Self {
            config,
            hub: hub.into(),
            session: Mutex::new(Some(session)),
            journal: None,
        })
    }

    #[must_use]
    pub fn with_journal(mut self, journal: Arc<dyn Journal>) -> Self {
        self.journal = Some(journal);
        self
    }

    /// Take over what another ledger of this hub holds. Nobody may write there any
    /// more. The same contents again change nothing.
    ///
    /// # Errors
    /// Fails if this ledger holds something else already. Nothing changed then.
    pub async fn adopt(&self, contents: &Contents) -> Result<(), Error> {
        let mut session = connect(&self.config).await.map_err(store)?;
        let tx = begin(&mut session.client).await.map_err(store)?;
        lock(&tx, &self.hub).await?;
        let mut rows = PostgresRows {
            tx: &tx,
            hub: &self.hub,
        };
        let known = rows.contents().await?;
        if known == *contents {
            return Ok(());
        }
        if !known.is_empty() {
            return Err(Error::Store("it holds other records of this hub".into()));
        }
        for (kind, id, open, body) in &contents.records {
            rows.put(*kind, id, *open, body).await?;
        }
        for (id, body) in &contents.receipts {
            rows.note(id, body).await?;
        }
        tx.commit().await.map_err(failed)
    }

    async fn run(&self, session: &mut Session, change: &Change) -> Result<Applied, Error> {
        let tx = begin(&mut session.client).await.map_err(store)?;
        let applied = apply_in(&tx, &self.hub, change).await?;
        if let Some(journal) = &self.journal {
            for receipt in &applied.receipts {
                journal.record(&tx, receipt).await?;
                PostgresRows {
                    tx: &tx,
                    hub: &self.hub,
                }
                .settle(&receipt.id)
                .await?;
            }
        }
        tx.commit().await.map_err(failed)?;
        Ok(applied)
    }
}

impl Ledger for FleetLedger {
    fn commit(&self, change: Change) -> BoxFuture<'_, Result<Applied, Error>> {
        Box::pin(async move {
            let mut slot = self.session.lock().await;
            // A caller that goes away in the middle leaves the slot empty, and
            // the dropped connection takes its transaction back.
            let mut session = match slot.take() {
                Some(session) if !session.is_closed() => session,
                _ => connect(&self.config).await.map_err(store)?,
            };
            let applied = self.run(&mut session, &change).await;
            // A refusal is an answer. After any other failure start afresh.
            if matches!(applied, Ok(_) | Err(Error::Refused(_))) {
                *slot = Some(session);
            }
            applied
        })
    }
}

struct PostgresRows<'a> {
    tx: &'a Transaction<'a>,
    hub: &'a str,
}

impl PostgresRows<'_> {
    async fn contents(&self) -> Result<Contents, Error> {
        let mut contents = Contents::default();
        let sql = "SELECT id, open, body FROM psyche_fleet.records
                   WHERE hub=$1 AND kind=$2 ORDER BY seq";
        for kind in Kind::ALL {
            let rows = self.tx.query(sql, &[&self.hub, &kind.name()]).await;
            let rows = rows.map_err(failed)?;
            let record = rows
                .iter()
                .map(|row| (kind, row.get(0), row.get(1), row.get(2)));
            contents.records.extend(record);
        }
        let sql = "SELECT id, body FROM psyche_fleet.receipts WHERE hub=$1 ORDER BY seq";
        let rows = self.tx.query(sql, &[&self.hub]).await.map_err(failed)?;
        contents.receipts = rows.iter().map(|row| (row.get(0), row.get(1))).collect();
        Ok(contents)
    }

    async fn change(
        &self,
        sql: &str,
        params: &[&(dyn tokio_postgres::types::ToSql + Sync)],
    ) -> Result<(), Error> {
        self.tx.execute(sql, params).await.map(drop).map_err(failed)
    }
}

impl Rows for PostgresRows<'_> {
    fn get<'a>(
        &'a mut self,
        kind: Kind,
        id: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, Error>> {
        Box::pin(async move {
            let sql = "SELECT body FROM psyche_fleet.records WHERE hub=$1 AND kind=$2 AND id=$3";
            let row = self
                .tx
                .query_opt(sql, &[&self.hub, &kind.name(), &id])
                .await;
            Ok(row.map_err(failed)?.map(|row| row.get(0)))
        })
    }

    fn list(&mut self, kind: Kind, open: bool) -> BoxFuture<'_, Result<Vec<String>, Error>> {
        Box::pin(async move {
            let sql = if open {
                "SELECT body FROM psyche_fleet.records WHERE hub=$1 AND kind=$2 AND open ORDER BY seq"
            } else {
                "SELECT body FROM psyche_fleet.records WHERE hub=$1 AND kind=$2 ORDER BY seq"
            };
            let rows = self.tx.query(sql, &[&self.hub, &kind.name()]).await;
            Ok(rows.map_err(failed)?.iter().map(|row| row.get(0)).collect())
        })
    }

    fn put<'a>(
        &'a mut self,
        kind: Kind,
        id: &'a str,
        open: bool,
        body: &'a str,
    ) -> BoxFuture<'a, Result<(), Error>> {
        Box::pin(async move {
            self.change(
                "INSERT INTO psyche_fleet.records (hub,kind,id,open,body) VALUES ($1,$2,$3,$4,$5)
                 ON CONFLICT (hub,kind,id) DO UPDATE SET open=excluded.open, body=excluded.body",
                &[&self.hub, &kind.name(), &id, &open, &body],
            )
            .await
        })
    }

    fn remove<'a>(&'a mut self, kind: Kind, id: &'a str) -> BoxFuture<'a, Result<(), Error>> {
        Box::pin(async move {
            self.change(
                "DELETE FROM psyche_fleet.records WHERE hub=$1 AND kind=$2 AND id=$3",
                &[&self.hub, &kind.name(), &id],
            )
            .await
        })
    }

    fn note<'a>(&'a mut self, id: &'a str, body: &'a str) -> BoxFuture<'a, Result<(), Error>> {
        Box::pin(async move {
            self.change(
                "INSERT INTO psyche_fleet.receipts (hub,id,body) VALUES ($1,$2,$3)",
                &[&self.hub, &id, &body],
            )
            .await
        })
    }

    fn notes(&mut self, limit: u32) -> BoxFuture<'_, Result<Vec<String>, Error>> {
        Box::pin(async move {
            let sql = "SELECT body FROM psyche_fleet.receipts WHERE hub=$1 ORDER BY seq LIMIT $2";
            let rows = self.tx.query(sql, &[&self.hub, &i64::from(limit)]).await;
            Ok(rows.map_err(failed)?.iter().map(|row| row.get(0)).collect())
        })
    }

    fn settle<'a>(&'a mut self, id: &'a str) -> BoxFuture<'a, Result<(), Error>> {
        Box::pin(async move {
            self.change(
                "DELETE FROM psyche_fleet.receipts WHERE hub=$1 AND id=$2",
                &[&self.hub, &id],
            )
            .await
        })
    }
}
