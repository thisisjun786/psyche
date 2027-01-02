// SPDX-License-Identifier: AGPL-3.0-only
//! Plain deletion of single messages and results. The entry keeps its place,
//! time and outcome, and only its text and files go. So the order of events, a
//! handoff and a resume stay as they were. The raised revision tells every
//! later reader that a quotation of the earlier one no longer stands.
use super::*;
use crate::{MASKED_ARGUMENTS, WITHDRAWN};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    sync::{Arc, Mutex, PoisonError},
};

/// Whether the text of this entry was deleted.
pub(crate) fn cleared(item: &Item) -> bool {
    item.revision > 1
}

/// Put `mark` in place of the text. False for an entry without text of its own.
pub(super) fn blank(event: &mut Entry, mark: &str) -> bool {
    match event {
        Entry::Words(Message {
            text,
            files,
            speaker,
            ..
        }) => {
            *text = mark.into();
            files.clear();
            *speaker = None;
        }
        Entry::Note(_, note) => note.text = mark.into(),
        Entry::ChildSettled(child) => child.result = mark.into(),
        Entry::ToolResult {
            text,
            view,
            from,
            gaps,
            repeats,
            files,
            ..
        }
        | Entry::LateTool {
            text,
            view,
            from,
            gaps,
            repeats,
            files,
            ..
        } => {
            *text = mark.into();
            *view = 0..text.len();
            from.clear();
            gaps.clear();
            repeats.clear();
            files.clear();
        }
        Entry::Answer { answer, .. } => {
            let blocks = std::mem::take(&mut answer.blocks);
            for mut block in blocks {
                let mut marks = 1;
                match &mut block {
                    // A result belongs to this call, so its name and ID stay.
                    Block::Call { args, .. } => args.0 = MASKED_ARGUMENTS.into(),
                    Block::Text(text) | Block::Result { text, .. } => *text = mark.into(),
                    // Signed bytes cannot be edited.
                    Block::Opaque { .. } | Block::Media { .. } => {
                        // A memory names a part by its number, so none may go missing.
                        let mut shown = Answer {
                            blocks: vec![block],
                            end: None,
                            native_stop: None,
                        };
                        crate::past::visible(&mut shown);
                        marks = shown.blocks.len().max(1);
                        block = Block::Text(mark.into());
                    }
                }
                answer.blocks.extend(std::iter::repeat_n(block, marks));
            }
            answer.native_stop = None;
        }
        _ => return false,
    }
    true
}

/// Whether something made from these sources repeats an entry that is gone.
fn quotes(from: &[SourceRef], gone: &BTreeSet<String>) -> bool {
    from.iter()
        .any(|source| gone.contains(crate::past::entry_of(source)))
}

/// The entries of one journal to replace so that none of `seqs` has text. A
/// result that only repeats one of them goes as well, with the arguments that
/// asked for it. So does a note that an engine recalled from one, and the copy
/// of an answer that the end of its run holds. `gone` names what was deleted in any
/// journal and takes what goes here.
fn edits(
    key: &SessionKey,
    lines: &[Json],
    seqs: &BTreeSet<u64>,
    gone: &mut BTreeSet<String>,
) -> Result<Vec<(u64, Json)>, StoreError> {
    let origins = validate(key, lines)?.origins;
    let mut changes = BTreeMap::new();
    let mut calls = HashMap::<String, u64>::new();
    let mut asked = Vec::new();
    let mut masked = HashSet::<(u64, String, String)>::new();
    let mut answered: HashMap<RunId, Vec<String>> = HashMap::new();
    for (index, line) in lines.iter().enumerate() {
        let seq = index as u64 + 1;
        let bad = || StoreError::Damaged { seq };
        let mut data: Value = serde_json::from_str(&line.0).map_err(|_| bad())?;
        let Some(raw) = data.get_mut("item") else {
            continue;
        };
        let mut item = crate::codec::decode(raw)?;
        let quoted = match &item.event {
            Entry::ToolResult { from, .. } | Entry::LateTool { from, .. } => quotes(from, gone),
            // What an engine recalled for a conversation holds the words too.
            Entry::Note(_, note) => quotes(&note.from, gone),
            Entry::Answer { answer, .. } => {
                for block in &answer.blocks {
                    if let Block::Call { id, .. } = block {
                        calls.insert(id.clone(), seq);
                    }
                }
                false
            }
            _ => false,
        };
        if quoted
            && let Entry::ToolResult { id, .. } | Entry::LateTool { id, .. } = &item.event
            && let Some(call) = calls.get(id)
        {
            // A search for the words repeats them.
            asked.push((*call, id.clone()));
        }
        if seqs.contains(&seq) || quoted {
            let source = crate::past::source_of(key, &origins, seq, 0, item.revision);
            let entry = crate::past::entry_of(&source).to_owned();
            if cleared(&item) {
                gone.insert(entry);
                continue;
            }
            if let Entry::Answer { answer, .. } = &item.event {
                let mut shown = answer.clone();
                crate::past::visible(&mut shown);
                let texts = shown.blocks.into_iter().filter_map(|block| match block {
                    Block::Text(text) if !text.trim().is_empty() => Some(text),
                    _ => None,
                });
                answered.entry(item.run).or_default().extend(texts);
            }
            masked.extend(arguments(&item, |_| true));
            if !blank(&mut item.event, WITHDRAWN) {
                continue;
            }
            gone.insert(entry);
            item.revision += 1;
        } else if let Entry::Ended {
            answer: Some(text), ..
        } = &mut item.event
            && let Some(answers) = answered.get(&item.run)
            && answers.iter().any(|answer| text.contains(answer.as_str()))
        {
            *text = WITHDRAWN.into();
        } else if let Entry::Shortened(shortened) = &mut item.event {
            // Notes that were kept beside a summary are copies of their own.
            let mut edited = false;
            for note in &mut shortened.notes {
                if !note.text.is_empty() && quotes(&note.from, gone) {
                    note.text.clear();
                    edited = true;
                }
            }
            if !edited {
                continue;
            }
        } else {
            continue;
        }
        *raw = crate::codec::encode(&item)?;
        changes.insert(seq, Json(data.to_string()));
    }
    for (seq, id) in asked {
        let bad = || StoreError::Damaged { seq };
        let line = changes.get(&seq).unwrap_or(&lines[seq as usize - 1]);
        let mut data: Value = serde_json::from_str(&line.0).map_err(|_| bad())?;
        let raw = data.get_mut("item").ok_or_else(bad)?;
        let mut item = crate::codec::decode(raw)?;
        masked.extend(arguments(&item, |call| call == id));
        if let Entry::Answer { answer, .. } = &mut item.event {
            for block in &mut answer.blocks {
                if let Block::Call { id: call, args, .. } = block
                    && *call == id
                {
                    args.0 = MASKED_ARGUMENTS.into();
                }
            }
        }
        *raw = crate::codec::encode(&item)?;
        changes.insert(seq, Json(data.to_string()));
    }
    masked.retain(|(_, _, args)| args != MASKED_ARGUMENTS);
    if masked.is_empty() {
        return Ok(changes.into_iter().collect());
    }
    // The question before the call and its permission hold the arguments again.
    for (index, line) in lines.iter().enumerate() {
        let seq = index as u64 + 1;
        let bad = || StoreError::Damaged { seq };
        let line = changes.get(&seq).unwrap_or(line);
        let mut data: Value = serde_json::from_str(&line.0).map_err(|_| bad())?;
        let mut edited = false;
        if let Some(raw) = data.get_mut("item") {
            let mut item = crate::codec::decode(raw)?;
            if let Entry::Question { call, .. } = &mut item.event
                && masked.contains(&(item.run.0, call.tool.clone(), call.args.clone()))
            {
                call.args = MASKED_ARGUMENTS.into();
                edited = true;
                *raw = crate::codec::encode(&item)?;
            }
        }
        let acts = data.get_mut("allowed").and_then(Value::as_array_mut);
        for act in acts.into_iter().flatten() {
            let text = |name: &str| act[name].as_str().map(str::to_owned);
            if let (Some(run), Some(tool), Some(args)) =
                (act["run"].as_u64(), text("tool"), text("args"))
                && masked.contains(&(run, tool, args))
            {
                act["args"] = MASKED_ARGUMENTS.into();
                crate::erase::reprint(act).ok_or_else(bad)?;
                edited = true;
            }
        }
        if edited {
            changes.insert(seq, Json(data.to_string()));
        }
    }
    Ok(changes.into_iter().collect())
}

/// The run, tool and arguments of the calls that an answer makes.
fn arguments(item: &Item, wanted: impl Fn(&str) -> bool) -> Vec<(u64, String, String)> {
    let Entry::Answer { answer, .. } = &item.event else {
        return vec![];
    };
    let calls = answer.blocks.iter().filter_map(|block| match block {
        Block::Call { id, tool, args, .. } if wanted(id) => {
            Some((item.run.0, tool.clone(), args.0.clone()))
        }
        _ => None,
    });
    calls.collect()
}

impl Sessions {
    /// Delete the text of these entries for good, and of their copies: in every
    /// fork, and in a result or a recalled note of any conversation that quotes them.
    /// Returns the entries of `key` that have no text any more. Structure such as
    /// a permission or the end of a run is left alone.
    ///
    /// # Errors
    /// Fails if a journal that holds a copy cannot be changed now. Repeating the
    /// call is safe and finishes the rest.
    pub fn clear(&self, key: &SessionKey, seqs: &[u64]) -> Result<Vec<u64>, StoreError> {
        // A fork keeps the number of a copied entry, so its origin and number name it everywhere.
        let first = |origins: &[(u64, String)], name: &str, seq: u64| {
            let origin = origins.iter().find(|(end, _)| seq <= *end);
            origin.map_or_else(|| name.to_owned(), |(_, origin)| origin.clone())
        };
        let own = self.origins(key)?;
        let mut roots = BTreeMap::<String, BTreeSet<u64>>::new();
        for &seq in seqs {
            let root = first(&own, &key.name, seq);
            roots.entry(root).or_default().insert(seq);
        }
        let mut gone = BTreeSet::new();
        let mut done = BTreeSet::new();
        let mut waiting = vec![key.clone()];
        // A fork can appear meanwhile. It was published before the edit of the
        // journal it copied, so the next look at the list finds it.
        while !waiting.is_empty() {
            for holder in waiting {
                let known = gone.len();
                self.clear_copy(&holder, &roots, first, &mut gone)?;
                if gone.len() > known {
                    // A journal before this one can quote what went here.
                    done.clear();
                }
                done.insert(holder.name);
            }
            waiting = self.keys(&key.owner)?;
            waiting.retain(|other| !done.contains(&other.name));
        }
        self.drop_files(&key.owner);
        let wanted: HashSet<_> = seqs.iter().copied().collect();
        Ok(self
            .items(key)?
            .iter()
            .filter(|item| cleared(item) && wanted.contains(&item.seq))
            .map(|item| item.seq)
            .collect())
    }

    fn clear_copy(
        &self,
        holder: &SessionKey,
        roots: &BTreeMap<String, BTreeSet<u64>>,
        first: impl Fn(&[(u64, String)], &str, u64) -> String,
        gone: &mut BTreeSet<String>,
    ) -> Result<(), StoreError> {
        // A damaged or newer journal shows its text to nobody, and would stand in
        // the way of every deletion. Any other failure can pass, and the text is
        // still there, so the caller has to hear of it.
        let origins = match self.origins(holder) {
            Err(StoreError::Damaged { .. } | StoreError::Newer { .. }) => return Ok(()),
            origins => origins?,
        };
        let here: BTreeSet<u64> = roots
            .iter()
            .flat_map(|(root, seqs)| seqs.iter().map(move |seq| (root, *seq)))
            .filter(|(root, seq)| first(&origins, &holder.name, *seq) == **root)
            .map(|(_, seq)| seq)
            .collect();
        if here.is_empty() {
            // Most journals quote nothing of it. Leave their writers alone.
            let lines = match self.journals.lines(holder) {
                Err(StoreError::Damaged { .. } | StoreError::Newer { .. }) => return Ok(()),
                lines => lines?,
            };
            let found = edits(holder, &lines, &here, &mut gone.clone());
            if !found.is_ok_and(|changes| !changes.is_empty()) {
                return Ok(());
            }
        }
        let target = holder.clone();
        let shared = Arc::new(Mutex::new(std::mem::take(gone)));
        let held = shared.clone();
        let change = Box::new(move |lines: &[Json]| {
            let mut gone = held.lock().unwrap_or_else(PoisonError::into_inner);
            edits(&target, lines, &here, &mut gone)
        });
        let edited = self.journals.edit(holder, change);
        *gone = std::mem::take(&mut *shared.lock().unwrap_or_else(PoisonError::into_inner));
        edited?;
        Ok(())
    }

    /// The copied ranges that the first line of a journal names.
    fn origins(&self, key: &SessionKey) -> Result<Vec<(u64, String)>, StoreError> {
        let bad = || StoreError::Damaged { seq: 1 };
        let Some(line) = self.journals.first(key)? else {
            return Ok(vec![]);
        };
        let opening: Value = serde_json::from_str(&line.0).map_err(|_| bad())?;
        match opening.get("origins") {
            Some(origins) => serde_json::from_value(origins.clone()).map_err(|_| bad()),
            None => Ok(vec![]),
        }
    }

    /// Delete originals of files that no entry names any more. One that stays
    /// for now goes with the next sweep.
    fn drop_files(&self, owner: &Owner) {
        let originals = crate::Originals::of(&self.root, owner, self.library.clone());
        let Ok(Some(leftovers)) = originals.leftovers() else {
            return;
        };
        let read = |key: SessionKey| Ok((self.journals.lines(&key)?, key));
        let journals = self.keys(owner).and_then(|keys| {
            let journals = keys.into_iter().map(read);
            journals.collect::<Result<Vec<_>, StoreError>>()
        });
        if let Ok(journals) = journals {
            let _ = leftovers.clear(journals.iter().map(|(lines, key)| (key, &lines[..])));
        }
    }

    /// The results of this owner's conversations that repeat records of the seat,
    /// by the ID of their line. A journal that cannot be read has none.
    #[must_use]
    pub fn told(&self, owner: &Owner) -> HashMap<String, Vec<SourceRef>> {
        let mut told = HashMap::new();
        for key in self.keys(owner).unwrap_or_default() {
            let Ok(journal) = self.journal(&key) else {
                continue;
            };
            for item in journal.items {
                let (Entry::ToolResult { from, .. } | Entry::LateTool { from, .. }) = item.event
                else {
                    continue;
                };
                if from.iter().any(|source| source.id.starts_with("record:")) {
                    let line = crate::past::source_of(&key, &journal.origins, item.seq, 0, 1);
                    told.insert(line.id, from);
                }
            }
        }
        told
    }

    /// Those of `sources` whose text was deleted since. One lookup answers for
    /// all of them. A source of another kind, or of a journal that cannot be
    /// read, is not among them.
    pub(crate) fn deleted(
        &self,
        owner: &Owner,
        sources: &[SourceRef],
    ) -> Result<Vec<SourceRef>, StoreError> {
        let asked: Vec<_> = sources
            .iter()
            .filter_map(|source| Some((source, crate::past::place_of(owner, source)?)))
            .collect();
        if asked.is_empty() {
            return Ok(vec![]);
        }
        let mut wanted = HashMap::<String, HashSet<u64>>::new();
        for (_, (name, seq)) in &asked {
            wanted.entry(name.clone()).or_default().insert(*seq);
        }
        let revisions = self.revisions(owner, &wanted)?;
        Ok(asked
            .into_iter()
            .filter(|(source, place)| {
                revisions
                    .get(place)
                    .is_some_and(|revision| *revision > source.revision)
            })
            .map(|(source, _)| source.clone())
            .collect())
    }
}

/// Mark the entries of a view whose text was deleted, without the placeholder.
pub(super) fn hide(items: &mut [Item]) -> BTreeSet<u64> {
    let gone = items.iter_mut().filter(|item| cleared(item));
    gone.map(|item| {
        blank(&mut item.event, "");
        item.seq
    })
    .collect()
}

#[cfg(test)]
mod tests;
