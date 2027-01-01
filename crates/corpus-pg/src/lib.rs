// SPDX-License-Identifier: AGPL-3.0-only
//! Keeps what [`psys_corpus`] collects in PostgreSQL, in a schema of its own
//! beside the ledger.
//!
//! [`PgCorpus`] only adds. [`Archive`] is for the person who owns the database:
//! it takes rows out for training and deletes them. Nothing that runs an agent
//! needs an `Archive`, and a login from [`Archive::grant`] could not use one.
mod archive;
mod rows;

pub use archive::{Archive, Dataset, Gone};

use psys_corpus::{Batch, Fault, Kept, Reached, Store, step_id};
use psys_outlets::{At, BoxFuture, corpus::Target};
use psys_storage::schema;
use std::{collections::BTreeMap, time::Duration};
use tokio::{sync::Mutex, task::JoinHandle, time::timeout};
use tokio_postgres::{Client, Config, NoTls, Transaction};

const WAIT: Duration = Duration::from_secs(8);

/// One connection of its own. It opens at the first use and again after a
/// failure, so a database that is down costs the host nothing.
pub struct PgCorpus {
    config: Config,
    session: Mutex<Option<Session>>,
    /// The schema is somebody else's to install.
    granted: bool,
}

pub(crate) struct Session {
    pub client: Client,
    driver: JoinHandle<Result<(), tokio_postgres::Error>>,
}

impl Drop for Session {
    fn drop(&mut self) {
        self.driver.abort();
    }
}

// The code alone. A message can quote what was to be stored.
pub(crate) fn fault(error: &tokio_postgres::Error) -> Fault {
    let Some(code) = error.code() else {
        return Fault::Unavailable("the corpus database is not there".into());
    };
    let why = format!("PostgreSQL refused the corpus ({})", code.code());
    // Classes 22 and 23 are about the row, and it will never be another one.
    if matches!(code.code().get(..2), Some("22" | "23" | "54")) {
        Fault::Refused(why)
    } else {
        Fault::Unavailable(why)
    }
}

pub(crate) fn schema_fault(error: schema::Error) -> Fault {
    match error {
        schema::Error::Database(error) => fault(&error),
        error => Fault::Unavailable(error.to_string()),
    }
}

pub(crate) async fn connect(config: &Config) -> Result<Session, Fault> {
    let open = async {
        let (client, connection) = config.connect(NoTls).await.map_err(|e| fault(&e))?;
        let session = Session {
            client,
            driver: tokio::spawn(connection),
        };
        let limits = "SET lock_timeout='3s'; SET statement_timeout='20s';
            SET idle_in_transaction_session_timeout='30s'";
        let set = session.client.batch_execute(limits).await;
        set.map_err(|e| fault(&e))?;
        Ok(session)
    };
    let late = |_| Fault::Unavailable("the corpus database does not answer".into());
    timeout(WAIT, open).await.map_err(late)?
}

async fn install(client: &mut Client) -> Result<(), Fault> {
    let tx = client.transaction().await.map_err(|e| fault(&e))?;
    schema::install_corpus(&tx).await.map_err(schema_fault)?;
    tx.commit().await.map_err(|e| fault(&e))
}

impl PgCorpus {
    /// For the owner of the database. The first use brings the tables up to this
    /// version.
    #[must_use]
    pub fn new(mut config: Config) -> Self {
        config.connect_timeout(WAIT);
        Self {
            config,
            session: Mutex::default(),
            granted: false,
        }
    }

    /// For a login that [`Archive::grant`] let in. It installs nothing.
    #[must_use]
    pub fn granted(config: Config) -> Self {
        Self {
            granted: true,
            ..Self::new(config)
        }
    }

    async fn with<T>(
        &self,
        work: impl AsyncFnOnce(&mut Client) -> Result<T, Fault>,
    ) -> Result<T, Fault> {
        let mut place = self.session.lock().await;
        // Taken out until it is done. A future that is dropped half way takes
        // its connection with it, and with that the open transaction.
        let mut session = match place.take() {
            Some(session) if !session.client.is_closed() => session,
            _ => {
                let mut session = connect(&self.config).await?;
                if !self.granted {
                    install(&mut session.client).await?;
                }
                session
            }
        };
        let done = work(&mut session.client).await;
        if !matches!(done, Err(Fault::Unavailable(_))) {
            *place = Some(session);
        }
        done
    }
}

impl Store for PgCorpus {
    fn keep<'a>(&'a self, batch: &'a Batch) -> BoxFuture<'a, Result<Kept, Fault>> {
        Box::pin(self.with(async move |client| {
            let tx = client.transaction().await.map_err(|e| fault(&e))?;
            let kept = add(&tx, batch).await?;
            tx.commit().await.map_err(|e| fault(&e))?;
            Ok(kept)
        }))
    }

    fn reached<'a>(&'a self, stream: &'a str) -> BoxFuture<'a, Result<Option<Reached>, Fault>> {
        Box::pin(self.with(async move |client| {
            let sql = "SELECT furthest, (extract(epoch FROM latest)*1000)::bigint
                FROM psyche_corpus.reached($1)";
            let row = client.query_one(sql, &[&rows::clean(stream)]).await;
            let row = row.map_err(|e| fault(&e))?;
            let (position, recorded): (Option<i64>, Option<i64>) = (row.get(0), row.get(1));
            Ok(position.zip(recorded).map(|(position, recorded)| Reached {
                position: rows::number(position),
                recorded: At(rows::number(recorded)),
            }))
        }))
    }
}

// `ON CONFLICT DO NOTHING` without a target needs no right to read. Several rows
// go in with one statement, and everything in the order of its references.
async fn add(tx: &Transaction<'_>, batch: &Batch) -> Result<Kept, Fault> {
    let run = async |sql: &str, values: &[&(dyn tokio_postgres::types::ToSql + Sync)]| {
        tx.execute(sql, values).await.map_err(|e| fault(&e))
    };
    // One order for all, so that two writers never wait for each other in a ring.
    let episodes: BTreeMap<_, _> = batch
        .observations
        .iter()
        .map(|seen| (seen.episode.id.as_str(), &seen.episode))
        .collect();
    let scopes: BTreeMap<_, _> = episodes
        .values()
        .map(|episode| (rows::scope(&episode.owner), &episode.owner))
        .collect();
    for (id, owner) in scopes {
        let sql = "INSERT INTO psyche_corpus.scopes(id,product,person,agent)
            VALUES ($1,$2,$3,$4) ON CONFLICT DO NOTHING";
        let [product, person, agent] = [owner.product(), owner.person(), owner.agent()];
        let parts = [product, person, agent].map(rows::clean);
        run(sql, &[&&id[..], &parts[0], &parts[1], &parts[2]]).await?;
    }
    let steps = || batch.observations.iter().flat_map(|seen| &seen.steps);
    let texts: BTreeMap<_, _> = steps()
        .flat_map(|step| &step.refs)
        .filter_map(|reference| match &reference.target {
            Target::Text(text) => Some((psys_corpus::sha256(text.as_bytes()), text)),
            Target::Original(..) => None,
        })
        .collect();
    for (hash, text) in texts {
        let sql = "INSERT INTO psyche_corpus.blobs(sha256,content)
            VALUES ($1,$2) ON CONFLICT DO NOTHING";
        run(sql, &[&&hash[..], &text.as_bytes()]).await?;
    }
    for episode in episodes.values() {
        let lineage = &episode.lineage;
        let sql = "INSERT INTO psyche_corpus.episodes
            (id,scope,module,kind,origin,generation,replay_of,root,job,started_at)
            VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,to_timestamp($10::bigint/1000.0))
            ON CONFLICT DO NOTHING";
        run(
            sql,
            &[
                &rows::clean(&episode.id),
                &&rows::scope(&episode.owner)[..],
                &episode.module.name(),
                &episode.kind.name(),
                &lineage.origin.name(),
                &i32::try_from(lineage.generation).unwrap_or(i32::MAX),
                &lineage.replay_of.as_deref().map(rows::clean),
                &rows::clean(&lineage.root),
                &lineage.job.as_deref().map(rows::clean),
                &rows::bits(episode.at.0),
            ],
        )
        .await?;
    }
    let mut kept = Kept::default();
    let mut known = (Vec::new(), Vec::new());
    for seen in &batch.observations {
        for step in &seen.steps {
            let id = step_id(&step.address);
            let print = psys_corpus::fingerprint(&seen.episode.id, step);
            let sql = "INSERT INTO psyche_corpus.steps
                (id,stream,position,revision,episode,module,kind,turn,route,model,outcome,body,fingerprint,at)
                VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,to_timestamp($14::bigint/1000.0))
                ON CONFLICT DO NOTHING";
            let added = run(
                sql,
                &[
                    &&id[..],
                    &rows::clean(&step.address.stream),
                    &rows::bits(step.address.position),
                    &rows::bits(step.address.revision),
                    &rows::clean(&seen.episode.id),
                    &step.module.name(),
                    &step.kind.name(),
                    &step.turn.map(rows::bits),
                    &step.call.as_ref().map(|call| rows::clean(call.route())),
                    &step.call.as_ref().map(|call| rows::clean(call.model())),
                    &step.outcome.name(),
                    &rows::body(&step.body)?,
                    &&print[..],
                    &rows::bits(step.at.0),
                ],
            )
            .await?;
            if added == 0 {
                known.0.push(id.to_vec());
                known.1.push(print.to_vec());
                continue;
            }
            kept.added += 1;
            for (ordinal, reference) in step.refs.iter().enumerate() {
                let (store, address, revision, blob) = rows::target(&reference.target);
                let sql = "INSERT INTO psyche_corpus.refs
                    (step,ordinal,role,store,address,revision,blob)
                    VALUES ($1,$2,$3,$4,$5,$6,$7) ON CONFLICT DO NOTHING";
                let ordinal = i32::try_from(ordinal).unwrap_or(i32::MAX);
                let role = rows::clean(&reference.role);
                let blob = blob.as_ref().map(|hash| &hash[..]);
                run(
                    sql,
                    &[
                        &&id[..],
                        &ordinal,
                        &role,
                        &store,
                        &address,
                        &revision,
                        &blob,
                    ],
                )
                .await?;
            }
        }
    }
    if !known.0.is_empty() {
        let sql = "SELECT psyche_corpus.differing($1,$2)";
        let row = tx.query_one(sql, &[&known.0, &known.1]).await;
        kept.differs = rows::number(row.map_err(|e| fault(&e))?.get(0));
        kept.known = known.0.len() as u64;
    }
    for signal in &batch.signals {
        let (good, reason) = rows::rating(&signal.reaction);
        let sql = "INSERT INTO psyche_corpus.signals
            (id,revision,episode,step,kind,good,reason,at)
            VALUES ($1,$2,$3,$4,$5,$6,$7,to_timestamp($8::bigint/1000.0)) ON CONFLICT DO NOTHING";
        let step = signal.step.as_ref().map(step_id);
        let added = run(
            sql,
            &[
                &rows::clean(&signal.id),
                &rows::bits(signal.revision),
                &rows::clean(&signal.episode),
                &step.as_ref().map(|id| &id[..]),
                &signal.reaction.name(),
                &good,
                &reason.map(rows::clean),
                &rows::bits(signal.at.0),
            ],
        )
        .await?;
        kept.added += added;
        kept.known += 1 - added;
    }
    Ok(kept)
}
