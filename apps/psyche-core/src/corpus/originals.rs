// SPDX-License-Identifier: AGPL-3.0-only
//! The words behind the addresses of the collection, from the conversations and
//! the ledger of one folder.
use psys_cognition::mind::recall;
use psys_corpus::{
    export::{Found, Originals},
    hex,
    journal::{self, Sender, asked_in, key_of},
    sha256,
};
use psys_outlets::{
    BoxFuture,
    commit::RecordReader,
    corpus::{Episode, Original, Step},
    outlets::SourceRef,
    past::Past as _,
    wire::Dialect,
};
use psys_session_journal::Sessions;
use psys_types::{Entry, FileRef, How, Item, SessionKey, output::WITHDRAWN};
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
    /// Where each question to the memory was asked, by the hash of its words.
    asked: HashMap<String, Vec<String>>,
    /// As recorded, for the requests that were made from them.
    items: Vec<Item>,
}

fn files(item: &Item) -> &[FileRef] {
    match &item.event {
        Entry::Words(message) => &message.files,
        Entry::ToolResult { files, .. } | Entry::LateTool { files, .. } => files,
        _ => &[],
    }
}

/// The words at each address as this host sends them.
fn told(items: &[Item]) -> Vec<(&Item, usize, String)> {
    let mut words = journal::words(items);
    let first = items.first().map(|item| &item.event);
    if !matches!(first, Some(Entry::Opened(opening)) if opening.parent.is_some()) {
        return words;
    }
    for (item, _, text) in &mut words {
        // A late one comes as a message, which gets no guidance.
        if matches!(&item.event, Entry::ToolResult { how, .. } if *how != How::Done) {
            psys_kit::children::guide_result(text);
        }
    }
    words
}

fn read(sessions: &Sessions, key: &SessionKey) -> Conversation {
    // One that was deleted or cannot be read has nothing at any address.
    let (Ok(trace), Ok(items)) = (sessions.trace(key), sessions.recorded(key)) else {
        return Conversation::default();
    };
    let (mut words, mut held) = (HashMap::new(), HashMap::new());
    let mut asked = HashMap::<_, Vec<_>>::new();
    for (item, part, text) in told(&trace.items) {
        let source = trace.source(item, part);
        let found = match text == WITHDRAWN {
            true => Found::Gone,
            false => Found::Text(text),
        };
        if let (Entry::Words(_), Found::Text(text)) = (&item.event, &found) {
            let question = hex(&sha256(recall::asked(text).as_bytes()));
            asked.entry(question).or_default().push(source.id.clone());
        }
        words.insert(source.id, (source.revision, found));
    }
    for item in &trace.items {
        for file in files(item) {
            held.insert(file.sha256.clone(), sessions.holds(key, file));
        }
    }
    Conversation {
        words,
        files: held,
        asked,
        items,
    }
}

impl Conversation {
    /// The question with this hash, as long as a line that asks it still stands.
    fn question(&self, hash: &str) -> Found {
        let lines = self.asked.get(hash).into_iter().flatten();
        let mut found = lines.filter_map(|id| match &self.words.get(id)?.1 {
            Found::Text(text) => Some(Found::Text(recall::asked(text))),
            _ => None,
        });
        found.next().unwrap_or(Found::Gone)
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
        if let Some((key, hash)) = asked_in(id) {
            return self.conversation(&key).await.question(hash);
        }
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

/// The conversation that a ranking of this episode was asked in. A replay repeats the question
/// of the one it runs again. The root is a last resort, for the replay of a replay: in a
/// delegated conversation it is the parent, which never heard the question.
fn asked_at(seat: &str, episode: &Episode) -> Option<String> {
    let lineage = &episode.lineage;
    let of = lineage.replay_of.as_ref().unwrap_or(&episode.id);
    [of, &lineage.root]
        .into_iter()
        .find_map(|id| journal::name_of(seat, id))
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

    fn question<'a>(&'a self, episode: &'a Episode, words: &'a str) -> BoxFuture<'a, Found> {
        Box::pin(async move {
            let Some(name) = asked_at(&self.seat, episode) else {
                return Found::Here;
            };
            let key = crate::index::session(&episode.owner, &name);
            let hash = hex(&sha256(words.as_bytes()));
            self.conversation(&key).await.question(&hash)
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

#[cfg(test)]
mod tests {
    use super::*;
    use psys_types::{At, ChildFirst, Owner, RunId};

    #[test]
    fn an_old_question_is_looked_up_where_it_was_asked() {
        use psys_outlets::corpus::{EpisodeKind, Lineage, Module, Origin};
        let owner = Owner::new("desk", "person", "mara").unwrap();
        let id = |name: &str| {
            let key = SessionKey {
                owner: owner.clone(),
                name: name.into(),
            };
            journal::episode_id("seat", &key)
        };
        let episode = |id: String, lineage: Lineage| Episode {
            id,
            owner: owner.clone(),
            module: Module::Icarus,
            kind: EpisodeKind::Conversation,
            lineage,
            at: At(1),
        };
        let top = Lineage::top(&id("parent"), Origin::Person);
        let delegated = episode(id("child"), top.clone());
        let again = episode("replay/1".into(), top.replayed(&id("child")));
        let twice = episode("replay/2".into(), top.replayed("replay/1"));
        let found = |episode| asked_at("seat", episode);
        assert_eq!(found(&delegated).as_deref(), Some("child"));
        assert_eq!(found(&again).as_deref(), Some("child"));
        assert_eq!(found(&twice).as_deref(), Some("parent"));
        assert_eq!(asked_at("elsewhere", &delegated), None);
    }

    #[test]
    fn a_refusal_of_a_delegated_task_says_what_the_task_was_told() {
        let key = SessionKey {
            owner: Owner::new("desk", "person", "mara").unwrap(),
            name: "talk".into(),
        };
        let said = |delegated: bool, how: How| {
            let mut first = crate::live::talks::opening(&key);
            let Entry::Opened(opening) = &mut first else {
                unreachable!()
            };
            opening.parent = delegated.then(|| ChildFirst {
                parent: key.clone(),
                call_id: "call".into(),
                grant: opening.grant.clone(),
            });
            let result = Entry::ToolResult {
                id: "c1".into(),
                text: "Permission denied.".into(),
                how,
                view: 0..18,
                from: Vec::new(),
                gaps: Vec::new(),
                repeats: Vec::new(),
                files: Vec::new(),
            };
            let items: Vec<_> = (1..)
                .zip([first, result])
                .map(|(seq, event)| Item {
                    seq,
                    revision: 1,
                    at: At(seq),
                    run: RunId(1),
                    event,
                })
                .collect();
            told(&items).pop().unwrap().2
        };
        let guided = said(true, How::Blocked);
        assert!(guided.contains("Report it to the parent."), "{guided}");
        assert_eq!(said(true, How::Done), "Permission denied.");
        assert_eq!(said(false, How::Blocked), "Permission denied.");
    }
}
