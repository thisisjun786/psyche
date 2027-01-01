// SPDX-License-Identifier: AGPL-3.0-only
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

    /// Replace `to` with a copy of the contents. Nobody may be connected to
    /// `from`. Rules about the database as a whole need [`Self::copy_rules`].
    pub async fn copy(&self, from: &str, to: &str) -> Result<()> {
        self.remove(to).await?;
        let owner: String = self
            .admin
            .query_one(
                "SELECT pg_get_userbyid(datdba)::text FROM pg_database WHERE datname=$1",
                &[&from],
            )
            .await?
            .get(0);
        self.admin
            .batch_execute(&format!(
                "CREATE DATABASE {} TEMPLATE {} OWNER {}",
                quoted(to),
                quoted(from),
                quoted(&owner)
            ))
            .await
            .map_err(busy)
    }

    /// Give the new database `to` the grants, connection limit and settings of
    /// `from`, which PostgreSQL keeps outside the contents. Returns the
    /// settings that this role may not make or that PostgreSQL refuses here.
    pub async fn copy_rules(&mut self, from: &str, to: &str) -> Result<Vec<String>> {
        let tx = self.admin.transaction().await?;
        let rows = tx
            .query(
                "WITH source AS (SELECT * FROM pg_database WHERE datname=$1)
                 SELECT format('ALTER DATABASE %I CONNECTION LIMIT %s', $2::text, datconnlimit)
                 FROM source
                 UNION ALL
                 SELECT format('REVOKE ALL ON DATABASE %I FROM PUBLIC, %I', $2::text,
                               pg_get_userbyid(datdba))
                 FROM source WHERE datacl IS NOT NULL
                 UNION ALL
                 SELECT format('GRANT %s ON DATABASE %I TO %s%s', a.privilege_type, $2::text,
                               CASE a.grantee WHEN 0 THEN 'PUBLIC'
                               ELSE quote_ident(pg_get_userbyid(a.grantee)) END,
                               CASE WHEN a.is_grantable THEN ' WITH GRANT OPTION' ELSE '' END)
                 FROM source, aclexplode(datacl) a",
                &[&from, &to],
            )
            .await?;
        for row in rows {
            tx.batch_execute(row.get(0)).await?;
        }
        let settings = tx
            .query(
                "SELECT CASE s.setrole WHEN 0 THEN format('ALTER DATABASE %I', $2::text)
                        ELSE format('ALTER ROLE %I IN DATABASE %I',
                                    pg_get_userbyid(s.setrole), $2::text) END,
                        split_part(c, '=', 1), substr(c, strpos(c, '=') + 1)
                 FROM pg_db_role_setting s JOIN pg_database d ON d.oid=s.setdatabase,
                      unnest(s.setconfig) c
                 WHERE d.datname=$1",
                &[&from, &to],
            )
            .await?;
        let mut skipped = Vec::new();
        for row in settings {
            let (target, name, value): (&str, &str, &str) = (row.get(0), row.get(1), row.get(2));
            // Going through the setting itself keeps lists such as search_path.
            // Each one is undone at once, so it cannot affect the next.
            tx.batch_execute("SAVEPOINT setting").await?;
            let result = async {
                tx.execute("SELECT set_config($1,$2,true)", &[&name, &value])
                    .await?;
                let name = name.split('.').map(quoted).collect::<Vec<_>>().join(".");
                tx.batch_execute(&format!("{target} SET {name} FROM CURRENT"))
                    .await?;
                tx.batch_execute(&format!("RESET {name}; RELEASE setting"))
                    .await
            }
            .await;
            match result {
                Err(error) if error.as_db_error().is_some() => {
                    tx.batch_execute("ROLLBACK TO setting; RELEASE setting")
                        .await?;
                    skipped.push(name.to_owned());
                }
                result => result?,
            }
        }
        tx.commit().await?;
        Ok(skipped)
    }

    /// Whether new connections are accepted. They are not while a switch of
    /// this database is unfinished.
    pub async fn is_open(&self, name: &str) -> Result<bool> {
        Ok(self
            .admin
            .query_opt(
                "SELECT datallowconn FROM pg_database WHERE datname=$1",
                &[&name],
            )
            .await?
            .is_some_and(|row| row.get(0)))
    }

    pub async fn reopen(&self, name: &str) -> Result<()> {
        self.admin
            .batch_execute(&format!(
                "ALTER DATABASE {} ALLOW_CONNECTIONS true",
                quoted(name)
            ))
            .await?;
        Ok(())
    }

    /// Refuse everyone from now on, or change nothing if somebody is there.
    pub async fn close(&self, name: &str) -> Result<()> {
        let was_open = self.is_open(name).await?;
        self.admin
            .batch_execute(&format!(
                "ALTER DATABASE {} ALLOW_CONNECTIONS false",
                quoted(name)
            ))
            .await?;
        // A client that has just left needs a moment to disappear.
        for _ in 0..40 {
            let busy: bool = self
                .admin
                .query_one(
                    "SELECT EXISTS (SELECT FROM pg_stat_activity WHERE datname=$1
                     AND (backend_type IS NULL OR backend_type='client backend'))",
                    &[&name],
                )
                .await?
                .get(0);
            if !busy {
                return Ok(());
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        if was_open {
            self.reopen(name).await?;
        }
        Err(Error::Busy)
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

    /// Put `next` in the place of the closed `live` and keep the replaced one,
    /// open again, as `aside`. Otherwise change nothing. `check` runs while
    /// nobody can connect to either.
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
        tx.batch_execute(&format!(
            "ALTER DATABASE {} ALLOW_CONNECTIONS true",
            quoted(aside)
        ))
        .await?;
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
        plan.empty(&tx).await?;
        tx.commit().await?;
        Ok(())
    }

    pub(super) async fn empty(&self, tx: &tokio_postgres::Transaction<'_>) -> Result<()> {
        // Tables this plan does not know could keep rows. Refuse them first.
        self.check_inventory(tx).await?;
        let mut names = self.names();
        for &table in &super::DISPOSABLE {
            if tx
                .query_one("SELECT to_regclass($1) IS NOT NULL", &[&table])
                .await?
                .get::<_, bool>(0)
            {
                names.push(',');
                names.push_str(table);
            }
        }
        if !self.tables.iter().any(|t| t.name == super::MEMORIES) {
            names = format!("{names},{}", super::MEMORIES);
        }
        if postgres::has_backend_tables(tx).await? {
            for table in super::BACKEND.into_iter().chain([postgres::RESTORED]) {
                if !self.tables.iter().any(|t| t.name == table) {
                    names = format!("{names},{table}");
                }
            }
        }
        if postgres::has_session_tables(tx).await? {
            for table in super::SESSIONS {
                if !self.tables.iter().any(|t| t.name == table) {
                    names = format!("{names},{table}");
                }
            }
        }
        if postgres::has_files_table(tx).await?
            && !self.tables.iter().any(|t| t.name == super::FILES)
        {
            names = format!("{names},{}", super::FILES);
        }
        if postgres::has_forge_tables(tx).await? {
            for table in super::FORGE {
                if !self.tables.iter().any(|t| t.name == table) {
                    names = format!("{names},{table}");
                }
            }
        }
        if postgres::has_capture_tables(tx).await? {
            for table in super::CAPTURE {
                if !self.tables.iter().any(|t| t.name == table) {
                    names = format!("{names},{table}");
                }
            }
        }
        tx.batch_execute(&format!("TRUNCATE {names} RESTART IDENTITY"))
            .await?;
        // The projections repeat the words of the emptied records.
        crate::schema::drop_projections(tx).await?;
        Ok(())
    }
}
