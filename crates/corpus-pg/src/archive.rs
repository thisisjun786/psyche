// SPDX-License-Identifier: AGPL-3.0-only
//! For the owner of the database, apart from anything that runs an agent.
use crate::{Session, connect, fault, install, rows, schema_fault};
use psys_corpus::{
    Fault,
    dataset::{Bundle, Format},
    export::{Criteria, Export, Fronts, Originals, Seen, barred},
    sha256,
};
use psys_outlets::{
    At, Owner,
    corpus::{
        Address, Called, Episode, EpisodeKind, Lineage, Module, Observation, Origin, Outcome,
        Reference, Signal, Step, StepKind,
    },
};
use psys_storage::{pg, schema};
use psys_types::Json;
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeSet, HashMap},
    path::Path,
};
use tokio_postgres::{Config, IsolationLevel, Transaction};

/// Takes rows out and deletes them.
pub struct Archive(Session);

/// An export that was written down. The examples are not in it.
#[derive(Clone, Debug, PartialEq)]
pub struct Dataset {
    pub name: String,
    pub version: i32,
    /// `episodes`, or the name of a [`Format`].
    pub format: String,
    /// The name, count and SHA-256 of each file, if there are files.
    pub contents: Value,
    pub criteria: Value,
    pub episodes: u64,
    pub steps: u64,
    pub left_out: Value,
    pub fingerprint: Vec<u8>,
}

/// How much was deleted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Gone {
    pub episodes: u64,
    pub steps: u64,
    pub signals: u64,
}

fn unreadable(what: &str) -> Fault {
    Fault::Refused(format!("a newer version wrote this {what}"))
}

impl Archive {
    /// # Errors
    /// If the database does not answer or a newer version made the tables.
    pub async fn open(config: &Config) -> Result<Self, Fault> {
        let mut session = connect(config).await?;
        // A large collection takes longer than any one turn of an agent.
        let patient = session.client.batch_execute("SET statement_timeout=0");
        patient.await.map_err(|e| fault(&e))?;
        install(&mut session.client).await?;
        Ok(Self(session))
    }

    /// Take out what `criteria` allow. Nothing in the collection changes.
    ///
    /// # Errors
    /// If the database stops answering, or a newer version wrote something that
    /// this one cannot read.
    pub async fn export(
        &mut self,
        criteria: &Criteria,
        originals: &dyn Originals,
    ) -> Result<Export, Fault> {
        let tx = self.0.client.build_transaction();
        let tx = tx
            .isolation_level(IsolationLevel::RepeatableRead)
            .read_only(true)
            .start()
            .await
            .map_err(|e| fault(&e))?;
        let owners: Vec<_> = criteria.owners.iter().map(rows::scope).collect();
        let owners: Vec<_> = owners.iter().map(|id| &id[..]).collect();
        let sql = "SELECT e.id FROM psyche_corpus.episodes e
            WHERE cardinality($1::bytea[])=0 OR e.scope=ANY($1)
            ORDER BY e.started_at, e.id COLLATE \"C\"";
        let episodes = tx.query(sql, &[&owners]).await.map_err(|e| fault(&e))?;
        // A task can be for another agent than the one that gave it away.
        let barred = if criteria.chooses_models() {
            refused(&tx, criteria).await?
        } else {
            BTreeSet::new()
        };
        let mut export = Export::default();
        for row in episodes {
            let id: String = row.get(0);
            let (observation, altered) = observation(&tx, &id).await?;
            let seen = Seen {
                observation,
                signals: signals(&tx, &id).await?,
                altered,
                barred: barred.clone(),
            };
            export.take(criteria, seen, originals).await;
        }
        Ok(export)
    }

    /// Put the files of `format` into `folder` and then write down what they are,
    /// under the next version of this name. No version is without its files.
    ///
    /// Answers of a provider that lets no other model learn from them stay out,
    /// whatever `criteria` say. [`Format::criteria`] is the usual choice.
    ///
    /// # Errors
    /// Like [`export`](Self::export) and [`freeze`](Self::freeze), and if the
    /// files cannot be written. Then the folder is as it was.
    pub async fn bundle(
        &mut self,
        name: &str,
        format: Format,
        criteria: &Criteria,
        originals: &dyn Originals,
        folder: &Path,
    ) -> Result<(Dataset, Bundle), Fault> {
        let criteria = Criteria {
            learnable: true,
            ..criteria.clone()
        };
        let export = self.export(&criteria, originals).await?;
        let unfit = |why: psys_corpus::dataset::Unfit| Fault::Refused(why.0);
        let bundle = Bundle::new(format, &export).map_err(unfit)?;
        let mut contents = bundle.contents();
        let Fronts { checked, unchecked } = export.fronts;
        contents["fronts"] = json!({"checked": checked, "unchecked": unchecked});
        let dataset = Dataset {
            format: format.name().into(),
            contents,
            fingerprint: bundle.fingerprint().to_vec(),
            ..described(name, &criteria, &export)
        };
        let unsaved = |why| Fault::Refused(format!("{}: {why}", folder.display()));
        bundle.save(folder).map_err(unsaved)?;
        let noted = self.note(dataset).await;
        if noted.is_err() {
            bundle.discard(folder);
        }
        Ok((noted?, bundle))
    }

    /// Write down what an export was, under the next version of this name.
    ///
    /// # Errors
    /// If the database stops answering.
    pub async fn freeze(
        &mut self,
        name: &str,
        criteria: &Criteria,
        export: &Export,
    ) -> Result<Dataset, Fault> {
        self.note(described(name, criteria, export)).await
    }

    async fn note(&mut self, mut dataset: Dataset) -> Result<Dataset, Fault> {
        let tx = self.0.client.transaction().await.map_err(|e| fault(&e))?;
        // Two that freeze at once take one number after the other.
        let lock = "LOCK TABLE psyche_corpus.datasets IN SHARE ROW EXCLUSIVE MODE";
        tx.batch_execute(lock).await.map_err(|e| fault(&e))?;
        let sql = "INSERT INTO psyche_corpus.datasets
            (name,version,criteria,episodes,steps,left_out,fingerprint,format,contents)
            SELECT $1, coalesce(max(version),0)+1, $2, $3, $4, $5, $6, $7, $8
            FROM psyche_corpus.datasets WHERE name=$1
            RETURNING version";
        let (episodes, steps) = (pg::bits(dataset.episodes), pg::bits(dataset.steps));
        let (criteria, left_out) = (&dataset.criteria, &dataset.left_out);
        let (name, print) = (&dataset.name, &dataset.fingerprint);
        let (format, contents) = (&dataset.format, &dataset.contents);
        let row = tx
            .query_one(
                sql,
                &[
                    name, criteria, &episodes, &steps, left_out, print, format, contents,
                ],
            )
            .await;
        dataset.version = row.map_err(|e| fault(&e))?.get(0);
        tx.commit().await.map_err(|e| fault(&e))?;
        Ok(dataset)
    }

    /// Delete everything of one owner.
    ///
    /// # Errors
    /// If the database stops answering. Then nothing was deleted.
    pub async fn forget_owner(&mut self, owner: &Owner) -> Result<Gone, Fault> {
        let id = rows::scope(owner).to_vec();
        let tx = self.0.client.transaction().await.map_err(|e| fault(&e))?;
        let gone = forget(&tx, "scope=$1", &id).await?;
        let sql = "DELETE FROM psyche_corpus.scopes WHERE id=$1";
        tx.execute(sql, &[&id]).await.map_err(|e| fault(&e))?;
        tx.commit().await.map_err(|e| fault(&e))?;
        Ok(gone)
    }

    /// Delete one episode at the top of a lineage and everything below it, such
    /// as the tasks it gave away and the runs that repeat it.
    ///
    /// # Errors
    /// If the database stops answering. Then nothing was deleted.
    pub async fn forget_root(&mut self, root: &str) -> Result<Gone, Fault> {
        let tx = self.0.client.transaction().await.map_err(|e| fault(&e))?;
        let gone = forget(&tx, "root=$1", &rows::clean(root)).await?;
        tx.commit().await.map_err(|e| fault(&e))?;
        Ok(gone)
    }

    /// Let another login add rows, for [`PgCorpus::granted`](crate::PgCorpus::granted).
    /// It can never read one back.
    ///
    /// # Errors
    /// Also for a login that PostgreSQL cannot hold back.
    pub async fn grant(&mut self, role: &str) -> Result<(), Fault> {
        let tx = self.0.client.transaction().await.map_err(|e| fault(&e))?;
        schema::grant_corpus(&tx, role)
            .await
            .map_err(schema_fault)?;
        tx.commit().await.map_err(|e| fault(&e))
    }
}

fn described(name: &str, criteria: &Criteria, export: &Export) -> Dataset {
    let left_out = export.left_out.iter();
    let left_out: Map<_, _> = left_out
        .map(|(reason, count)| (reason.name().to_owned(), (*count).into()))
        .collect();
    Dataset {
        name: rows::clean(name),
        version: 0,
        format: "episodes".into(),
        contents: json!({}),
        criteria: criteria.json(),
        episodes: export.examples.len() as u64,
        steps: export.steps(),
        left_out: left_out.into(),
        fingerprint: export.fingerprint().to_vec(),
    }
}

// Every episode with an answer that may not be used, here or in a task below it.
async fn refused(tx: &Transaction<'_>, criteria: &Criteria) -> Result<BTreeSet<String>, Fault> {
    // One step for each connection and model of an episode is enough.
    let sql = "SELECT DISTINCT episode,route,model,body->>'asked_model'
        FROM psyche_corpus.steps WHERE kind='model'";
    let calls = tx.query(sql, &[]).await.map_err(|e| fault(&e))?;
    let refused = calls.iter().filter(|row| {
        let asked = json!({"asked_model": row.get::<_, Option<String>>(3)});
        !criteria.allows(&Step {
            address: Address {
                stream: String::new(),
                position: 0,
                revision: 0,
            },
            module: Module::Icarus,
            kind: StepKind::Model,
            turn: None,
            call: Some(Called::new(row.get(1), row.get(2))),
            outcome: Outcome::Done,
            body: Json(asked.to_string()),
            refs: Vec::new(),
            at: At(0),
        })
    });
    let refused = refused.map(|row| row.get(0)).collect();
    let sql = "SELECT DISTINCT episode,body->>'episode' FROM psyche_corpus.steps
        WHERE kind='stage' AND body->>'stage'='delegated' AND body->>'episode' IS NOT NULL";
    let given = tx.query(sql, &[]).await.map_err(|e| fault(&e))?;
    let given: Vec<_> = given.iter().map(|row| (row.get(0), row.get(1))).collect();
    Ok(barred(refused, &given))
}

// Plain deletes from the leaves to the root. Text that other steps use stays.
async fn forget(
    tx: &Transaction<'_>,
    which: &str,
    value: &(dyn tokio_postgres::types::ToSql + Sync),
) -> Result<Gone, Fault> {
    // No writer adds to an episode while it goes. Writers take the tables in this
    // order too, so neither side holds what the other needs next.
    let lock = "LOCK TABLE psyche_corpus.scopes, psyche_corpus.blobs, psyche_corpus.episodes,
        psyche_corpus.steps, psyche_corpus.refs, psyche_corpus.signals
        IN SHARE ROW EXCLUSIVE MODE";
    tx.batch_execute(lock).await.map_err(|e| fault(&e))?;
    let episodes = format!("SELECT id FROM psyche_corpus.episodes WHERE {which}");
    let steps = format!("SELECT id FROM psyche_corpus.steps WHERE episode IN ({episodes})");
    let sql = format!(
        "SELECT DISTINCT blob FROM psyche_corpus.refs WHERE blob IS NOT NULL AND step IN ({steps})"
    );
    let blobs = tx.query(&*sql, &[value]).await.map_err(|e| fault(&e))?;
    let blobs: Vec<Vec<u8>> = blobs.iter().map(|row| row.get(0)).collect();
    let run = async |sql: String| tx.execute(&*sql, &[value]).await.map_err(|e| fault(&e));
    let of = |table: &str, test: String| format!("DELETE FROM psyche_corpus.{table} WHERE {test}");
    let signals = run(of("signals", format!("episode IN ({episodes})"))).await?;
    run(of("refs", format!("step IN ({steps})"))).await?;
    let steps = run(of("steps", format!("episode IN ({episodes})"))).await?;
    let episodes = run(of("episodes", which.to_owned())).await?;
    let sql = "DELETE FROM psyche_corpus.blobs b WHERE b.sha256=ANY($1)
        AND NOT EXISTS (SELECT FROM psyche_corpus.refs r WHERE r.blob=b.sha256)";
    tx.execute(sql, &[&blobs]).await.map_err(|e| fault(&e))?;
    Ok(Gone {
        episodes,
        steps,
        signals,
    })
}

const MS: &str = "(extract(epoch FROM";

/// An episode, and its steps with a text that is no longer the one put in.
async fn observation(
    tx: &Transaction<'_>,
    id: &str,
) -> Result<(Observation, BTreeSet<Address>), Fault> {
    let sql = format!(
        "SELECT s.product,s.person,s.agent,e.module,e.kind,e.origin,e.generation,e.replay_of,
                e.root,e.job,{MS} e.started_at)*1000)::bigint
         FROM psyche_corpus.episodes e JOIN psyche_corpus.scopes s ON s.id=e.scope
         WHERE e.id=$1"
    );
    let row = tx.query_one(&*sql, &[&id]).await.map_err(|e| fault(&e))?;
    let episode = || {
        Some(Episode {
            id: id.into(),
            owner: Owner::new(row.get(0), row.get(1), row.get(2))?,
            module: Module::parse(row.get(3))?,
            kind: EpisodeKind::parse(row.get(4))?,
            lineage: Lineage {
                origin: Origin::parse(row.get(5))?,
                generation: u32::try_from(row.get::<_, i32>(6)).ok()?,
                replay_of: row.get(7),
                root: row.get(8),
                job: row.get(9),
            },
            at: At(pg::number(row.get(10))),
        })
    };
    let episode = episode().ok_or_else(|| unreadable("episode"))?;
    let sql = "SELECT r.step,r.role,r.store,r.address,r.revision,b.content,r.blob
        FROM psyche_corpus.refs r JOIN psyche_corpus.steps s ON s.id=r.step
        LEFT JOIN psyche_corpus.blobs b ON b.sha256=r.blob
        WHERE s.episode=$1 ORDER BY r.step,r.ordinal";
    let mut refs: HashMap<Vec<u8>, Vec<Reference>> = HashMap::new();
    let mut changed: BTreeSet<Vec<u8>> = BTreeSet::new();
    for row in tx.query(sql, &[&id]).await.map_err(|e| fault(&e))? {
        let (text, hash): (Option<&[u8]>, Option<&[u8]>) = (row.get(5), row.get(6));
        if text.is_some_and(|text| Some(&sha256(text)[..]) != hash) {
            changed.insert(row.get(0));
            continue;
        }
        let target = rows::read_target(row.get(2), row.get(3), row.get(4), row.get(5));
        refs.entry(row.get(0)).or_default().push(Reference {
            role: row.get::<_, String>(1).into(),
            target: target.ok_or_else(|| unreadable("reference"))?,
        });
    }
    let sql = format!(
        "SELECT id,stream,position,revision,module,kind,turn,route,model,outcome,body,
                {MS} at)*1000)::bigint
         FROM psyche_corpus.steps WHERE episode=$1
         ORDER BY at, stream COLLATE \"C\", position, revision"
    );
    let (mut steps, mut altered) = (Vec::new(), BTreeSet::new());
    for row in tx.query(&*sql, &[&id]).await.map_err(|e| fault(&e))? {
        let called = |route: &str| Called::new(Some(route), row.get(8));
        let step = || {
            Some(Step {
                address: Address {
                    stream: row.get(1),
                    position: pg::number(row.get(2)),
                    revision: pg::number(row.get(3)),
                },
                module: Module::parse(row.get(4))?,
                kind: StepKind::parse(row.get(5))?,
                turn: row.get::<_, Option<i64>>(6).map(pg::number),
                call: row.get::<_, Option<&str>>(7).map(called),
                outcome: Outcome::parse(row.get(9))?,
                body: Json(row.get::<_, Value>(10).to_string()),
                refs: Vec::new(),
                at: At(pg::number(row.get(11))),
            })
        };
        let mut step = step().ok_or_else(|| unreadable("step"))?;
        step.refs = refs.remove(row.get::<_, &[u8]>(0)).unwrap_or_default();
        if changed.contains(row.get::<_, &[u8]>(0)) {
            altered.insert(step.address.clone());
        }
        steps.push(step);
    }
    Ok((Observation { episode, steps }, altered))
}

async fn signals(tx: &Transaction<'_>, id: &str) -> Result<Vec<Signal>, Fault> {
    let sql = format!(
        "SELECT g.id,g.revision,g.kind,g.good,g.reason,{MS} g.at)*1000)::bigint,
                g.step IS NOT NULL,s.stream,s.position,s.revision
         FROM psyche_corpus.signals g LEFT JOIN psyche_corpus.steps s ON s.id=g.step
         WHERE g.episode=$1"
    );
    let rows = tx.query(&*sql, &[&id]).await.map_err(|e| fault(&e))?;
    let signal = |row: &tokio_postgres::Row| {
        let stream: Option<String> = row.get(7);
        let step = stream.map(|stream| Address {
            stream,
            position: pg::number(row.get(8)),
            revision: pg::number(row.get(9)),
        });
        // It is about a step that never arrived.
        if row.get::<_, bool>(6) && step.is_none() {
            return None;
        }
        let reaction = rows::read_reaction(row.get(2), row.get(3), row.get(4));
        Some(reaction.map(|reaction| Signal {
            id: row.get(0),
            revision: pg::number(row.get(1)),
            episode: id.into(),
            step,
            reaction,
            at: At(pg::number(row.get(5))),
        }))
    };
    let signals = rows.iter().filter_map(signal);
    signals
        .map(|signal| signal.ok_or_else(|| unreadable("signal")))
        .collect()
}
