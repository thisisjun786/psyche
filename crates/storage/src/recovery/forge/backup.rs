// SPDX-License-Identifier: AGPL-3.0-only
use super::{Forge, Scratch, durable, git, history, init, invalid, path, publish, refs};
use crate::recovery::{Error, Plan, Result, Sha256, Table, ledger::Locked};
use std::{collections::BTreeMap, fs, path::Path};
use tokio_postgres::Transaction;
use uuid::Uuid;

pub(in crate::recovery) type Bundles = BTreeMap<Uuid, Sha256>;

impl Plan {
    /// Include all repositories and the local review catalog in this plan.
    pub fn with_forge(mut self, forge: &Forge) -> Self {
        if self.forge.is_none() {
            self.tables
                .extend(["repositories", "issues", "reviews"].map(|table| Table {
                    name: format!("psyche_forge.{table}"),
                    role: None,
                    registered: false,
                }));
        }
        self.forge = Some(forge.clone());
        self
    }

    pub(in crate::recovery) async fn capture_git(
        &self,
        tx: &Transaction<'_>,
        set: &Path,
        id: Uuid,
        manifest: &mut String,
    ) -> Result<()> {
        let Some(forge) = &self.forge else {
            return Ok(());
        };
        if forge.log.id() != id {
            return Err(Error::Ledger);
        }
        let folder = std::path::absolute(set.join("git"))?;
        fs::create_dir(&folder)?;
        for (generation, expected) in catalog(tx).await? {
            let source = forge.root.join(generation.to_string());
            let bundle = folder.join(generation.to_string());
            if refs(&source)? != expected {
                return Err(invalid());
            }
            git(&source, &["fsck", "--strict"], b"")?;
            git(
                &source,
                &["bundle", "create", path(&bundle)?, "--branches"],
                b"",
            )?;
            let tmp = Scratch::new(&folder)?;
            let hash = super::super::archive::checksum(&bundle, None).await?;
            unpack(&bundle, hash, &tmp.0.join("verify"), &expected).await?;
            fs::File::open(&bundle)?.sync_all()?;
            manifest.push_str(&format!("git/{generation}\t{hash}\n"));
        }
        fs::File::open(folder)?.sync_all()?;
        Ok(())
    }

    pub(in crate::recovery) async fn restore_git(
        &self,
        tx: &Transaction<'_>,
        set: &Path,
        dest: &Path,
        bundles: &Bundles,
        guard: &Locked,
    ) -> Result<()> {
        if self.forge.is_none() {
            return Ok(());
        }
        let repos = catalog(tx).await?;
        if !repos.keys().eq(bundles.keys()) {
            return Err(invalid());
        }
        let root = dest.join("git");
        fs::create_dir(&root)?;
        for (id, expected) in repos {
            let bundle = set.join("git").join(id.to_string());
            let tmp = Scratch::new(&root)?;
            let source = tmp.0.join("source");
            unpack(&bundle, bundles[&id], &source, &expected).await?;
            let dir = root.join(id.to_string());
            if guard.blocked.is_empty() {
                fs::rename(source, &dir)?;
                durable(&dir)?;
            } else {
                let rewritten = history::clean(&source, &dir, &guard.blocked)?;
                publish(tx, id, id, &dir, rewritten).await?;
            }
        }
        Ok(())
    }
}

async fn catalog(tx: &Transaction<'_>) -> Result<BTreeMap<Uuid, String>> {
    let mut repos = BTreeMap::new();
    for row in tx
        .query("SELECT generation,refs FROM psyche_forge.repositories", &[])
        .await?
    {
        repos.insert(row.try_get(0)?, row.try_get(1)?);
    }
    Ok(repos)
}

async fn unpack(bundle: &Path, hash: Sha256, dir: &Path, expected: &str) -> Result<()> {
    // Consume exactly the verified bytes, including if the archive is changing.
    init(dir)?;
    let input = dir.join("input.bundle");
    tokio::fs::copy(bundle, &input).await?;
    if super::super::archive::checksum(&input, None).await? != hash {
        return Err(invalid());
    }
    git(
        dir,
        &[
            "fetch",
            "--no-write-fetch-head",
            "./input.bundle",
            "refs/heads/*:refs/heads/*",
        ],
        b"",
    )?;
    fs::remove_file(input)?;
    git(dir, &["fsck", "--strict"], b"")?;
    if refs(dir)? != expected {
        return Err(invalid());
    }
    Ok(())
}
