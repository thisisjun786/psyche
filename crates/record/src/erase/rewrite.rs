// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use crate::{Validated, codec, identity, past};
use psys_permission::fingerprint;
use psys_types::output::LOOK_BACK;
use serde_json::json;
use std::collections::{BTreeMap, HashSet};

/// The codes that each withdrawn message stated, by its source.
pub(crate) type Codes = BTreeMap<String, BTreeSet<String>>;

pub(crate) struct Snapshot {
    pub key: SessionKey,
    pub lines: Vec<Json>,
    pub batches: Vec<usize>,
    journal: Validated,
    losses: BTreeMap<u64, SourceRef>,
    markers: BTreeMap<SourceRef, u64>,
    locks: Locks,
}

impl Snapshot {
    pub fn new(key: SessionKey, lines: Vec<Json>, batches: Vec<usize>) -> Result<Self, StoreError> {
        let journal = crate::validate(&key, &lines)?;
        let mut markers = BTreeMap::new();
        for item in &journal.items {
            if let Entry::Withdrawn { source } = &item.event {
                markers.entry(source.clone()).or_insert(item.seq);
            }
        }
        Ok(Self {
            locks: locks(&lines)?,
            key,
            lines,
            journal,
            batches,
            losses: BTreeMap::new(),
            markers,
        })
    }

    /// Read every origin before changing any file. A fork can contain the
    /// only surviving copy, and a dependent note can have its own wording.
    pub fn collect(
        &mut self,
        fallen: &HashSet<String>,
        copies: &mut Copies,
        codes: &mut Codes,
    ) -> Result<(), StoreError> {
        for item in &self.journal.items {
            let seq = item.seq;
            let mut origin = self.key.clone();
            if let Some((_, name)) = self.journal.origins.iter().find(|(end, _)| seq <= *end) {
                origin.name.clone_from(name);
            }
            let line = past::line_source(&identity(&origin).to_string(), seq, 0, item.revision);
            let mut mark = |s: &SourceRef| {
                if fallen.contains(&s.id) || self.markers.contains_key(s) {
                    self.markers.entry(s.clone()).or_insert(u64::MAX);
                    self.losses.entry(seq).or_insert_with(|| s.clone());
                    return true;
                }
                false
            };
            let notes = match &item.event {
                Entry::Words(m) if mark(&line) => {
                    copies.remember_message(&m.text);
                    copies
                        .files
                        .extend(m.files.iter().map(|file| file.sha256.clone()));
                    let stated = std::mem::take(&mut copies.codes);
                    codes.entry(line.id).or_default().extend(stated);
                    continue;
                }
                Entry::Note(_, n) => {
                    if mark(&line) {
                        copies.remember(&n.text);
                    }
                    std::slice::from_ref(n)
                }
                Entry::Answer { answer, .. } => {
                    let mut visible = answer.clone();
                    past::visible(&mut visible);
                    for (part, block) in visible.blocks.iter().enumerate() {
                        if let Block::Text(text) = block
                            && mark(&past::line_source(
                                &identity(&origin).to_string(),
                                seq,
                                part,
                                item.revision,
                            ))
                        {
                            copies.remember(text);
                        }
                    }
                    continue;
                }
                Entry::ToolResult {
                    text, from, files, ..
                }
                | Entry::LateTool {
                    text, from, files, ..
                } => {
                    if mark(&line) {
                        copies.remember(text);
                        copies
                            .files
                            .extend(files.iter().map(|file| file.sha256.clone()));
                    }
                    for r in from {
                        mark(r);
                    }
                    continue;
                }
                Entry::ChildSettled(child) if mark(&line) => {
                    copies.remember(&child.result);
                    continue;
                }
                Entry::Shortened(s) => {
                    for r in &s.from {
                        mark(r);
                    }
                    &s.notes
                }
                Entry::RebuildProgress { from, .. } => {
                    for r in from {
                        mark(r);
                    }
                    continue;
                }
                _ => continue,
            };
            for note in notes {
                let mut lost = false;
                for source in &note.from {
                    lost |= mark(source);
                }
                if lost {
                    copies.remember(&note.text);
                }
            }
        }
        // A phrase that this person uses again is not removed elsewhere.
        let mut stored = Copies {
            tokens: self.locks.keys().cloned().collect(),
            ..Copies::default()
        };
        let restated = self.restated(&stored);
        stored.tokens.retain(|token| !restated.contains(token));
        copies.tokens.append(&mut stored.tokens);
        Ok(())
    }

    /// Withdrawn messages no longer count, so a phrase returns to the filter
    /// when the person withdraws the message that restated it. A parent model
    /// writes the messages of a child, and cannot restate a phrase.
    fn restated(&self, copies: &Copies) -> BTreeSet<Token> {
        if self.parent().is_some() {
            return BTreeSet::new();
        }
        let kept = self
            .journal
            .items
            .iter()
            .filter(|item| !self.losses.contains_key(&item.seq))
            .map(|item| &item.event);
        copies.restated(&self.locks, kept)
    }

    fn parent(&self) -> Option<&SessionKey> {
        match self.journal.items.first().map(|item| &item.event) {
            Some(Entry::Opened(opening)) => opening.parent.as_ref().map(|first| &first.parent),
            _ => None,
        }
    }

    /// Codes of the withdrawn messages that this journal refers to.
    fn codes(&self, codes: &Codes) -> Copies {
        let mut own = Copies::default();
        for source in self.markers.keys() {
            own.codes
                .extend(codes.get(&source.id).into_iter().flatten().cloned());
        }
        // A parent model writes the words of a delegated task. Only a person
        // can state a code again and so keep it.
        if self.parent().is_none() {
            for item in &self.journal.items {
                if let Entry::Words(m) = &item.event
                    && !self.losses.contains_key(&item.seq)
                {
                    own.keep_codes_in(&m.text);
                }
            }
        }
        own
    }

    /// Preserve envelopes, offsets, request boundaries and raw gaps. Only
    /// affected items get a replacement payload. Keep markers even across a
    /// second sweep so the cleaned original cannot revive an old handoff.
    pub fn rewrite(&mut self, copies: &Copies, requesting: bool) -> Result<bool, StoreError> {
        let mut changed = false;
        let child = self
            .journal
            .items
            .first()
            .is_some_and(|item| matches!(&item.event, Entry::Opened(o) if o.parent.is_some()));
        let mut results = BTreeMap::new();
        // Lines whose text this sweep changes, and what repeated them.
        let mut edited = HashSet::new();
        let mut quotes = Quotes::default();
        let mut invalid = BTreeSet::new();
        let own = |seq, revision| {
            let mut key = self.key.clone();
            let origins = &self.journal.origins;
            if let Some((_, name)) = origins.iter().find(|(end, _)| seq <= *end) {
                key.name.clone_from(name);
            }
            past::line_source(&identity(&key).to_string(), seq, 0, revision)
        };
        for (index, line) in self.lines.iter_mut().enumerate() {
            let seq = index as u64 + 1;
            let bad = || StoreError::Damaged { seq };
            let mut data: Value = serde_json::from_str(&line.0).map_err(|_| bad())?;
            let original = data.clone();
            if let Some(raw) = data.get_mut("item") {
                let mut item = codec::decode(raw)?;
                let old = item.event.clone();
                if let Some(source) = self.losses.get(&seq)
                    && self.markers[source] > seq
                {
                    invalid.insert(source.clone());
                }
                copies.scrub(&mut item.event);
                quotes.see(&item);
                if let Entry::ToolResult {
                    id,
                    text,
                    view,
                    from,
                    gaps,
                    files,
                    ..
                }
                | Entry::LateTool {
                    id,
                    text,
                    view,
                    from,
                    gaps,
                    files,
                    ..
                } = &mut item.event
                {
                    // No comparison finds a file, unlike the text of the result.
                    if self.losses.contains_key(&seq) {
                        files.clear();
                    }
                    let arguments = quotes.open.remove(id);
                    let gone = |source: &SourceRef| self.markers.contains_key(source);
                    if from
                        .iter()
                        .any(|source| gone(source) || edited.contains(line_of(&source.id)))
                    {
                        super::drop_quote((text, view, gaps, files), from, gone);
                        quotes.gone.insert(seq);
                        quotes.arguments.extend(arguments);
                        // Its source only repeated the withdrawn words and stays. A
                        // summary made from the slice cannot, so withdraw the result.
                        if from.is_empty() {
                            let source = own(seq, item.revision);
                            self.markers.entry(source.clone()).or_insert(u64::MAX);
                            invalid.insert(source);
                        }
                    }
                }
                if item.event != old
                    && let Entry::ToolResult { text, .. } | Entry::LateTool { text, .. } = &old
                {
                    results.insert(seq, copies.result_spans(text));
                }
                if self.losses.contains_key(&seq) || item.event != old {
                    edited.insert(line_of(&own(seq, 1).id).to_owned());
                }
                match &mut item.event {
                    Entry::Words(m) if self.losses.contains_key(&seq) => {
                        m.text = WITHDRAWN.into();
                        m.files.clear();
                    }
                    Entry::Words(m) if child => {
                        copies.redact_reply(&mut m.text);
                    }
                    Entry::Note(_, n) if self.losses.contains_key(&seq) => {
                        n.text.clear();
                        // Keep only the tombstone needed by replay and Past.
                        n.from = vec![self.losses[&seq].clone()];
                    }
                    Entry::Withdrawn { source } => {
                        invalid.remove(source);
                    }
                    Entry::Shortened(s) => {
                        s.views.retain(|(seq, _)| !quotes.gone.contains(seq));
                        for (id, view) in &mut s.views {
                            if let Some(spans) = results.get(id) {
                                Copies::remap(view, spans);
                            }
                        }
                        for note in &mut s.notes {
                            if note.from.iter().any(|r| self.markers.contains_key(r)) {
                                note.text.clear();
                            }
                        }
                        invalidate(&mut s.summary, &mut s.from, &invalid, &self.markers);
                    }
                    Entry::RebuildProgress { summary, from, .. } => {
                        invalidate(summary, from, &invalid, &self.markers);
                    }
                    _ => {}
                }
                if item.event != old {
                    *raw = codec::encode(&item)?;
                }
            }
            if let Some(Value::String(note)) = data.get_mut("note") {
                copies.raw_note(note);
            }
            if let Some(Value::Array(batch)) = data.get_mut("allowed") {
                for act in batch {
                    let tool = act["tool"].as_str().ok_or_else(bad)?.to_owned();
                    let Some(Value::String(args)) = act.get_mut("args") else {
                        return Err(bad());
                    };
                    if copies.arguments(&tool, args) {
                        reprint(act).ok_or_else(bad)?;
                    }
                }
            }
            if data != original {
                line.0 = data.to_string();
                changed = true;
            }
        }
        if !edited.is_empty() {
            changed |= quotes.redact_calls(&mut self.lines)?;
        }

        let before = self.lines.len();
        for (source, _) in self.markers.iter().filter(|(_, seq)| **seq == u64::MAX) {
            let last = self.journal.items.last().ok_or(StoreError::Taken)?;
            let marker = Item {
                seq: self.lines.len() as u64 + 1,
                run: last.run,
                at: crate::entries::now()?,
                revision: 1,
                event: Entry::Withdrawn {
                    source: source.clone(),
                },
            };
            self.lines
                .push(Json(json!({"item":codec::encode(&marker)?}).to_string()));
        }
        if before < self.lines.len() {
            changed = true;
            self.batches.push(self.lines.len() - before);
        }
        // Keep a restated token too. It applies again if the person withdraws
        // the message that restated it.
        let count = self.lines.len() - before
            + self
                .journal
                .items
                .iter()
                .filter(|item| matches!(item.event, Entry::Withdrawn { .. }))
                .count();
        let mut locks = if child {
            Locks::new()
        } else {
            self.locks.clone()
        };
        for token in &copies.tokens {
            let since = match self.locks.get(token) {
                Some(&since) if !copies.fresh.contains(token) => since,
                _ => count,
            };
            locks.insert(token.clone(), since);
        }
        // The requesting session can withdraw a line that only exists in
        // a fork. Its marker alone cannot catch a reply after restart.
        changed |= requesting && !self.markers.is_empty() && locks != self.locks;
        if changed {
            let first = &mut self.lines[0];
            let mut opening: Value =
                serde_json::from_str(&first.0).map_err(|_| StoreError::Damaged { seq: 1 })?;
            opening["erased"] = json!(locks.keys().collect::<Vec<_>>());
            opening["erased_since"] = json!(locks.values().collect::<Vec<_>>());
            first.0 = opening.to_string();
            crate::validate(&self.key, &self.lines)?;
        }
        Ok(changed)
    }
}

/// A line without its part. A result repeats blocks of an answer, and any
/// change to that answer can be in the slice it holds.
fn line_of(source: &str) -> &str {
    source.rsplit_once('/').map_or(source, |(line, _)| line)
}

/// Calls that read this journal, and the ones whose result is dropped. The
/// model often searches for the very words that it remembers of a line.
#[derive(Default)]
struct Quotes {
    /// Arguments by call ID, until the call has a result.
    open: BTreeMap<String, String>,
    gone: BTreeSet<u64>,
    arguments: BTreeSet<String>,
}

impl Quotes {
    fn see(&mut self, item: &Item) {
        let Entry::Answer { answer, .. } = &item.event else {
            return;
        };
        for block in &answer.blocks {
            if let Block::Call { id, tool, args, .. } = block
                && tool == LOOK_BACK
            {
                self.open.insert(id.clone(), args.0.clone());
            }
        }
    }

    /// The result of a call still under way will be dropped as well.
    fn redact_calls(mut self, lines: &mut [Json]) -> Result<bool, StoreError> {
        self.arguments.extend(self.open.into_values());
        self.arguments.remove(MASKED_ARGUMENTS);
        if self.arguments.is_empty() {
            return Ok(false);
        }
        let mut changed = false;
        for (index, line) in lines.iter_mut().enumerate() {
            if !line.0.contains(LOOK_BACK) {
                continue;
            }
            let bad = || StoreError::Damaged {
                seq: index as u64 + 1,
            };
            let mut data: Value = serde_json::from_str(&line.0).map_err(|_| bad())?;
            let mut edited = false;
            if let Some(raw) = data.get_mut("item") {
                let mut item = codec::decode(raw)?;
                match &mut item.event {
                    Entry::Answer { answer, .. } => {
                        for block in &mut answer.blocks {
                            if let Block::Call { tool, args, .. } = block
                                && tool == LOOK_BACK
                                && self.arguments.contains(&args.0)
                            {
                                args.0 = MASKED_ARGUMENTS.into();
                                edited = true;
                            }
                        }
                    }
                    Entry::Question { call, .. }
                        if call.tool == LOOK_BACK && self.arguments.contains(&call.args) =>
                    {
                        call.args = MASKED_ARGUMENTS.into();
                        edited = true;
                    }
                    _ => {}
                }
                if edited {
                    *raw = codec::encode(&item)?;
                }
            }
            for act in data
                .get_mut("allowed")
                .and_then(Value::as_array_mut)
                .into_iter()
                .flatten()
            {
                if act["tool"] == LOOK_BACK
                    && act["args"]
                        .as_str()
                        .is_some_and(|args| self.arguments.contains(args))
                {
                    act["args"] = json!(MASKED_ARGUMENTS);
                    reprint(act).ok_or_else(bad)?;
                    edited = true;
                }
            }
            if edited {
                line.0 = data.to_string();
                changed = true;
            }
        }
        Ok(changed)
    }
}

/// A repeated read is compared by the fingerprint of its arguments.
fn reprint(act: &mut Value) -> Option<()> {
    if act["kind"] != "read" {
        return Some(());
    }
    let call = Call {
        act: Act {
            id: act["id"].as_u64()?,
            rev: act["rev"].as_u64()?,
            kind: Kind::Read,
        },
        tool: act["tool"].as_str()?.into(),
        args: act["args"].as_str()?.into(),
    };
    act["print"] = json!(fingerprint(RunId(act["run"].as_u64()?), &call));
    Some(())
}

/// What to remove from each journal. An unrelated conversation can use the
/// same number, so a code is removed only from journals that refer to its
/// message and from the children they started. Collect every journal first.
pub(crate) fn scope(journals: &[&Snapshot], copies: &Copies, codes: &Codes) -> Vec<Copies> {
    let own: Vec<Copies> = journals.iter().map(|j| j.codes(codes)).collect();
    (0..journals.len())
        .map(|start| {
            let mut all = copies.clone();
            let mut next = Some(start);
            let mut root = start;
            for _ in 0..journals.len() {
                let Some(at) = next else { break };
                root = at;
                all.codes.extend(own[at].codes.iter().cloned());
                next = journals[at]
                    .parent()
                    .and_then(|parent| journals.iter().position(|j| j.key == *parent));
            }
            // A child follows the person's words in the conversation it serves.
            let restated = journals[root].restated(&all);
            let fresh = &all.fresh;
            all.tokens
                .retain(|token| fresh.contains(token) || !restated.contains(token));
            all
        })
        .collect()
}

fn invalidate(
    text: &mut String,
    from: &mut Vec<SourceRef>,
    invalid: &BTreeSet<SourceRef>,
    markers: &BTreeMap<SourceRef, u64>,
) {
    if !invalid.is_empty() || from.iter().any(|s| markers.contains_key(s)) {
        text.clear();
        for source in invalid {
            if !from.contains(source) {
                from.push(source.clone());
            }
        }
    }
}
