// SPDX-License-Identifier: AGPL-3.0-only
//! Issues, and what people and agents said about them.
use super::{Caller, Forge, ForgeError, area::missing};
use serde::Serialize;
use tokio_postgres::{Client, GenericClient, Row};

type Result<T> = std::result::Result<T, ForgeError>;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Issue {
    pub number: i64,
    pub title: String,
    pub body: String,
    pub author: String,
    /// `open`, `closed` or, for a pull request, `merged`.
    pub state: String,
    pub pull: bool,
    /// The card of a design map that it belongs to.
    pub card: Option<String>,
    /// Seconds since 1970.
    pub opened: i64,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub remarks: Vec<Remark>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Remark {
    pub author: String,
    pub body: String,
    pub at: i64,
}

const COLUMNS: &str = "number,title,body,author,state,pull,card,extract(epoch FROM opened)::bigint";

fn issue(row: &Row) -> Result<Issue> {
    Ok(Issue {
        number: row.try_get(0)?,
        title: row.try_get(1)?,
        body: row.try_get(2)?,
        author: row.try_get(3)?,
        state: row.try_get(4)?,
        pull: row.try_get(5)?,
        card: row.try_get(6)?,
        opened: row.try_get(7)?,
        remarks: Vec::new(),
    })
}

pub(super) fn no_item(repo: &str, number: i64) -> ForgeError {
    ForgeError::Missing(format!("issue or pull request {repo}#{number}"))
}

/// Add an issue or a pull request under the next number of its repository.
pub(super) async fn add(
    tx: &tokio_postgres::Transaction<'_>,
    caller: &Caller,
    repo: &str,
    pull: bool,
    title: &str,
    body: &str,
    card: Option<&str>,
) -> Result<i64> {
    if title.trim().is_empty() {
        return Err(ForgeError::Invalid("a title is needed".into()));
    }
    let lock = "SELECT FROM psyche_forge.repositories WHERE name=$1 FOR UPDATE";
    let found = tx.query_opt(lock, &[&repo]).await?;
    found.ok_or_else(|| missing(repo))?;
    let row = tx
        .query_one(
            "INSERT INTO psyche_forge.items(repository,number,pull,title,body,author,card)
             SELECT $1, coalesce(max(number),0)+1, $2, $3, $4, $5, $6
             FROM psyche_forge.items WHERE repository=$1 RETURNING number",
            &[&repo, &pull, &title, &body, &caller.name, &card],
        )
        .await?;
    Ok(row.try_get(0)?)
}

pub(super) async fn settle(
    db: &impl GenericClient,
    repo: &str,
    number: i64,
    state: &str,
) -> Result<u64> {
    let sql = "UPDATE psyche_forge.items
        SET state=$3, closed=CASE WHEN $3='open' THEN NULL ELSE now() END
        WHERE repository=$1 AND number=$2 AND state<>$3 AND state<>'merged'";
    Ok(db.execute(sql, &[&repo, &number, &state]).await?)
}

pub(super) async fn one(db: &impl GenericClient, repo: &str, number: i64) -> Result<Option<Issue>> {
    let sql = format!("SELECT {COLUMNS} FROM psyche_forge.items WHERE repository=$1 AND number=$2");
    let Some(row) = db.query_opt(&sql, &[&repo, &number]).await? else {
        return Ok(None);
    };
    let mut found = issue(&row)?;
    let sql = "SELECT author,body,extract(epoch FROM made)::bigint FROM psyche_forge.remarks
        WHERE repository=$1 AND number=$2 ORDER BY place";
    for row in db.query(sql, &[&repo, &number]).await? {
        found.remarks.push(Remark {
            author: row.try_get(0)?,
            body: row.try_get(1)?,
            at: row.try_get(2)?,
        });
    }
    Ok(Some(found))
}

impl Forge {
    pub async fn open_issue(
        &self,
        db: &mut Client,
        caller: &Caller,
        repo: &str,
        title: &str,
        body: &str,
        card: Option<&str>,
    ) -> Result<i64> {
        caller.may_see(repo)?;
        let tx = db.transaction().await?;
        let number = add(&tx, caller, repo, false, title, body, card).await?;
        tx.commit().await?;
        Ok(number)
    }

    /// Issues or pull requests, newest first.
    pub async fn items(
        &self,
        db: &Client,
        repo: &str,
        pulls: bool,
        state: Option<&str>,
    ) -> Result<Vec<Issue>> {
        self.repository(db, repo).await?;
        let sql = format!(
            "SELECT {COLUMNS} FROM psyche_forge.items
             WHERE repository=$1 AND pull=$2 AND ($3::text IS NULL OR state=$3)
             ORDER BY number DESC"
        );
        let rows = db.query(&sql, &[&repo, &pulls, &state]).await?;
        rows.iter().map(issue).collect()
    }

    pub async fn issue(&self, db: &Client, repo: &str, number: i64) -> Result<Issue> {
        one(db, repo, number)
            .await?
            .ok_or_else(|| no_item(repo, number))
    }

    pub async fn remark(
        &self,
        db: &mut Client,
        caller: &Caller,
        repo: &str,
        number: i64,
        body: &str,
    ) -> Result<()> {
        caller.may_see(repo)?;
        let tx = db.transaction().await?;
        let lock = "SELECT FROM psyche_forge.items WHERE repository=$1 AND number=$2 FOR UPDATE";
        let found = tx.query_opt(lock, &[&repo, &number]).await?;
        found.ok_or_else(|| no_item(repo, number))?;
        tx.execute(
            "INSERT INTO psyche_forge.remarks(repository,number,place,author,body)
             SELECT $1, $2, coalesce(max(place),0)+1, $3, $4
             FROM psyche_forge.remarks WHERE repository=$1 AND number=$2",
            &[&repo, &number, &caller.name, &body],
        )
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Close or reopen an issue, or a pull request that is not merged.
    pub async fn set_open(
        &self,
        db: &Client,
        caller: &Caller,
        repo: &str,
        number: i64,
        open: bool,
    ) -> Result<()> {
        caller.may_decide(repo)?;
        let state = if open { "open" } else { "closed" };
        if settle(db, repo, number, state).await? == 0 {
            let now = self.issue(db, repo, number).await?.state;
            if now != state {
                return Err(ForgeError::Conflict(format!("{repo}#{number} is {now}")));
            }
        }
        Ok(())
    }
}
