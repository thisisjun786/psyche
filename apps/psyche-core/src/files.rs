// SPDX-License-Identifier: AGPL-3.0-only
//! Where this installation keeps its large files. They are next to the session
//! folder or in the S3-compatible store that the environment names, and
//! PostgreSQL records who holds them. Without PostgreSQL each original stays
//! beside the journals of its owner.
use crate::{cli::Exit, program::Failure};
use psys_ledger_pg::files::Originals;
use psys_storage::{
    large_files::{Address, LargeFiles, catalog::Catalog},
    recovery::{Error, Plan},
};
use std::{
    env,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio_postgres::{Config, NoTls};

const ADDRESS: &str = "PSYCHE_LARGE_FILES";
const REGION: &str = "PSYCHE_LARGE_FILES_REGION";
const KEY: &str = "PSYCHE_LARGE_FILES_KEY_ID";
const SECRET: &str = "PSYCHE_LARGE_FILES_SECRET";

/// The store that the environment names, or the folders `files` and `brain` in
/// `data`. Nothing is written yet.
///
/// # Errors
/// An address without its credentials, or one that is no bucket.
pub fn store(data: &Path) -> Result<LargeFiles, Failure> {
    from(data, |name| env::var(name).ok().filter(|v| !v.is_empty()))
}

fn from(data: &Path, lookup: impl Fn(&str) -> Option<String>) -> Result<LargeFiles, Failure> {
    let Some(address) = lookup(ADDRESS) else {
        // The store makes its folders last one by one, up to the root.
        let data = std::path::absolute(data)
            .map_err(|_| Failure::new(Exit::Config, "cannot find the folder of large files"))?;
        return Ok(LargeFiles::built_in(data));
    };
    let address = Address::parse(&address).filter(Address::is_http);
    match (address, lookup(KEY), lookup(SECRET)) {
        (Some(address), Some(key), Some(secret)) => {
            let region = lookup(REGION).unwrap_or_else(|| "us-east-1".into());
            Ok(LargeFiles::new(address, &region, key, secret))
        }
        _ => Err(Failure::new(
            Exit::Config,
            format!(
                "{ADDRESS} must be the http(s) address of a bucket and needs {KEY} and {SECRET}"
            ),
        )),
    }
}

/// Backups look for large files in the `data` folder of `PSYCHE_RECOVERY`, and
/// that holds the session folder as `sessions`.
fn data(sessions: &Path, recovery: Option<PathBuf>) -> PathBuf {
    recovery.unwrap_or_else(|| {
        let parent = sessions.parent().filter(|_| sessions.ends_with("sessions"));
        parent.unwrap_or(sessions).to_owned()
    })
}

/// Where the large files of everything but conversations stand. It is the same
/// place, so that a file which comes in by two ways is there once.
pub(crate) fn folder() -> Result<PathBuf, Failure> {
    match crate::git::recovery()? {
        Some(set) => Ok(set.data),
        None => crate::git::home(),
    }
}

/// The store of this installation and the records of who holds what.
pub(crate) async fn catalog(config: &Config) -> Result<Arc<Catalog>, Failure> {
    let files = Arc::new(store(&folder()?)?);
    let catalog = Catalog::open(config.clone(), files).await;
    let catalog =
        catalog.map_err(|error| Failure::new(Exit::Failed, format!("large files: {error}")))?;
    Ok(Arc::new(catalog))
}

/// Remove what nobody has held for a week. With backups, each of them does that.
pub(crate) async fn tidy(config: &Config, catalog: &Catalog) {
    if crate::git::recovery().is_ok_and(|set| set.is_none()) {
        // The next one tries again.
        let _ = collect(config, catalog).await;
    }
}

/// The large files of this session folder. With backups the operator names where they are.
pub(crate) fn beside(sessions: &Path, recovery: Option<PathBuf>) -> Result<LargeFiles, Failure> {
    store(&data(sessions, recovery))
}

/// The originals of every conversation of one journal. Without `scheduled` backups this also
/// collects what nothing names any more.
pub(crate) async fn originals(
    config: Config,
    journal: &str,
    files: Arc<LargeFiles>,
    scheduled: bool,
) -> Result<Arc<Originals>, Failure> {
    let refused = |_| {
        Failure::new(
            Exit::Session,
            "cannot open the records of large files; check the PostgreSQL engine storage",
        )
    };
    let opening =
        tokio::time::timeout(Duration::from_secs(8), Catalog::open(config.clone(), files));
    let catalog = Arc::new(
        opening
            .await
            .map_err(|_| refused(()))?
            .map_err(|_| refused(()))?,
    );
    if !scheduled {
        // With backups, each of them collects.
        let catalog = Arc::clone(&catalog);
        tokio::spawn(async move {
            // The next opening tries again.
            let _ = collect(&config, &catalog).await;
        });
    }
    Ok(Arc::new(Originals::new(catalog, journal)))
}

async fn collect(config: &Config, catalog: &Catalog) -> Result<usize, Error> {
    let (mut db, driver) = config.connect(NoTls).await?;
    tokio::spawn(driver);
    Plan::new(&[])?.collect(&mut db, catalog).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_external_store_needs_a_bucket_and_both_credentials() {
        let open = |set: &[(&str, &str)]| {
            from(Path::new("/data"), |name| {
                let found = set.iter().find(|(key, _)| *key == name);
                found.map(|(_, value)| (*value).to_owned())
            })
        };
        assert!(open(&[]).unwrap().streamed().is_some());
        let all = [
            (ADDRESS, "https://store.example.com/files"),
            (KEY, "id"),
            (SECRET, "secret"),
        ];
        assert!(open(&all).unwrap().streamed().is_none());
        for missing in 1..3 {
            let mut some = all.to_vec();
            some.remove(missing);
            assert!(open(&some).is_err(), "{some:?}");
        }
        for address in [
            "files",
            "ftp://store.example.com/files",
            "https://store.example.com",
        ] {
            assert!(
                open(&[(ADDRESS, address), all[1], all[2]]).is_err(),
                "{address}"
            );
        }
    }

    #[tokio::test]
    async fn a_session_folder_named_from_here_takes_large_files() {
        let here = env::current_dir().unwrap();
        let folder = tempfile::tempdir_in(&here).unwrap();
        let name = Path::new(folder.path().file_name().unwrap());
        for sessions in [name.to_owned(), name.join("sessions")] {
            let files = from(&data(&sessions, None), |_| None).unwrap();
            let mut bytes = psys_storage::large_files::catalog::pieces(b"film"[..].into());
            let bucket = psys_storage::large_files::Bucket::Files;
            files.add(bucket, &mut bytes).await.unwrap();
        }
    }

    #[test]
    fn large_files_stand_where_a_backup_looks_for_them() {
        let at = |sessions: &str, recovery: Option<&str>| {
            data(Path::new(sessions), recovery.map(PathBuf::from))
        };
        assert_eq!(at("/srv/sessions", None), Path::new("/srv"));
        assert_eq!(at("/tmp/talks", None), Path::new("/tmp/talks"));
        assert_eq!(at("/srv/sessions", Some("/data")), Path::new("/data"));
    }
}
