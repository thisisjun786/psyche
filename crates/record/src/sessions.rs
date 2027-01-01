// SPDX-License-Identifier: AGPL-3.0-only
use crate::{
    FileStore, Store, StoreError,
    file::{DirectoryLock, first_line, private, snapshot, sync_parent, unsure},
    files::{Shelf, Vault, hex, unique},
    validate,
};
use psys_outlets::store::Library;
use psys_types::*;
mod overview;
mod shown;
mod whole;
pub use overview::Overview;
use sha2::{Digest, Sha256};
pub use shown::Shown;
use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::Arc,
};
pub use whole::{Entries, Launch, RebuildView};

#[derive(Clone)]
pub struct Sessions {
    pub(super) root: PathBuf,
    pub(super) outlines: crate::past::Outlines,
    pub(super) library: Option<Arc<dyn Library>>,
}

impl std::fmt::Debug for Sessions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Sessions")
            .field("root", &self.root)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionInfo {
    pub key: SessionKey,
    pub title: Option<String>,
    pub started: Option<At>,
    pub last: Option<At>,
    pub ended: Option<String>,
    pub damaged: bool,
}

/// Tells one state of a journal from another. Two lines can come within one
/// tick of the clock, but each makes the file longer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub struct Written {
    /// Since the start of 1970.
    pub nanos: u64,
    pub len: u64,
}

impl Written {
    #[must_use]
    pub fn at(self) -> At {
        At(self.nanos / 1_000_000)
    }
}

/// A journal as it stands, for a reader that follows it line by line and needs
/// no words. Withdrawn lines are in it like any other.
/// An answer has the blocks that a person can see, as [`Trace::source`] counts them.
/// It ends before an answer that still waits to be shown or discarded, because
/// that line changes without a new number.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Trace {
    pub items: Vec<Item>,
    /// Lines up to here were copied from another conversation by a fork.
    pub inherited: u64,
    key: SessionKey,
    origins: Vec<(u64, String)>,
}

impl Trace {
    /// The source of one part of an item, as every other reader names it.
    #[must_use]
    pub fn source(&self, item: &Item, part: usize) -> SourceRef {
        crate::past::source_of(&self.key, &self.origins, item.seq, part, item.revision)
    }
}

// One prefix byte, two hex digits per byte, and a full u64 recovery suffix.
const MAX_NAME: usize = (255 - "s.jsonl.torn.".len() - 20) / 2;

fn name(key: &SessionKey) -> String {
    use std::fmt::Write;
    let mut name = String::from("s");
    for byte in key.name.bytes() {
        write!(name, "{byte:02x}").expect("writing to a string");
    }
    name
}
pub(super) fn decode(path: &Path) -> Option<String> {
    if path.extension()? != "jsonl" {
        return None;
    }
    let hex = path.file_stem()?.to_str()?.strip_prefix('s')?;
    if !hex.is_ascii() || !hex.len().is_multiple_of(2) {
        return None;
    }
    let bytes = (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16))
        .collect::<Result<Vec<_>, _>>()
        .ok()?;
    String::from_utf8(bytes).ok()
}

pub(super) fn owner_id(owner: &Owner) -> String {
    let mut hash = Sha256::new();
    for part in [owner.product(), owner.person(), owner.agent()] {
        hash.update((part.len() as u64).to_be_bytes());
        hash.update(part.as_bytes());
    }
    hex(hash.finalize())
}

impl Sessions {
    pub fn at(folder: impl Into<PathBuf>) -> Self {
        Self {
            root: folder.into(),
            outlines: Default::default(),
            library: None,
        }
    }
    /// Keep the originals of attached files in a store that the whole
    /// installation shares. Those beside the journals stay readable.
    #[must_use]
    pub fn with_library(mut self, library: Option<Arc<dyn Library>>) -> Self {
        self.library = library;
        self
    }
    /// The originals of one owner, for a journal in this folder.
    pub(super) fn vault(&self, journal: &Path, owner: &Owner) -> Vault {
        let shelf = self
            .library
            .clone()
            .map(|library| Shelf::new(library, owner.clone()));
        Vault::beside(journal).sharing(shelf)
    }
    /// Accepted for callers. These values change nothing while automatic
    /// masking is off by default.
    pub fn with_hidden(self, _hidden: Vec<String>) -> Self {
        self
    }
    pub(super) fn path(&self, key: &SessionKey) -> PathBuf {
        self.root
            .join(owner_id(&key.owner))
            .join(name(key))
            .with_extension("jsonl")
    }
    // A snapshot holds the root exclusively until the host has also taken
    // its database snapshot. Ordinary writers still run concurrently.
    fn writing(&self) -> io::Result<Option<DirectoryLock>> {
        #[cfg(unix)]
        {
            let root = fs::File::open(&self.root)?;
            root.try_lock_shared()?;
            Ok(Some(DirectoryLock(root)))
        }
        #[cfg(not(unix))]
        Ok(None)
    }
    pub fn create(&self, key: &SessionKey) -> io::Result<FileStore> {
        if key.name.len() > MAX_NAME {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "session name exceeds 111 bytes",
            ));
        }
        let path = self.path(key);
        let dir = self.root.join(owner_id(&key.owner));
        let mut folders = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            folders.mode(0o700);
        }
        folders.recursive(true).create(&self.root)?;
        let guard = self.writing()?;
        folders.create(&dir)?;
        sync_parent(&dir)?;
        FileStore::options(&path, true, true).map(|s| s.in_directory(self, key, guard))
    }
    pub fn resume(&self, key: &SessionKey) -> io::Result<FileStore> {
        let guard = self.writing()?;
        FileStore::options(&self.path(key), false, false).map(|s| s.in_directory(self, key, guard))
    }
    /// Whether a process has this journal open for writing.
    ///
    /// # Errors
    ///
    /// Fails if the journal cannot be opened.
    pub fn held(&self, key: &SessionKey) -> io::Result<bool> {
        let file = fs::File::open(self.path(key))?;
        match file.try_lock_shared() {
            Ok(()) => file.unlock().map(|()| false),
            Err(fs::TryLockError::WouldBlock) => Ok(true),
            Err(fs::TryLockError::Error(error)) => Err(error),
        }
    }
    pub(super) fn journal(&self, key: &SessionKey) -> Result<crate::Validated, StoreError> {
        Ok(self.settled(key)?.0)
    }

    /// The journal, and the line from which the last run still waits for the
    /// decision to show or discard its answer.
    fn settled(&self, key: &SessionKey) -> Result<(crate::Validated, Option<u64>), StoreError> {
        let lines = snapshot(&self.path(key), key)?;
        let mut journal = validate(key, &lines)?;
        let decisions = crate::publication::decisions(&lines);
        let last = journal.items.last().map(|item| item.run);
        let mut waits = None;
        if !decisions.is_empty() {
            journal.items.retain_mut(|item| {
                let Some(decision) = decisions.get(&item.run) else {
                    return true;
                };
                let pending = matches!(decision, crate::publication::Publication::Pending);
                let end = matches!(
                    item.event,
                    Entry::Ended {
                        answer: Some(_),
                        ..
                    }
                );
                let hidden = decision.project(item);
                if pending && hidden && last == Some(item.run) {
                    waits.get_or_insert(item.seq);
                }
                !(pending && end)
            });
        }
        Ok((journal, waits))
    }
    /// # Errors
    /// If the journal is missing or damaged.
    pub fn trace(&self, key: &SessionKey) -> Result<Trace, StoreError> {
        let (mut journal, waits) = self.settled(key)?;
        if let Some(seq) = waits {
            journal.items.retain(|item| item.seq < seq);
        }
        for item in &mut journal.items {
            if let Entry::Answer { answer, .. } = &mut item.event {
                crate::past::visible(answer);
            }
        }
        Ok(Trace {
            inherited: journal.origins.last().map_or(0, |(end, _)| *end),
            items: journal.items,
            key: key.clone(),
            origins: journal.origins,
        })
    }

    /// When something was last written to this journal and how long it is. It
    /// reads no line.
    ///
    /// # Errors
    /// If the journal is missing.
    pub fn written(&self, key: &SessionKey) -> io::Result<Written> {
        let file = fs::metadata(self.path(key))?;
        let since = file.modified()?.duration_since(std::time::UNIX_EPOCH);
        let nanos = since.unwrap_or_default().as_nanos();
        Ok(Written {
            nanos: u64::try_from(nanos).unwrap_or(u64::MAX),
            len: file.len(),
        })
    }

    fn items(&self, key: &SessionKey) -> Result<Vec<Item>, StoreError> {
        Ok(self.journal(key)?.items)
    }

    // Unlike entries(), these projections need no cross-session withdrawal
    // lookup. A withdrawal changes evidence, not what was already delivered.
    fn conversations(
        &self,
        owner: &Owner,
    ) -> Result<impl Iterator<Item = (SessionKey, crate::Validated, u64)>, StoreError> {
        Ok(self.keys(owner)?.into_iter().filter_map(|key| {
            let journal = self.journal(&key).ok()?;
            if matches!(journal.items.first().map(|i| &i.event), Some(Entry::Opened(o)) if o.parent.is_some())
            {
                return None;
            }
            let through = journal.origins.last().map_or(0, |(seq, _)| *seq);
            Some((key, journal, through))
        }))
    }

    /// Trusted delivery history, including private notes and their original
    /// sources. Skip delegated tasks, damaged sessions and inherited copies.
    pub fn delivered_notes(&self, owner: &Owner, plugs: &[&str]) -> Result<Vec<Note>, StoreError> {
        let mut notes = Vec::new();
        for (_, journal, through) in self.conversations(owner)? {
            for item in journal.items.into_iter().filter(|item| item.seq > through) {
                if let Entry::Note(name, note) = item.event
                    && plugs.contains(&name.as_str())
                {
                    notes.push(note);
                }
            }
        }
        Ok(notes)
    }

    /// Stable run identities and first end times, independent of later edits
    /// to evidence. Delegated tasks are not exchanges with the person.
    pub fn ended_exchanges(&self, owner: &Owner) -> Result<Vec<(String, At)>, StoreError> {
        self.exchanges(owner, false)
    }

    /// Only runs the host shared with World on every arrival. An unmarked
    /// exchange stays private to the conversation and ordinary memory.
    pub fn world_exchanges(&self, owner: &Owner) -> Result<Vec<(String, At)>, StoreError> {
        self.exchanges(owner, true)
    }

    fn exchanges(&self, owner: &Owner, world_only: bool) -> Result<Vec<(String, At)>, StoreError> {
        let mut ended = Vec::new();
        for (key, journal, through) in self.conversations(owner)? {
            let session = crate::identity(&key);
            let mut words = std::collections::HashSet::new();
            let mut finished = std::collections::HashSet::new();
            for item in journal.items {
                match item.event {
                    Entry::Words(_)
                        if !world_only || journal.world_runs.get(&item.run) == Some(&true) =>
                    {
                        words.insert(item.run);
                    }
                    // A fork can finish inherited words. Remember copied ends
                    // too, so a later end cannot count a completed run again.
                    Entry::Ended { .. }
                        if finished.insert(item.run)
                            && item.seq > through
                            && words.contains(&item.run) =>
                    {
                        ended.push((format!("{session}/{}", item.run.0), item.at));
                    }
                    _ => {}
                }
            }
        }
        Ok(ended)
    }

    /// Whether the last run has accepted words but has no durable end.
    /// This says nothing about whether the writer is still alive.
    pub fn unfinished_exchange(&self, key: &SessionKey) -> Result<bool, StoreError> {
        self.unfinished(key, false)
    }

    /// An interrupted exchange started without Cradle cannot block a meeting
    /// when the host resumes it with Cradle enabled.
    pub fn unfinished_world_exchange(&self, key: &SessionKey) -> Result<bool, StoreError> {
        self.unfinished(key, true)
    }

    fn unfinished(&self, key: &SessionKey, world_only: bool) -> Result<bool, StoreError> {
        let journal = self.journal(key)?;
        let Some(last) = journal.items.last() else {
            return Ok(false);
        };
        if world_only && journal.world_runs.get(&last.run) != Some(&true) {
            return Ok(false);
        }
        let mut run = journal.items.iter().rev().filter(|i| i.run == last.run);
        Ok(!run.clone().any(|i| matches!(i.event, Entry::Ended { .. }))
            && run.any(|i| matches!(i.event, Entry::Words(_))))
    }

    pub fn set_title(&self, key: &SessionKey, title: &str) -> io::Result<()> {
        let _guard = self.writing()?;
        let path = self.path(key);
        fs::metadata(&path)?;
        let temp = Temporary::path(&path);
        let mut file = private().create_new(true).write(true).open(&temp)?;
        let guard = Temporary(temp);
        file.write_all(title.as_bytes())?;
        file.sync_all()?;
        fs::rename(&guard.0, path.with_extension("title"))?;
        sync_parent(&path)
    }
    /// The folder this session opened with. This reads only the first batch, so
    /// it does not notice damage behind it.
    pub fn folder(&self, key: &SessionKey) -> Result<Option<String>, StoreError> {
        let Some(line) = first_line(&self.path(key), key)? else {
            return Ok(None);
        };
        let bad = StoreError::Damaged { seq: 1 };
        let line: serde_json::Value = serde_json::from_str(&line.0).map_err(|_| bad.clone())?;
        let Some(item) = line.get("item") else {
            return Ok(None);
        };
        let item = crate::codec::decode(item).map_err(|error| match error {
            StoreError::Damaged { .. } => bad.clone(),
            other => other,
        })?;
        if !crate::entries::State::default().check(key, &item, &[], &[], false) {
            return Err(bad);
        }
        Ok(match item.event {
            Entry::Opened(opening) => Some(opening.grant.folder),
            _ => None,
        })
    }
    pub fn receipts(&self, key: &SessionKey) -> Result<Vec<Receipt>, StoreError> {
        Ok(self
            .items(key)?
            .into_iter()
            .filter_map(|i| match i.event {
                Entry::Used(r) => Some(*r),
                _ => None,
            })
            .collect())
    }
    /// Whether the original of a file that this session names is still there.
    #[must_use]
    pub fn holds(&self, key: &SessionKey, file: &FileRef) -> bool {
        self.vault(&self.path(key), &key.owner).holds(file)
    }
    pub fn history(&self, key: &SessionKey) -> Result<Vec<Item>, StoreError> {
        let journal = self.journal(key)?;
        let (fallen, _) = self.related(key, &journal.items)?;
        let mut wiped = std::collections::HashSet::new();
        let mut items: Vec<_> = journal
            .items
            .into_iter()
            .filter_map(|mut item| {
                let Item { seq, revision, .. } = item;
                // The sweep that removes a withdrawn line can still be ahead.
                let lost = |part| {
                    !fallen.is_empty()
                        && fallen.contains(&crate::past::source_of(
                            key,
                            &journal.origins,
                            seq,
                            part,
                            revision,
                        ))
                };
                match &mut item.event {
                    Entry::Words(Message { text, files, .. }) => {
                        if lost(0) {
                            *text = crate::WITHDRAWN.into();
                            files.clear();
                        }
                    }
                    Entry::ChildSettled(ChildSettled { result: text, .. }) => {
                        if lost(0) {
                            *text = crate::WITHDRAWN.into();
                        }
                    }
                    Entry::ToolResult { from, .. } | Entry::LateTool { from, .. } => {
                        if lost(0) || from.iter().any(|s| fallen.contains(s)) {
                            wiped.insert(seq);
                            crate::erase::drop_quote(&mut item.event, |s| fallen.contains(s));
                        }
                    }
                    Entry::Note(_, n)
                        if n.seen == Seen::Everyone
                            && !n.from.iter().any(|s| fallen.contains(s)) => {}
                    Entry::Answer { answer, .. } => {
                        crate::past::visible(answer);
                        for (part, block) in answer.blocks.iter_mut().enumerate() {
                            if let Block::Text(text) = block
                                && lost(part)
                            {
                                *text = crate::WITHDRAWN.into();
                            }
                        }
                        if answer.blocks.is_empty() {
                            return None;
                        }
                    }
                    _ => return None,
                }
                Some(item)
            })
            .collect();
        if !fallen.is_empty() {
            crate::erase::mask_searches(&mut items, &wiped);
        }
        Ok(items)
    }
    /// Publish only after the complete prefix is synced. Never transfer
    /// dispatch authorizations, launch receipts or private checkpoints.
    pub async fn fork(
        &self,
        from: &SessionKey,
        seq: u64,
        new_name: &str,
    ) -> Result<SessionKey, StoreError> {
        let _guard = self.writing().map_err(unsure)?;
        // Prevent publication of a pre-erasure snapshot after the sweep.
        let _publication = self.publication_lock(from)?;
        let lines = snapshot(&self.path(from), from)?;
        let journal = validate(from, &lines)?;
        let all = journal.items;
        let bad = StoreError::Damaged { seq };
        if new_name.len() > MAX_NAME {
            return Err(unsure("session name exceeds 111 bytes"));
        }
        let cut = all
            .iter()
            .find(|i| i.seq == seq)
            .ok_or_else(|| bad.clone())?;
        let unfinished = !all
            .iter()
            .take_while(|item| item.seq <= seq)
            .any(|item| item.run == cut.run && matches!(item.event, Entry::Ended { .. }));
        let active_run = unfinished.then_some(cut.run);
        let mut legacy_world = false;
        let key = SessionKey {
            owner: from.owner.clone(),
            name: new_name.into(),
        };
        let mut prefix = Vec::new();
        let mut position = 0;
        let mut last_copied = 0;
        let mut omitted = std::collections::HashMap::new();
        let decisions = crate::publication::decisions(&lines);
        for mut item in all {
            if item.seq <= seq {
                while position + 1 < item.seq {
                    let raw = &lines[position as usize].0;
                    let mut kept = Json(r#"{"note":""}"#.into());
                    if Some(item.run) == active_run && raw.contains(crate::arrival::REQUIRES) {
                        let line: serde_json::Value =
                            serde_json::from_str(raw).map_err(|_| bad.clone())?;
                        // The unfinished run still depends on this engine.
                        if line["run"] == item.run.0
                            && let Some(engine) = line["note"]
                                .as_str()
                                .and_then(crate::arrival::required_engine)
                        {
                            legacy_world |= engine == "Cradle";
                            kept = lines[position as usize].clone();
                        }
                    }
                    prefix.push(kept);
                    position += 1;
                }
                position += 1;
                if matches!(
                    item.event,
                    Entry::RebuildProgress { .. } | Entry::PlugFailed { .. }
                ) {
                    omitted.insert(item.seq, last_copied);
                    prefix.push(Json(r#"{"note":""}"#.into()));
                } else {
                    last_copied = item.seq;
                    let mut line = lines[prefix.len()].clone();
                    // Keep the legacy dependency on the first inherited arrival.
                    // This neither opts it into visits nor overrides an explicit off state.
                    if legacy_world && matches!(item.event, Entry::Words(_)) {
                        legacy_world = false;
                        let mut data: serde_json::Value =
                            serde_json::from_str(&line.0).map_err(|_| bad.clone())?;
                        let mut arrival = crate::arrival::decode(&data).map_err(|_| bad.clone())?;
                        if arrival.world_required.is_none() {
                            arrival.world_required = Some(true);
                            crate::arrival::encode(arrival, &mut data);
                            line = Json(data.to_string());
                        }
                    }
                    // Forks drop raw recovery notes. Do not turn a pending or
                    // discarded response into an ordinary historical answer.
                    if let Some(decision) = decisions.get(&item.run)
                        && decision.project(&mut item)
                    {
                        if matches!(decision, crate::publication::Publication::Pending) {
                            return Err(bad);
                        }
                        let mut data: serde_json::Value =
                            serde_json::from_str(&line.0).map_err(|_| bad.clone())?;
                        data["item"] = crate::codec::encode(&item)?;
                        line = Json(data.to_string());
                    }
                    // A cut may land on a private checkpoint. Keep its covered
                    // messages and the node ID when the fork drops that item.
                    if let Entry::Shortened(s) = &item.event
                        && let Some(cut) = omitted.get(&s.cut)
                    {
                        let mut data: serde_json::Value =
                            serde_json::from_str(&line.0).map_err(|_| bad.clone())?;
                        data["item"]["data"]["cut"] = serde_json::json!(cut);
                        line = Json(data.to_string());
                    }
                    prefix.push(line);
                }
            } else if matches!(item.event, Entry::Withdrawn { .. }) {
                // Renumber the withdrawal without losing its original metadata.
                let mut line: serde_json::Value =
                    serde_json::from_str(&lines[item.seq as usize - 1].0)
                        .map_err(|_| bad.clone())?;
                line["item"]["seq"] = serde_json::json!(prefix.len() as u64 + 1);
                prefix.push(Json(line.to_string()));
            }
        }
        // Keep the copied ranges in the same synced batch as the prefix.
        // A nested cut can fall inside any ancestor's segment.
        let mut origins = journal.origins;
        let inherited = origins.partition_point(|(end, _)| *end < seq);
        if inherited < origins.len() {
            origins.truncate(inherited + 1);
            origins[inherited].0 = seq;
        } else {
            origins.push((seq, from.name.clone()));
        }
        let mut opening: serde_json::Value =
            serde_json::from_str(&prefix[0].0).map_err(|_| bad.clone())?;
        opening["origins"] = serde_json::json!(origins);
        prefix[0] = Json(opening.to_string());
        if !validate(&key, &prefix)?.checked.settled() {
            return Err(bad);
        }
        let path = self.path(&key);
        let temp = Temporary::path(&path);
        let store = FileStore::options(&temp, true, true).map_err(unsure)?;
        let guard = Temporary(temp);
        let mut writer = store.open(key.clone()).await?.writer;
        store.append(&mut writer, 0, &prefix).await?;
        fs::hard_link(&guard.0, &path).map_err(|e| {
            if e.kind() == io::ErrorKind::AlreadyExists {
                StoreError::Taken
            } else {
                unsure(e)
            }
        })?;
        sync_parent(&path).map_err(unsure)?;
        Ok(key)
    }
}

pub(super) struct Temporary(pub(super) PathBuf);
impl Temporary {
    pub(super) fn path(path: &Path) -> PathBuf {
        path.with_file_name(unique(".writing"))
    }
}
impl Drop for Temporary {
    fn drop(&mut self) {
        if let Err(e) = fs::remove_file(&self.0)
            && e.kind() != io::ErrorKind::NotFound
        {
            eprintln!("temporary file cleanup failed: {e}");
        }
    }
}
