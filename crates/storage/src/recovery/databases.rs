// SPDX-License-Identifier: MIT
//! Whole databases beside the live one, on the same server. The caller derives
//! every name but the live one from this installation, so that no other
//! program's database can be replaced or removed.
use super::{Error, Plan, Result, postgres};
use tokio_postgres::{Client, error::SqlState};

/// Needs a connection to another database of the server, such as `postgres`,
/// whose role owns the live database and may create databases.
pub struct Databases {
    admin: Client,
}

fn quoted(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

fn busy(error: tokio_postgres::Error) -> Error {
    if error.code() == Some(&SqlState::OBJECT_IN_USE) {
        return Error::Busy;
    }
    error.into()
}

impl Databases {
    pub fn new(admin: Client) -> Self {
        Self { admin }
    }

    pub async fn exists(&self, name: &str) -> Result<bool> {
        Ok(self
            .admin
            .query_opt("SELECT FROM pg_database WHERE datname=$1", &[&name])
            .await?
            .is_some())
    }

    pub async fn remove(&self, name: &str) -> Result<()> {
        self.admin
            .batch_execute(&format!("DROP DATABASE IF EXISTS {}", quoted(name)))
            .await
            .map_err(busy)
    }

    /// Replace `to` with an exact copy. Nobody may be connected to `from`.
    pub async fn copy(&self, from: &str, to: &str) -> Result<()> {
        self.remove(to).await?;
        self.admin
            .batch_execute(&format!(
                "CREATE DATABASE {} TEMPLATE {}",
                quoted(to),
                quoted(from)
            ))
            .await
            .map_err(busy)
    }

    pub async fn rename(&self, from: &str, to: &str) -> Result<()> {
        self.admin
            .batch_execute(&format!(
                "ALTER DATABASE {} RENAME TO {}",
                quoted(from),
                quoted(to)
            ))
            .await
            .map_err(busy)
    }

    /// Put `next` in the place of `live` and keep the replaced one as `aside`,
    /// or change nothing. `check` runs while nobody can connect to either.
    pub async fn switch(
        &mut self,
        live: &str,
        next: &str,
        aside: &str,
        check: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        let tx = self.admin.transaction().await?;
        for (from, to) in [(live, aside), (next, live)] {
            tx.batch_execute(&format!(
                "ALTER DATABASE {} RENAME TO {}",
                quoted(from),
                quoted(to)
            ))
            .await
            .map_err(busy)?;
        }
        check()?;
        tx.commit().await?;
        Ok(())
    }
}

impl Plan {
    pub(super) async fn clear(&self, db: &mut Client) -> Result<()> {
        let tx = db.transaction().await?;
        postgres::configure(&tx).await?;
        let plan = self.registered(&tx, "ACCESS EXCLUSIVE", None).await?;
        // Tables this plan does not know could keep rows. Refuse them first.
        plan.check_inventory(&tx).await?;
        let mut names = plan.names();
        if !plan.tables.iter().any(|t| t.name == super::MEMORIES) {
            names = format!("{names},{}", super::MEMORIES);
        }
        tx.batch_execute(&format!("TRUNCATE {names} RESTART IDENTITY"))
            .await?;
        tx.commit().await?;
        Ok(())
    }
}
