// SPDX-License-Identifier: AGPL-3.0-only
//! Large files that the owner gives to a job. The hub keeps them in the store of
//! this installation, and the payload names them. A worker fetches each one once
//! and keeps it for the next job that needs it.
use crate::{cli::Exit, database::Database, files, git, program::Failure};
use axum::{
    Json, Router,
    extract::{Path, State},
    http::{HeaderMap, StatusCode, header::AUTHORIZATION},
    routing::get,
};
use psys_fleet::{Error, hub::Hub, key::fresh_id, records::Job};
use psys_storage::{
    http_client,
    large_files::{
        Bucket, Reading, Sha256, StoreError,
        catalog::{About, Catalog, CatalogError, Holder, Kind},
        chunks,
        input::{InputCache, InputError, Staged},
        transfer::{self, Object, Transfers},
    },
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{BTreeSet, HashMap},
    fs::File,
    path::{self, PathBuf},
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};
use tokio_postgres::Config;

/// Where the files stand in the payload, beside the program.
pub const FIELD: &str = "files";
/// Where the router of the signed addresses stands.
const SIGNED: &str = "/inputs/bytes";
const MIME: &str = "application/octet-stream";
const TRIES: u32 = 3;
const ASK_LIMIT: Duration = Duration::from_secs(30);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Given {
    pub name: String,
    pub sha256: String,
    pub size: u64,
}

/// What one job gets, and the name under which the store keeps it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Inputs {
    holder: String,
    pub files: Vec<Given>,
}

fn failed(error: impl std::fmt::Display) -> Failure {
    Failure::new(Exit::Failed, error.to_string())
}

async fn open() -> Result<(Arc<Catalog>, Config, Database), Failure> {
    let (database, config) = git::database().await?;
    Ok((files::catalog(&config).await?, config, database))
}

impl Inputs {
    pub fn of(payload: &Value) -> Option<Self> {
        Self::deserialize(payload.get(FIELD)?).ok()
    }
}

/// The owner's side: what the hub holds in the store for its jobs.
///
/// The jobs and the store commit apart, also because the jobs can be in a file.
/// So the files are stored before the job and let go after it, and [`Self::check`]
/// settles what a crash left between the two.
pub struct Desk {
    /// Tells this hub from others that share the database.
    hub: String,
    /// Exists once a job had files. Shared from the first file to the job that
    /// names it, and held alone by a check.
    lock: PathBuf,
}

impl Desk {
    pub fn new(folder: &path::Path) -> Result<Self, Failure> {
        Ok(Self {
            hub: super::certificate(folder)?.pin().text().to_owned(),
            lock: folder.join("inputs.lock"),
        })
    }

    fn lock(&self) -> std::io::Result<File> {
        File::options().create(true).append(true).open(&self.lock)
    }

    fn holder<'a>(&'a self, id: &'a str) -> Holder<'a> {
        Holder {
            kind: Kind::Run,
            owner: &self.hub,
            id,
        }
    }

    /// Take the files as they are now, so that a later change cannot reach the job.
    /// Keep the lock until the job is assigned.
    pub async fn store(&self, paths: &[String]) -> Result<(Inputs, File), Failure> {
        let mut names = BTreeSet::new();
        let mut found = Vec::new();
        for path in paths {
            let wrong = |why: String| Failure::new(Exit::Usage, format!("{path}: {why}"));
            let name = path::Path::new(path).file_name();
            let name = name.and_then(|name| name.to_str());
            let name = name.ok_or_else(|| wrong("it names no file".into()))?;
            if !names.insert(name) {
                return Err(wrong("another file of the job has this name".into()));
            }
            let file = tokio::fs::File::open(path).await;
            let file = file.map_err(|error| wrong(error.to_string()))?;
            if !file.metadata().await?.is_file() {
                return Err(wrong("it is no file".into()));
            }
            found.push((name, file));
        }
        let (catalog, _, _database) = open().await?;
        let lock = self.lock()?;
        lock.lock_shared()?;
        let mut inputs = Inputs {
            holder: fresh_id("files").map_err(failed)?,
            files: Vec::new(),
        };
        for (name, file) in found {
            let about = About { mime: MIME, name };
            let mut bytes = chunks(file);
            let holder = self.holder(&inputs.holder);
            let (sha256, size) = match catalog.add(holder, about, &mut bytes).await {
                Ok(added) => added,
                Err(error) => {
                    let _ = catalog.keep(holder, &[]).await;
                    return Err(failed(format!("{name}: {error}")));
                }
            };
            inputs.files.push(Given {
                name: name.to_owned(),
                sha256: sha256.to_string(),
                size,
            });
        }
        Ok((inputs, lock))
    }

    /// Let go of them. The store removes what nothing else holds later.
    pub async fn release(&self, inputs: &Inputs) -> Result<(), Failure> {
        let (catalog, config, _database) = open().await?;
        for holder in self.holders(inputs) {
            catalog.keep(holder, &[]).await.map_err(failed)?;
        }
        // A hub without conversations and repositories has no other occasion.
        files::tidy(&config, &catalog).await;
        Ok(())
    }

    /// Jobs of earlier versions hold their files without the name of the hub.
    fn holders<'a>(&'a self, inputs: &'a Inputs) -> [Holder<'a>; 2] {
        let holder = self.holder(&inputs.holder);
        [
            holder,
            Holder {
                owner: "",
                ..holder
            },
        ]
    }

    /// Bring the store in step with the jobs: let go of files whose job never came
    /// to be or is forgotten, and take hold again of what an open job needs.
    pub async fn check(&self, hub: &Hub) -> Result<(), Failure> {
        let jobs = hub.jobs(false).await.map_err(failed)?;
        let needs = |job: &Job| Inputs::of(&job.work.payload).is_some();
        if !self.lock.exists() && !jobs.iter().any(needs) {
            return Ok(());
        }
        let lock = self.lock()?;
        if lock.try_lock().is_err() {
            // A job with files is on its way. The next start looks again.
            return Ok(());
        }
        let (catalog, config, _database) = open().await?;
        let (released, lost) = self.settle(hub, &catalog).await?;
        for (job, file) in lost {
            eprintln!(
                "psyche: job {job} needs {file}, which the store no longer has. \
                 Stop the job and assign it again with the file"
            );
        }
        if released {
            files::tidy(&config, &catalog).await;
        }
        Ok(())
    }

    /// Whether files were let go, and each open job with a file that is lost.
    async fn settle(
        &self,
        hub: &Hub,
        catalog: &Catalog,
    ) -> Result<(bool, Vec<(String, String)>), Failure> {
        let jobs = hub.jobs(true).await.map_err(failed)?;
        let jobs: Vec<_> = (jobs.iter())
            .filter_map(|job| Some((job, Inputs::of(&job.work.payload)?)))
            .collect();
        let named: BTreeSet<_> = jobs.iter().map(|(_, inputs)| &inputs.holder).collect();
        // A hold without the name of the hub could not be found once its job is gone.
        let old = catalog.holders(Kind::Run, "").await.map_err(failed)?;
        let old: BTreeSet<_> = old.into_iter().collect();
        for (_, inputs) in &jobs {
            if old.contains(&inputs.holder) {
                self.name(catalog, inputs).await?;
            }
        }
        let mut released = false;
        let holders = catalog.holders(Kind::Run, &self.hub).await;
        for id in holders.map_err(failed)? {
            if !named.contains(&id) {
                let holder = self.holder(&id);
                catalog.keep(holder, &[]).await.map_err(failed)?;
                released = true;
            }
        }
        let mut lost = Vec::new();
        for (job, inputs) in jobs.iter().filter(|(job, _)| job.open()) {
            let held = catalog.held(self.holder(&inputs.holder)).await;
            let held: HashMap<_, _> = held.map_err(failed)?.into_iter().collect();
            for file in &inputs.files {
                let sha256: Sha256 = file.sha256.parse().map_err(failed)?;
                if held.contains_key(&sha256) {
                    continue;
                }
                if !self.hold(catalog, inputs, file, sha256).await? {
                    lost.push((job.work.id.clone(), file.name.clone()));
                }
            }
        }
        Ok((released, lost))
    }

    /// Hold the files of an earlier version's job in the name of this hub.
    async fn name(&self, catalog: &Catalog, inputs: &Inputs) -> Result<(), Failure> {
        for file in &inputs.files {
            let sha256 = file.sha256.parse().map_err(failed)?;
            self.hold(catalog, inputs, file, sha256).await?;
        }
        let [_, old] = self.holders(inputs);
        catalog.keep(old, &[]).await.map_err(failed)?;
        Ok(())
    }

    /// Whether the store still has the file and now keeps it for the job.
    async fn hold(
        &self,
        catalog: &Catalog,
        inputs: &Inputs,
        file: &Given,
        sha256: Sha256,
    ) -> Result<bool, Failure> {
        let about = About {
            mime: MIME,
            name: &file.name,
        };
        let holder = self.holder(&inputs.holder);
        match catalog.record(holder, about, &[(sha256, file.size)]).await {
            Ok(()) => Ok(true),
            Err(CatalogError::Bytes(StoreError::Missing(_))) => Ok(false),
            Err(error) => Err(failed(error)),
        }
    }
}

struct Gate {
    hub: Arc<Hub>,
    transfers: Arc<Transfers>,
}

/// The hub's side: an address for each file, to the run that has to have it.
pub fn routes(hub: Arc<Hub>) -> Result<Router, Failure> {
    // The payload says what a job may read, so this needs no database.
    let store = Arc::new(files::store(&files::folder()?)?);
    let transfers = Arc::new(Transfers::fresh(store));
    let desk = Gate {
        hub,
        transfers: transfers.clone(),
    };
    Ok(Router::new()
        .route("/inputs/{sha256}", get(address))
        .with_state(Arc::new(desk))
        .nest(SIGNED, transfers.router()))
}

async fn address(
    State(desk): State<Arc<Gate>>,
    Path(wanted): Path<String>,
    headers: HeaderMap,
) -> Result<Json<String>, StatusCode> {
    let pass = headers.get(AUTHORIZATION);
    let pass = pass.and_then(|value| value.to_str().ok()?.strip_prefix("Bearer "));
    let job = match desk.hub.bearer(pass.unwrap_or_default()).await {
        Ok(job) => job,
        Err(Error::Refused(_)) => return Err(StatusCode::UNAUTHORIZED),
        Err(_) => return Err(StatusCode::SERVICE_UNAVAILABLE),
    };
    let inputs = Inputs::of(&job.work.payload);
    let given = inputs.and_then(|inputs| {
        let mut files = inputs.files.into_iter();
        files.find(|file| file.sha256 == wanted)
    });
    let given = given.ok_or(StatusCode::NOT_FOUND)?;
    let object = Object {
        bucket: Bucket::Files,
        sha256: given.sha256.parse().map_err(|_| StatusCode::NOT_FOUND)?,
        size: given.size,
        mime: MIME,
    };
    let transfers = desk.transfers.reached(&headers, SIGNED);
    let transfers = transfers.ok_or(StatusCode::BAD_REQUEST)?;
    Ok(Json(transfers.download(&object).url.into()))
}

/// The worker's side. The folder appears with the first file.
pub struct Cache {
    folder: PathBuf,
    limit: u64,
    open: Mutex<Option<InputCache>>,
}

/// A folder with a link to each file. They stay until this is dropped.
pub struct Brought {
    pub folder: tempfile::TempDir,
    _held: Vec<Staged>,
}

impl Cache {
    pub fn new(folder: PathBuf, limit: u64) -> Self {
        Self {
            folder,
            limit,
            open: Mutex::default(),
        }
    }

    fn open(&self) -> std::io::Result<InputCache> {
        let mut open = self.open.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(cache) = &*open {
            return Ok(cache.clone());
        }
        let cache = InputCache::open(self.folder.clone(), self.limit)?;
        Ok(open.insert(cache).clone())
    }

    /// Have every file of a job on this computer. `hub` is where the tunnel answers.
    pub async fn bring(&self, inputs: &Inputs, hub: &str, pass: &str) -> Result<Brought, String> {
        let cache = self.open().map_err(|error| {
            let folder = self.folder.display();
            format!("{folder}: {error}")
        })?;
        let folder = tempfile::tempdir().map_err(|error| error.to_string())?;
        let mut held = Vec::new();
        for file in &inputs.files {
            let wrong = |why: String| format!("{}: {why}", file.name);
            let plain = path::Path::new(&file.name).file_name();
            let sha256 = file.sha256.parse::<Sha256>();
            let (Some(name), Ok(sha256)) = (plain, sha256) else {
                return Err(wrong("the payload does not name a file".into()));
            };
            let mut tries = 1;
            let staged = loop {
                let open = || fetch(hub, pass, &sha256, file.size);
                match cache.stage_from(&sha256, file.size, open).await {
                    Ok(staged) => break staged,
                    Err(InputError::Full(_)) => {
                        let most = self.limit >> 30;
                        let why = format!("the input cache of {most} GiB has no room");
                        return Err(wrong(why));
                    }
                    Err(_) if tries < TRIES => {
                        tokio::time::sleep(Duration::from_secs(tries.into())).await;
                    }
                    Err(error) => return Err(wrong(error.to_string())),
                }
                tries += 1;
            };
            let linked = std::os::unix::fs::symlink(staged.path(), folder.path().join(name));
            linked.map_err(|error| wrong(error.to_string()))?;
            held.push(staged);
        }
        Ok(Brought {
            folder,
            _held: held,
        })
    }
}

async fn fetch(hub: &str, pass: &str, sha256: &Sha256, size: u64) -> Result<Reading, StoreError> {
    let refused = std::io::Error::other;
    let http = http_client::builder().no_proxy().timeout(ASK_LIMIT);
    let http = http.build().map_err(refused)?;
    let asked = http.get(format!("{hub}/inputs/{sha256}")).bearer_auth(pass);
    let answer = asked.send().await.map_err(refused)?;
    let answer = answer.error_for_status().map_err(refused)?;
    let address: String = answer.json().await.map_err(refused)?;
    let address = address.parse();
    let address = address.map_err(std::io::Error::other)?;
    transfer::open(address, sha256, size).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use psys_fleet::{
        records::{Command, Labels, NewJob, Policy},
        sqlite::SqliteLedger,
    };
    use psys_storage::large_files::{LargeFiles, catalog::pieces};
    use serde_json::json;

    /// The jobs are in a file and the files in PostgreSQL, so a crash can fall
    /// between the two.
    #[tokio::test]
    #[ignore = "requires PSYCHE_RECOVERY_TEST_URL for disposable local PostgreSQL 18"]
    async fn files_and_jobs_agree_again_after_a_crash_between_the_two() {
        let base = std::env::var("PSYCHE_RECOVERY_TEST_URL").unwrap();
        let name = format!("fleet_inputs_{}", std::process::id());
        let config = Database::config(&base).unwrap();
        let (admin, driver) = config.connect(tokio_postgres::NoTls).await.unwrap();
        tokio::spawn(driver);
        let sql = format!("CREATE DATABASE {name}");
        admin.batch_execute(&sql).await.unwrap();

        let home = tempfile::tempdir().unwrap();
        let bytes = Arc::new(LargeFiles::built_in(home.path().join("data")));
        let mut config = Database::config(&base).unwrap();
        config.dbname(&name);
        let catalog = Catalog::open(config, bytes).await.unwrap();
        let ledger = SqliteLedger::open(&home.path().join("hub.db")).unwrap();
        let hub = Hub::new(Arc::new(ledger), Policy::default());
        let desk = Desk::new(home.path()).unwrap();

        let inputs = |holder: &str, sha256: &Sha256| Inputs {
            holder: holder.into(),
            files: vec![Given {
                name: "film".into(),
                sha256: sha256.to_string(),
                size: 4,
            }],
        };
        let assign = async |id: &str, inputs: &Inputs| {
            let work = NewJob {
                id: id.into(),
                payload: json!({FIELD: inputs}),
                needs: Labels::new(),
                node: None,
                outward: false,
            };
            hub.assign(work).await.unwrap();
        };
        let add = async |holder: Holder<'_>, text: &'static [u8]| {
            let mut bytes = pieces(text.into());
            let about = About::default();
            catalog.add(holder, about, &mut bytes).await.unwrap().0
        };
        // Stored, and the crash came before the job.
        add(desk.holder("never"), b"lone").await;
        // Another hub in the same database is not ours to judge.
        let other = Holder {
            owner: "other",
            ..desk.holder("foreign")
        };
        add(other, b"else").await;
        // A job whose files were let go, one of an earlier version, and a lost one.
        let film = add(desk.holder("dropped"), b"film").await;
        catalog.keep(desk.holder("dropped"), &[]).await.unwrap();
        assign("dropped", &inputs("dropped", &film)).await;
        let old = Holder {
            owner: "",
            ..desk.holder("old")
        };
        add(old, b"film").await;
        assign("old", &inputs("old", &film)).await;
        assign("lost", &inputs("lost", &"0".repeat(64).parse().unwrap())).await;

        let lost = vec![("lost".to_owned(), "film".to_owned())];
        let first = desk.settle(&hub, &catalog).await.unwrap();
        assert_eq!(first, (true, lost.clone()));
        let again = desk.settle(&hub, &catalog).await.unwrap();
        assert_eq!(again, (false, lost));
        let held = async |holder| catalog.held(holder).await.unwrap().len();
        assert_eq!(held(desk.holder("never")).await, 0);
        assert_eq!(held(other).await, 1);
        assert_eq!(held(desk.holder("dropped")).await, 1);
        assert_eq!(held(old).await, 0);
        assert_eq!(held(desk.holder("old")).await, 1);

        // Forgotten, and the crash came before the files were let go.
        for job in ["dropped", "old"] {
            hub.stop(job).await.unwrap();
            let forget = Command::Forget { job: job.into() };
            hub.command(forget).await.unwrap();
            assert!(desk.settle(&hub, &catalog).await.unwrap().0);
            assert_eq!(held(desk.holder(job)).await, 0);
        }

        drop(catalog);
        let sql = format!("DROP DATABASE {name} WITH (FORCE)");
        admin.batch_execute(&sql).await.unwrap();
    }
}
