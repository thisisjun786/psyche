// SPDX-License-Identifier: AGPL-3.0-only
use super::{Forge, Scratch, durable, git, history, init, invalid, path, publish, refs};
use crate::{
    large_files::Sha256,
    recovery::{Error, Plan, Result, Table, ledger::Locked, postgres::has_forge_tables},
};
use std::{collections::BTreeMap, fs, path::Path};
use tokio_postgres::Transaction;
use uuid::Uuid;

pub(crate) type Bundles = BTreeMap<Uuid, Sha256>;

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

    pub(crate) async fn capture_git(
        &self,
        tx: &Transaction<'_>,
        set: &Path,
        id: Uuid,
        manifest: &mut String,
    ) -> Result<()> {
        let Some(forge) = &self.forge else {
            return Ok(());
        };
        if forge.log()?.id() != id {
            return Err(Error::Ledger);
        }
        let folder = std::path::absolute(set.join("git"))?;
        fs::create_dir(&folder)?;
        for (generation, (expected, trunk)) in catalog(tx).await? {
            let source = forge.root.join(generation.to_string());
            let bundle = folder.join(generation.to_string());
            if refs(&source)? != expected {
                return Err(invalid());
            }
            let make = ["bundle", "create", "--quiet", path(&bundle)?];
            git(
                &source,
                &[&make[..], &["--branches", "--tags"]].concat(),
                b"",
            )?;
            let tmp = Scratch::new(&folder)?;
            let hash = crate::recovery::archive::checksum(&bundle, None).await?;
            unpack(&bundle, hash, &tmp.0.join("verify"), &expected, &trunk).await?;
            fs::File::open(&bundle)?.sync_all()?;
            manifest.push_str(&format!("git/{generation}\t{hash}\n"));
        }
        fs::File::open(folder)?.sync_all()?;
        Ok(())
    }

    pub(crate) async fn restore_git(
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
        for (id, (expected, trunk)) in repos {
            let bundle = set.join("git").join(id.to_string());
            let tmp = Scratch::new(&root)?;
            let source = tmp.0.join("source");
            unpack(&bundle, bundles[&id], &source, &expected, &trunk).await?;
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

/// Every folder that counts, with what its branches are and which is the trunk.
async fn catalog(tx: &Transaction<'_>) -> Result<BTreeMap<Uuid, (String, String)>> {
    let mut repos = BTreeMap::new();
    let sql = if has_forge_tables(tx).await? {
        "SELECT generation,refs,coalesce(trunk,'main') FROM psyche_forge.repositories
         LEFT JOIN psyche_forge.areas ON repository=name"
    } else {
        "SELECT generation,refs,'main' FROM psyche_forge.repositories"
    };
    for row in tx.query(sql, &[]).await? {
        repos.insert(row.try_get(0)?, (row.try_get(1)?, row.try_get(2)?));
    }
    Ok(repos)
}

async fn unpack(
    bundle: &Path,
    hash: Sha256,
    dir: &Path,
    expected: &str,
    trunk: &str,
) -> Result<()> {
    // Consume exactly the verified bytes, including if the archive is changing.
    init(dir)?;
    let input = dir.join("input.bundle");
    tokio::fs::copy(bundle, &input).await?;
    if crate::recovery::archive::checksum(&input, None).await? != hash {
        return Err(invalid());
    }
    git(
        dir,
        &[
            "fetch",
            "--no-write-fetch-head",
            "./input.bundle",
            "refs/heads/*:refs/heads/*",
            "refs/tags/*:refs/tags/*",
        ],
        b"",
    )?;
    fs::remove_file(input)?;
    let trunk = format!("refs/heads/{trunk}");
    git(dir, &["symbolic-ref", "HEAD", &trunk], b"")?;
    // Git names each object by its content while it unpacks. Older commits of
    // other programs can break its stricter rules and are kept as they are.
    git(dir, &["fsck", "--connectivity-only"], b"")?;
    if refs(dir)? != expected {
        return Err(invalid());
    }
    Ok(())
}
