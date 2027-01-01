// SPDX-License-Identifier: AGPL-3.0-only
//! The batch interface of Git LFS, for its own client and for [`Hub`]. It says
//! where to send or read the bytes behind pointers. The bytes themselves go
//! straight between the client and the store, at a signed address.
#![expect(
    clippy::result_large_err,
    reason = "a refusal is the answer itself, made once for a request"
)]
use super::{Error, ForgeError, Result, invalid, large::Large, pointer::Pointer, serving::App};
use crate::large_files::{
    Bucket, LARGEST, LargeFilesError, Reading, Sha256, StoreError,
    transfer::{self, LIFE, Object, Signed, Transfers},
};
use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, sync::Arc, time::Duration};
use url::Url;

/// Where the router of the signed addresses stands.
pub(super) const SIGNED: &str = "/large-files";
const KIND: &str = "application/vnd.git-lfs+json";
const ASK_LIMIT: Duration = Duration::from_secs(60);

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Operation {
    Download,
    Upload,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Batch {
    operation: Operation,
    /// How the client can move bytes. Everyone knows `basic`, also unsaid.
    #[serde(default)]
    transfers: Vec<String>,
    objects: Vec<Wanted>,
}

#[derive(Serialize, Deserialize)]
struct Wanted {
    oid: String,
    size: u64,
}

#[derive(Serialize, Deserialize)]
struct Answer {
    transfer: String,
    objects: Vec<Found>,
}

#[derive(Serialize, Deserialize)]
struct Found {
    oid: String,
    size: u64,
    /// The address needs no sign-in.
    authenticated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    actions: Option<Actions>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    error: Option<Refused>,
}

#[derive(Default, Serialize, Deserialize)]
struct Actions {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    download: Option<Action>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    upload: Option<Action>,
}

#[derive(Serialize, Deserialize)]
struct Action {
    href: String,
    #[serde(default)]
    header: BTreeMap<String, String>,
    expires_in: u64,
}

#[derive(Serialize, Deserialize)]
struct Refused {
    code: u16,
    message: String,
}

impl Action {
    fn address(&self) -> std::result::Result<Url, LargeFilesError> {
        let unreadable = |_| LargeFilesError::Parse("it is no address");
        self.href.parse().map_err(unreadable)
    }
}

impl From<Signed> for Action {
    fn from(signed: Signed) -> Self {
        let header = signed.headers.into_iter();
        Self {
            href: signed.url.into(),
            header: header.map(|(name, value)| (name.into(), value)).collect(),
            expires_in: LIFE,
        }
    }
}

/// What one object needs. Only what this repository holds can be read through
/// it, and only that need not be sent again.
fn one(
    operation: Operation,
    wanted: Wanted,
    held: &std::collections::HashMap<Sha256, u64>,
    transfers: &Transfers,
) -> Found {
    let Wanted { oid, size } = wanted;
    let found = |actions, error| Found {
        oid: oid.clone(),
        size,
        authenticated: true,
        actions,
        error,
    };
    let refused = |code, message: &str| {
        let message = message.into();
        found(None, Some(Refused { code, message }))
    };
    let Ok(sha256) = oid.parse::<Sha256>() else {
        return refused(422, "the name is not a sha256");
    };
    let object = Object {
        bucket: Bucket::Files,
        sha256,
        size,
        mime: "application/octet-stream",
    };
    let mut actions = Actions::default();
    match (operation, held.get(&sha256)) {
        (_, Some(kept)) if *kept != size => return refused(422, "the file has another size"),
        (Operation::Download, Some(_)) => {
            actions.download = Some(transfers.download(&object).into());
        }
        (Operation::Download, None) => return refused(404, "the repository has no such file"),
        (Operation::Upload, Some(_)) => return found(None, None),
        (Operation::Upload, None) if size > LARGEST => {
            return refused(422, "a file holds at most 5 GiB");
        }
        (Operation::Upload, None) => actions.upload = Some(transfers.upload(&object).into()),
    }
    found(Some(actions), None)
}

pub(super) async fn batch(
    State(app): State<App>,
    Path(repo): Path<String>,
    headers: HeaderMap,
    Json(batch): Json<Batch>,
) -> std::result::Result<Response, Response> {
    let (_, repo) = app.reader(&headers, &repo).await?;
    let refuse = |why: &str| ForgeError::Invalid(why.into()).into_response();
    let answer = async {
        let db = app.service.connect().await?;
        app.service.forge.repository(&db, &repo).await?;
        let large = app.service.forge.large.as_ref().ok_or_else(invalid)?;
        let held = large.catalog.held(Large::holder(&repo)).await;
        Ok::<_, ForgeError>(held.map_err(Error::from)?)
    };
    let held = answer.await.map_err(IntoResponse::into_response)?;
    if !batch.transfers.is_empty() && !batch.transfers.iter().any(|way| way == "basic") {
        return Err(refuse("this server only knows basic transfers"));
    }
    let transfers = app.transfers.as_ref();
    let transfers = transfers.and_then(|transfers| transfers.reached(&headers, SIGNED));
    let transfers = transfers.ok_or_else(|| refuse("the request names no host"))?;
    let objects = batch.objects.into_iter();
    let objects = objects.map(|wanted| one(batch.operation, wanted, &held, &transfers));
    let answer = Answer {
        transfer: "basic".into(),
        objects: objects.collect(),
    };
    Ok(([(header::CONTENT_TYPE, KIND)], Json(answer)).into_response())
}

/// The large files of one repository on another computer, for a job that has a
/// pass for it.
pub struct Hub {
    http: reqwest::Client,
    repository: Url,
    pass: String,
}

impl Hub {
    /// `repository` is its address for Git, such as `http://127.0.0.1:7435/git/app.git`.
    #[must_use]
    pub fn new(repository: Url, pass: String) -> Self {
        let http = transfer::client(&repository).build();
        Self {
            http: http.expect("a client with a time limit builds"),
            repository,
            pass,
        }
    }

    async fn ask(
        &self,
        operation: Operation,
        pointer: &Pointer,
    ) -> std::result::Result<Actions, StoreError> {
        let mut url = self.repository.clone();
        if let Ok(mut path) = url.path_segments_mut() {
            path.extend(["info", "lfs", "objects", "batch"]);
        }
        let objects = vec![Wanted {
            oid: pointer.sha256.clone(),
            size: pointer.size,
        }];
        let batch = Batch {
            operation,
            transfers: Vec::new(),
            objects,
        };
        let asked = self.http.post(url).bearer_auth(&self.pass).json(&batch);
        let answer = asked.timeout(ASK_LIMIT).send().await;
        let answer = answer.map_err(LargeFilesError::from)?;
        if answer.status() != StatusCode::OK {
            return Err(LargeFilesError::Status(answer.status()).into());
        }
        let unreadable = |_| LargeFilesError::Parse("it is no answer to a batch");
        let answer: Answer = answer.json().await.map_err(unreadable)?;
        let found = answer.objects.into_iter().next();
        let found = found.ok_or(LargeFilesError::Parse("it names no file"))?;
        match found.error {
            Some(Refused { code: 404, .. }) => {
                let sha256 = pointer.sha256.parse();
                let sha256 = sha256.map_err(|_| LargeFilesError::Parse("it names no sha256"))?;
                Err(StoreError::Missing(sha256))
            }
            Some(Refused { code, .. }) => {
                let status = StatusCode::from_u16(code).unwrap_or(StatusCode::BAD_REQUEST);
                Err(LargeFilesError::Status(status).into())
            }
            None => Ok(found.actions.unwrap_or_default()),
        }
    }

    pub(super) async fn open(&self, pointer: &Pointer) -> std::result::Result<Reading, StoreError> {
        let actions = self.ask(Operation::Download, pointer).await?;
        let address = actions
            .download
            .ok_or(LargeFilesError::Parse("no address"))?;
        let sha256 = pointer.sha256.parse();
        let sha256 = sha256.map_err(|_| LargeFilesError::Parse("no sha256"))?;
        transfer::open(address.address()?, &sha256, pointer.size).await
    }

    /// Send the file that `pointer` stands for, unless the repository has it.
    pub(super) async fn send(&self, pointer: &Pointer, from: &std::path::Path) -> Result<()> {
        let asked = self.ask(Operation::Upload, pointer).await;
        let actions = asked.map_err(|error| match error {
            StoreError::Store(error) => error.into(),
            other => Error::Mismatch(other.to_string()),
        })?;
        let Some(to) = actions.upload else {
            return Ok(());
        };
        let file = tokio::fs::File::open(from).await?;
        transfer::send(to.address()?, to.header, file, pointer.size).await?;
        Ok(())
    }
}

pub(super) fn transfers(large: &Large) -> Arc<Transfers> {
    Arc::new(Transfers::fresh(large.catalog.files().clone()))
}
