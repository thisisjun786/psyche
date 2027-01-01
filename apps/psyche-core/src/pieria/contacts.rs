// SPDX-License-Identifier: AGPL-3.0-only
//! The contact room on the wire: requests, events and drafts of local files.
use crate::{
    initiative::draft,
    protocol::{Event, Request},
    session::Input,
};
use psys_behavior::{
    advice::Change,
    contacts::{Held, Notice, Promised, Room, Shown, View},
    promise::Kind,
};
use psys_kit::exclusions::Exclusions;
use psys_runtime::host::preview::ReadGrant;
use psys_types::{Cancel, Owner, SourceRef};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    path::{Path, PathBuf},
    sync::{
        Arc,
        mpsc::{SyncSender, TrySendError},
    },
    time::Duration,
};

const INVALID: &str = "Choose a text file in the session directory.";

pub(crate) struct Contacts {
    pub room: Arc<Room>,
    pub agent: Owner,
    pub folder: PathBuf,
    pub may_read: bool,
    pub exclusions: Exclusions,
    pub postman: Arc<super::reports::Postman>,
}

impl Contacts {
    pub async fn view(&self, id: u64) -> Result<Event, &'static str> {
        self.room.view().await.map(|view| seen(id, view))
    }

    pub async fn request(&self, request: Request) -> Result<Event, &'static str> {
        match request {
            Request::Promise {
                id,
                promise,
                due_ms,
                text,
            } => {
                let view = self.room.promise(&promise, due_ms, &text).await?;
                self.postman.plan(&self.room).await;
                Ok(seen(id, view))
            }
            Request::CheckIn { id, text, activity } => {
                let queued = self.room.check_in(&text, activity.as_deref()).await?;
                Ok(queued.map_or_else(|why| held(id, why), |view| seen(id, view)))
            }
            Request::Offer {
                id,
                path,
                before,
                after,
            } => self.offer(id, &path, &before, &after).await,
            Request::Contacts {
                id,
                preference: Some(preference),
            } => {
                self.room.prefer(preference).await?;
                self.view(id).await
            }
            request => self.view(request.id()).await,
        }
    }

    /// The draft lives in this event alone. The room keeps the file's name as
    /// a digest, and its version.
    async fn offer(
        &self,
        id: u64,
        path: &str,
        before: &str,
        after: &str,
    ) -> Result<Event, &'static str> {
        let budget = self.room.policy().draft_bytes();
        if budget == 0 || !self.may_read {
            return Ok(held(id, Held("not_allowed".into())));
        }
        for text in [path, before, after] {
            self.room.checked(text)?;
        }
        let wish =
            format!("Offer a draft that changes {path:?} by replacing {before:?} with {after:?}.");
        let safe = |text: &str| self.exclusions.receipt(text.into()).as_deref() == Some(text);
        let show = |source: &SourceRef| {
            let file = File::open(self.file(path)?).map_err(|_| INVALID)?;
            let grant = ReadGrant {
                owner: &self.agent,
                source: source.clone(),
                file: &file,
                byte_budget: budget,
            };
            let mut shown = None;
            draft(
                grant,
                &self.agent,
                &Change { before, after },
                |owner, view| {
                    if safe(view.original) && safe(view.draft) {
                        shown = Some(Event::Offer {
                            id,
                            agent: owner.agent().into(),
                            path: path.into(),
                            original: view.original.into(),
                            draft: view.draft.into(),
                        });
                    }
                },
            );
            Ok(shown)
        };
        let version = || version(&self.file(path)?);
        let offered = self.room.offer(&wish, version, show).await?;
        Ok(offered.unwrap_or_else(|why| held(id, why)))
    }

    fn file(&self, path: &str) -> Result<PathBuf, &'static str> {
        let full = self.folder.join(path).canonicalize();
        full.ok()
            .filter(|full| full.starts_with(&self.folder) && full.is_file())
            .ok_or(INVALID)
    }

    /// Runs beside an open conversation until the caller aborts it.
    pub async fn run(self: Arc<Self>, events: SyncSender<Input>, cancel: Cancel) {
        self.postman.plan(&self.room).await;
        let show = |notice| {
            let (events, here) = (events.clone(), self.clone());
            let show = async move {
                if let Notice::Report(promise) = &notice {
                    let promise = promise.clone();
                    if promise.kind == Kind::Action {
                        return here.postman.act(&here.room, promise).await;
                    }
                    let event = event(notice);
                    let origin = promise.origin.as_deref();
                    return here.postman.show(&promise.promise, origin, event).await;
                }
                match hand(&events, Input::live(event(notice))).await {
                    true => Shown::Yes,
                    false => Shown::Gone,
                }
            };
            Box::pin(show) as psys_outlets::BoxFuture<'_, _>
        };
        self.room.run(&cancel, show).await;
    }
}

fn version(full: &Path) -> Result<SourceRef, &'static str> {
    let changed = full.metadata().and_then(|m| m.modified()).ok();
    let changed = changed.and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok());
    let digest = Sha256::digest(full.as_os_str().as_encoded_bytes());
    Ok(SourceRef {
        id: format!("file/{}", base16ct::lower::encode_string(&digest)),
        revision: changed.ok_or(INVALID)?.as_millis() as u64,
    })
}

fn seen(id: u64, view: View) -> Event {
    Event::Contacts {
        id,
        preference: view.preference,
        waiting: view.waiting,
        promised: view.promised,
        reports: view.reports,
    }
}

fn held(id: u64, Held(reason): Held) -> Event {
    Event::Held { id, reason }
}

fn event(notice: Notice) -> Event {
    match notice {
        Notice::CheckIn { agent, text } => Event::CheckIn { agent, text },
        Notice::Report(Promised {
            promise,
            agent,
            due_ms,
            text,
            notify,
            ..
        }) => Event::Report {
            promise,
            agent,
            due_ms,
            text,
            notify,
        },
        Notice::Dropped {
            agent,
            reason,
            text,
        } => Event::CheckInDropped {
            agent,
            reason,
            text,
        },
    }
}

/// Returns false once nobody reads the events.
pub(crate) async fn hand(events: &SyncSender<Input>, mut input: Input) -> bool {
    loop {
        match events.try_send(input) {
            Ok(()) => return true,
            Err(TrySendError::Disconnected(_)) => return false,
            Err(TrySendError::Full(back)) => input = back,
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}
