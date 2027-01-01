// SPDX-License-Identifier: AGPL-3.0-only
//! Each version of a research document, for whoever learns from them. This goes
//! one way: documents are written in Git, and nothing here writes them.
use super::{
    Forge, ForgeError,
    area::{Area, Kind, tip},
    ask::Service,
    git, invalid,
};
use serde::Serialize;
use std::{
    future::{Future, poll_fn},
    path::Path,
    pin::pin,
    task::{Poll, ready},
};
use tokio_postgres::{AsyncMessage, Client, NoTls, Row, Transaction};

type Result<T> = std::result::Result<T, ForgeError>;

/// What to `LISTEN` to in PostgreSQL for news of versions.
const NEWS: &str = "psyche_forge_versions";
/// What Git compares the first commit with.
const NOTHING: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";

/// What one document was at one commit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Version {
    /// Later versions have greater numbers, over all documents.
    pub number: i64,
    pub repository: String,
    pub path: String,
    pub commit: String,
    /// The text, or `None` when this commit deleted the document.
    pub blob: Option<String>,
    /// When it arrived, in milliseconds since 1970.
    pub made: i64,
}

impl Version {
    /// The document whatever its version.
    pub fn document(&self) -> String {
        format!("git:{}/{}", self.repository, self.path)
    }

    /// How a memory names what it was made from. Each version is a source of its
    /// own, so that what was learned from an older one still stands beside it.
    pub fn source(&self) -> String {
        format!("{}/{}@{}", self.document(), self.number, self.commit)
    }
}

fn version(row: &Row) -> Result<Version> {
    Ok(Version {
        number: row.try_get(0)?,
        repository: row.try_get(1)?,
        path: row.try_get(2)?,
        commit: row.try_get(3)?,
        blob: row.try_get(4)?,
        made: row.try_get(5)?,
    })
}

const COLUMNS: &str = "number,repository,path,commit,blob,
    (extract(epoch FROM made)*1000)::bigint";

impl Forge {
    /// The versions after the last one that was read, oldest first. Listen on
    /// `psyche_forge_versions` to hear of new ones.
    /// With `only`, those of one repository.
    pub async fn versions(
        &self,
        db: &mut Client,
        only: Option<&str>,
        after: i64,
        limit: i64,
    ) -> Result<Vec<Version>> {
        let sql = format!(
            "SELECT {COLUMNS} FROM psyche_forge.versions
             WHERE number>$1 AND ($2::text IS NULL OR repository=$2) ORDER BY number LIMIT $3"
        );
        // Two repositories can change at once, and the later number can be
        // visible first. Nobody writes while this reads, so that no reader
        // skips a version.
        let tx = db.transaction().await?;
        tx.batch_execute("LOCK TABLE psyche_forge.versions IN SHARE MODE")
            .await?;
        let rows = tx
            .query(&sql, &[&after, &only, &limit.clamp(1, 1000)])
            .await?;
        tx.commit().await?;
        rows.iter().map(version).collect()
    }

    /// The version that a memory was made from, by its [`Version::source`]. After
    /// a withdrawal rewrote the history, this is the commit that took its place.
    pub async fn version_of(&self, db: &Client, source: &str) -> Result<Version> {
        let parts = source.rsplit_once('/').and_then(|(document, version)| {
            let (number, _) = version.split_once('@')?;
            Some((document, number.parse::<i64>().ok()?))
        });
        let missing = || ForgeError::Missing(format!("version {source}"));
        let (document, number) = parts.ok_or_else(missing)?;
        let sql = format!("SELECT {COLUMNS} FROM psyche_forge.versions WHERE number=$1");
        let row = db.query_opt(&sql, &[&number]).await?;
        let found = row.as_ref().map(version).transpose()?;
        let found = found.filter(|found| found.document() == document);
        found.ok_or_else(missing)
    }
}

impl Service {
    /// Calls `ring` when documents got new versions, and once at the start, as some
    /// may have come before. Goes on until the connection ends.
    pub async fn hear(&self, ring: impl Fn()) -> Result<()> {
        let (client, mut driver) = self.database.connect(NoTls).await?;
        let listen = format!("LISTEN {NEWS}");
        let mut listen = pin!(client.batch_execute(&listen));
        let mut heard = false;
        poll_fn(|cx| {
            if !heard && let Poll::Ready(done) = listen.as_mut().poll(cx) {
                done?;
                heard = true;
                ring();
            }
            loop {
                match ready!(driver.poll_message(cx)).transpose()? {
                    Some(AsyncMessage::Notification(_)) => ring(),
                    Some(_) => {}
                    None => return Poll::Ready(Ok(())),
                }
            }
        })
        .await
    }
}

/// Note what a move of the trunk did to the documents.
pub(super) async fn record(
    tx: &Transaction<'_>,
    area: &Area,
    before: Option<&str>,
    dir: &Path,
) -> Result<()> {
    if area.about.kind != Kind::Research {
        return Ok(());
    }
    let now = tip(dir, &area.about.trunk).ok_or_else(invalid)?;
    if before == Some(now.as_str()) {
        return Ok(());
    }
    let before = before.unwrap_or(NOTHING);
    let args = [
        "diff-tree",
        "-r",
        "-z",
        "--no-renames",
        "--raw",
        "--no-abbrev",
    ];
    let list = git(dir, &[&args[..], &[before, &now]].concat(), b"")?;
    // `:<mode> <mode> <blob> <blob> <status>` and the path, each ended by NUL.
    let mut parts = list.split(|&b| b == 0).filter(|part| !part.is_empty());
    let mut found = false;
    while let (Some(about), Some(path)) = (parts.next(), parts.next()) {
        let about = std::str::from_utf8(about).map_err(|_| invalid())?;
        let fields: Vec<_> = about.split(' ').collect();
        let [_, mode, _, blob, _] = fields[..] else {
            return Err(invalid().into());
        };
        // A document is a file. Links and nested repositories have no text.
        let blob = match mode {
            "000000" => None,
            "100644" | "100755" => Some(blob),
            _ => continue,
        };
        // PostgreSQL holds UTF-8 only, and few documents have another name.
        let path = String::from_utf8_lossy(path);
        tx.execute(
            "INSERT INTO psyche_forge.versions(repository,path,commit,blob) VALUES ($1,$2,$3,$4)",
            &[&area.about.name, &path, &now, &blob],
        )
        .await?;
        found = true;
    }
    if found {
        tx.execute("SELECT pg_notify($1,$2)", &[&NEWS, &area.about.name])
            .await?;
    }
    Ok(())
}
