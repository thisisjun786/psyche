// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use crate::{Validated, codec, identity, past};
use psys_permission::fingerprint;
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
                Entry::ToolResult { text, .. } | Entry::LateTool { text, .. } if mark(&line) => {
                    copies.remember(text);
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
        let mut invalid = BTreeSet::new();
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
                if item.event != old
                    && let Entry::ToolResult { text, .. } | Entry::LateTool { text, .. } = &old
                {
                    results.insert(seq, copies.result_spans(text));
                }
                match &mut item.event {
                    Entry::Words(m) if self.losses.contains_key(&seq) => m.text = WITHDRAWN.into(),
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
                    if copies.arguments(&tool, args) && act["kind"] == "read" {
                        let call = Call {
                            act: Act {
                                id: act["id"].as_u64().ok_or_else(bad)?,
                                rev: act["rev"].as_u64().ok_or_else(bad)?,
                                kind: Kind::Read,
                            },
                            tool,
                            args: act["args"].as_str().ok_or_else(bad)?.into(),
                        };
                        act["print"] = json!(fingerprint(
                            RunId(act["run"].as_u64().ok_or_else(bad)?),
                            &call
                        ));
                    }
                }
            }
            if data != original {
                line.0 = data.to_string();
                changed = true;
            }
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
