// SPDX-License-Identifier: AGPL-3.0-only
use crate::{Account, Ask, BoxFuture, Error, Event, Read, Reader};
use psys_connector_runner::{Connector, Error as Failed};
use serde::Deserialize;
use std::path::{Component, Path, PathBuf};

/// Reads an account through a connector program of the owner.
pub struct Program {
    account: Account,
    connector: Connector,
    work: PathBuf,
}

#[derive(Deserialize)]
struct Done {
    cursor: Option<String>,
    #[serde(default)]
    more: bool,
}

impl Program {
    /// Each round runs in a fresh folder below `work`, which has to exist.
    #[must_use]
    pub fn new(account: Account, connector: Connector, work: impl Into<PathBuf>) -> Self {
        let work = work.into();
        Self {
            account,
            connector,
            work,
        }
    }

    async fn round(&self, ask: &Ask) -> Result<Read, Error> {
        let scratch = tempfile::Builder::new()
            .prefix("ingest-")
            .tempdir_in(&self.work)
            .map_err(|error| Error::File(error.kind().to_string()))?;
        let input = serde_json::json!({
            "account": self.account.id,
            "cursor": ask.cursor,
            "excluded": ask.excluded,
        });
        let reply = self.connector.call("read", &input, scratch.path()).await?;
        let done: Done = serde_json::from_value(reply.done).map_err(|_| Failed::Protocol)?;
        let mut events = Vec::with_capacity(reply.items.len());
        for item in reply.items {
            let mut event: Event = serde_json::from_value(item).map_err(|_| Failed::Protocol)?;
            if let Event::Message(message) = &mut event {
                for path in message.files.iter_mut().filter_map(|f| f.path.as_mut()) {
                    *path = inside(scratch.path(), path)?;
                }
            }
            events.push(event);
        }
        Ok(Read {
            events,
            cursor: done.cursor,
            more: done.more,
            scratch: Some(scratch),
        })
    }
}

/// A program names a file by its bare name in the folder it ran in.
fn inside(folder: &Path, name: &Path) -> Result<PathBuf, Error> {
    let mut parts = name.components();
    match (parts.next(), parts.next()) {
        (Some(Component::Normal(name)), None) => Ok(folder.join(name)),
        _ => Err(Failed::Protocol.into()),
    }
}

impl Reader for Program {
    fn account(&self) -> &Account {
        &self.account
    }

    fn read<'a>(&'a self, ask: &'a Ask) -> BoxFuture<'a, Result<Read, Error>> {
        Box::pin(self.round(ask))
    }
}
