// SPDX-License-Identifier: AGPL-3.0-only
//! Take over everything from another kind of seat, in one transaction.
use super::*;
use futures_util::pin_mut;
use psys_outlets::seat::contents::{Attempt, Completion, Contents, Engine, Source};
use tokio_postgres::{
    binary_copy::BinaryCopyInWriter,
    types::{ToSql, Type},
};

type Row = Vec<Box<dyn ToSql + Sync + Send>>;

macro_rules! row {
    ($($value:expr),+ $(,)?) => {{
        let row: Row = vec![$(Box::new($value)),+];
        row
    }};
}

const BIG: Type = Type::INT8;
const TEXT: Type = Type::TEXT;
const TEXTS: Type = Type::TEXT_ARRAY;
const BIGS: Type = Type::INT8_ARRAY;

/// Children before what they refer to.
const TABLES: [&str; 7] = [
    "edges",
    "records",
    "completions",
    "attempts",
    "streaks",
    "sources",
    "engines",
];

fn names(who: &Owner) -> Vec<String> {
    owner(who).map(String::from).to_vec()
}

fn split(list: &[SourceRef]) -> (Vec<String>, Vec<i64>) {
    let pair = |s: &SourceRef| (s.id.clone(), bits(s.revision));
    list.iter().map(pair).unzip()
}

fn join(ids: Vec<String>, revisions: Vec<i64>) -> Vec<SourceRef> {
    let pairs = ids.into_iter().zip(revisions);
    let source = |(id, revision)| SourceRef {
        id,
        revision: number(revision),
    };
    pairs.map(source).collect()
}

fn named(parts: &[String]) -> Result<Owner> {
    let owner = match parts {
        [product, person, agent] => Owner::new(product, person, agent),
        _ => None,
    };
    owner.ok_or_else(|| Unsure("an owner has no name".into()))
}

fn counter(n: u64) -> Result<i64> {
    i64::try_from(n).map_err(|_| Unsure("seat counter exhausted".into()))
}

async fn copy(
    tx: &Transaction<'_>,
    table: &str,
    columns: &[(&str, Type)],
    rows: Vec<Row>,
) -> Result<()> {
    let (columns, types): (Vec<&str>, Vec<Type>) = columns.iter().cloned().unzip();
    let columns = columns.join(",");
    let sql = format!("COPY psyche_seat.{table}({columns}) FROM STDIN BINARY");
    let sink = tx.copy_in(&*sql).await.map_err(db)?;
    let writer = BinaryCopyInWriter::new(sink, &types);
    pin_mut!(writer);
    for row in rows {
        let values: Vec<&(dyn ToSql + Sync)> = row.iter().map(|value| &**value as _).collect();
        writer.as_mut().write(&values).await.map_err(db)?;
    }
    writer.finish().await.map_err(db)?;
    Ok(())
}

impl PostgresSeat {
    /// Make this seat an exact copy of `contents`, or leave it as it was. What
    /// PostgreSQL then holds is read back and compared before the commit.
    ///
    /// Call it only before anything else has used the seat, since it replaces
    /// whatever an interrupted call left. Calling it again gives the same seat.
    ///
    /// # Errors
    /// Fails if PostgreSQL does or cannot hold a value, such as a zero character.
    pub async fn take_over(&self, contents: &Contents) -> Result<()> {
        let mut client = self.connection().await?;
        let tx = self.writer(&mut client).await?;
        for table in TABLES {
            let sql = format!("DELETE FROM psyche_seat.{table} WHERE seat=$1");
            tx.execute(&*sql, &[&self.id]).await.map_err(db)?;
        }
        self.write(&tx, contents).await?;
        if self.read_all(&tx).await? != *contents {
            return Err(Unsure("the copied engine records differ".into()));
        }
        tx.commit().await.map_err(db)
    }

    /// Everything in this seat, to compare it with where it came from.
    ///
    /// # Errors
    /// Fails if PostgreSQL does.
    pub async fn contents(&self) -> Result<Contents> {
        let mut client = self.connection().await?;
        let tx = self.writer(&mut client).await?;
        self.read_all(&tx).await
    }

    async fn write(&self, tx: &Transaction<'_>, contents: &Contents) -> Result<()> {
        let seat = self.id;
        let falls = contents.sources.values().filter_map(|s| s.fallen).max();
        tx.execute(
            "UPDATE psyche_seat.seats SET fence=$2,last_record=$3,last_fall=$4 WHERE id=$1",
            &[
                &seat,
                &counter(contents.fence)?,
                &counter(contents.last)?,
                &counter(falls.unwrap_or(0))?,
            ],
        )
        .await
        .map_err(db)?;
        let columns = [
            ("seat", BIG),
            ("engine", TEXT),
            ("generation", BIG),
            ("running", Type::BOOL),
        ];
        let rows = contents.engines.iter();
        let rows = rows.map(|(name, e)| row![seat, name.clone(), bits(e.generation), e.running]);
        copy(tx, "engines", &columns, rows.collect()).await?;

        let columns = [
            ("seat", BIG),
            ("engine", TEXT),
            ("owner", TEXTS),
            ("keys", TEXTS),
        ];
        let rows = contents.streaks.iter();
        let rows =
            rows.map(|((name, who), keys)| row![seat, name.clone(), names(who), keys.clone()]);
        copy(tx, "streaks", &columns, rows.collect()).await?;

        let columns = [
            ("seat", BIG),
            ("id", TEXT),
            ("revision", BIG),
            ("fallen", BIG),
        ];
        let rows = contents.sources.iter();
        let rows = rows.map(|(id, s)| row![seat, id.clone(), bits(s.revision), s.fallen.map(bits)]);
        copy(tx, "sources", &columns, rows.collect()).await?;

        let columns = [
            ("seat", BIG),
            ("engine", TEXT),
            ("owner", TEXTS),
            ("key", TEXT),
            ("generation", BIG),
            ("fence", BIG),
            ("until_ms", BIG),
            ("hold_ms", BIG),
            ("tries", BIG),
            ("basis", TEXTS),
            ("revisions", BIGS),
            ("seen", BIG),
        ];
        let rows = contents.attempts.iter().map(|a| {
            let (ids, revisions) = split(&a.step.basis);
            row![
                seat,
                a.step.engine.clone(),
                names(&a.step.owner),
                a.step.key.0.clone(),
                bits(a.generation),
                bits(a.fence),
                bits(a.until),
                bits(a.hold_ms),
                bits(a.tries),
                ids,
                revisions,
                a.step.seen.map(bits),
            ]
        });
        copy(tx, "attempts", &columns, rows.collect()).await?;

        let columns = [
            ("seat", BIG),
            ("engine", TEXT),
            ("owner", TEXTS),
            ("key", TEXT),
            ("cursor", BIG),
            ("receipt", BIGS),
        ];
        let rows = contents.completions.iter().map(|c| {
            let receipt: Vec<i64> = c.records.iter().copied().map(bits).collect();
            let (engine, key) = (c.engine.clone(), c.key.0.clone());
            row![seat, engine, names(&c.owner), key, bits(c.last), receipt]
        });
        copy(tx, "completions", &columns, rows.collect()).await?;

        let columns = [
            ("seat", BIG),
            ("seq", BIG),
            ("engine", TEXT),
            ("owner", TEXTS),
            ("key", TEXT),
            ("kind", TEXT),
            ("at_ms", BIG),
            ("body", TEXT),
            ("parents", TEXTS),
            ("revisions", BIGS),
        ];
        let rows = contents.records.iter().map(|r| {
            let (ids, revisions) = split(&r.proposal.made_from);
            row![
                seat,
                bits(r.seq),
                r.engine.clone(),
                names(&r.owner),
                r.key.0.clone(),
                r.proposal.kind.clone(),
                bits(r.proposal.at.0),
                r.proposal.body.0.clone(),
                ids,
                revisions,
            ]
        });
        copy(tx, "records", &columns, rows.collect()).await?;
        tx.execute(
            "INSERT INTO psyche_seat.edges(seat,parent,child)
             SELECT DISTINCT r.seat,p.id,r.seq FROM psyche_seat.records r
             CROSS JOIN LATERAL unnest(r.parents) AS p(id) WHERE r.seat=$1",
            &[&seat],
        )
        .await
        .map_err(db)?;
        Ok(())
    }

    async fn rows(&self, tx: &Transaction<'_>, what: &str) -> Result<Vec<tokio_postgres::Row>> {
        let sql = format!("SELECT {what} WHERE seat=$1");
        tx.query(&*sql, &[&self.id]).await.map_err(db)
    }

    async fn read_all(&self, tx: &Transaction<'_>) -> Result<Contents> {
        let sql = "SELECT fence,last_record FROM psyche_seat.seats WHERE id=$1";
        let seat = tx.query_one(sql, &[&self.id]).await.map_err(db)?;
        let mut contents = Contents {
            fence: number(seat.get(0)),
            last: number(seat.get(1)),
            ..Contents::default()
        };
        for row in self
            .rows(tx, "engine,generation,running FROM psyche_seat.engines")
            .await?
        {
            let engine = Engine {
                generation: number(row.get(1)),
                running: row.get(2),
            };
            contents.engines.insert(row.get(0), engine);
        }
        for row in self
            .rows(tx, "engine,owner,keys FROM psyche_seat.streaks")
            .await?
        {
            let who = named(&row.get::<_, Vec<String>>(1))?;
            contents.streaks.insert((row.get(0), who), row.get(2));
        }
        for row in self
            .rows(tx, "id,revision,fallen FROM psyche_seat.sources")
            .await?
        {
            let source = Source {
                revision: number(row.get(1)),
                fallen: row.get::<_, Option<i64>>(2).map(number),
            };
            contents.sources.insert(row.get(0), source);
        }
        let attempts =
            "engine,owner,key,basis,revisions,seen,generation,fence,until_ms,hold_ms,tries
             FROM psyche_seat.attempts";
        for row in self.rows(tx, attempts).await? {
            contents.attempts.push(Attempt {
                step: Step {
                    engine: row.get(0),
                    owner: named(&row.get::<_, Vec<String>>(1))?,
                    key: StepKey(row.get(2)),
                    basis: join(row.get(3), row.get(4)),
                    seen: row.get::<_, Option<i64>>(5).map(number),
                },
                generation: number(row.get(6)),
                fence: number(row.get(7)),
                until: number(row.get(8)),
                hold_ms: number(row.get(9)),
                tries: number(row.get(10)),
            });
        }
        for row in self
            .rows(
                tx,
                "engine,owner,key,cursor,receipt FROM psyche_seat.completions",
            )
            .await?
        {
            let receipt: Vec<i64> = row.get(4);
            contents.completions.push(Completion {
                engine: row.get(0),
                owner: named(&row.get::<_, Vec<String>>(1))?,
                key: StepKey(row.get(2)),
                last: number(row.get(3)),
                records: receipt.into_iter().map(number).collect(),
            });
        }
        let records =
            "seq,engine,owner,key,kind,at_ms,body,parents,revisions FROM psyche_seat.records";
        for row in self.rows(tx, records).await? {
            contents.records.push(Record {
                seq: number(row.get(0)),
                engine: row.get(1),
                owner: named(&row.get::<_, Vec<String>>(2))?,
                key: StepKey(row.get(3)),
                proposal: Proposal {
                    kind: row.get(4),
                    at: At(number(row.get(5))),
                    body: Json(row.get(6)),
                    made_from: join(row.get(7), row.get(8)),
                },
            });
        }
        contents.sort();
        Ok(contents)
    }
}
