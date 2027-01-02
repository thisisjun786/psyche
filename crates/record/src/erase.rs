// SPDX-License-Identifier: AGPL-3.0-only
//! Keep the identity and ordering of a record while removing its contents.
//! A late provider reply can arrive after the original has already been erased.
use crate::{MASKED_ARGUMENTS, Session, Store, StoreError, codec};
use psys_types::*;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    cell::LazyCell,
    collections::{BTreeMap, BTreeSet},
    ops::Range,
    sync::{Arc, RwLock, RwLockReadGuard},
};

mod rewrite;
mod token;
pub(crate) use rewrite::{Codes, Snapshot, reprint, scope};
use token::Token;

/// Every token a journal stores, with the number of withdrawals the journal
/// held when the token was last removed. A fork renumbers its lines but keeps
/// each withdrawal in order, so this count stays valid there.
type Locks = BTreeMap<Token, usize>;

pub const WITHDRAWN: &str = psys_types::output::WITHDRAWN;

/// Remove a result that repeats withdrawn lines. A slice of a line matches no
/// comparison token, so nothing of the text can stay. Only the sources that
/// are gone are kept, for the readers that check them.
pub(crate) fn drop_quote(event: &mut Entry, gone: impl Fn(&SourceRef) -> bool) {
    if let Entry::ToolResult {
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
    } = event
    {
        *text = WITHDRAWN.into();
        *view = 0..text.len();
        gaps.clear();
        repeats.clear();
        files.clear();
        from.retain(gone);
    }
}

/// Mask each search whose result is wiped, and each without a result yet. The
/// model often searches for the very words that it remembers of a line.
pub(crate) fn mask_searches(items: &mut [Item], wiped: &std::collections::HashSet<u64>) {
    // Backwards, so that a call ID used again belongs to its own result.
    let mut results = BTreeMap::new();
    for item in items.iter_mut().rev() {
        match &mut item.event {
            Entry::ToolResult { id, .. } | Entry::LateTool { id, .. } => {
                results.insert(id.clone(), wiped.contains(&item.seq));
            }
            Entry::Answer { answer, .. } => {
                for block in &mut answer.blocks {
                    if let Block::Call { id, tool, args, .. } = block
                        && results.remove(id).unwrap_or(true)
                        && tool == psys_types::output::LOOK_BACK
                    {
                        args.0 = MASKED_ARGUMENTS.into();
                    }
                }
            }
            _ => {}
        }
    }
}

/// Comparison tokens for later verbatim copies. Short inputs can be guessed.
#[derive(Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(transparent)]
pub(crate) struct Copies {
    tokens: BTreeSet<Token>,
    /// A reply often repeats only the number from a message. Keep those codes
    /// in memory during a sweep. A stored digest of one could be guessed.
    #[serde(skip)]
    codes: BTreeSet<String>,
    /// The text that this sweep removes, by its token. An earlier restatement
    /// does not keep such a token.
    #[serde(skip)]
    fresh: BTreeMap<Token, Arc<str>>,
    /// Hashes of the files that go with withdrawn words. A saved tail that
    /// names one still holds the message.
    #[serde(skip)]
    files: BTreeSet<String>,
}

/// Read the tokens from the first line. A journal from before the counts were
/// stored treats each token as removed by its latest withdrawal.
fn locks(lines: &[Json]) -> Result<Locks, StoreError> {
    let Some(first) = lines.first() else {
        return Ok(Locks::new());
    };
    let damaged = || StoreError::Damaged { seq: 1 };
    let opening: Value = serde_json::from_str(&first.0).map_err(|_| damaged())?;
    let Some(erased) = opening.get("erased") else {
        return Ok(Locks::new());
    };
    let tokens: Vec<Token> = serde_json::from_value(erased.clone()).map_err(|_| damaged())?;
    let since: Vec<usize> = match opening.get("erased_since") {
        Some(value) => serde_json::from_value(value.clone()).map_err(|_| damaged())?,
        None => vec![withdrawals(lines); tokens.len()],
    };
    if since.len() != tokens.len() {
        return Err(damaged());
    }
    Ok(tokens.into_iter().zip(since).collect())
}

fn withdrawals(lines: &[Json]) -> usize {
    lines
        .iter()
        .filter_map(|line| serde_json::from_str::<Value>(&line.0).ok())
        .filter(|line| line["item"]["kind"] == "withdrawn")
        .count()
}

/// Where `text` repeats any of `originals` as whole words, as disjoint spans in
/// order. A short message like "east" is not a copy inside "northeast".
pub fn quotes<'a>(text: &str, originals: impl IntoIterator<Item = &'a str>) -> Vec<(usize, usize)> {
    let edges = LazyCell::new(|| token::Edges::new(text));
    let mut spans = Vec::new();
    for original in originals {
        token::overlapping(text, original, |start, end| {
            if edges.allow(start, end) {
                spans.push((start, end));
            }
        });
    }
    merge(spans)
}

/// Put the placeholder in place of each span. They are disjoint and in order.
pub fn cover(text: &mut String, spans: &[(usize, usize)]) {
    if spans.is_empty() {
        return;
    }
    let mut out = String::with_capacity(text.len());
    let mut end = 0;
    for &(start, next) in spans {
        out.push_str(&text[end..start]);
        out.push_str(WITHDRAWN);
        end = next;
    }
    out.push_str(&text[end..]);
    *text = out;
}

/// Join spans that share text, so no part of either stays between them.
fn merge(mut spans: Vec<(usize, usize)>) -> Vec<(usize, usize)> {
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

/// A long number or a password-like word. Dates, times and years are common
/// in unrelated replies and do not identify this message. "My PIN is 1984"
/// still states a code.
fn codes(text: &str) -> impl Iterator<Item = &str> {
    let mut before = "";
    text.split(|c: char| c.is_whitespace() || "\"'`,;()[]{}<>".contains(c))
        .filter(|word| !word.is_empty())
        .map(move |word| {
            let last = std::mem::replace(&mut before, word);
            let stated = last.ends_with([':', '='])
                || ["is", "pin", "code", "number", "password", "passcode"]
                    .iter()
                    .any(|name| last.eq_ignore_ascii_case(name))
                || ["\u{bc88}\u{d638}", "\u{c554}\u{d638}", "\u{cf54}\u{b4dc}"]
                    .iter()
                    .any(|name| last.contains(name));
            let word = word.trim_matches(|c: char| !c.is_ascii_alphanumeric());
            // A Korean particle can follow the number without a space.
            let end = word.find(|c: char| !c.is_ascii()).unwrap_or(word.len());
            let word = word[..end].trim_end_matches(|c: char| !c.is_ascii_alphanumeric());
            (word, stated)
        })
        .filter(|(word, stated)| {
            let digits = word.bytes().filter(u8::is_ascii_digit).count();
            let has = |f: fn(&u8) -> bool| word.bytes().any(|b| f(&b));
            let year =
                !stated && word.len() == 4 && (word.starts_with("19") || word.starts_with("20"));
            let date = digits == 8
                && word.len() == 10
                && word
                    .bytes()
                    .filter(|b| matches!(b, b'-' | b'/' | b'.'))
                    .count()
                    == 2;
            let long = digits >= 4 && !year && !date && !word.contains(':');
            let password = word.len() >= 8
                && digits > 0
                && has(u8::is_ascii_uppercase)
                && has(u8::is_ascii_lowercase);
            long || password
        })
        .map(|(word, _)| word)
}

impl Copies {
    /// The tokens in force after the person's later messages.
    pub(crate) fn read(lines: &[Json]) -> Result<Self, StoreError> {
        let locks = locks(lines)?;
        if locks.is_empty() {
            return Ok(Self::default());
        }
        let mut copies = Self {
            tokens: locks.keys().cloned().collect(),
            ..Self::default()
        };
        let mut events = Vec::new();
        for (index, line) in lines.iter().enumerate() {
            let damaged = || StoreError::Damaged {
                seq: index as u64 + 1,
            };
            let data: Value = serde_json::from_str(&line.0).map_err(|_| damaged())?;
            if let Some(raw) = data.get("item")
                && matches!(raw["kind"].as_str(), Some("words" | "withdrawn"))
            {
                events.push(codec::decode(raw)?.event);
            }
        }
        let restated = copies.restated(&locks, events.iter());
        copies.tokens.retain(|token| !restated.contains(token));
        Ok(copies)
    }

    /// Tokens that the person used again after their withdrawal. `events` has
    /// the withdrawals and the messages that stay, in journal order.
    fn restated<'a>(
        &self,
        locks: &Locks,
        events: impl Iterator<Item = &'a Entry>,
    ) -> BTreeSet<Token> {
        let mut restated = BTreeSet::new();
        let mut withdrawals = 0;
        for event in events {
            match event {
                Entry::Withdrawn { .. } => withdrawals += 1,
                Entry::Words(m) => restated.extend(
                    self.stated(&m.text)
                        .into_iter()
                        .filter(|t| locks.get(*t).is_none_or(|&since| since <= withdrawals))
                        .cloned(),
                ),
                _ => {}
            }
        }
        restated
    }

    fn stated(&self, text: &str) -> BTreeSet<&Token> {
        let mut stated = BTreeSet::new();
        token::collect(
            &self.tokens,
            &self.fresh,
            text,
            &mut |input| Sha256::digest(input).into(),
            &mut |token, _, _| {
                stated.insert(token);
            },
        );
        stated
    }

    /// What still applies once the person has said `text`. The words are theirs
    /// to use again. `None` if they name nothing that was withdrawn.
    pub(super) fn after(&self, text: &str) -> Option<Self> {
        if self.is_empty() {
            return None;
        }
        let mut next = self.clone();
        next.keep_codes_in(text);
        for token in self.stated(text) {
            next.tokens.remove(token);
        }
        (next != *self).then_some(next)
    }

    fn is_empty(&self) -> bool {
        self.tokens.is_empty() && self.codes.is_empty()
    }

    fn remember(&mut self, text: &str) {
        if !text.is_empty() && text != WITHDRAWN {
            let token = Token::new(text);
            self.fresh.insert(token.clone(), text.into());
            self.tokens.insert(token);
        }
    }

    // A quoted sentence can be shorter than the arrival containing it.
    // Match fragments in replies and tools, never in independent evidence.
    pub(super) fn remember_message(&mut self, text: &str) {
        self.remember(text);
        self.codes.extend(codes(text).map(str::to_owned));
        for sentence in text.split(['.', '!', '?', '\n']) {
            let part = sentence.trim();
            if part != text && part.len() >= 8 && part.split_whitespace().nth(1).is_some() {
                self.remember(part);
            }
        }
    }

    /// The person stated these codes elsewhere too, and that message stays.
    pub(super) fn keep_codes_in(&mut self, text: &str) {
        self.codes
            .retain(|code| !codes(text).any(|other| other.eq_ignore_ascii_case(code)));
    }

    /// The model writes replies and tool arguments, and can shorten a message
    /// to its code there. Four digits are often a port or a line count in tool
    /// output, so that needs a longer code.
    fn reply_spans(&self, text: &str) -> Vec<(usize, usize)> {
        self.code_spans(text, 4)
    }

    pub(super) fn result_spans(&self, text: &str) -> Vec<(usize, usize)> {
        self.code_spans(text, 5)
    }

    fn code_spans(&self, text: &str, least: usize) -> Vec<(usize, usize)> {
        let mut spans = self.spans(text);
        // A reply can change the case. ASCII folding keeps byte offsets.
        let lower = text.to_ascii_lowercase();
        for code in self.codes.iter().filter(|code| code.len() >= least) {
            token::overlapping(&lower, &code.to_ascii_lowercase(), |at, end| {
                let inside = text[..at].ends_with(|c: char| c.is_ascii_alphanumeric())
                    || text[end..].starts_with(|c: char| c.is_ascii_alphanumeric());
                if !inside {
                    spans.push((at, end));
                }
            });
        }
        merge(spans)
    }

    pub(super) fn redact_reply(&self, text: &mut String) -> bool {
        let spans = self.reply_spans(text);
        cover(text, &spans);
        !spans.is_empty()
    }

    fn spans(&self, text: &str) -> Vec<(usize, usize)> {
        self.match_spans(text, |input| Sha256::digest(input).into())
    }

    fn match_spans(
        &self,
        text: &str,
        mut hash: impl FnMut(&str) -> [u8; 32],
    ) -> Vec<(usize, usize)> {
        let mut spans = Vec::new();
        token::collect(
            &self.tokens,
            &self.fresh,
            text,
            &mut hash,
            &mut |_, start, end| spans.push((start, end)),
        );
        merge(spans)
    }

    fn redact(&self, text: &mut String) -> bool {
        let spans = self.spans(text);
        cover(text, &spans);
        !spans.is_empty()
    }

    // Host recovery stores a few control records in the legacy note slot.
    // A phrase like "workers gone" or an act number is not a quotation there.
    pub(super) fn raw_note(&self, note: &mut String) {
        use crate::publication::{DISCARDED, PENDING, RELEASED};
        if matches!(
            note.as_str(),
            "parked" | "workers gone" | PENDING | RELEASED | DISCARDED
        ) || crate::arrival::required_engine(note).is_some()
            || note
                .strip_prefix("engine ")
                .and_then(|rest| rest.split_once(" failures "))
                .is_some_and(|(engine, count)| {
                    psys_outlets::outlets::is_engine_name(engine) && count.parse::<u64>().is_ok()
                })
            || [
                "survivor ",
                "background ",
                "take-back ",
                "world failures ",
                "memory failures ",
            ]
            .iter()
            .any(|prefix| {
                note.strip_prefix(prefix)
                    .is_some_and(|s| s.parse::<u64>().is_ok())
            })
        {
            return;
        }
        for kind in ["cut-output ", "background-end "] {
            if let Some((id, rest)) = note.strip_prefix(kind).and_then(|s| s.split_once(' '))
                && id.parse::<u64>().is_ok()
            {
                // The outcome word is no quotation either.
                let (how, output) = match rest.split_once(' ') {
                    Some((how, output)) if kind == "background-end " => (format!("{how} "), output),
                    _ => (String::new(), rest),
                };
                // It is the output of a tool, so a code counts here as well.
                let spans = self.result_spans(output);
                if !spans.is_empty() {
                    let mut text = output.to_owned();
                    cover(&mut text, &spans);
                    *note = format!("{kind}{id} {how}{text}");
                }
                return;
            }
        }
        self.redact(note);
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
        if self.files.iter().any(|sha256| raw.contains(sha256)) {
            return true;
        }
        if self.is_empty() {
            return false;
        }
        if !self.reply_spans(raw).is_empty() {
            return true;
        }
        let mut bytes = raw.bytes().enumerate();
        while let Some((start, _)) = bytes.find(|(_, b)| *b == b'"') {
            while let Some((end, b)) = bytes.next() {
                if b == b'\\' {
                    bytes.next();
                } else if b == b'"' {
                    if let Ok(value) = serde_json::from_str::<String>(&raw[start..=end])
                        && !self.reply_spans(&value).is_empty()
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
            && self.redact_reply(&mut task)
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
        let spans = self.reply_spans(&joined);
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
        if self.is_empty() {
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
                        Block::Text(t) => {
                            self.redact_reply(t);
                        }
                        Block::Result { text: t, .. } => {
                            let spans = self.result_spans(t);
                            cover(t, &spans);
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
                // It repeats what the call asked for.
                if let Some(note) = c.route.as_mut().and_then(|r| r.fallback.as_mut()) {
                    self.redact(note);
                }
                if let Some(brief) = &mut c.brief {
                    self.redact(brief);
                }
            }
            Entry::ChildSettled(c) => {
                self.redact_reply(&mut c.result);
            }
            Entry::ToolResult {
                text,
                view,
                gaps,
                repeats,
                ..
            }
            | Entry::LateTool {
                text,
                view,
                gaps,
                repeats,
                ..
            } => {
                let spans = self.result_spans(text);
                if !spans.is_empty() {
                    let repeated = repeats.iter_mut().map(|repeat| &mut repeat.range);
                    let ranges = std::iter::once(&mut *view).chain(gaps.iter_mut());
                    for range in ranges.chain(repeated) {
                        Self::remap(range, &spans);
                    }
                    cover(text, &spans);
                    // A gap inside a removed span is empty now.
                    output::fit_repeats(text, view, gaps, repeats);
                }
            }
            Entry::Shortened(s) => {
                self.redact_reply(&mut s.summary);
                for note in &mut s.notes {
                    self.redact(&mut note.text);
                }
            }
            Entry::RebuildProgress { summary, .. } => {
                self.redact_reply(summary);
            }
            Entry::Ended {
                answer: Some(text), ..
            } => {
                self.redact_reply(text);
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

    pub(super) fn copies(&self) -> RwLockReadGuard<'_, Copies> {
        self.0.read().expect("withdrawal filter")
    }

    /// Take over what the person restated, once that message is in the journal.
    pub(super) fn restate(&self, copies: Copies) {
        *self.0.write().expect("withdrawal filter") = copies;
    }

    /// A late stream must compare its complete reply before publishing it.
    pub fn requires_buffering(&self) -> bool {
        !self.copies().is_empty()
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
            .map(WithdrawalFilter::copies)
    }

    /// Apply the same comparison to the host's transient history as to journal writes.
    pub fn redact_call(&self, call: &mut Call) {
        for filter in self.filters() {
            filter.arguments(&call.tool, &mut call.args);
        }
    }

    pub fn redact_copies(&self, text: &mut String) {
        for filter in self.filters() {
            filter.redact_reply(text);
        }
    }

    /// The seat has fenced these sources and the withdrawal markers are durable.
    /// Do not reopen the writer here: an opening resets single-use read grants.
    pub async fn purge_withdrawals(&mut self, fallen: &[SourceRef]) -> Result<(), StoreError> {
        if let Some(error) = &self.failed {
            return Err(error.clone());
        }
        // A reply that is still being written can repeat a code as well.
        let mut late = Copies::default();
        let gone = |item: &Item| {
            let source = self.line_source(item, 0);
            fallen.iter().any(|f| f.id == source.id)
        };
        for item in &self.items {
            if let Entry::Words(m) = &item.event
                && gone(item)
            {
                late.remember_message(&m.text);
            }
        }
        for item in &self.items {
            if let Entry::Words(m) = &item.event
                && !gone(item)
            {
                late.keep_codes_in(&m.text);
            }
        }
        let at = self.now()?;
        self.failed = Some(StoreError::Unsure("journal erasure interrupted".into()));
        let Some(purge) = self.writer.purge() else {
            return Err(StoreError::Unsure(
                "This store cannot erase journal contents.".into(),
            ));
        };
        let lines = purge
            .purge(&self.writer, self.lines.len() as u64, fallen, at)
            .await?;
        if lines.len() < self.lines.len() {
            return Err(StoreError::Taken);
        }
        let restored = crate::validate(self.key(), &lines)?;
        {
            let mut erased = self.erased.0.write().expect("withdrawal filter");
            late.codes.append(&mut erased.codes);
            *erased = Copies {
                codes: late.codes,
                ..Copies::read(&lines)?
            };
        }
        self.adopt(lines, restored);
        self.failed = None;
        Ok(())
    }

    /// Take over what was deleted from the stored journal since this session read
    /// it, so that the next request holds none of it. Returns whether anything was.
    ///
    /// # Errors
    /// Fails if the store cannot tell. The session then ends as after a failed write.
    pub async fn take_edits(&mut self) -> Result<bool, StoreError> {
        if let Some(error) = &self.failed {
            return Err(error.clone());
        }
        let Some(purge) = self.writer.purge() else {
            return Ok(false);
        };
        let taken = purge.edited(&self.writer).await.and_then(|lines| {
            let Some(mut lines) = lines else {
                return Ok(None);
            };
            // An opening can still wait for its first write.
            let waiting = self.lines.get(lines.len()..).ok_or(StoreError::Taken)?;
            lines.extend_from_slice(waiting);
            let restored = crate::validate(self.key(), &lines)?;
            Ok(Some((lines, restored)))
        });
        match taken {
            Ok(None) => Ok(false),
            Ok(Some((lines, restored))) => {
                self.adopt(lines, restored);
                Ok(true)
            }
            Err(error) => {
                self.failed = Some(error.clone());
                Err(error)
            }
        }
    }

    fn adopt(&mut self, lines: Vec<Json>, restored: crate::Validated) {
        self.lines = lines;
        let last = self.items.last().map_or(0, |item| item.seq);
        let kept = restored.items.get(..self.items.len());
        if kept != Some(&self.items) {
            self.swept = last;
        }
        self.items = restored.items;
        self.checked = restored.checked;
        // Preserve denials for launches from this opening.
        for (key, value) in &mut self.begun {
            if value.is_some() && restored.begun.get(key) != Some(value) {
                *value = None;
            }
        }
    }
}

/// What [`sweep`] changed in one journal.
pub struct Swept {
    /// Its place in the list that was given.
    pub journal: usize,
    /// All lines. Earlier ones keep their place, and new markers come last.
    pub lines: Vec<Json>,
}

/// Apply confirmed withdrawals to every journal of one owner, for a store that
/// keeps them elsewhere than in files. The first journal asked for it. Write all
/// of the result in one transaction, in which the journals were read as well.
/// Added markers are recorded at `at`.
///
/// # Errors
/// Fails on a journal that cannot be read. Nothing may be written then.
pub fn sweep(
    journals: Vec<(SessionKey, Vec<Json>)>,
    fallen: &[SourceRef],
    at: At,
) -> Result<Vec<Swept>, StoreError> {
    let fallen = fallen.iter().map(|source| source.id.clone()).collect();
    let mut snapshots = Vec::with_capacity(journals.len());
    for (key, lines) in journals {
        let batches = vec![lines.len()];
        snapshots.push(Snapshot::new(key, lines, batches)?);
    }
    let mut copies = Copies::default();
    let mut codes = Codes::new();
    for snapshot in &mut snapshots {
        snapshot.collect(&fallen, &mut copies, &mut codes)?;
    }
    let all: Vec<_> = snapshots.iter().collect();
    let scopes = scope(&all, &copies, &codes);
    let mut swept = Vec::new();
    for (journal, (mut snapshot, copies)) in snapshots.into_iter().zip(scopes).enumerate() {
        if snapshot.rewrite(&copies, journal == 0, at)? {
            let lines = snapshot.lines;
            swept.push(Swept { journal, lines });
        }
    }
    Ok(swept)
}

#[cfg(test)]
mod properties;
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recovery_notes_of_any_engine_survive_a_withdrawal_that_quotes_them() {
        let mut copies = Copies::default();
        for (note, kept) in [
            ("requires Cradle", true),
            ("requires Acme", true),
            ("world failures 2", true),
            ("engine Acme failures 2", true),
            ("background 7", true),
            ("background noise", false),
            ("requires a second look", false),
            ("engine Acme failures were frequent", false),
        ] {
            copies.remember(note);
            let mut text = note.to_owned();
            copies.raw_note(&mut text);
            assert_eq!(text == note, kept, "{text}");
        }
    }

    #[test]
    fn both_token_formats_preserve_boundaries_and_disjoint_unicode_quotes() {
        let phrase = "caf\u{e9}".repeat(70);
        let mut new = Copies::default();
        new.remember(&phrase);
        let digest: [u8; 32] = Sha256::digest(&phrase).into();
        let old = serde_json::json!({"erased": [[phrase.len(), digest]]});
        let legacy = Copies::read(&[Json(old.to_string())]).unwrap();
        for copies in [new, legacy] {
            let mut body = format!("x{phrase} {phrase} {phrase}_ ({phrase})");
            assert!(copies.redact(&mut body));
            assert_eq!(
                body,
                format!("x{phrase} {WITHDRAWN} {phrase}_ ({WITHDRAWN})")
            );
        }
    }

    #[test]
    fn replies_lose_a_repeated_code_but_evidence_and_dates_stay() {
        let mut copies = Copies::default();
        copies.remember_message("Use 552873 or Blue-Horse7 on 2026-12-28 at 19:30, sha256, 2026.");
        assert_eq!(
            copies.codes.iter().collect::<Vec<_>>(),
            ["552873", "Blue-Horse7"]
        );
        let mut reply = "Noted: 552873. Not 1552873. Blue-Horse7 at 19:30.".to_owned();
        assert!(copies.redact_reply(&mut reply));
        assert_eq!(
            reply,
            format!("Noted: {WITHDRAWN}. Not 1552873. {WITHDRAWN} at 19:30.")
        );
        // A short code is too common in tool evidence to remove there.
        copies.remember_message("The door is 7391.");
        assert_eq!(copies.reply_spans("7391").len(), 1);
        assert!(copies.result_spans("port 7391").is_empty());
        assert_eq!(copies.result_spans("grep 552873").len(), 1);
        // The model writes tool arguments, and can change the case of a word.
        assert!(copies.copied_json(r#"{"command":"grep 7391 ."}"#));
        assert!(copies.copied_json(r#"{"command":"grep blue-horse7 ."}"#));
        // The stored form has no digest that a short code could be found in.
        let saved = serde_json::to_string(&copies).unwrap();
        let restored: Copies = serde_json::from_str(&saved).unwrap();
        assert!(restored.codes.is_empty() && restored.tokens == copies.tokens);
        copies.keep_codes_in("My order is 552873.");
        assert!(!copies.codes.contains("552873"));

        let codes = |text| codes(text).collect::<Vec<_>>();
        assert_eq!(codes("My PIN is 1984."), ["1984"]);
        assert_eq!(
            codes("\u{b0b4} \u{be44}\u{bc00}\u{bc88}\u{d638}\u{b294} 1984"),
            ["1984"]
        );
        assert!(codes("I was born in 1984.").is_empty());
    }

    #[test]
    fn many_short_copies_of_one_length_share_one_pass_over_the_text() {
        let mut copies = Copies::default();
        for n in 0..40 {
            copies.remember(&format!("secret phrase {n:02}"));
        }
        // Only what an earlier sweep removed has to be hashed.
        copies.fresh.clear();
        let line = "test erase::case ... ok, secret phrase 07, secret phrase 40\n";
        let text = line.repeat(64);
        let mut hashed = 0;
        let spans = copies.match_spans(&text, |candidate| {
            hashed += 1;
            Sha256::digest(candidate).into()
        });
        let quote = line.find("secret phrase 07").unwrap();
        let expected: Vec<_> = (0..64)
            .map(|n| n * line.len() + quote)
            .map(|at| (at, at + "secret phrase 07".len()))
            .collect();
        assert_eq!(spans, expected);
        // One token alone costs the same as all forty.
        let mut one = Copies::default();
        one.remember("secret phrase 07");
        one.fresh.clear();
        let mut alone = 0;
        assert_eq!(
            one.match_spans(&text, |candidate| {
                alone += 1;
                Sha256::digest(candidate).into()
            }),
            expected
        );
        assert_eq!(hashed, alone);
        assert!(hashed <= text.len());
        // A short digest never gets a search hint that helps to guess it.
        let saved = serde_json::to_value(&copies).unwrap();
        assert!(
            saved
                .as_array()
                .unwrap()
                .iter()
                .all(|t| t.as_array().unwrap().len() == 2)
        );
    }

    #[test]
    fn long_copies_have_a_bounded_verification_cost_after_reopening() {
        let original = "x ".repeat(32 * 1024);
        let mut copies = Copies::default();
        copies.remember(&original);
        let opening = serde_json::json!({"erased": copies});
        let copies = Copies::read(&[Json(opening.to_string())]).unwrap();

        // Every second offset is eligible. Exercise both a near miss and
        // thousands of overlapping matches, with a non-ASCII byte offset.
        for (body, expected) in [
            ("y ".repeat(original.len()), vec![]),
            (original.repeat(2), vec![(4, 4 + original.len() * 2)]),
            (
                format!("{}{original}", "y ".repeat(original.len() / 2)),
                vec![(4 + original.len(), 4 + original.len() * 2)],
            ),
        ] {
            let text = format!("☀ {body}end");
            let mut bytes = 0;
            let spans = copies.match_spans(&text, |candidate| {
                bytes += candidate.len();
                assert!(bytes <= text.len(), "rehashed {bytes} bytes");
                Sha256::digest(candidate).into()
            });
            assert_eq!(spans, expected);
        }
    }
}
