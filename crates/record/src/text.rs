// SPDX-License-Identifier: AGPL-3.0-only
//! Final text policy shared by the typed and untyped writers.
use crate::{Session, Store, StoreError};
use psyche_types::*;
use serde_json::Value;
mod escapes;
mod inspect;
mod responses;
mod stream;
use inspect::Inspect;
pub use stream::StreamingMasker;

// Compare whitespace runs as one space without changing unrelated layout.
// Return the matched byte length in the original string.
fn matched(text: &str, value: &str, interrupted: bool) -> Option<usize> {
    if text.starts_with(value) {
        return Some(value.len());
    }
    if interrupted && value.starts_with(text) {
        return Some(text.len());
    }
    let mut rest = text;
    for (i, word) in value.split_whitespace().enumerate() {
        if i != 0 {
            let next = rest.trim_start();
            if next.len() == rest.len() {
                return (interrupted && rest.is_empty()).then_some(text.len());
            }
            rest = next;
        }
        if interrupted && word.starts_with(rest) {
            return Some(text.len());
        }
        rest = rest.strip_prefix(word)?;
    }
    Some(text.len() - rest.len())
}

fn match_end(text: &str, hidden: &[String], cut: Option<usize>, at: usize, ch: char) -> usize {
    let mut end = at;
    for value in hidden {
        if !value.starts_with(ch) && !value.trim_start().starts_with(ch) {
            continue;
        }
        if let Some(len) = matched(&text[at..], value, false) {
            end = end.max(at + len);
        }
        if let Some(cut) = cut
            && at < cut
            && text[at..cut].chars().nth(3).is_some()
            && matched(&text[at..cut], value, true) == Some(cut - at)
        {
            end = end.max(cut);
        }
    }
    end
}

fn matches_in<'a>(
    text: &'a str,
    hidden: &'a [String],
    cut: Option<usize>,
) -> impl Iterator<Item = (usize, char, usize)> + 'a {
    let mut marker_end = 0;
    text.char_indices().map(move |(at, ch)| {
        if matches!(ch, '«' | '[') {
            marker_end = at + psyche_masking::marker_len(&text[at..]);
        }
        let end = match_end(text, hidden, cut, at, ch);
        (at, ch, if end <= marker_end { at } else { end })
    })
}

fn configured(text: &str, hidden: &[String], cut: Option<usize>) -> String {
    if hidden.is_empty() {
        return text.to_owned();
    }
    if text.contains('\\') {
        return escapes::mask(text, hidden, cut);
    }
    // A partial match applies only at the cut. Full matches may cross the
    // status boundary. Scan all starts so both participate in the same union.
    let mut out = String::with_capacity(text.len());
    let mut covered = 0;
    for (at, ch, matched) in matches_in(text, hidden, cut) {
        let end = covered.max(matched);
        if end <= at {
            out.push(ch)
        } else if at == 0 || covered < at {
            out.push_str(psyche_masking::SECRET)
        }
        covered = end;
    }
    out
}

pub(super) fn stored(text: &str, hidden: &[String], cut: Option<usize>) -> String {
    redact(text, hidden, cut, psyche_masking::model_content)
}

/// A person can paste a payment number without any surrounding explanation.
pub fn mask_input(text: &str, hidden: &[String]) -> String {
    redact(text, hidden, None, |text| {
        psyche_masking::file_content(text, false)
    })
}

fn redact(text: &str, hidden: &[String], cut: Option<usize>, detect: fn(&str) -> String) -> String {
    let masked = configured(text, hidden, cut);
    let recognized = detect(&masked);
    if recognized == masked {
        masked
    } else {
        configured(&recognized, hidden, None)
    }
}

// An identifier, approval target or signed fragment must never silently
// acquire a different meaning. Check nested JSON strings without rewriting
// any provider bytes or changing the permission fingerprint.
pub(super) fn check(value: &Value, hidden: &[String], seq: u64) -> Result<(), StoreError> {
    Inspect::new(hidden)
        .entry(value)
        .then_some(())
        .ok_or(StoreError::Damaged { seq })
}

pub(super) fn check_copy(line: &str, hidden: &[String], seq: u64) -> Result<(), StoreError> {
    Inspect::new(hidden)
        .copied_entry(line)
        .then_some(())
        .ok_or(StoreError::Damaged { seq })
}

// A short heading or status is evidence only when copied as a whole
// value. Longer passages can be recognized inside free-form arguments.
const EMBEDDED_CHARS: usize = 8;

// The model sees one concatenated tail. Check the complete text and
// excerpts across the join. Longer excerpts contain an eight-character
// window across it. Shorter ones only count as entire values.
fn joined_tail(tail: &str, split: usize, out: &mut Vec<String>) {
    let (left, right) = tail.split_at(split);
    if left.is_empty() || right.is_empty() {
        return;
    }
    out.push(tail.into());
    for (n, (start, _)) in left
        .char_indices()
        .rev()
        .take(EMBEDDED_CHARS - 1)
        .enumerate()
    {
        if left[start..].trim().is_empty() {
            continue;
        }
        for (i, c) in right.char_indices().take(EMBEDDED_CHARS - n - 1) {
            let end = i + c.len_utf8();
            if !right[..end].trim().is_empty() {
                out.push(tail[start..split + end].into());
            }
        }
    }
}

// A note can contain a collection of facts, or several labelled lines of
// prose. Compare the individual texts as well as the original envelope.
fn private_text(text: &str, sources: &[SourceRef], out: &mut Vec<String>) {
    fn fields(value: Value, sources: &[SourceRef], out: &mut Vec<String>) {
        match value {
            // A correction can refer to a source by its recorded ID. Keep
            // checking its contents, including the original quote.
            Value::String(s) if !s.trim().is_empty() && !sources.iter().any(|r| r.id == s) => {
                out.push(s)
            }
            Value::Array(values) => values.into_iter().for_each(|v| fields(v, sources, out)),
            Value::Object(map) => map.into_values().for_each(|v| fields(v, sources, out)),
            _ => {}
        }
    }
    if text.trim().is_empty() {
        return;
    }
    out.push(text.into());
    if let Ok(value) = serde_json::from_str(text) {
        fields(value, sources, out);
    } else {
        for line in text.lines().map(str::trim).filter(|s| !s.is_empty()) {
            if line != text {
                out.push(line.into());
            }
            if let Some((_, body)) = line.split_once(": ")
                && !body.trim().is_empty()
            {
                out.push(body.trim().into());
            }
        }
    }
}

impl<S: Store> Session<S> {
    /// Byte lengths before instruction plugs contributed to the opening.
    /// Legacy journals identify only the complete frozen strings.
    pub fn caller_bytes(&self) -> Result<[usize; 2], StoreError> {
        let invalid = StoreError::Damaged { seq: 1 };
        let Some(Entry::Opened(opening)) = self.items()?.first().map(|i| &i.event) else {
            return Err(invalid);
        };
        let first = self.read().first().ok_or_else(|| invalid.clone())?;
        let line: Value = serde_json::from_str(&first.0).map_err(|_| invalid.clone())?;
        match line.get("caller_bytes") {
            Some(value) => serde_json::from_value(value.clone()).map_err(|_| invalid),
            None => Ok([opening.fixed.len(), opening.tail.len()]),
        }
    }
}

/// Whether a passage states this text as such. A short value, such as a code,
/// can turn up inside anything, so it has to be the whole passage.
fn shows(passage: &str, text: &str) -> bool {
    let text = text.trim();
    if text.chars().nth(EMBEDDED_CHARS - 1).is_none() {
        return passage.trim() == text;
    }
    passage.match_indices(text).any(|(start, _)| {
        let edge = |c: Option<char>| c.is_none_or(|c| !c.is_alphanumeric());
        edge(passage[..start].chars().next_back())
            && edge(passage[start + text.len()..].chars().next())
    })
}

/// A Markdown heading: one to six marks and a space.
fn heading(line: &str) -> bool {
    let rest = line.trim_start_matches('#');
    (1..=6).contains(&(line.len() - rest.len())) && rest.starts_with(' ')
}

/// Check direct copies before a call leaves its conversation. Only the
/// shared host instructions are public. Caller boundaries come from the
/// opening envelope. Inspect decoded strings without changing signed bytes.
/// What the person said or a finished tool returned in this conversation is
/// not private to it, even when a memory note repeats it.
pub fn copies_private_context(items: &[Item], caller: [usize; 2], id: &str, call: &Call) -> bool {
    let mut private = Vec::new();
    let mut folder = "";
    for item in items {
        let notes = match &item.event {
            Entry::Opened(o) => {
                folder = &o.grant.folder;
                if let (Some(extra), Some((tail, session))) =
                    (o.fixed.get(caller[0]..), o.tail.split_at_checked(caller[1]))
                {
                    joined_tail(&o.tail, caller[1], &mut private);
                    for text in [tail, session] {
                        private_text(text, &[], &mut private);
                    }
                    // Headings such as "## Changes" and "# Target: code" are
                    // too common to show that a document copied a procedure.
                    let body: Vec<_> = extra.lines().filter(|line| !heading(line)).collect();
                    private_text(&body.join("\n"), &[], &mut private);
                    if !extra.trim().is_empty() {
                        private.push(extra.into());
                    }
                } else {
                    return true;
                }
                continue;
            }
            Entry::Note(_, note) => std::slice::from_ref(note),
            Entry::Shortened(s) => &s.notes[..],
            _ => continue,
        };
        for note in notes.iter().filter(|n| n.seen == Seen::ModelOnly) {
            private_text(&note.text, &note.from, &mut private);
        }
    }
    // Taking the words back makes the memory private again. A reference from
    // another session can match by position, which only keeps more private.
    let gone: Vec<_> = items
        .iter()
        .filter_map(|item| match &item.event {
            Entry::Withdrawn { source } => Some(source.id.as_str()),
            _ => None,
        })
        .collect();
    let placed = crate::past::placements(items);
    private.retain(|text| {
        // Every tool already works in the granted folder. Naming it tells
        // nothing, even when the opening states it on a line of its own.
        text.trim() != folder
            && !items.iter().any(|item| match &item.event {
                Entry::Words(message) if placed.contains_key(&message.id) => {
                    let own = format!("/{}/0", item.seq);
                    !gone.iter().any(|id| id.ends_with(&own)) && shows(&message.text, text)
                }
                Entry::ToolResult {
                    text: result,
                    how,
                    view,
                    ..
                }
                | Entry::LateTool {
                    text: result,
                    how,
                    view,
                    ..
                } => {
                    // The model never saw what its view leaves out.
                    *how == How::Done
                        && result
                            .get(view.clone())
                            .is_some_and(|result| shows(result, text))
                }
                _ => false,
            })
    });
    if private.is_empty() {
        return false;
    }
    let (hidden, exact): (Vec<_>, Vec<_>) = private
        .into_iter()
        .partition(|s| s.trim().chars().nth(EMBEDDED_CHARS - 1).is_some());
    let inspect = Inspect {
        hidden: &hidden,
        exact: &exact,
    };
    !inspect.value(id) || !inspect.clear(&call.tool) || !inspect.json(&call.args)
}

/// Reserved journal representation of a blocked call. Never dispatch it,
/// including when restoring a run before its permission decision.
pub const MASKED_ARGUMENTS: &str = r#"{"_psyche_masked":true}"#;

fn mask_arguments(args: &mut Json, hidden: &[String]) -> bool {
    if args.0 == MASKED_ARGUMENTS
        || !Inspect::new(hidden).json(&args.0)
        || psyche_masking::model_content(&args.0) != args.0
    {
        args.0 = MASKED_ARGUMENTS.into();
        return true;
    }
    false
}

/// Prepare editable fields before the stream checks signed items and IDs.
/// Leave adjacent text intact for the runtime's whole-span masking pass.
/// This does not authorize a call or replace the final journal check.
pub fn mask_received_fields(blocks: &mut [Block], hidden: &[String]) -> Option<()> {
    for block in blocks {
        match block {
            Block::Call { args, .. } => {
                mask_arguments(args, hidden);
            }
            Block::Opaque { provider, raw, .. } if provider == Format::Responses.name() => {
                responses::mask(&mut raw.0, hidden)?;
            }
            _ => {}
        }
    }
    Some(())
}

fn answer_text(answer: &mut Answer, hidden: &[String]) -> Option<()> {
    for block in &mut answer.blocks {
        match block {
            Block::Text(s) | Block::Result { text: s, .. } => *s = stored(s, hidden, None),
            Block::Opaque { provider, raw, .. } if provider == Format::Responses.name() => {
                responses::mask(&mut raw.0, hidden)?;
            }
            Block::Call { .. } | Block::Image { .. } | Block::Opaque { .. } => {}
        }
    }
    if let Some(stop) = &mut answer.native_stop {
        *stop = stored(stop, hidden, None);
    }
    Some(())
}

/// Return the recordable answer and zero-based indices in `Answer::blocks`
/// of calls the runtime must refuse. Drop the answer on `None`: a sensitive
/// field remains that cannot safely be changed, such as a provider signature.
/// Clean argument JSON keeps its exact spelling. The writer still checks
/// every field independently and never grants permission through this helper.
pub fn mask_answer(answer: &Answer, hidden: &[String]) -> Option<(Answer, Vec<usize>)> {
    let mut answer = answer.clone();
    answer_text(&mut answer, hidden)?;
    let mut blocked = Vec::new();
    for (index, block) in answer.blocks.iter_mut().enumerate() {
        let Block::Call { args, .. } = block else {
            continue;
        };
        if mask_arguments(args, hidden) {
            blocked.push(index);
        }
    }
    check(&crate::pieces::encode_answer(&answer), hidden, 0).ok()?;
    Some((answer, blocked))
}

pub(super) fn prepare(
    event: &mut Entry,
    session: &Session<impl Store>,
    output_cut: Option<usize>,
) -> Option<()> {
    let hidden = &session.hidden;
    let mask = |s: &mut String| *s = session.stored_text(s);
    match event {
        Entry::Truncated { .. } => return None,
        Entry::Opened(o) => {
            o.tools.sort_by(|a, b| a.name.cmp(&b.name));
            mask(&mut o.fixed);
            mask(&mut o.tail);
            for t in &mut o.tools {
                mask(&mut t.about)
            }
        }
        Entry::Words(m) => m.text = mask_input(&m.text, hidden),
        Entry::Note(plug, n) => {
            mask(plug);
            mask(&mut n.text)
        }
        Entry::Answer { answer, .. } => answer_text(answer, hidden)?,
        Entry::Used(r) => {
            mask(&mut r.model);
            for field in [&mut r.actual_model, &mut r.account, &mut r.miss_reason]
                .into_iter()
                .flatten()
            {
                mask(field)
            }
        }
        Entry::PlugFailed { plug, outlet, why } => {
            for (field, fallback) in [
                (plug, "unnamed"),
                (outlet, "unnamed"),
                (why, "no reason given"),
            ] {
                *field = stored(
                    if field.trim().is_empty() {
                        fallback
                    } else {
                        field
                    },
                    hidden,
                    None,
                );
            }
        }
        Entry::RebuildProgress { summary, .. } => mask(summary),
        Entry::ToolResult {
            text, view, how, ..
        }
        | Entry::LateTool {
            text, view, how, ..
        } => {
            let status = match how {
                How::Cut => "\n[tool stopped]",
                How::Unknown => "\n[tool outcome unknown]",
                How::Done | How::Failed | How::Blocked => "",
            };
            let cut = output_cut.or_else(|| (!status.is_empty()).then_some(text.len()));
            text.push_str(status);
            *text = stored(text, hidden, cut);
            view.start = text.ceil_char_boundary(view.start);
            view.end = text.floor_char_boundary(view.end);
            view.start = view.start.min(view.end);
        }
        Entry::ChildSettled(c) => {
            let cut = matches!(c.how, ChildHow::Cut | ChildHow::Unknown).then_some(c.result.len());
            c.result = stored(&c.result, hidden, cut);
        }
        Entry::Shortened(s) => {
            mask(&mut s.summary);
            mask(&mut s.reason);
            for note in &mut s.notes {
                mask(&mut note.text)
            }
        }
        Entry::ModelChanged { reason, .. } | Entry::Retrying { reason, .. } => mask(reason),
        Entry::Ended { why, answer } => {
            mask(why);
            if let Some(s) = answer {
                mask(s)
            }
        }
        Entry::Loop(_)
        | Entry::Placed(_)
        | Entry::Pending { .. }
        | Entry::Question { .. }
        | Entry::QuestionClosed { .. }
        | Entry::Withdrawn { .. }
        | Entry::ChildStarted(_) => {}
    }
    Some(())
}
