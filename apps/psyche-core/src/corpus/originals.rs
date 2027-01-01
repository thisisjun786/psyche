// SPDX-License-Identifier: AGPL-3.0-only
//! The words behind the addresses of the collection, from the conversations and
//! the ledger of one folder.
use psys_corpus::{
    export::{Found, Originals},
    journal::{self, Sender, key_of},
};
use psys_outlets::{
    BoxFuture,
    commit::RecordReader,
    corpus::{Episode, Original, Step},
    outlets::SourceRef,
    past::Past as _,
    replay::results,
    wire::Dialect,
};
use psys_session_journal::Sessions;
use psys_types::{Block, Entry, FileRef, Item, SessionKey, output::WITHDRAWN};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex, PoisonError},
};

/// How many conversations are kept in memory at once.
const OPEN: usize = 8;

pub(crate) struct Folder {
    /// The sessions folder, which is part of what a provider is told.
    pub dir: PathBuf,
    /// The ledger of the folder. Every address in it begins with its name.
    pub seat: String,
    pub sessions: Sessions,
    pub ledger: Arc<dyn RecordReader>,
    pub open: Mutex<HashMap<SessionKey, Arc<Conversation>>>,
}

/// One conversation as it is now.
#[derive(Default)]
pub(crate) struct Conversation {
    /// What a source names, with its revision.
    words: HashMap<String, (u64, Found)>,
    files: HashMap<String, bool>,
    /// As recorded, for the requests that were made from them.
    items: Vec<Item>,
}

/// The words of each part of a line, by its number.
fn parts(item: &Item) -> Vec<(usize, String)> {
    let one = |text: &str| vec![(0, text.to_owned())];
    match &item.event {
        Entry::Opened(opening) if opening.tail.is_empty() => one(&opening.fixed),
        Entry::Opened(opening) => one(&format!("{}\n\n{}", opening.fixed, opening.tail)),
        Entry::Words(message) => one(&message.text),
        Entry::Note(_, note) => one(&note.text),
        Entry::Answer { answer, .. } => {
            let parts = answer.blocks.iter().enumerate();
            let parts = parts.filter_map(|(part, block)| match block {
                Block::Text(text) => Some((part, text.clone())),
                Block::Call { args, .. } => Some((part, args.0.clone())),
                _ => None,
            });
            parts.collect()
        }
        Entry::ToolResult { text, .. } | Entry::LateTool { text, .. } => one(text),
        Entry::Question { call, .. } => one(&call.args),
        Entry::Shortened(shortened) => one(&shortened.summary),
        Entry::ChildSettled(child) => one(&child.result),
        _ => Vec::new(),
    }
}

fn files(item: &Item) -> &[FileRef] {
    match &item.event {
        Entry::Words(message) => &message.files,
        Entry::ToolResult { files, .. } | Entry::LateTool { files, .. } => files,
        _ => &[],
    }
}

fn read(sessions: &Sessions, key: &SessionKey) -> Conversation {
    // One that was deleted or cannot be read has nothing at any address.
    let (Ok(trace), Ok(items)) = (sessions.trace(key), sessions.recorded(key)) else {
        return Conversation::default();
    };
    let (mut words, mut held) = (HashMap::new(), HashMap::new());
    // A long result is in the record as a whole, and the model read a part.
    let mut results = results(&trace.items);
    for item in &trace.items {
        for (part, text) in parts(item) {
            let source = trace.source(item, part);
            let found = match text == WITHDRAWN {
                true => Found::Gone,
                false => Found::Text(results.remove(&item.seq).unwrap_or(text)),
            };
            words.insert(source.id, (source.revision, found));
        }
        for file in files(item) {
            held.insert(file.sha256.clone(), sessions.holds(key, file));
        }
    }
    Conversation {
        words,
        files: held,
        items,
    }
}

impl Folder {
    async fn conversation(&self, key: &SessionKey) -> Arc<Conversation> {
        let open = || self.open.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(known) = open().get(key) {
            return known.clone();
        }
        let (sessions, own) = (self.sessions.clone(), key.clone());
        let read = tokio::task::spawn_blocking(move || read(&sessions, &own));
        let mut read = read.await.unwrap_or_default();
        let sources = read.words.iter().map(|(id, (revision, _))| SourceRef {
            id: id.clone(),
            revision: *revision,
        });
        let sources: Vec<_> = sources.collect();
        // The sweep that removes a deleted line can still be ahead.
        let mut gone = self.sessions.gone(&key.owner, &sources).await;
        if let (Ok(gone), Ok(more)) = (&mut gone, self.ledger.fallen(&sources).await) {
            gone.extend(more);
        }
        for source in gone.unwrap_or_default() {
            if let Some((_, found)) = read.words.get_mut(&source.id) {
                *found = Found::Gone;
            }
        }
        let read = Arc::new(read);
        let mut all = open();
        if all.len() >= OPEN {
            all.clear();
        }
        all.insert(key.clone(), read.clone());
        read
    }

    async fn words(&self, source: &SourceRef) -> Found {
        // Another folder of this database has its own ledger.
        let own = source.id.strip_prefix(&self.seat);
        let Some(id) = own.and_then(|rest| rest.strip_prefix('/')) else {
            return Found::Gone;
        };
        if let Some(key) = key_of(id) {
            let conversation = self.conversation(&key).await;
            return match conversation.words.get(id) {
                None => Found::Gone,
                Some((_, Found::Gone)) => Found::Gone,
                Some((revision, _)) if *revision != source.revision => Found::Changed,
                Some((_, found)) => found.clone(),
            };
        }
        let source = SourceRef {
            id: id.into(),
            revision: source.revision,
        };
        match self.ledger.fallen(std::slice::from_ref(&source)).await {
            Ok(fallen) if fallen.is_empty() => Found::Here,
            _ => Found::Gone,
        }
    }

    fn file(&self, sha256: &str) -> Found {
        let open = self.open.lock().unwrap_or_else(PoisonError::into_inner);
        // The line that names a file stands before it, so its conversation is open.
        let mut known = open.values().filter_map(|one| one.files.get(sha256));
        match known.all(|held| *held) {
            true => Found::Here,
            false => Found::Gone,
        }
    }
}

impl Originals for Folder {
    fn find<'a>(&'a self, store: Original, source: &'a SourceRef) -> BoxFuture<'a, Found> {
        Box::pin(async move {
            match store {
                Original::File => self.file(&source.id),
                _ => self.words(source).await,
            }
        })
    }

    fn prompt<'a>(&'a self, episode: &'a Episode, call: &'a Step) -> BoxFuture<'a, Found> {
        Box::pin(async move {
            // The calls of an engine have no conversation that tells them.
            let Some(name) = journal::name_of(&self.seat, &call.address.stream) else {
                return Found::Here;
            };
            let key = crate::index::session(&episode.owner, &name);
            let conversation = self.conversation(&key).await;
            let items = &conversation.items;
            let Some(Entry::Opened(opening)) = items.first().map(|item| &item.event) else {
                return Found::Gone;
            };
            let Ok(affinity) = crate::live::affinity(&self.dir, &opening.affinity.name) else {
                return Found::Here;
            };
            let route = call.call.as_ref().map_or("", |call| call.route());
            let delegated = opening.parent.is_some();
            let sender = Sender {
                affinity: &affinity,
                dialects: &[Dialect::Direct, Dialect::Client, Dialect::Chat(route)],
                guide: &|request| {
                    if delegated {
                        psys_kit::children::guide(request);
                    }
                },
            };
            journal::front(&key, items, call.address.position, &sender)
        })
    }
}
