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
use psys_fleet::{Error, hub::Hub, key::fresh_id};
use psys_storage::{
    http_client,
    large_files::{
        Bucket, Reading, Sha256, StoreError,
        catalog::{About, Catalog, Holder, Kind},
        chunks,
        input::{InputCache, InputError, Staged},
        transfer::{self, Object, Transfers},
    },
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::BTreeSet,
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

    fn holder(&self) -> Holder<'_> {
        Holder {
            kind: Kind::Run,
            owner: "",
            id: &self.holder,
        }
    }

    /// Take the files as they are now, so that a later change cannot reach the job.
    pub async fn store(paths: &[String]) -> Result<Self, Failure> {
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
        let mut inputs = Self {
            holder: fresh_id("files").map_err(failed)?,
            files: Vec::new(),
        };
        for (name, file) in found {
            let about = About { mime: MIME, name };
            let mut bytes = chunks(file);
            let added = catalog.add(inputs.holder(), about, &mut bytes).await;
            let (sha256, size) = match added {
                Ok(added) => added,
                Err(error) => {
                    // What nobody lets go of stays for good.
                    let _ = catalog.keep(inputs.holder(), &[]).await;
                    return Err(failed(format!("{name}: {error}")));
                }
            };
            inputs.files.push(Given {
                name: name.to_owned(),
                sha256: sha256.to_string(),
                size,
            });
        }
        Ok(inputs)
    }

    /// Let go of them. The store removes what nothing else holds later.
    pub async fn release(&self) -> Result<(), Failure> {
        let (catalog, config, _database) = open().await?;
        let released = catalog.keep(self.holder(), &[]).await;
        released.map_err(failed)?;
        // A hub without conversations and repositories has no other occasion.
        files::tidy(&config, &catalog).await;
        Ok(())
    }
}

struct Desk {
    hub: Arc<Hub>,
    transfers: Arc<Transfers>,
}

/// The hub's side: an address for each file, to the run that has to have it.
pub fn routes(hub: Arc<Hub>) -> Result<Router, Failure> {
    // The payload says what a job may read, so this needs no database.
    let store = Arc::new(files::store(&files::folder()?)?);
    let transfers = Arc::new(Transfers::fresh(store));
    let desk = Desk {
        hub,
        transfers: transfers.clone(),
    };
    Ok(Router::new()
        .route("/inputs/{sha256}", get(address))
        .with_state(Arc::new(desk))
        .nest(SIGNED, transfers.router()))
}

async fn address(
    State(desk): State<Arc<Desk>>,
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
