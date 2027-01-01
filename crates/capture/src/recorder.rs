// SPDX-License-Identifier: AGPL-3.0-only
use crate::{Batch, Coverage, Error, Kind, Moved, Original, Span, Store};
use psys_connector_runner::{Connector, Error as Failed};
use psys_outlets::{
    BoxFuture,
    store::{Files, Hold, Pieces},
};
use psys_types::{At, Json};
use serde::Deserialize;
use std::{
    fs::File,
    io::{self, Read as _},
    path::{Component, Path, PathBuf},
};

/// How much of a recording is in memory at once.
const PIECE: u64 = 1024 * 1024;

/// Records a device through a connector program of the owner.
pub struct Recorder {
    device: String,
    connector: Connector,
    work: PathBuf,
}

/// What one round kept.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Round {
    pub added: u64,
    /// The program has more to give at once.
    pub more: bool,
}

#[derive(Deserialize)]
struct Done {
    cursor: Option<String>,
    #[serde(default)]
    more: bool,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Event {
    Original(Box<Seen>),
    Covered {
        capture: String,
        from_ms: u64,
        until_ms: u64,
    },
}

#[derive(Deserialize)]
struct Seen {
    id: String,
    capture: String,
    from_ms: u64,
    until_ms: Option<u64>,
    app: Option<String>,
    title: Option<String>,
    address: Option<String>,
    #[serde(default)]
    text: String,
    detail: Option<serde_json::Value>,
    #[serde(default)]
    files: Vec<Named>,
}

#[derive(Deserialize)]
struct Named {
    name: String,
    media_type: String,
    path: PathBuf,
}

struct FilePieces(File);

impl Pieces for FilePieces {
    fn next(&mut self) -> BoxFuture<'_, io::Result<Option<Vec<u8>>>> {
        let mut bytes = Vec::new();
        let read = (&mut self.0).take(PIECE).read_to_end(&mut bytes);
        Box::pin(async move { read.map(|size| (size > 0).then_some(bytes)) })
    }
}

fn kind(name: &str) -> Result<Kind, Error> {
    Kind::of(name).ok_or(Error::Recorder(Failed::Protocol))
}

/// A program names a file by its bare name in the folder it ran in.
fn inside(folder: &Path, name: &Path) -> Result<PathBuf, Error> {
    let mut parts = name.components();
    match (parts.next(), parts.next()) {
        (Some(Component::Normal(name)), None) => Ok(folder.join(name)),
        _ => Err(Error::Recorder(Failed::Protocol)),
    }
}

impl Recorder {
    /// Each round runs in a fresh folder below `work`, which has to exist.
    #[must_use]
    pub fn new(device: impl Into<String>, connector: Connector, work: impl Into<PathBuf>) -> Self {
        Self {
            device: device.into(),
            connector,
            work: work.into(),
        }
    }

    /// Runs one round: reads from the cursor of the device on, and keeps everything with the new
    /// cursor or nothing. A round that fails moves nothing, so the next one reads the same again.
    ///
    /// # Errors
    /// What the program or the store reports. [`Error::Moved`] if another round was faster.
    pub async fn record(&self, store: &dyn Store, files: &dyn Files) -> Result<Round, Error> {
        let unsure = |error: &dyn std::fmt::Display| Error::Unsure(error.to_string());
        let cursor = store.cursor(&self.device).await?;
        let scratch = tempfile::Builder::new()
            .prefix("capture-")
            .tempdir_in(&self.work)
            .map_err(|error| unsure(&error.kind()))?;
        let input = serde_json::json!({"device": self.device, "cursor": cursor});
        let reply = self.connector.call("record", &input, scratch.path());
        let reply = reply.await.map_err(Error::Recorder)?;
        let protocol = |_| Error::Recorder(Failed::Protocol);
        let done: Done = serde_json::from_value(reply.done).map_err(protocol)?;
        let mut batch = Batch {
            cursor: Some(Moved {
                device: self.device.clone(),
                from: cursor,
                to: done.cursor,
            }),
            ..Batch::default()
        };
        // The store keeps the bytes until the originals that name them are there.
        let mut holds: Vec<Box<dyn Hold>> = vec![];
        for item in reply.items {
            match serde_json::from_value(item).map_err(protocol)? {
                Event::Covered {
                    capture,
                    from_ms,
                    until_ms,
                } => batch.coverage.push(Coverage {
                    device: self.device.clone(),
                    kind: kind(&capture)?,
                    span: Span::new(At(from_ms), At(until_ms)),
                }),
                Event::Original(seen) => {
                    let mut kept = vec![];
                    for file in seen.files {
                        let path = inside(scratch.path(), &file.path)?;
                        let bytes = File::open(path).map_err(|error| unsure(&error.kind()))?;
                        let bytes = Box::new(FilePieces(bytes));
                        let added = files.add(&file.name, &file.media_type, bytes).await;
                        let (stored, hold) =
                            added.map_err(|_| unsure(&"a file could not be stored"))?;
                        kept.extend(stored);
                        holds.push(hold);
                    }
                    batch.originals.push(Original {
                        id: seen.id,
                        device: self.device.clone(),
                        kind: kind(&seen.capture)?,
                        span: Span::new(
                            At(seen.from_ms),
                            At(seen.until_ms.unwrap_or(seen.from_ms)),
                        ),
                        app: seen.app,
                        title: seen.title,
                        address: seen.address,
                        text: seen.text,
                        detail: seen.detail.map(|detail| Json(detail.to_string())),
                        files: kept,
                    });
                }
            }
        }
        let added = store.put(&batch).await?;
        Ok(Round {
            added,
            more: done.more,
        })
    }
}
