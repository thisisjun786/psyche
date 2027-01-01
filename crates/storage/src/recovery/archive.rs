// SPDX-License-Identifier: AGPL-3.0-only
use super::{Error, Plan, Result, Role, Sha256, digest, ledger::Seal};
use crate::large_files::{Bucket, BuiltIn, LargeFiles, LargeFilesError};
use futures_util::{Stream, stream};
use sha2::Digest;
use std::{
    collections::{BTreeMap, HashSet},
    io,
    path::Path,
};
use tokio::{
    fs::{self, File},
    io::{AsyncReadExt, AsyncWriteExt},
};
use tokio_postgres::Transaction;
use uuid::Uuid;

const SNAPSHOT_VERSION: u32 = 2;

pub(super) struct Part {
    pub name: String,
    pub schema: Sha256,
    pub data: Sha256,
    pub rows: Sha256,
    pub sequences: Vec<(i64, bool)>,
}
type Objects = BTreeMap<String, u64>;
pub(super) struct Manifest {
    pub hash: Sha256,
    pub sessions: Option<Vec<u8>>,
    pub tables: Vec<Part>,
    pub objects: Objects,
    pub bundles: crate::forge::backup::Bundles,
}

impl Manifest {
    pub fn has_any(&self, names: &[&str]) -> bool {
        self.tables.iter().any(|t| names.contains(&t.name.as_str()))
    }
}

async fn sync_directory(folder: &Path) -> Result<()> {
    // The directory entry must survive even when no blob transfer ran.
    File::open(folder).await?.sync_all().await?;
    File::open(folder.join("..")).await?.sync_all().await?;
    Ok(())
}

fn object(key: &str) -> Result<(Bucket, Sha256)> {
    let bad = || Error::Mismatch("file address".into());
    let (folder, hash) = key.split_once('/').ok_or_else(bad)?;
    Ok((
        Bucket::of_folder(folder).ok_or_else(bad)?,
        hash.parse().map_err(|_| bad())?,
    ))
}

fn chunks(file: File) -> impl Stream<Item = io::Result<Vec<u8>>> {
    stream::try_unfold(file, |mut f| async move {
        let mut buf = vec![0; 64 * 1024];
        let n = f.read(&mut buf).await?;
        buf.truncate(n);
        Ok((n != 0).then_some((buf, f)))
    })
}

async fn transfer(src: &LargeFiles, dest: &BuiltIn, key: &str, size: u64) -> Result<()> {
    let (bucket, hash) = object(key)?;
    if let Some(local) = src.streamed() {
        let (file, len) = local
            .open(bucket, &hash)
            .await?
            .ok_or_else(|| Error::Mismatch(key.to_owned()))?;
        if len != size {
            return Err(Error::Mismatch(key.to_owned()));
        }
        let bytes = chunks(file);
        tokio::pin!(bytes);
        dest.take(bucket, &hash, size, &mut bytes).await?;
    } else {
        let url = src
            .download(bucket, &hash)
            .ok_or_else(|| Error::Mismatch(key.to_owned()))?;
        let response = crate::http_client::new()
            .get(url)
            .send()
            .await
            .and_then(|r| r.error_for_status())
            .map_err(LargeFilesError::from)?;
        dest.take(bucket, &hash, size, &mut response.bytes_stream())
            .await?;
    }
    Ok(())
}

async fn check(path: &Path, hash: Sha256, size: Option<u64>) -> Result<()> {
    if checksum(path, size).await? != hash {
        return Err(Error::Mismatch(path.display().to_string()));
    }
    Ok(())
}

pub(crate) async fn checksum(path: &Path, size: Option<u64>) -> Result<Sha256> {
    let bad = || Error::Mismatch(path.display().to_string());
    if !fs::symlink_metadata(path)
        .await
        .map_err(|_| bad())?
        .is_file()
    {
        return Err(bad());
    }
    let mut file = File::open(path).await?;
    let mut sum = sha2::Sha256::new();
    let mut buf = vec![0; 64 * 1024];
    let mut len = 0;
    loop {
        let n = file.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        sum.update(&buf[..n]);
        len += n as u64;
    }
    if size.is_some_and(|s| s != len) {
        return Err(bad());
    }
    Ok(Sha256(sum.finalize().into()))
}

impl Plan {
    pub(super) async fn objects(&self, tx: &Transaction<'_>) -> Result<Objects> {
        let mut objects = Objects::new();
        for t in &self.tables {
            let sql = if t.role == Some(Role::Files) {
                format!("SELECT DISTINCT bucket,sha256,size FROM {}", t.name)
            } else if t.name == super::CAPTURE[0] {
                format!(
                    "SELECT DISTINCT 'files',f->>'sha256',(f->>'size')::bigint
                     FROM {},jsonb_array_elements(files) f",
                    t.name
                )
            } else if t.name == super::INGEST[4] {
                format!(
                    "SELECT DISTINCT 'files',sha256,size FROM {} WHERE sha256 IS NOT NULL",
                    t.name
                )
            } else {
                continue;
            };
            for row in tx.query(&*sql, &[]).await? {
                let (bucket, hash, len): (&str, &str, i64) =
                    (row.try_get(0)?, row.try_get(1)?, row.try_get(2)?);
                let key = format!("{bucket}/{hash}");
                let (_, sha) = object(&key)?;
                if hash != sha.to_string()
                    || len < 0
                    || objects
                        .insert(key.clone(), len as u64)
                        .is_some_and(|old| old != len as u64)
                {
                    return Err(Error::Mismatch(key));
                }
            }
        }
        Ok(objects)
    }

    pub(super) async fn write(
        &self,
        tx: &Transaction<'_>,
        files: &LargeFiles,
        set: &Path,
        id: Uuid,
        sessions: Option<&[u8]>,
    ) -> Result<Seal> {
        let bound = tx
            .query_opt("SELECT ledger FROM psyche_seat.recovery", &[])
            .await?;
        if !bound.is_some_and(|row| row.get::<_, Uuid>(0) == id) {
            return Err(Error::Ledger);
        }
        super::postgres::check_records(tx).await?;
        fs::create_dir(set).await?;
        let target = LargeFiles::built_in(set.to_owned());
        let mut manifest = format!("psyche-backup-v{SNAPSHOT_VERSION}\n");
        if let Some(id) = &self.set_id {
            manifest.push_str(&format!("set\t{id}\n"));
        }
        for t in &self.tables {
            let schema = t.schema(tx).await?;
            let (hash, rows) = t.export(tx, set).await?;
            manifest.push_str(&format!(
                "{}\t{:?}\t{schema}\t{hash}\t{rows}",
                t.name, t.role
            ));
            for (value, called) in t.positions(tx).await? {
                manifest.push_str(&format!("\t{value}:{called}"));
            }
            manifest.push('\n');
        }
        for (key, len) in self.objects(tx).await? {
            transfer(files, target.streamed().unwrap(), &key, len).await?;
            manifest.push_str(&format!("{key}\t{len}\n"));
        }
        self.check_binding(tx, sessions).await?;
        if let Some(bytes) = sessions {
            let mut part = File::create_new(set.join("sessions")).await?;
            part.write_all(bytes).await?;
            part.flush().await?;
            part.sync_all().await?;
            manifest.push_str(&format!("sessions\t{}\n", digest(bytes)));
        }
        self.capture_git(tx, set, id, &mut manifest).await?;
        let mut file = File::create_new(set.join("manifest")).await?;
        file.write_all(manifest.as_bytes()).await?;
        file.flush().await?;
        file.sync_all().await?;
        sync_directory(set).await?;
        let cursors = tx
            .query(
                "SELECT name,last_record FROM psyche_seat.seats WHERE last_record>0",
                &[],
            )
            .await?
            .into_iter()
            .map(|r| (r.get(0), r.get(1)))
            .collect();
        Ok(Seal {
            hash: digest(manifest.as_bytes()),
            cursors,
        })
    }

    pub(super) async fn inspect(
        &self,
        set: &Path,
        seals: &HashSet<Sha256>,
        match_registration: bool,
    ) -> Result<Manifest> {
        let bad = || Error::Mismatch("manifest".into());
        let manifest = fs::read_to_string(set.join("manifest"))
            .await
            .map_err(|_| bad())?;
        if !seals.contains(&digest(manifest.as_bytes())) {
            return Err(bad());
        }
        let mut lines = manifest.lines().peekable();
        let version = lines
            .next()
            .and_then(|line| line.strip_prefix("psyche-backup-v"))
            .ok_or_else(bad)?;
        let found = version.parse::<u32>().map_err(|_| bad())?;
        if version != found.to_string() {
            return Err(bad());
        }
        if found != SNAPSHOT_VERSION {
            return Err(Error::Mismatch(format!(
                "unsupported snapshot version {found}, expected {SNAPSHOT_VERSION}"
            )));
        }
        if let Some(id) = &self.set_id
            && lines.next() != Some(format!("set\t{id}").as_str())
        {
            return Err(Error::Mismatch("backup time".into()));
        }
        let mut tables = Vec::new();
        let mut table_files = HashSet::new();
        while lines
            .peek()
            .is_some_and(|line| line.split('\t').count() >= 5)
        {
            let line = lines.next().ok_or_else(bad)?;
            let fields: Vec<_> = line.split('\t').collect();
            let [name, role, schema, data, rows, positions @ ..] = fields.as_slice() else {
                return Err(bad());
            };
            // Rotation checks each sealed inventory even after a product adds
            // tables. Import also matches the target's trusted registry.
            if match_registration {
                let expected = if let Some(t) = self.tables.get(tables.len()) {
                    if *name != t.name {
                        return Err(Error::Registration);
                    }
                    t.role
                } else if super::optional(name)
                    || (self.forge.is_some() && super::FORGE.contains(name))
                {
                    None
                } else {
                    if !crate::products::relation(name) {
                        return Err(Error::Registration);
                    }
                    Some(Role::Derived)
                };
                if *role != format!("{expected:?}") {
                    return Err(Error::Registration);
                }
            }
            if !name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'.'))
            {
                return Err(bad());
            }
            let path = set.join(format!("{name}.copy"));
            let part = Part {
                name: name.to_string(),
                schema: schema.parse().map_err(|_| bad())?,
                data: data.parse().map_err(|_| bad())?,
                rows: rows.parse().map_err(|_| bad())?,
                sequences: positions
                    .iter()
                    .map(|position| {
                        let (value, called) = position.split_once(':').ok_or_else(bad)?;
                        Ok((
                            value.parse().map_err(|_| bad())?,
                            called.parse().map_err(|_| bad())?,
                        ))
                    })
                    .collect::<Result<_>>()?,
            };
            check(&path, part.data, None).await?;
            if !table_files.insert(path) {
                return Err(bad());
            }
            tables.push(part);
        }
        if match_registration && tables.len() < self.tables.len() {
            return Err(Error::Registration);
        }
        let mut objects = Objects::new();
        let mut bundles = crate::forge::backup::Bundles::new();
        let mut sessions = None;
        for line in lines {
            let (key, len) = line.split_once('\t').ok_or_else(bad)?;
            if key == "sessions" {
                let path = set.join(key);
                let hash = len.parse().map_err(|_| bad())?;
                if sessions.is_some()
                    || !fs::symlink_metadata(&path).await.is_ok_and(|m| m.is_file())
                {
                    return Err(Error::Mismatch(key.into()));
                }
                let bytes = fs::read(&path).await?;
                if digest(&bytes) != hash {
                    return Err(Error::Mismatch(key.into()));
                }
                table_files.insert(path);
                sessions = Some(bytes);
                continue;
            }
            if let Some(id) = key.strip_prefix("git/") {
                let id = uuid::Uuid::parse_str(id).map_err(|_| bad())?;
                let hash = len.parse().map_err(|_| bad())?;
                if self.forge.is_none() || bundles.insert(id, hash).is_some() {
                    return Err(bad());
                }
                check(&set.join(key), hash, None).await?;
                continue;
            }
            let (_, hash) = object(key)?;
            let size = len.parse().map_err(|_| bad())?;
            check(&set.join(key), hash, Some(size)).await?;
            objects.insert(key.to_owned(), size);
        }
        if self.set_id.is_some() {
            // Retention may only remove files owned by this exact backup.
            // Check directory entries too, including symlinks and extra files.
            let mut expected = table_files;
            expected.insert(set.join("manifest"));
            expected.extend(objects.keys().map(|key| set.join(key)));
            expected.extend(
                bundles
                    .keys()
                    .map(|key| set.join("git").join(key.to_string())),
            );
            let mut folders = vec![set.to_owned()];
            while let Some(folder) = folders.pop() {
                let mut entries = fs::read_dir(&folder).await?;
                while let Some(entry) = entries.next_entry().await? {
                    let kind = entry.file_type().await?;
                    if kind.is_dir()
                        && folder == set
                        && matches!(
                            entry.file_name().to_str(),
                            Some("git" | "files" | "brain" | "partial")
                        )
                    {
                        folders.push(entry.path());
                    } else if !kind.is_file() || !expected.remove(&entry.path()) {
                        return Err(Error::Mismatch(entry.path().display().to_string()));
                    }
                }
            }
            if !expected.is_empty() {
                return Err(bad());
            }
        }
        Ok(Manifest {
            sessions,
            hash: digest(manifest.as_bytes()),
            tables,
            objects,
            bundles,
        })
    }

    pub(super) async fn restore_files(
        &self,
        tx: &Transaction<'_>,
        set: &Path,
        dest: &Path,
    ) -> Result<()> {
        let source = LargeFiles::built_in(set.to_owned());
        let target = LargeFiles::built_in(dest.to_owned());
        fs::create_dir(dest).await?;
        // Only still-reachable objects leave the archive. BuiltIn::take verifies
        // length and hash again while streaming and fsyncs before publication.
        for (key, len) in self.objects(tx).await? {
            transfer(&source, target.streamed().unwrap(), &key, len).await?;
        }
        sync_directory(dest).await
    }
}

#[tokio::test]
async fn only_authenticated_manifests_report_unsupported_versions() {
    let dir = std::env::temp_dir().join(Uuid::new_v4().to_string());
    fs::create_dir(&dir).await.unwrap();
    let log = super::Ledger::create(&dir).unwrap();
    let plan = Plan {
        set_id: None,
        tables: Vec::new(),
        forge: None,
        sessions: None,
    };
    for version in [1, 3] {
        let header = format!("psyche-backup-v{version}\n");
        fs::write(dir.join("manifest"), &header).await.unwrap();
        assert!(
            matches!(plan.verify(&dir, &log).await, Err(Error::Mismatch(s)) if s == "manifest")
        );
        log.lock()
            .unwrap()
            .seal(Seal {
                hash: digest(header.as_bytes()),
                cursors: vec![],
            })
            .unwrap();
        let err = plan.verify(&dir, &log).await.unwrap_err();
        assert!(
            err.to_string().contains(&format!(
                "unsupported snapshot version {version}, expected 2"
            )),
            "{err}"
        );
    }
    fs::remove_dir_all(dir).await.unwrap();
}
