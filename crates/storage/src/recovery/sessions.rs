// SPDX-License-Identifier: AGPL-3.0-only
use super::{Error, Plan, Result, archive::Manifest, ledger::Locked};
use std::{path::Path, sync::Arc};
use tokio_postgres::Transaction;

/// The core owns journal format, writer exclusion and policy replay.
/// Only the allowlisted payload crosses the storage boundary.
pub trait Sessions: Send + Sync {
    fn lock(&self) -> Result<Box<dyn Send>>;
    /// `alone` also keeps every conversation out until the guard is dropped, as an
    /// update needs. A backup leaves open conversations alone wherever it can.
    fn capture(&self, alone: bool) -> Result<(Vec<u8>, Box<dyn Send>)>;
    fn binding(&self, bytes: &[u8]) -> Result<Option<(String, String)>>;
    fn restore(
        &self,
        bytes: Option<&[u8]>,
        dest: &Path,
        withdrawals: &[(String, String)],
        policies: &[(String, String, String)],
    ) -> Result<()>;
}

pub(super) struct Capture(Option<(Vec<u8>, Box<dyn Send>)>);

impl Capture {
    pub fn bytes(&self) -> Option<&[u8]> {
        self.0.as_ref().map(|(bytes, _lock)| bytes.as_slice())
    }
}

impl Plan {
    pub fn with_sessions(mut self, sessions: Arc<dyn Sessions>) -> Self {
        self.sessions = Some(sessions);
        self
    }

    pub(super) fn capture_sessions(&self, alone: bool) -> Result<Capture> {
        Ok(Capture(
            self.sessions
                .as_ref()
                .map(|s| s.capture(alone))
                .transpose()?,
        ))
    }

    pub(super) async fn check_binding(
        &self,
        tx: &Transaction<'_>,
        bytes: Option<&[u8]>,
    ) -> Result<()> {
        let binding = match bytes {
            Some(bytes) => self
                .sessions
                .as_ref()
                .ok_or_else(|| Error::Mismatch("session adapter".into()))?
                .binding(bytes)?,
            None if self.set_id.is_none() => return Ok(()),
            None => None,
        };
        let rows = tx.query(
            "SELECT s.name,j.token::text FROM psyche_seat.journals j JOIN psyche_seat.seats s ON s.id=j.seat LIMIT 2", &[]
        ).await?;
        if rows.iter().map(|r| (r.get(0), r.get(1))).ne(binding) {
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
