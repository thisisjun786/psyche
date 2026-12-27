// SPDX-License-Identifier: MIT
//! Keep the identity and ordering of a record while removing its contents.
//! A late provider reply can arrive after the original has already been erased.
use crate::{MASKED_ARGUMENTS, Session, Store, StoreError};
use psyche_types::*;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    ops::Range,
    sync::{Arc, RwLock, RwLockReadGuard},
};

mod rewrite;
pub(crate) use rewrite::Snapshot;

pub const WITHDRAWN: &str = "[withdrawn by the user]";

/// Retain only a length and a digest for matching later verbatim copies.
/// This is a comparison token, not a guarantee against guessing short inputs.
#[derive(Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct Copies(BTreeSet<(usize, [u8; 32])>);

impl Copies {
    pub(crate) fn read(lines: &[Json]) -> Result<Self, StoreError> {
        let Some(first) = lines.first() else {
            return Ok(Self::default());
        };
        let damaged = || StoreError::Damaged { seq: 1 };
        let opening: Value = serde_json::from_str(&first.0).map_err(|_| damaged())?;
        opening.get("erased").map_or_else(
            || Ok(Self::default()),
            |value| serde_json::from_value(value.clone()).map_err(|_| damaged()),
        )
    }

    fn remember(&mut self, text: &str) {
        if !text.is_empty() && text != WITHDRAWN {
            self.0.insert((text.len(), Sha256::digest(text).into()));
        }
    }

    // A quoted sentence can be shorter than the arrival containing it.
    // Match fragments in replies and tools, never in independent evidence.
    fn remember_message(&mut self, text: &str) {
        self.remember(text);
        for sentence in text.split(['.', '!', '?', '\n']) {
            let part = sentence.trim();
            if part != text && part.len() >= 8 && part.split_whitespace().nth(1).is_some() {
                self.remember(part);
            }
        }
    }

    fn spans(&self, text: &str) -> Vec<(usize, usize)> {
        let word = |c: char| c.is_alphanumeric() || c == '_';
        let mut spans = Vec::new();
        for &(size, digest) in &self.0 {
            if size == 0 || size > text.len() {
                continue;
            }
            for (start, _) in text
                .char_indices()
                .take_while(|(i, _)| *i <= text.len() - size)
            {
                let end = start + size;
                let Some(candidate) = text.get(start..end) else {
                    continue;
                };
                if (candidate.starts_with(word) && text[..start].ends_with(word))
                    || (candidate.ends_with(word) && text[end..].starts_with(word))
                    || <[u8; 32]>::from(Sha256::digest(candidate)) != digest
                    || text[..start].rfind('[').is_some_and(|i| {
                        start - i < WITHDRAWN.len() && text[i..].starts_with(WITHDRAWN)
                    })
                {
                    continue;
                }
                spans.push((start, end));
            }
        }
        spans.sort_unstable();
        let mut merged: Vec<(usize, usize)> = Vec::new();
        for (start, end) in spans {
            if let Some(last) = merged.last_mut()
                && start < last.1
            {
                last.1 = last.1.max(end);
            } else {
                merged.push((start, end));
            }
        }
        merged
    }

    fn redact(&self, text: &mut String) -> bool {
        let spans = self.spans(text);
        if spans.is_empty() {
            return false;
        }
        self.replace(text, &spans);
        true
    }

    // Host recovery stores a few control records in the legacy note slot.
    // A phrase like "workers gone" or an act number is not a quotation there.
    pub(super) fn raw_note(&self, note: &mut String) {
        if matches!(note.as_str(), "parked" | "workers gone")
            || ["survivor ", "take-back "].iter().any(|prefix| {
                note.strip_prefix(prefix)
                    .is_some_and(|s| s.parse::<u64>().is_ok())
            })
        {
            return;
        }
        if let Some((id, output)) = note
            .strip_prefix("cut-output ")
            .and_then(|s| s.split_once(' '))
            && id.parse::<u64>().is_ok()
        {
            let mut text = output.to_owned();
            if self.redact(&mut text) {
                *note = format!("cut-output {id} {text}");
            }
            return;
        }
        self.redact(note);
    }

    fn replace(&self, text: &mut String, spans: &[(usize, usize)]) {
        let mut out = String::new();
        let mut end = 0;
        for &(start, next) in spans {
            out.push_str(&text[end..start]);
            out.push_str(WITHDRAWN);
            end = next;
        }
        out.push_str(&text[end..]);
        *text = out;
    }

    // Translate both ends of a recorded result view. A boundary inside a
    // removed span rounds inward, never exposing previously hidden output.
    fn remap(view: &mut Range<usize>, spans: &[(usize, usize)]) {
        let translate = |at: usize, right: bool| {
            let (mut old, mut new) = (0, 0);
            for &(start, end) in spans {
                if at <= start {
                    break;
                }
                new += start - old;
                if at < end {
                    return new + if right { WITHDRAWN.len() } else { 0 };
                }
                new += WITHDRAWN.len();
                old = end;
            }
            new + (at - old)
        };
        view.end = translate(view.end, false);
        view.start = translate(view.start, true).min(view.end);
    }

    // Check every string token, including escaped strings and duplicate keys.
    // Refuse a protected block as a unit instead of editing signed bytes.
    pub(super) fn copied_json(&self, raw: &str) -> bool {
        if self.0.is_empty() {
            return false;
        }
        if !self.spans(raw).is_empty() {
            return true;
        }
        let mut bytes = raw.bytes().enumerate();
        while let Some((start, _)) = bytes.find(|(_, b)| *b == b'"') {
            while let Some((end, b)) = bytes.next() {
                if b == b'\\' {
                    bytes.next();
                } else if b == b'"' {
                    if let Ok(value) = serde_json::from_str::<String>(&raw[start..=end])
                        && !self.spans(&value).is_empty()
                    {
                        return true;
                    }
                    break;
                }
            }
        }
        false
    }

    fn arguments(&self, tool: &str, args: &mut String) -> bool {
        if args == MASKED_ARGUMENTS || !self.copied_json(args) {
            return false;
        }
        // A delegated task is a message. Do not modify any restriction, tool
        // argument or permission in order to make a call executable.
        #[derive(Deserialize)]
        struct Delegation<'a> {
            #[serde(borrow)]
            task: &'a serde_json::value::RawValue,
        }
        if tool == "delegate"
            && let Ok(value) = serde_json::from_str::<Delegation>(args)
            && let Ok(mut task) = serde_json::from_str::<String>(value.task.get())
            && self.redact(&mut task)
        {
            // Replace only that token. Never collapse duplicate keys into
            // a formerly invalid request that could pass validation.
            let token = value.task.get();
            let start = token.as_ptr() as usize - args.as_ptr() as usize;
            args.replace_range(start..start + token.len(), &Value::String(task).to_string());
            if !self.copied_json(args) {
                return true;
            }
        }
        *args = MASKED_ARGUMENTS.into();
        true
    }

    // History joins text blocks. Apply matches across those boundaries too,
    // keeping the block positions that identify independently sourced parts.
    fn scrub_split_text(&self, answer: &mut Answer) {
        let mut displayed = answer.clone();
        crate::past::visible(&mut displayed);
        let mut joined = String::new();
        let mut boundaries = Vec::new();
        for block in &displayed.blocks {
            if let Block::Text(text) = block {
                if !joined.is_empty() {
                    boundaries.push(joined.len());
                }
                joined.push_str(text);
            }
        }
        if boundaries.is_empty() {
            return;
        }
        let spans = self.spans(&joined);
        if !spans
            .iter()
            .any(|&(start, end)| boundaries.iter().any(|&b| start < b && b < end))
        {
            return;
        }
        let mut offset = 0;
        for block in &mut displayed.blocks {
            let Block::Text(text) = block else { continue };
            let next = offset + text.len();
            for &(start, end) in spans.iter().rev() {
                if start < next && offset < end {
                    let range = start.saturating_sub(offset)..end.min(next) - offset;
                    text.replace_range(range, if start >= offset { WITHDRAWN } else { "" });
                }
            }
            offset = next;
        }
        // Never retain or edit signed bytes containing a fragment.
        answer.blocks = displayed.blocks;
    }

    pub(super) fn scrub(&self, event: &mut Entry) {
        if self.0.is_empty() {
            return;
        }
        match event {
            // An independent user message or sourced note can have identical
            // wording. The journal removes them only by their source identity.
            Entry::Note(_, n) if n.from.is_empty() => {
                self.redact(&mut n.text);
            }
            Entry::Answer { answer, .. } => {
                self.scrub_split_text(answer);
                for block in &mut answer.blocks {
                    match block {
                        Block::Text(t) | Block::Result { text: t, .. } => {
                            self.redact(t);
                        }
                        Block::Call { tool, args, .. } => {
                            self.arguments(tool, &mut args.0);
                        }
                        Block::Opaque { raw, .. } if self.copied_json(&raw.0) => {
                            *block = Block::Text(WITHDRAWN.into());
                        }
                        _ => {}
                    }
                }
                if let Some(stop) = &mut answer.native_stop {
                    self.redact(stop);
                }
            }
            Entry::Question { call, .. } => {
                self.arguments(&call.tool, &mut call.args);
            }
            Entry::ChildStarted(c) => {
                if c.carry.as_ref().is_some_and(|v| self.copied_json(&v.0)) {
                    c.carry = None;
                }
            }
            Entry::ChildSettled(c) => {
                self.redact(&mut c.result);
            }
            Entry::ToolResult { text, view, .. } | Entry::LateTool { text, view, .. } => {
                let spans = self.spans(text);
                if !spans.is_empty() {
                    Self::remap(view, &spans);
                    self.replace(text, &spans);
                }
            }
            Entry::Shortened(s) => {
                self.redact(&mut s.summary);
                for note in &mut s.notes {
                    self.redact(&mut note.text);
                }
            }
            Entry::RebuildProgress { summary, .. } => {
                self.redact(summary);
            }
            Entry::Ended {
                answer: Some(text), ..
            } => {
                self.redact(text);
            }
            Entry::Retrying { reason, .. }
            | Entry::ModelChanged { reason, .. }
            | Entry::PlugFailed { why: reason, .. } => {
                self.redact(reason);
            }
            Entry::Used(r) => {
                for text in [&mut r.actual_model, &mut r.account, &mut r.miss_reason]
                    .into_iter()
                    .flatten()
                {
                    self.redact(text);
                }
            }
            _ => {}
        }
    }
}

/// Host-only view of a parent's comparison tokens. A child receives neither
/// original words nor permission to change or persist the parent filter.
#[derive(Clone)]
pub struct WithdrawalFilter(Arc<RwLock<Copies>>);

impl WithdrawalFilter {
    pub(super) fn read(lines: &[Json]) -> Result<Self, StoreError> {
        Ok(Self(Arc::new(RwLock::new(Copies::read(lines)?))))
    }

    /// A late stream must compare its complete reply before publishing it.
    pub fn requires_buffering(&self) -> bool {
        !self.0.read().expect("withdrawal filter").0.is_empty()
    }
}

impl<S: Store> Session<S> {
    pub fn withdrawal_filter(&self) -> WithdrawalFilter {
        self.erased.clone()
    }

    pub fn guard_child(&mut self, parent: WithdrawalFilter) {
        self.parent_filter = Some(parent);
    }

    pub(super) fn filters(&self) -> impl Iterator<Item = RwLockReadGuard<'_, Copies>> {
        std::iter::once(&self.erased)
            .chain(self.parent_filter.iter())
            .map(|f| f.0.read().expect("withdrawal filter"))
    }

    /// Apply the same comparison to the host's transient history as to journal writes.
    pub fn redact_call(&self, call: &mut Call) {
        for filter in self.filters() {
            filter.arguments(&call.tool, &mut call.args);
        }
    }

    pub fn redact_copies(&self, text: &mut String) {
        for filter in self.filters() {
            filter.redact(text);
        }
    }

    /// The seat has fenced these sources and the withdrawal markers are durable.
    /// Do not reopen the writer here: an opening resets single-use read grants.
    pub async fn purge_withdrawals(&mut self, fallen: &[SourceRef]) -> Result<(), StoreError> {
        if let Some(error) = &self.failed {
            return Err(error.clone());
        }
        self.failed = Some(StoreError::Unsure("journal erasure interrupted".into()));
        let Some(purge) = self.writer.purge() else {
            return Err(StoreError::Unsure(
                "This store cannot erase journal contents.".into(),
            ));
        };
        let lines = purge
            .purge(&self.writer, self.lines.len() as u64, fallen)
            .await?;
        if lines.len() < self.lines.len() {
            return Err(StoreError::Taken);
        }
        let restored = crate::validate(self.key(), &lines)?;
        *self.erased.0.write().expect("withdrawal filter") = Copies::read(&lines)?;
        self.lines = lines;
        self.items = restored.items;
        self.checked = restored.checked;
        // Preserve denials for launches from this opening.
        for (key, value) in &mut self.begun {
            if value.is_some() && restored.begun.get(key) != Some(value) {
                *value = None;
            }
        }
        self.failed = None;
        Ok(())
    }
}
