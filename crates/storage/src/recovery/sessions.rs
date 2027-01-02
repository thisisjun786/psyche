// SPDX-License-Identifier: AGPL-3.0-only
use super::{Error, Plan, Result, archive::Manifest, ledger::Locked};
use std::{path::Path, sync::Arc};
use tokio_postgres::{Client, GenericClient, Transaction};

/// The core owns journal format, writer exclusion and policy replay.
/// Only the allowlisted payload crosses the storage boundary.
pub trait Sessions: Send + Sync {
    fn lock(&self) -> Result<Box<dyn Send>>;
    /// `alone` also keeps every conversation out until the guard is dropped, as an
    /// update needs. A backup leaves open conversations alone wherever it can.
    /// `journals` are the names and tokens of the database that is captured. One
    /// database can serve several folders, and all of them go into the same set.
    fn capture(
        &self,
        alone: bool,
        journals: &[(String, String)],
    ) -> Result<(Vec<u8>, Box<dyn Send>)>;
    /// The journals of every folder in the set.
    fn bindings(&self, bytes: &[u8]) -> Result<Vec<(String, String)>>;
    fn restore(
        &self,
        bytes: Option<&[u8]>,
        dest: &Path,
        withdrawals: &[(String, String)],
        policies: &[(String, String, String)],
    ) -> Result<()>;
}

async fn journals(db: &impl GenericClient) -> Result<Vec<(String, String)>> {
    let rows = db.query(
        "SELECT s.name,j.token::text FROM psyche_seat.journals j JOIN psyche_seat.seats s ON s.id=j.seat ORDER BY j.seat", &[]
    ).await?;
    Ok(rows.iter().map(|row| (row.get(0), row.get(1))).collect())
}

pub(super) struct Capture(Option<(Vec<u8>, Box<dyn Send>)>, Vec<(String, String)>);

/// A folder that was bound since would be in the snapshot without its files.
pub(super) async fn whole(tx: &Transaction<'_>, before: Option<&[(String, String)]>) -> Result<()> {
    match before {
        Some(before) if journals(tx).await?.iter().any(|one| !before.contains(one)) => {
            Err(Error::Busy)
        }
        _ => Ok(()),
    }
}

impl Capture {
    pub fn bytes(&self) -> Option<&[u8]> {
        self.0.as_ref().map(|(bytes, _lock)| bytes.as_slice())
    }

    /// The journals that the database had when the folders were read.
    pub fn journals(&self) -> Option<&[(String, String)]> {
        self.0.as_ref().map(|_| self.1.as_slice())
    }
}

impl Plan {
    pub fn with_sessions(mut self, sessions: Arc<dyn Sessions>) -> Self {
        self.sessions = Some(sessions);
        self
    }

    pub(super) async fn capture_sessions(&self, db: &Client, alone: bool) -> Result<Capture> {
        let Some(sessions) = &self.sessions else {
            return Ok(Capture(None, vec![]));
        };
        let journals = journals(db).await?;
        let captured = sessions.capture(alone, &journals)?;
        Ok(Capture(Some(captured), journals))
    }

    pub(super) async fn check_binding(
        &self,
        tx: &Transaction<'_>,
        bytes: Option<&[u8]>,
    ) -> Result<()> {
        let bound = match bytes {
            Some(bytes) => self
                .sessions
                .as_ref()
                .ok_or_else(|| Error::Mismatch("session adapter".into()))?
                .bindings(bytes)?,
            None if self.set_id.is_none() => return Ok(()),
            None => vec![],
        };
        let known = journals(tx).await?;
        // A folder that is gone leaves its journal in the database, where the set
        // has it. Without any folder at all, the set was made from the wrong place.
        if bound.iter().any(|one| !known.contains(one)) || (bound.is_empty() && !known.is_empty()) {
            return Err(Error::Mismatch(
                "sessions and PostgreSQL journal binding".into(),
            ));
        }
        Ok(())
    }

    pub(super) async fn restore_sessions(
        &self,
        tx: &Transaction<'_>,
        manifest: &Manifest,
        dest: &Path,
        guard: &Locked,
    ) -> Result<()> {
        self.check_binding(tx, manifest.sessions.as_deref()).await?;
        if let Some(adapter) = &self.sessions {
            let mut fallen = guard.withdrawals.clone();
            fallen.extend(tx.query(
                "SELECT s.name,f.id FROM psyche_seat.sources f JOIN psyche_seat.seats s ON s.id=f.seat WHERE f.fallen IS NOT NULL", &[]
            ).await?.into_iter().map(|row| (row.get::<_,String>(0),row.get::<_,String>(1))));
            let policies: Vec<_> = guard
                .policies
                .iter()
                .map(|((seat, owner), kinds)| (seat.clone(), owner.clone(), kinds.clone()))
                .collect();
            adapter.restore(
                manifest.sessions.as_deref(),
                &dest.join("sessions"),
                &fallen,
                &policies,
            )?;
        }
        Ok(())
    }
}
