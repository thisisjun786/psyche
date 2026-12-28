// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Remember which withdrawals began until the core has verified them. The
//! file holds message numbers only. It proves a request, never a copy.
use psyche_record::Entries;
use psyche_types::SessionKey;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    fs::{self, File},
    io::{self, Write},
    path::{Path, PathBuf},
};

pub(crate) struct Requested {
    dir: PathBuf,
    path: PathBuf,
}

impl Requested {
    pub fn at(dir: &Path, key: &SessionKey) -> Self {
        let mut id = Sha256::new();
        for name in [
            key.owner.product(),
            key.owner.person(),
            key.owner.agent(),
            &key.name,
        ] {
            id.update((name.len() as u64).to_be_bytes());
            id.update(name);
        }
        let name = format!(
            "withdrawals-{}.json",
            base16ct::lower::encode_string(&id.finalize())
        );
        Self {
            dir: dir.to_owned(),
            path: dir.join(name),
        }
    }

    pub fn list(&self) -> io::Result<BTreeSet<u64>> {
        match fs::read(&self.path) {
            Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(BTreeSet::new()),
            Err(e) => Err(e),
        }
    }

    fn save(&self, pending: &BTreeSet<u64>) -> io::Result<()> {
        if pending.is_empty() {
            match fs::remove_file(&self.path) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
                _ => {}
            }
        } else {
            let mut file = tempfile::NamedTempFile::new_in(&self.dir)?;
            file.write_all(&serde_json::to_vec(pending)?)?;
            file.as_file().sync_all()?;
            file.persist(&self.path)?;
        }
        File::open(&self.dir)?.sync_all()
    }

    /// Call before the first deletion, so that a crash leaves a trace.
    pub fn begin(&self, seq: u64) -> io::Result<()> {
        let mut pending = self.list()?;
        if pending.insert(seq) {
            self.save(&pending)?;
        }
        Ok(())
    }

    pub fn verified(&self, seq: u64) -> io::Result<()> {
        let mut pending = self.list()?;
        if pending.remove(&seq) {
            self.save(&pending)?;
        }
        Ok(())
    }

    /// Opening a session completes every withdrawal the store has confirmed.
    /// Report those once. Keep the others visible at each start.
    pub fn reconcile(&self, key: &SessionKey, entries: &Entries) -> io::Result<Option<String>> {
        let pending = self.list()?;
        if pending.is_empty() {
            return Ok(None);
        }
        let confirmed: BTreeSet<_> = super::confirmed_withdrawals(key, entries).collect();
        let (done, open): (BTreeSet<u64>, BTreeSet<u64>) =
            pending.into_iter().partition(|seq| confirmed.contains(seq));
        let mut report = Vec::new();
        if !done.is_empty() {
            self.save(&open)?;
            report.push(format!(
                "Removal of message {} is now verified.",
                numbers(&done)
            ));
        }
        if !open.is_empty() {
            report.push(format!(
                "Removal of message {} was requested but not completed. A copy may remain. Repeat 'Forget message N' to finish.",
                numbers(&open)
            ));
        }
        Ok(Some(report.join(" ")))
    }
}

fn numbers(seqs: &BTreeSet<u64>) -> String {
    seqs.iter()
        .map(u64::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

/// Explain a failed open. Only a folder that was connected to PostgreSQL can
/// have a copy there. A recorded request alone says nothing about one.
pub(crate) fn unreachable(
    cause: String,
    dir: &Path,
    key: Option<&SessionKey>,
    forgetting: bool,
) -> String {
    if !crate::seat::connected(dir) {
        return cause;
    }
    let pending = key
        .and_then(|key| Requested::at(dir, key).list().ok())
        .unwrap_or_default();
    if !forgetting && pending.is_empty() {
        return cause;
    }
    let mut text = cause;
    if forgetting {
        text.push_str(". Nothing was removed and this request was not queued");
    }
    if !pending.is_empty() {
        text.push_str(&format!(
            ". Removal of message {} was requested earlier and is still unverified",
            numbers(&pending)
        ));
    }
    text.push_str(
        ". A copy may remain in the PostgreSQL store this folder used. Its deletion cannot be verified while the store is unreachable. Start that server, set PSYCHE_SEAT_POSTGRES to the same database and repeat 'Forget message N' to verify",
    );
    text
}
