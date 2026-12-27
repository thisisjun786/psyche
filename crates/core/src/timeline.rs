// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! What the person posts for the village to read, kept in a journal of its own.
//! It is owned by World, so no conversation lists or reads it.
use crate::{cli::Exit, hands, program::Failure};
use psyche_outlets::{
    BoxFuture,
    commit::Commit,
    posts::{Post, PostError, Posts},
    store::{Store, StoreError},
};
use psyche_record::{FileStore, Session, Sessions};
use psyche_runtime::SessionSeat;
use psyche_types::{
    ChildGrant, Delivery, Entry, Format, Item, Lane, Limits, Message, MessageId, Opening, Owner,
    RunId, SessionKey,
};
use std::{io::ErrorKind, path::Path, sync::Arc, time::Duration};

const NAME: &str = "timeline";
const TRIES: u32 = 20;
const PAUSE: Duration = Duration::from_millis(50);

pub(crate) struct Timeline {
    db: Sessions,
    key: SessionKey,
    seat: Arc<dyn SessionSeat>,
}

fn failed(error: StoreError) -> PostError {
    match error {
        StoreError::Taken => PostError::Busy,
        StoreError::Damaged { .. } => PostError::Unsure("damaged timeline".into()),
        StoreError::Newer { .. } => PostError::Unsure("timeline requires a newer version".into()),
        StoreError::Unsure(cause) => PostError::Unsure(cause),
    }
}

/// A journal starts with an opening. No model or tool ever runs in this one.
fn opening(key: &SessionKey) -> Entry {
    Entry::Opened(Box::new(Opening {
        affinity: key.clone(),
        format: Format::Messages,
        model: String::new(),
        effort: String::new(),
        thinking: None,
        max_output: 0,
        lane: Lane(NAME.into()),
        fixed: String::new(),
        tail: String::new(),
        tools: vec![],
        shape: None,
        grant: ChildGrant {
            tools: vec![],
            folder: String::new(),
            limits: Limits {
                turns: 0,
                retries: 0,
                deaths: 0,
                all_deaths: 0,
                ms: 0,
            },
        },
        parent: None,
    }))
}

async fn write<S: Store>(
    session: &mut Session<S>,
    key: &SessionKey,
    text: String,
) -> Result<Post, PostError> {
    let items = session.items().map_err(failed)?;
    let last = items.iter().filter_map(words).map(|m| m.id.0).max();
    let mut batch = vec![Entry::Words(Message {
        id: MessageId(last.unwrap_or(0) + 1),
        delivery: Delivery::Immediate,
        text,
    })];
    // Also after a crash between creating the file and its first line.
    if items.is_empty() {
        batch.insert(0, opening(key));
    }
    let written = session.record_batch(batch).await.map_err(failed)?;
    let (item, message) = written
        .iter()
        .find_map(|item| Some((item, words(item)?)))
        .ok_or_else(|| PostError::Unsure("the post was not read back".into()))?;
    Ok(Post {
        id: item.seq,
        at: item.at,
        text: message.text.clone(),
        source: session.line_source(item, 0),
    })
}

fn words(item: &Item) -> Option<&Message> {
    match &item.event {
        Entry::Words(message) => Some(message),
        _ => None,
    }
}

fn key(person: &Owner) -> SessionKey {
    SessionKey {
        owner: crate::cradle::owner(person),
        name: NAME.into(),
    }
}

impl Timeline {
    pub(crate) fn new(db: Sessions, person: &Owner, seat: Arc<dyn SessionSeat>) -> Self {
        Self {
            db,
            key: key(person),
            seat,
        }
    }

    /// The person's own timeline beside their conversations.
    pub(crate) fn at(dir: &Path) -> Result<Self, Failure> {
        let db = Sessions::at(dir);
        let person = crate::index::owner();
        let key = key(&person);
        // The first use of a new home also makes its private folder.
        match db.create(&key) {
            Err(e) if e.kind() != ErrorKind::AlreadyExists => {
                return Err(Failure(
                    Exit::Session,
                    format!("cannot open the timeline: {e}"),
                ));
            }
            _ => {}
        }
        let seat = crate::seat::open(dir.join("engines.json"))
            .map_err(|_| Failure::new(Exit::Session, "cannot open engine storage"))?;
        Ok(Self::new(db, &person, Arc::new(seat)))
    }

    pub(crate) fn seat(&self) -> Arc<dyn Commit> {
        self.seat.clone()
    }

    fn exists(&self) -> Result<bool, PostError> {
        let known = self.db.list(&self.key.owner).map_err(failed)?;
        Ok(known.iter().any(|info| info.key == self.key))
    }

    /// Holds the only writer for as long as one change takes. Another process
    /// may be doing the same, so a taken journal is tried again for a second.
    async fn writer(&self) -> Result<Session<FileStore>, PostError> {
        let unsure = |e: std::io::Error| PostError::Unsure(e.to_string());
        for attempt in 0.. {
            let store = match self.db.create(&self.key) {
                Err(e) if e.kind() == ErrorKind::AlreadyExists => {
                    self.db.resume(&self.key).map_err(unsure)?
                }
                other => other.map_err(unsure)?,
            };
            match Session::open(self.key.clone(), RunId(1), &hands::gate(), store).await {
                Err(StoreError::Taken) if attempt < TRIES => tokio::time::sleep(PAUSE).await,
                other => return other.map_err(failed),
            }
        }
        unreachable!("the last attempt returns")
    }
}

impl Posts for Timeline {
    fn post(&self, text: String) -> BoxFuture<'_, Result<Post, PostError>> {
        Box::pin(async move {
            let mut session = self.writer().await?;
            write(&mut session, &self.key, text).await
        })
    }

    fn withdraw(&self, id: u64) -> BoxFuture<'_, Result<(), PostError>> {
        Box::pin(async move {
            if !self.exists()? {
                return Err(PostError::Missing);
            }
            let mut session = self.writer().await?;
            let items = session.items().map_err(failed)?;
            let item = items
                .iter()
                .find(|item| item.seq == id && words(item).is_some())
                .ok_or(PostError::Missing)?;
            let source = session.line_source(item, 0);
            psyche_runtime::withdraw(self.seat.as_ref(), &mut session, &[], source)
                .await
                .map_err(|e| match e {
                    psyche_runtime::Error::Store(e) => failed(e),
                    other => PostError::Unsure(other.to_string()),
                })
        })
    }

    fn posts(&self) -> BoxFuture<'_, Result<Vec<Post>, PostError>> {
        Box::pin(async move {
            if !self.exists()? {
                return Ok(vec![]);
            }
            let entries = self.db.entries(&self.key).map_err(failed)?;
            let mut posts: Vec<_> = entries
                .items
                .iter()
                .filter(|item| !entries.withdrawn.contains(&item.seq))
                .filter_map(|item| {
                    Some(Post {
                        id: item.seq,
                        at: item.at,
                        text: words(item)?.text.clone(),
                        source: entries.line_source(&self.key, item, 0),
                    })
                })
                .collect();
            // The seat is told first, so a crash can leave the journal behind it.
            let sources: Vec<_> = posts.iter().map(|post| post.source.clone()).collect();
            let fallen = psyche_runtime::host::fallen(self.seat.as_ref(), &sources)
                .await
                .map_err(|e| PostError::Unsure(e.0))?;
            posts.retain(|post| !fallen.contains(&post.source));
            Ok(posts)
        })
    }
}

#[cfg(test)]
mod tests;
