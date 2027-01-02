// SPDX-License-Identifier: AGPL-3.0-only
use crate::{
    Journals, SessionStore, StoreError,
    file::{folder, unsure},
    files::{Shelf, Vault, hex, unique},
    past::Want,
    validate,
};
use psys_outlets::store::Library;
use psys_types::*;
mod clear;
mod overview;
#[cfg(test)]
mod probe;
mod shown;
mod whole;
pub(crate) use clear::cleared;
pub use overview::Overview;
use sha2::{Digest, Sha256};
pub use shown::Shown;
use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::Arc,
};
pub use whole::{Entries, Launch, RebuildView};

#[derive(Clone)]
pub struct Sessions {
    /// Holds the originals of attached files for each owner, wherever the
    /// journals are.
    pub(super) root: PathBuf,
    journals: Arc<dyn Journals>,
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

/// What a stored title ends with if a model worded it, or if a person chose one that
/// ends like these. Any other title is stored as it is.
const GENERATED: &str = "\u{1}generated";
const CHOSEN: &str = "\u{1}chosen";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionInfo {
    pub key: SessionKey,
    pub title: Option<String>,
    pub started: Option<At>,
    pub last: Option<At>,
    pub ended: Option<String>,
    pub damaged: bool,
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

/// The name of an owner's folder: a SHA-256 digest in hex.
#[must_use]
pub fn owner_digest(owner: &Owner) -> String {
    owner_id(owner)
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
    /// Keep the journals as files in this folder, without a database.
    pub fn at(folder: impl Into<PathBuf>) -> Self {
        let root = folder.into();
        Self::with_journals(&root, Arc::new(folder::Folder::new(root.clone())))
    }

    /// Keep the journals in another store. The originals of attached files stay
    /// in `folder`.
    pub fn with_journals(folder: impl Into<PathBuf>, journals: Arc<dyn Journals>) -> Self {
        Self {
            root: folder.into(),
            journals,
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
    /// Every original that came with a message or a result of this owner's conversations.
    #[must_use]
    pub fn files(&self, owner: &Owner) -> Arc<dyn psys_outlets::store::Files> {
        let library = self.library.clone();
        Arc::new(super::Originals::of(&self.root, owner, library))
    }
    /// Accepted for callers. These values change nothing while automatic
    /// masking is off by default.
    pub fn with_hidden(self, _hidden: Vec<String>) -> Self {
        self
    }
    pub(super) fn journals(&self) -> &dyn Journals {
        self.journals.as_ref()
    }
    pub(super) fn path(&self, key: &SessionKey) -> PathBuf {
        folder::path(&self.root, key)
    }
    pub fn create(&self, key: &SessionKey) -> io::Result<SessionStore> {
        if key.name.len() > MAX_NAME {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "session name exceeds 111 bytes",
            ));
        }
        self.journals.create(key, self.library.as_ref())
    }
    pub fn resume(&self, key: &SessionKey) -> io::Result<SessionStore> {
        self.journals.resume(key, self.library.as_ref())
    }
    /// Whether a process has this journal open for writing.
    ///
    /// # Errors
    ///
    /// Fails if the journal cannot be opened.
    pub fn held(&self, key: &SessionKey) -> io::Result<bool> {
        self.journals.held(key)
    }
    pub(super) fn journal(&self, key: &SessionKey) -> Result<crate::Validated, StoreError> {
        Ok(self.settled(key)?.0)
    }

    /// The journal, and the line from which the last run still waits for the
    /// decision to show or discard its answer.
    fn settled(&self, key: &SessionKey) -> Result<(crate::Validated, Option<u64>), StoreError> {
        let lines = self.journals.lines(key)?;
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

    fn items(&self, key: &SessionKey) -> Result<Vec<Item>, StoreError> {
        Ok(self.journal(key)?.items)
    }

    /// Trusted delivery history, including private notes and their original
    /// sources. Skip delegated tasks, damaged sessions and inherited copies.
    pub fn delivered_notes(&self, owner: &Owner, plugs: &[&str]) -> Result<Vec<Note>, StoreError> {
        // A withdrawal changes evidence, not what was already delivered, so this
        // and `exchanges` look for none.
        let mut notes = Vec::new();
        for (key, outline) in self.outlined(owner, |_| Want::Outline)? {
            let through = outline.origins.last().map_or(0, |(seq, _)| *seq);
            let wanted = |item: &Item| match &item.event {
                Entry::Note(name, _) => item.seq > through && plugs.contains(&name.as_str()),
                _ => false,
            };
            // An outline has the names of notes without their words.
            if outline.delegated || !outline.items.iter().any(wanted) {
                continue;
            }
            let Ok(items) = self.items(&key) else {
                continue;
            };
            for item in items.into_iter().filter(wanted) {
                if let Entry::Note(_, note) = item.event {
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
        for (key, journal) in self.outlined(owner, |_| Want::Outline)? {
            if journal.delegated {
                continue;
            }
            let through = journal.origins.last().map_or(0, |(seq, _)| *seq);
            let session = crate::identity(&key);
            let mut words = std::collections::HashSet::new();
            let mut finished = std::collections::HashSet::new();
            for item in &journal.items {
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

    /// What the conversation is called, if it has a name.
    pub fn title(&self, key: &SessionKey) -> Result<Option<String>, StoreError> {
        let title = self.journals.title(key)?.map(|stored| {
            let marked = [GENERATED, CHOSEN]
                .iter()
                .find_map(|m| stored.strip_suffix(m));
            marked.map(str::to_owned).unwrap_or(stored)
        });
        Ok(title.filter(|title| !title.is_empty()))
    }

    /// Whether a model worded the title, so that it may go without asking.
    pub fn title_is_generated(&self, key: &SessionKey) -> Result<bool, StoreError> {
        let title = self.journals.title(key)?;
        Ok(title.is_some_and(|title| title.ends_with(GENERATED)))
    }

    /// Save a title that no person chose.
    pub fn set_generated_title(&self, key: &SessionKey, title: &str) -> io::Result<()> {
        self.journals.set_title(key, &format!("{title}{GENERATED}"))
    }

    /// An empty title takes the name away.
    pub fn set_title(&self, key: &SessionKey, title: &str) -> io::Result<()> {
        if [GENERATED, CHOSEN].iter().any(|mark| title.ends_with(mark)) {
            return self.journals.set_title(key, &format!("{title}{CHOSEN}"));
        }
        self.journals.set_title(key, title)
    }
    /// The folder this session opened with. This reads only the first batch, so
    /// it does not notice damage behind it.
    pub fn folder(&self, key: &SessionKey) -> Result<Option<String>, StoreError> {
        let Some(line) = self.journals.first(key)? else {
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
    /// The project that the host recorded beside the opening, in its own words.
    /// Like [`folder`](Self::folder), this reads only the first batch.
    pub fn project(&self, key: &SessionKey) -> Result<Option<String>, StoreError> {
        let Some(line) = self.journals.first(key)? else {
            return Ok(None);
        };
        let line: serde_json::Value =
            serde_json::from_str(&line.0).map_err(|_| StoreError::Damaged { seq: 1 })?;
        Ok(line["project"].as_str().map(str::to_owned))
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
    /// The lines as they were recorded, with what only a provider reads. Use it
    /// to make a request again, and [`trace`](Self::trace) to show anything.
    ///
    /// # Errors
    /// If the journal is missing or damaged.
    pub fn recorded(&self, key: &SessionKey) -> Result<Vec<Item>, StoreError> {
        self.items(key)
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
                    Entry::Words(Message {
                        text,
                        files,
                        speaker,
                        ..
                    }) => {
                        if lost(0) {
                            *text = crate::WITHDRAWN.into();
                            files.clear();
                            *speaker = None;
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
    /// Publish the complete prefix under a new name. Never transfer
    /// dispatch authorizations, launch receipts or private checkpoints.
    pub async fn fork(
        &self,
        from: &SessionKey,
        seq: u64,
        new_name: &str,
    ) -> Result<SessionKey, StoreError> {
        if new_name.len() > MAX_NAME {
            return Err(unsure("session name exceeds 111 bytes"));
        }
        let key = SessionKey {
            owner: from.owner.clone(),
            name: new_name.into(),
        };
        let (source, target) = (from.clone(), key.clone());
        let copy = Box::new(move |lines: Vec<Json>| prefix(&source, &target, &lines, seq));
        self.journals.fork(from, &key, copy).await?;
        Ok(key)
    }
}

/// The lines of a fork of `from` through `seq`.
fn prefix(
    from: &SessionKey,
    to: &SessionKey,
    lines: &[Json],
    seq: u64,
) -> Result<Vec<Json>, StoreError> {
    let journal = validate(from, lines)?;
    let all = journal.items;
    let bad = StoreError::Damaged { seq };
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
    let mut prefix = Vec::new();
    let mut position = 0;
    let mut last_copied = 0;
    let mut omitted = std::collections::HashMap::new();
    let decisions = crate::publication::decisions(lines);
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
                serde_json::from_str(&lines[item.seq as usize - 1].0).map_err(|_| bad.clone())?;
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
    if !validate(to, &prefix)?.checked.settled() {
        return Err(bad);
    }
    Ok(prefix)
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
