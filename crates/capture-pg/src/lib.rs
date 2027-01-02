// SPDX-License-Identifier: AGPL-3.0-only
#![forbid(unsafe_code)]
#![doc = include_str!("../README.md")]

use deadpool_postgres::{Object, Pool};
use psys_capture::{Arrival, Batch, Coverage, Delete, Error, Kind, Original, Query, Span, Store};
use psys_outlets::{BoxFuture, Owner};
use psys_storage::{
    large_files::{Bucket, LargeFiles, Sha256},
    schema,
};
use psys_types::{At, FileRef, Json, SourceRef};
use serde_json::{Value, json};
use std::{
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio_postgres::{Row, error::SqlState, types::ToSql};

mod files;
pub use files::CaptureFiles;

type Param<'a> = &'a (dyn ToSql + Sync);

const COLUMNS: &str = "id,device,kind,began,ended,app,title,address,body,detail,files";
/// At least a part lies between `$3` and `$4`. The end itself does not count, so
/// two days next to each other share nothing but what lasted through midnight.
/// A single moment as the span also finds what was there then.
const WITHIN: &str = "ended>=$3 AND (ended>$3 OR began=$3) AND (began<$4 OR (began=$4 AND $3=$4))";

/// The captures of one person in PostgreSQL.
pub struct PgCapture {
    pool: Pool,
    files: Arc<LargeFiles>,
    product: String,
    person: String,
    // The journal shelf is per agent, although all of a person's agents can read the page.
    owner: String,
}

impl PgCapture {
    /// Open the originals of `owner` and install the tables if they are missing.
    /// The login of the pool owns them. Every agent of a person opens the same
    /// originals. `files` has to be the store that the backup reads.
    ///
    /// # Errors
    /// PostgreSQL does not answer, or a newer version made the tables.
    pub async fn open(pool: Pool, owner: &Owner, files: Arc<LargeFiles>) -> Result<Self, Error> {
        let mut client = connection(&pool).await?;
        let tx = client.transaction().await.map_err(failed)?;
        schema::install_capture(&tx)
            .await
            .map_err(|error| match error {
                schema::Error::Database(error) => failed(error),
                error => Error::Unsure(error.to_string()),
            })?;
        tx.commit().await.map_err(failed)?;
        drop(client);
        Ok(Self {
            pool,
            files,
            product: owner.product().to_owned(),
            person: owner.person().to_owned(),
            owner: psys_storage::large_files::name_of(&[
                owner.product(),
                owner.person(),
                owner.agent(),
            ]),
        })
    }

    /// Where the bytes of screenshots and recordings go before an original names them.
    #[must_use]
    pub fn files(&self) -> CaptureFiles {
        CaptureFiles::new(Arc::clone(&self.files))
    }

    /// A reference to a file that the store lacks would stop every later backup.
    async fn check_files(&self, batch: &Batch) -> Result<(), Error> {
        for file in batch.originals.iter().flat_map(|original| &original.files) {
            let hash: Sha256 = file
                .sha256
                .parse()
                .map_err(|_| Error::Invalid("a file goes by its lowercase SHA-256"))?;
            match self.files.holds(Bucket::Files, &hash, file.size).await {
                Ok(true) => {}
                Ok(false) | Err(psys_storage::large_files::LargeFilesError::SizeMismatch) => {
                    return Err(Error::Invalid("the large-file store lacks a named file"));
                }
                Err(error) => return Err(Error::Unsure(error.to_string())),
            }
        }
        Ok(())
    }

    /// Save one browser original and its trusted message identities together.
    /// A regular recorder never supplies links, even if it uses the same device name.
    ///
    /// # Errors
    /// The bound journal is unavailable, a source has fallen, or the write failed.
    pub async fn put_browser(
        &self,
        original: Original,
        journal: &str,
        sources: &[SourceRef],
    ) -> Result<(), Error> {
        if sources.is_empty() || sources.iter().any(|s| !s.id.starts_with("line/")) {
            return Err(Error::Invalid("missing browser message"));
        }
        let batch = Batch {
            originals: vec![original],
            ..Batch::default()
        };
        self.keep(&batch, Some((journal, sources))).await.map(drop)
    }

    async fn keep(
        &self,
        batch: &Batch,
        browser: Option<(&str, &[SourceRef])>,
    ) -> Result<u64, Error> {
        batch.check()?;
        let mut client = connection(&self.pool).await?;
        let tx = client.transaction().await.map_err(failed)?;
        let link = if let Some((journal, sources)) = browser {
            schema::install_browser(&tx)
                .await
                .map_err(|error| Error::Unsure(error.to_string()))?;
            // Serialize with withdrawal. A look finishing after /forget cannot recreate the page.
            let row = tx
                .query_one(
                    "SELECT id FROM psyche_seat.seats WHERE name=$1 FOR UPDATE",
                    &[&journal],
                )
                .await
                .map_err(failed)?;
            let seat: i64 = row.get(0);
            let ids: Vec<_> = sources.iter().map(|source| source.id.as_str()).collect();
            let lost = "SELECT FROM psyche_seat.sources WHERE seat=$1 AND id=ANY($2) AND fallen IS NOT NULL LIMIT 1";
            if tx
                .query_opt(lost, &[&seat, &ids])
                .await
                .map_err(failed)?
                .is_some()
            {
                return Err(Error::Invalid("browser message withdrawn"));
            }
            Some((journal, ids))
        } else {
            None
        };
        // A withdrawal must not remove the last copy between checking a
        // recorder's file and publishing its new reference.
        if batch
            .originals
            .iter()
            .any(|original| !original.files.is_empty())
        {
            tx.batch_execute("LOCK TABLE psyche_capture.originals IN ROW EXCLUSIVE MODE")
                .await
                .map_err(failed)?;
            self.check_files(batch).await?;
        }
        // Two devices can send at once. Without turns a reader could pass the number of
        // the slower one.
        let turn = "SELECT pg_advisory_xact_lock(1667330164, hashtext($1||'/'||$2))";
        tx.execute(turn, &[&self.product, &self.person])
            .await
            .map_err(failed)?;
        let insert = tx
            .prepare_cached(
                "INSERT INTO psyche_capture.originals
                   (product,person,id,device,kind,began,ended,app,title,address,body,detail,files,site)
                 VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14)
                 ON CONFLICT (product,person,id) DO NOTHING",
            )
            .await
            .map_err(failed)?;
        let mut new = 0;
        for original in &batch.originals {
            let (began, ended) = times(original.span);
            let kind = original.kind.name();
            let detail = original.detail.as_ref().map(|json| json.0.as_str());
            let files = references(&original.files);
            let site = original.address.as_deref().and_then(psys_capture::site);
            let values: [Param<'_>; 14] = [
                &self.product,
                &self.person,
                &original.id,
                &original.device,
                &kind,
                &began,
                &ended,
                &original.app,
                &original.title,
                &original.address,
                &original.text,
                &detail,
                &files,
                &site,
            ];
            if tx.execute(&insert, &values).await.map_err(failed)? == 1 {
                if let Some((journal, ids)) = &link {
                    let pictures: Vec<_> = original.files.iter().map(|file| &file.sha256).collect();
                    // A distinct holder makes replay of /forget independent of journal
                    // sweeping. Other conversations may still hold these exact bytes.
                    let sql = "WITH linked AS (INSERT INTO psyche_browser.links(journal,sources,product,person,id,arrived,pictures,owner)
                        SELECT $1,$2,product,person,id,arrived,$3,$7 FROM psyche_capture.originals
                        WHERE product=$4 AND person=$5 AND id=$6 RETURNING owner,arrived)
                        INSERT INTO psyche_files.objects(bucket,sha256,size,kind,owner,holder,mime,name)
                        SELECT DISTINCT 'files',f->>'sha256',(f->>'size')::bigint,'browser',l.owner,
                            l.arrived::text,f->>'mime',f->>'name'
                        FROM linked l, jsonb_array_elements($8::jsonb) f
                        ON CONFLICT DO NOTHING";
                    tx.execute(
                        sql,
                        &[
                            journal,
                            ids,
                            &pictures,
                            &self.product,
                            &self.person,
                            &original.id,
                            &self.owner,
                            &files,
                        ],
                    )
                    .await
                    .map_err(failed)?;
                }
                new += 1;
                continue;
            }
            // Never claim an existing recorder entry as a browser result.
            if link.is_some() {
                return Err(Error::Changed(original.id.clone()));
            }
            // The device did not hear the first answer, or it used an ID twice.
            let same = "SELECT FROM psyche_capture.originals
                WHERE product=$1 AND person=$2 AND id=$3 AND device=$4 AND kind=$5
                  AND began=$6 AND ended=$7 AND app IS NOT DISTINCT FROM $8
                  AND title IS NOT DISTINCT FROM $9 AND address IS NOT DISTINCT FROM $10
                  AND body=$11 AND detail IS NOT DISTINCT FROM $12 AND files=$13";
            let found = tx.query_opt(same, &values[..13]).await.map_err(failed)?;
            if found.is_none() {
                return Err(Error::Changed(original.id.clone()));
            }
        }
        let cover = "INSERT INTO psyche_capture.coverage AS c
                       (product,person,device,kind,began,ended) VALUES ($1,$2,$3,$4,$5,$6)
                     ON CONFLICT (product,person,device,kind,began)
                     DO UPDATE SET ended=excluded.ended WHERE c.ended<excluded.ended";
        for part in &batch.coverage {
            let (began, ended) = times(part.span);
            let kind = part.kind.name();
            let values: [Param<'_>; 6] = [
                &self.product,
                &self.person,
                &part.device,
                &kind,
                &began,
                &ended,
            ];
            tx.execute(cover, &values).await.map_err(failed)?;
        }
        if let Some(cursor) = &batch.cursor {
            let sql = "SELECT cursor FROM psyche_capture.recorders
                       WHERE product=$1 AND person=$2 AND device=$3";
            let values: [Param<'_>; 4] = [&self.product, &self.person, &cursor.device, &cursor.to];
            let now = tx.query_opt(sql, &values[..3]).await.map_err(failed)?;
            if now.and_then(|row| row.get(0)) != cursor.from {
                return Err(Error::Moved);
            }
            let sql = "INSERT INTO psyche_capture.recorders (product,person,device,cursor)
                       VALUES ($1,$2,$3,$4)
                       ON CONFLICT (product,person,device) DO UPDATE SET cursor=excluded.cursor";
            tx.execute(sql, &values).await.map_err(failed)?;
        }
        tx.commit().await.map_err(failed)?;
        Ok(new)
    }

    async fn rows(&self, sql: &str, more: &[Param<'_>]) -> Result<Vec<Row>, Error> {
        let client = connection(&self.pool).await?;
        let mut values: Vec<Param<'_>> = vec![&self.product, &self.person];
        values.extend(more);
        client.query(sql, &values).await.map_err(failed)
    }

    async fn search(&self, query: &Query, limit: u32) -> Result<Vec<Original>, Error> {
        let mut values: Vec<Box<dyn ToSql + Send + Sync>> = Vec::new();
        let mut tests = String::new();
        if let Some(span) = query.span {
            span.check()?;
            let (from, until) = times(span);
            values.push(Box::new(from));
            values.push(Box::new(until));
            tests.push_str(&format!(" AND {WITHIN}"));
        }
        let site = match &query.site {
            Some(text) => {
                Some(psys_capture::site(text).ok_or(Error::Invalid("this is not a site"))?)
            }
            None => None,
        };
        let kind = query.kind.map(|kind| kind.name().to_owned());
        for (column, value) in [
            ("device", &query.device),
            ("kind", &kind),
            ("app", &query.app),
            ("site", &site),
        ] {
            if let Some(value) = value {
                values.push(Box::new(value.clone()));
                tests.push_str(&format!(" AND {column}=${}", values.len() + 2));
            }
        }
        if let Some(words) = &query.words {
            values.push(Box::new(format!("%{}%", literal(words))));
            let n = values.len() + 2;
            tests.push_str(&format!(
                " AND (body ILIKE ${n} OR title ILIKE ${n} OR address ILIKE ${n})"
            ));
        }
        if let Some((at, id)) = &query.after {
            Span::at(*at).check()?;
            values.push(Box::new(time(*at)));
            values.push(Box::new(id.clone()));
            let n = values.len() + 2;
            tests.push_str(&format!(" AND (began,id)<(${},${n})", n - 1));
        }
        values.push(Box::new(i64::from(limit)));
        let sql = format!(
            "SELECT {COLUMNS} FROM psyche_capture.originals WHERE product=$1 AND person=$2{tests}
             ORDER BY began DESC,id DESC LIMIT ${}",
            values.len() + 2
        );
        let values: Vec<Param<'_>> = values.iter().map(|value| &**value as Param<'_>).collect();
        self.rows(&sql, &values)
            .await?
            .iter()
            .map(original)
            .collect()
    }

    async fn stretches(&self, asked: &Coverage) -> Result<Vec<Span>, Error> {
        asked.check()?;
        let (from, until) = times(asked.span);
        let sql = "SELECT began,ended FROM psyche_capture.coverage
                   WHERE product=$1 AND person=$2 AND device=$3 AND kind=$4 AND began<$5 AND ended>$6";
        let kind = asked.kind.name();
        let rows = self
            .rows(sql, &[&asked.device, &kind, &until, &from])
            .await?;
        let spans = rows
            .iter()
            .map(|row| Ok(Span::new(at(row, 0)?, at(row, 1)?)))
            .collect::<Result<_, Error>>()?;
        Ok(psys_capture::covered(asked.span, spans))
    }

    async fn remove(&self, which: &Delete) -> Result<u64, Error> {
        let client = connection(&self.pool).await?;
        let delete = "DELETE FROM psyche_capture.originals WHERE product=$1 AND person=$2";
        let gone = match which {
            Delete::Ids(ids) => {
                let sql = format!("{delete} AND id=ANY($3)");
                client
                    .execute(&*sql, &[&self.product, &self.person, ids])
                    .await
            }
            Delete::Span(span) => {
                span.check()?;
                let (from, until) = times(*span);
                let sql = format!("{delete} AND {WITHIN}");
                client
                    .execute(&*sql, &[&self.product, &self.person, &from, &until])
                    .await
            }
        };
        gone.map_err(failed)
    }
}

impl Store for PgCapture {
    fn put<'a>(&'a self, batch: &'a Batch) -> BoxFuture<'a, Result<u64, Error>> {
        Box::pin(self.keep(batch, None))
    }

    fn cursor<'a>(&'a self, device: &'a str) -> BoxFuture<'a, Result<Option<String>, Error>> {
        Box::pin(async move {
            let sql = "SELECT cursor FROM psyche_capture.recorders
                       WHERE product=$1 AND person=$2 AND device=$3";
            let rows = self.rows(sql, &[&device]).await?;
            Ok(rows.first().and_then(|row| row.get(0)))
        })
    }

    fn get<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<Option<Original>, Error>> {
        Box::pin(async move {
            let sql = format!(
                "SELECT {COLUMNS} FROM psyche_capture.originals
                 WHERE product=$1 AND person=$2 AND id=$3"
            );
            self.rows(&sql, &[&id])
                .await?
                .first()
                .map(original)
                .transpose()
        })
    }

    fn find<'a>(
        &'a self,
        query: &'a Query,
        limit: u32,
    ) -> BoxFuture<'a, Result<Vec<Original>, Error>> {
        Box::pin(self.search(query, limit))
    }

    fn arrived(&self, after: u64, limit: u32) -> BoxFuture<'_, Result<Vec<Arrival>, Error>> {
        Box::pin(async move {
            let after = i64::try_from(after).unwrap_or(i64::MAX);
            let sql = format!(
                "SELECT {COLUMNS},arrived FROM psyche_capture.originals
                 WHERE product=$1 AND person=$2 AND arrived>$3 ORDER BY arrived LIMIT $4"
            );
            let rows = self.rows(&sql, &[&after, &i64::from(limit)]).await?;
            let arrival = |row: &Row| {
                Ok(Arrival {
                    number: row.get::<_, i64>(11).unsigned_abs(),
                    original: original(row)?,
                })
            };
            rows.iter().map(arrival).collect()
        })
    }

    fn covered<'a>(&'a self, asked: &'a Coverage) -> BoxFuture<'a, Result<Vec<Span>, Error>> {
        Box::pin(self.stretches(asked))
    }

    fn delete<'a>(&'a self, which: &'a Delete) -> BoxFuture<'a, Result<u64, Error>> {
        Box::pin(self.remove(which))
    }
}

async fn connection(pool: &Pool) -> Result<Object, Error> {
    pool.get()
        .await
        .map_err(|error| Error::Unsure(error.to_string()))
}

// The driver's text can quote an original. The code says enough.
fn failed(error: tokio_postgres::Error) -> Error {
    Error::Unsure(match error.code() {
        Some(&SqlState::INSUFFICIENT_PRIVILEGE) => {
            "this login does not own the capture tables".into()
        }
        Some(code) => format!("PostgreSQL error {}", code.code()),
        None => "the connection to PostgreSQL broke".into(),
    })
}

fn time(at: At) -> SystemTime {
    UNIX_EPOCH + Duration::from_millis(at.0)
}

fn times(span: Span) -> (SystemTime, SystemTime) {
    (time(span.from), time(span.until))
}

fn damaged() -> Error {
    Error::Unsure("a stored original cannot be read".into())
}

fn at(row: &Row, column: usize) -> Result<At, Error> {
    let time: SystemTime = row.try_get(column).map_err(|_| damaged())?;
    let passed = time.duration_since(UNIX_EPOCH).map_err(|_| damaged())?;
    u64::try_from(passed.as_millis())
        .map(At)
        .map_err(|_| damaged())
}

/// The words themselves, without the meaning that LIKE gives some characters.
fn literal(words: &str) -> String {
    words
        .replace('\\', r"\\")
        .replace('%', r"\%")
        .replace('_', r"\_")
}

fn references(files: &[FileRef]) -> Value {
    files
        .iter()
        .map(|file| {
            json!({"sha256": file.sha256, "size": file.size, "mime": file.mime, "name": file.name})
        })
        .collect()
}

fn reference(value: &Value) -> Option<FileRef> {
    let text = |key| value[key].as_str().map(str::to_owned);
    Some(FileRef {
        sha256: text("sha256")?,
        size: value["size"].as_u64()?,
        mime: text("mime")?,
        name: text("name")?,
    })
}

fn original(row: &Row) -> Result<Original, Error> {
    let files: Value = row.get(10);
    let files = files.as_array().ok_or_else(damaged)?;
    Ok(Original {
        id: row.get(0),
        device: row.get(1),
        kind: Kind::of(row.get(2)).ok_or_else(damaged)?,
        span: Span::new(at(row, 3)?, at(row, 4)?),
        app: row.get(5),
        title: row.get(6),
        address: row.get(7),
        text: row.get(8),
        detail: row.get::<_, Option<String>>(9).map(Json),
        files: files
            .iter()
            .map(reference)
            .collect::<Option<_>>()
            .ok_or_else(damaged)?,
    })
}
