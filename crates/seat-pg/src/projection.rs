// SPDX-License-Identifier: AGPL-3.0-only
//! The view of Lachesis or Clotho in PostgreSQL. It uses the reducer that a file
//! seat uses in memory. Each engine has its own connection, schema and locks.
use super::{Result, Session, WAIT, begin, bits, connect, db, number};
use psys_outlets::{
    BoxFuture,
    commit::Unsure,
    projection::{Batch, Changes, Mark, ProjectionStore, Section},
    stream::EngineId,
};
use psys_storage::schema;
use psys_types::Owner;
use std::collections::HashMap;
use tokio::{sync::Mutex, time::timeout};
use tokio_postgres::{Config, Transaction};

/// Drop the schema with every engine stopped and open this again to rebuild.
pub struct PgProjection {
    config: Config,
    session: Mutex<Session>,
    engine: EngineId,
    schema: &'static str,
    seat: i64,
}

/// How many rows one statement carries.
const ROWS: usize = 1_024;

// JSON keeps the three names apart whatever they contain.
const STREAM: &str = "sha256(convert_to(array_to_json($2::text[])::text, 'UTF8'))";

impl PgProjection {
    /// `seat` is [`PostgresSeat::product_seat_id`](crate::PostgresSeat::product_seat_id)
    /// of the seat whose records this view follows.
    ///
    /// # Errors
    /// Atropos has its own view, in `psys-recall-pg`.
    pub async fn open(config: Config, seat: i64, engine: EngineId) -> Result<Self> {
        let mut session = connect(&config).await?;
        let tx = begin(&mut session.client).await?;
        let projection = schema::install_projection(&tx, engine.name())
            .await
            .map_err(|error| match error {
                schema::Error::Database(error) => db(error),
                error => Unsure(error.to_string()),
            })?;
        tx.commit().await.map_err(db)?;
        Ok(Self {
            config,
            session: Mutex::new(session),
            engine,
            schema: projection.schema,
            seat,
        })
    }

    async fn session(&self) -> Result<tokio::sync::MutexGuard<'_, Session>> {
        let mut session = timeout(WAIT, self.session.lock())
            .await
            .map_err(|_| Unsure("engine projection busy".into()))?;
        if session.discard || session.is_closed() {
            *session = connect(&self.config).await?;
        }
        Ok(session)
    }

    /// Begin on one stream. The settings end with the transaction.
    async fn scoped<'a>(
        &self,
        session: &'a mut Session,
        owner: &Owner,
    ) -> Result<(Transaction<'a>, Vec<u8>)> {
        let tx = begin(&mut session.client).await?;
        let schema = self.schema;
        let row = tx
            .query_one(
                &*format!(
                    "WITH own AS (SELECT {STREAM} AS stream)
                     SELECT stream, set_config('{schema}.seat', $1::bigint::text, true),
                            set_config('{schema}.stream', encode(stream, 'hex'), true) FROM own"
                ),
                &[&self.seat, &&super::owner(owner)[..]],
            )
            .await
            .map_err(db)?;
        let stream = row.get(0);
        Ok((tx, stream))
    }

    async fn write(&self, owner: &Owner, expected: Mark, batch: &Batch) -> Result<bool> {
        let schema = self.schema;
        let mut session = self.session().await?;
        // An interrupted transaction must not reach the next caller.
        session.discard = true;
        let (tx, stream) = self.scoped(&mut session, owner).await?;
        let row = tx
            .query_one(
                &*format!(
                    "INSERT INTO {schema}.marks(seat,stream) VALUES ($1,$2)
                     ON CONFLICT (seat,stream) DO UPDATE SET stream=excluded.stream
                     RETURNING record,withdrawal"
                ),
                &[&self.seat, &stream],
            )
            .await
            .map_err(db)?;
        let applied = mark(&row) == expected;
        if applied {
            self.change(&tx, &stream, batch).await?;
            tx.execute(
                &*format!(
                    "UPDATE {schema}.marks SET record=$3, withdrawal=$4 WHERE seat=$1 AND stream=$2"
                ),
                &[
                    &self.seat,
                    &stream,
                    &bits(batch.mark.record),
                    &bits(batch.mark.withdrawal),
                ],
            )
            .await
            .map_err(db)?;
            tx.commit().await.map_err(db)?;
        } else {
            tx.rollback().await.map_err(db)?;
        }
        session.discard = false;
        Ok(applied)
    }

    /// Read and write each touched row once, a page at a time.
    async fn change(&self, tx: &Transaction<'_>, stream: &[u8], batch: &Batch) -> Result<()> {
        let schema = self.schema;
        let changes = Changes::of(&batch.records)?;
        let mut stored = HashMap::new();
        if batch.reset {
            tx.execute(
                &*format!("DELETE FROM {schema}.entries WHERE seat=$1 AND stream=$2"),
                &[&self.seat, &stream],
            )
            .await
            .map_err(db)?;
        } else {
            let needs: Vec<_> = changes.needs().into_iter().collect();
            for page in needs.chunks(ROWS) {
                let (sections, keys): (Vec<_>, Vec<_>) = page
                    .iter()
                    .map(|(section, key)| (section.name(), *key))
                    .unzip();
                let found = tx
                    .query(
                        &*format!(
                            "SELECT section,key,value FROM {schema}.entries
                             JOIN unnest($3::text[],$4::text[]) own(section,key) USING (section,key)
                             WHERE seat=$1 AND stream=$2"
                        ),
                        &[&self.seat, &stream, &sections, &keys],
                    )
                    .await
                    .map_err(db)?;
                for row in found {
                    let slot: (String, String) = (row.get(0), row.get(1));
                    stored.insert(slot, row.get::<_, String>(2));
                }
            }
        }
        let rows = changes.rows(|section, key| {
            let text = stored.remove(&(section.name().to_owned(), key.to_owned()));
            text.as_deref().map(value).transpose()
        })?;
        let put = format!(
            "INSERT INTO {schema}.entries SELECT $1,$2,section,key,value
             FROM unnest($3::text[],$4::text[],$5::text[]) new(section,key,value)
             ON CONFLICT (seat,stream,section,key) DO UPDATE SET value=excluded.value"
        );
        for page in rows.chunks(ROWS) {
            let sections: Vec<_> = page
                .iter()
                .map(|((section, _), _)| section.name())
                .collect();
            let keys: Vec<_> = page.iter().map(|((_, key), _)| key.as_str()).collect();
            let values: Vec<_> = page.iter().map(|(_, value)| value.to_string()).collect();
            tx.execute(&*put, &[&self.seat, &stream, &sections, &keys, &values])
                .await
                .map_err(db)?;
        }
        Ok(())
    }
}

fn mark(row: &tokio_postgres::Row) -> Mark {
    Mark {
        record: number(row.get(0)),
        withdrawal: number(row.get(1)),
    }
}

fn value(text: &str) -> Result<serde_json::Value> {
    serde_json::from_str(text).map_err(|_| Unsure("unreadable projection row".into()))
}

impl ProjectionStore for PgProjection {
    fn engine(&self) -> EngineId {
        self.engine
    }

    fn mark<'a>(&'a self, owner: &'a Owner) -> BoxFuture<'a, Result<Mark>> {
        Box::pin(async move {
            let sql = format!(
                "SELECT record,withdrawal FROM {}.marks WHERE seat=$1 AND stream={STREAM}",
                self.schema
            );
            let args: [&(dyn tokio_postgres::types::ToSql + Sync); 2] =
                [&self.seat, &&super::owner(owner)[..]];
            let session = self.session().await?;
            let row = session.query_opt(&*sql, &args).await.map_err(db)?;
            Ok(row.as_ref().map(mark).unwrap_or_default())
        })
    }

    fn apply<'a>(
        &'a self,
        owner: &'a Owner,
        expected: Mark,
        batch: &'a Batch,
    ) -> BoxFuture<'a, Result<bool>> {
        Box::pin(self.write(owner, expected, batch))
    }

    fn rows<'a>(
        &'a self,
        owner: &'a Owner,
        section: Section,
    ) -> BoxFuture<'a, Result<Vec<(String, serde_json::Value)>>> {
        Box::pin(async move {
            let mut session = self.session().await?;
            session.discard = true;
            let (tx, stream) = self.scoped(&mut session, owner).await?;
            let sql = format!(
                "SELECT key,value FROM {}.entries
                 WHERE seat=$1 AND stream=$2 AND section=$3 ORDER BY key",
                self.schema
            );
            let rows = tx
                .query(&*sql, &[&self.seat, &stream, &section.name()])
                .await
                .map_err(db)?;
            tx.commit().await.map_err(db)?;
            session.discard = false;
            rows.iter()
                .map(|row| Ok((row.get(0), value(row.get(1))?)))
                .collect()
        })
    }
}
