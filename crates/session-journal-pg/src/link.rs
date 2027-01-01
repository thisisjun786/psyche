// SPDX-License-Identifier: AGPL-3.0-only
//! One connection, bound to one store and one owner at a time.
use crate::{Inner, Result};
use psys_outlets::store::StoreError;
use psys_types::Owner;
use std::time::Duration;
use tokio_postgres::{Client, Config, NoTls};

const WAIT: Duration = Duration::from_secs(8);

const SILENT: &str = "session storage did not answer";

/// Whether the database could not be reached or refused, so that the same request
/// can succeed later.
#[must_use]
pub fn away(error: &StoreError) -> bool {
    matches!(error, StoreError::Unsure(cause) if cause.starts_with(SILENT))
}

/// The driver's text can quote a line, so only the code goes on.
pub(crate) fn failed(error: tokio_postgres::Error) -> StoreError {
    let code = error.code().map_or("connection", |code| code.code());
    StoreError::Unsure(format!("{SILENT} ({code})"))
}

/// A fault of this crate or of the rows, not of the connection.
pub(crate) fn ours() -> StoreError {
    StoreError::Unsure("session storage failed".into())
}

/// Notice a dead connection without limiting long work.
pub(crate) fn patient(config: &mut Config) {
    config
        .connect_timeout(WAIT)
        .keepalives(true)
        .keepalives_idle(Duration::from_secs(10))
        .keepalives_interval(Duration::from_secs(3))
        .keepalives_retries(3)
        .tcp_user_timeout(Duration::from_secs(20));
}

/// The name of an owner in every row, as the folder of this owner has it.
pub(crate) fn digest(owner: &Owner) -> String {
    psys_session_journal::owner_digest(owner)
}

/// Whoever holds the lock of this name writes the session.
pub(crate) fn lock_name(session: i64) -> String {
    format!("psyche_session/writer/{session}")
}

pub(crate) struct Link {
    pub client: Client,
    owner: Option<Owner>,
}

impl Link {
    pub async fn connect(inner: &Inner) -> Result<Self> {
        let connect = async {
            let (client, connection) = inner.config.connect(NoTls).await.map_err(failed)?;
            tokio::spawn(connection);
            client
                .batch_execute(
                    "SET lock_timeout='5s'; SET synchronous_commit=on;
                     SET idle_in_transaction_session_timeout='60s'; SET search_path=pg_catalog",
                )
                .await
                .map_err(failed)?;
            let sql = "SELECT set_config('psyche_session.store',$1,false)";
            client.execute(sql, &[&inner.store]).await.map_err(failed)?;
            Ok(Self {
                client,
                owner: None,
            })
        };
        let late = || StoreError::Unsure(format!("{SILENT} in time"));
        tokio::time::timeout(WAIT, connect)
            .await
            .unwrap_or_else(|_| Err(late()))
    }

    /// The policies show the rows of this owner alone from here on.
    pub async fn of(&mut self, owner: &Owner) -> Result<()> {
        if self.owner.as_ref() != Some(owner) {
            self.owner = None;
            let sql = "SELECT set_config('psyche_session.owner',$1,false)";
            self.client
                .execute(sql, &[&digest(owner)])
                .await
                .map_err(failed)?;
            self.owner = Some(owner.clone());
        }
        Ok(())
    }
}
