// SPDX-License-Identifier: AGPL-3.0-only
//! A sealed, closed directory can precede COMMIT. PostgreSQL's receipt
//! distinguishes an aborted transaction from a lost commit acknowledgement.
use super::{Error, Plan, Result, Review, Sha256, ledger::Locked};
use sha2::Digest;
use std::{
    fs::{self, File},
    io::{self, Read, Write},
    path::Path,
};
use tokio_postgres::Transaction;
use uuid::Uuid;

pub(super) const PENDING: &str = ".psyche-restore-pending";

fn inventory(root: &Path, hash: &mut sha2::Sha256) -> Result<()> {
    let mut entries = fs::read_dir(root)?.collect::<io::Result<Vec<_>>>()?;
    entries.sort_by_key(|e| e.file_name());
    hash.update((entries.len() as u64).to_be_bytes());
    for entry in entries {
        let name = entry.file_name();
        hash.update((name.len() as u64).to_be_bytes());
        hash.update(name.as_encoded_bytes());
        let kind = entry.file_type()?;
        if kind.is_dir() {
            hash.update([0]);
            inventory(&entry.path(), hash)?;
        } else if kind.is_file() {
            hash.update([1]);
            let mut sum = sha2::Sha256::new();
            let mut file = File::open(entry.path())?;
            let mut buffer = vec![0; 64 * 1024];
            loop {
                let n = file.read(&mut buffer)?;
                if n == 0 {
                    break;
                }
                sum.update(&buffer[..n]);
            }
            hash.update(sum.finalize());
        } else {
            return Err(Error::Occupied);
        }
    }
    Ok(())
}

async fn fingerprint(
    tx: &Transaction<'_>,
    manifest: Sha256,
    dest: &Path,
    root: &Path,
) -> Result<Sha256> {
    let mut hash = sha2::Sha256::new();
    hash.update(manifest.0);
    let db: String = tx.query_one(
        "SELECT oid::text || ':' || current_database() FROM pg_database WHERE datname=current_database()", &[]
    ).await?.get(0);
    hash.update(db);
    hash.update([0]);
    hash.update(dest.as_os_str().as_encoded_bytes());
    hash.update([0]);
    inventory(root, &mut hash)?;
    Ok(Sha256(hash.finalize().into()))
}

pub(super) fn finish(dest: &Path) -> Result<()> {
    fs::remove_file(dest.join(PENDING))?;
    File::open(dest)?.sync_all()?;
    Ok(())
}

pub(super) async fn resume(
    tx: &Transaction<'_>,
    guard: &Locked,
    manifest: Sha256,
    dest: &Path,
) -> Result<Option<Review>> {
    let meta = match dest.symlink_metadata() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        other => other?,
    };
    let review = guard.review.ok_or(Error::Occupied)?;
    if !meta.is_dir()
        || !dest
            .join(PENDING)
            .symlink_metadata()
            .is_ok_and(|m| m.is_file())
        || fs::read(dest.join(PENDING))? != review.0.as_bytes()
        || Some(fingerprint(tx, manifest, dest, dest).await?) != guard.publication
    {
        return Err(Error::Occupied);
    }
    if committed(tx, review).await? {
        return Ok(Some(review));
    }
    // Move aside only a byte-for-byte match, and only after load has
    // established that this database is empty and can accept the set.
    Ok(None)
}

pub(super) async fn committed(tx: &Transaction<'_>, review: Review) -> Result<bool> {
    if !tx
        .query_one(
            "SELECT to_regclass('psyche_seat.restore_receipt') IS NOT NULL",
            &[],
        )
        .await?
        .get::<_, bool>(0)
    {
        return Ok(false);
    }
    Ok(tx
        .query_opt(
            "SELECT FROM psyche_seat.restore_receipt WHERE review=$1",
            &[&review.0],
        )
        .await?
        .is_some())
}

// Only an untouched, never-opened import may be taken back. Include
// generated columns and sequence reservations as well as ordinary data.
impl Plan {
    async fn imported(&self, tx: &Transaction<'_>) -> Result<String> {
        let mut hash = sha2::Sha256::new();
        for table in &self.tables {
            hash.update(table.name.as_bytes());
            hash.update(table.schema(tx).await?.0);
            hash.update(table.copy(tx, "t.*", "", None).await?.0);
            hash.update(format!("{:?}", table.positions(tx).await?));
        }
        Ok(Sha256(hash.finalize().into()).to_string())
    }

    pub(super) async fn check_import(&self, tx: &Transaction<'_>, review: Review) -> Result<()> {
        let row = tx
            .query_one(
                "SELECT roles,inventory FROM psyche_seat.restore_receipt WHERE review=$1",
                &[&review.0],
            )
            .await?;
        if row.get::<_, &str>(0) != self.review_roles()
            || row.get::<_, &str>(1) != self.imported(tx).await?
        {
            return Err(Error::Mismatch("interrupted restore target changed".into()));
        }
        Ok(())
    }
}

pub(super) async fn publish(
    tx: Transaction<'_>,
    guard: &mut Locked,
    manifest: Sha256,
    staged: &Path,
    dest: &Path,
    plan: &Plan,
) -> Result<Review> {
    let review = Review(Uuid::new_v4());
    let mut marker = File::create_new(staged.join(PENDING))?;
    marker.write_all(review.0.as_bytes())?;
    marker.sync_all()?;
    File::open(staged)?.sync_all()?;
    tx.batch_execute("CREATE TABLE IF NOT EXISTS psyche_seat.restore_receipt(review uuid PRIMARY KEY, roles text NOT NULL, folder bytea NOT NULL, inventory text NOT NULL, ready boolean NOT NULL DEFAULT false)").await?;
    let inventory = plan.imported(&tx).await?;
    let hash = fingerprint(&tx, manifest, dest, staged).await?;
    guard.pause(review, hash)?;
    // Never replace even an empty directory created by another process.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        use rustix::fs::{CWD, RenameFlags, renameat_with};
        renameat_with(CWD, staged, CWD, dest, RenameFlags::NOREPLACE).map_err(io::Error::from)?;
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        if dest.try_exists()? {
            return Err(Error::Occupied);
        }
        fs::rename(staged, dest)?;
    }
    File::open(dest.parent().ok_or(Error::Occupied)?)?.sync_all()?;
    tx.execute(
        "INSERT INTO psyche_seat.restore_receipt(review,roles,folder,inventory) VALUES ($1,$2,$3,$4)",
        &[
            &review.0,
            &plan.review_roles(),
            &dest.as_os_str().as_encoded_bytes(),
            &inventory,
        ],
    )
    .await?;
    tx.commit().await?;
    Ok(review)
}
