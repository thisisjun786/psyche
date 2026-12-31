// SPDX-License-Identifier: AGPL-3.0-only
//! Source checks around the model crate's journal projection.
use super::fallen;
use psys_outlets::replay::replay;
use psys_outlets::{commit::Commit, store::StoreError};
use psys_record::{Session, Store};
use psys_types::*;
use std::collections::BTreeSet;

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Store(StoreError),
    Model(ModelError),
    Source(Unsure),
    Changed,
    Empty,
}
impl From<StoreError> for Error {
    fn from(value: StoreError) -> Self {
        Self::Store(value)
    }
}
impl From<ModelError> for Error {
    fn from(value: ModelError) -> Self {
        Self::Model(value)
    }
}

pub(crate) type Gone = BTreeSet<SourceRef>;

const WITHDRAWN: &str = psys_types::output::WITHDRAWN;

pub(crate) fn word_sources<S: Store>(
    session: &Session<S>,
    items: &[Item],
    gone: &Gone,
) -> Vec<SourceRef> {
    items
        .iter()
        .filter(|i| matches!(i.event, Entry::Words(_)))
        .map(|i| session.line_source(i, 0))
        .filter(|s| !gone.contains(s))
        .collect()
}

/// Only change the working copy. Placement, provider blocks and tool results
/// keep their journal identities, even when their text happens to match.
#[derive(Default)]
pub(crate) struct Withdrawals {
    words: Vec<String>,
    pub(crate) pending: bool,
    rebuild: bool,
}

impl Withdrawals {
    pub(crate) fn project<S: Store>(session: &Session<S>, items: &mut [Item]) -> Self {
        Self::including(session, items, &Gone::new())
    }

    fn including<S: Store>(session: &Session<S>, items: &mut [Item], fresh: &Gone) -> Self {
        let mut result = Self::default();
        let mut gone = known(items);
        gone.extend(fresh.iter().cloned());
        if gone.is_empty() {
            return result;
        }
        let last = items
            .iter()
            .rev()
            .find(|i| matches!(i.event, Entry::Shortened(_)))
            .map(|i| i.seq);
        let acknowledged = items
            .iter()
            .rev()
            .find(|item| matches!(&item.event, Entry::Used(r) if r.reset == Some(Reset::Withdrawn)))
            .map_or(0, |receipt| session.request_through(receipt));
        let mut arrivals = std::collections::BTreeMap::new();
        let mut emptied = BTreeSet::new();
        for item in items {
            if matches!(item.event, Entry::Words(_)) {
                let source = session.line_source(item, 0);
                if gone.contains(&source)
                    && let Entry::Words(m) = &mut item.event
                {
                    arrivals.insert(source, item.seq);
                    result
                        .words
                        .push(std::mem::replace(&mut m.text, WITHDRAWN.into()));
                }
            }
            // A result that repeats a lost line can hold any slice of it.
            if let Entry::ToolResult {
                text,
                view,
                from,
                gaps,
                ..
            }
            | Entry::LateTool {
                text,
                view,
                from,
                gaps,
                ..
            } = &mut item.event
                && !survives(from, &gone)
            {
                *text = WITHDRAWN.into();
                *view = 0..text.len();
                gaps.clear();
                emptied.insert(item.seq);
            }
            // A cut can have recorded a range of the text that was there.
            if let Entry::Shortened(s) = &mut item.event {
                s.views.retain(|(seq, _)| !emptied.contains(seq));
            }
            match &item.event {
                Entry::Withdrawn { source } if let Some(arrival) = arrivals.remove(source) => {
                    // A summary prompt includes the retained tail too. Older
                    // journals only recorded dependencies on plug notes.
                    result.rebuild |= last.is_some_and(|seq| arrival < seq && seq < item.seq);
                    result.pending |= item.seq > acknowledged;
                }
                _ => {}
            }
        }
        for arrival in arrivals.values() {
            result.pending = true;
            result.rebuild |= last.is_some_and(|seq| *arrival < seq);
        }
        result
    }

    pub(crate) fn redact(&self, text: &mut String) {
        if self.words.is_empty() {
            return;
        }
        let mut spans = Vec::new();
        for original in &self.words {
            spans.extend(copies(text, original));
        }
        // Match only against the input, never against an inserted placeholder.
        spans.sort_unstable();
        let mut out = String::new();
        let mut end = 0;
        for (start, next) in spans {
            if start >= end {
                out.push_str(&text[end..start]);
                out.push_str(WITHDRAWN);
            }
            end = end.max(next);
        }
        if end > 0 {
            out.push_str(&text[end..]);
            *text = out;
        }
    }
}

/// A short message like "east" is not a copy inside "northeast".
pub(crate) fn copies<'a>(
    text: &'a str,
    original: &'a str,
) -> impl Iterator<Item = (usize, usize)> + 'a {
    let word = |c: char| c.is_alphanumeric() || c == '_';
    text.match_indices(original)
        .filter_map(move |(start, value)| {
            let end = start + value.len();
            let before = &text[..start];
            let after = &text[end..];
            if value.is_empty()
                || (before.ends_with(word) && value.starts_with(word))
                || (after.starts_with(word) && value.ends_with(word))
                || before.rfind('[').is_some_and(|i| {
                    start - i < WITHDRAWN.len() && text[i..].starts_with(WITHDRAWN)
                })
            {
                return None;
            }
            Some((start, end))
        })
}

#[test]
fn direct_copies_keep_word_boundaries_and_existing_placeholders() {
    let mut text = "northeast: east, [withdrawn by the user] and a user".to_owned();
    Withdrawals {
        words: vec!["east".into(), "user".into(), "a".into()],
        ..Default::default()
    }
    .redact(&mut text);
    assert_eq!(
        text,
        format!("northeast: {WITHDRAWN}, {WITHDRAWN} and {WITHDRAWN} {WITHDRAWN}")
    );
}

pub(crate) fn known(items: &[Item]) -> Gone {
    items
        .iter()
        .filter_map(|i| match &i.event {
            Entry::Withdrawn { source } => Some(source.clone()),
            _ => None,
        })
        .collect()
}

pub(super) fn survives(from: &[SourceRef], gone: &Gone) -> bool {
    from.iter().all(|s| !gone.contains(s))
}

pub(crate) fn sources(items: &[Item], gone: &Gone) -> Vec<SourceRef> {
    let mut sources = BTreeSet::new();
    for item in items {
        let notes = match &item.event {
            Entry::Note(_, n) => std::slice::from_ref(n),
            Entry::Shortened(s) => {
                sources.extend(s.from.iter().filter(|r| !gone.contains(*r)).cloned());
                &s.notes
            }
            _ => continue,
        };
        for n in notes {
            if survives(&n.from, gone) {
                sources.extend(n.from.iter().cloned());
            }
        }
    }
    sources.into_iter().collect()
}

async fn check(seat: Option<&dyn Commit>, refs: &[SourceRef]) -> Result<Gone, Error> {
    if refs.is_empty() {
        return Ok(Gone::new());
    }
    let seat = seat.ok_or_else(|| Error::Source(Unsure("source status unavailable".into())))?;
    Ok(fallen(seat, refs)
        .await
        .map_err(Error::Source)?
        .into_iter()
        .filter(|s| refs.contains(s))
        .collect())
}

/// Return original conversation items only. Internal settings, partial
/// summaries and metadata never enter the export.
pub async fn visible(items: &[Item], seat: Option<&dyn Commit>) -> Result<Vec<Item>, Error> {
    let mut gone = known(items);
    gone.extend(check(seat, &sources(items, &gone)).await?);
    Ok(items
        .iter()
        .filter(|i| match &i.event {
            Entry::Note(_, n) => n.seen == Seen::Everyone && survives(&n.from, &gone),
            Entry::Words(_)
            | Entry::Answer { .. }
            | Entry::ToolResult { .. }
            | Entry::LateTool { .. }
            | Entry::ChildSettled(_) => true,
            _ => false,
        })
        .cloned()
        .collect())
}

// Use replay for recorded views, ordered results, delayed messages and
// signed blocks. Older handoffs are derived text and cannot be inputs.
fn originals(
    key: &SessionKey,
    items: &[Item],
    cut: u64,
    gone: &Gone,
) -> Result<(Vec<ConversationItem>, Vec<SourceRef>), Error> {
    let mut lines = Vec::new();
    let mut from = BTreeSet::new();
    for item in items.iter().take_while(|i| i.seq <= cut) {
        let mut add = |event| {
            lines.push(Item {
                seq: lines.len() as u64 + 1,
                event,
                ..*item
            })
        };
        match &item.event {
            Entry::Shortened(s) => {
                for note in &s.notes {
                    if survives(&note.from, gone) {
                        from.extend(note.from.iter().cloned());
                        add(Entry::Note(String::new(), note.clone()));
                    }
                }
            }
            Entry::Note(_, note) => {
                if survives(&note.from, gone) {
                    from.extend(note.from.iter().cloned());
                    add(item.event.clone());
                }
            }
            _ => add(item.event.clone()),
        }
    }
    Ok((replay(key, &lines)?.1.messages, from.into_iter().collect()))
}

/// Before every send, including retries. Pass surviving originals to the
/// injected compactor. Its input is history, not a single model request.
/// Only a completed rebuild may replace the recorded summary.
pub async fn prepare<S: Store, F: Future<Output = Result<String, ModelError>>>(
    session: &mut Session<S>,
    seat: Option<&dyn Commit>,
    summarize: impl FnOnce(Vec<ConversationItem>) -> F,
) -> Result<(Format, Request, Option<Reset>), Error> {
    let borrowed = session.items()?;
    let mut gone = known(borrowed);
    let mut refs = sources(borrowed, &gone);
    if seat.is_some() {
        refs.extend(word_sources(session, borrowed, &gone));
    }
    let fresh = check(seat, &refs).await?;
    gone.extend(fresh.iter().cloned());
    if gone.is_empty() {
        let (format, request, reset) = replay(session.key(), session.items()?)?;
        return Ok((format, request, reset));
    }
    let mut items = session.items()?.to_vec();
    let mut batch: Vec<_> = fresh
        .iter()
        .cloned()
        .map(|source| Entry::Withdrawn { source })
        .collect();
    let withdrawn = Withdrawals::including(session, &mut items, &fresh);
    let last = items.iter().rev().find_map(|i| match &i.event {
        Entry::Shortened(s) => Some(s),
        _ => None,
    });
    if let Some(old) = last
        && (withdrawn.rebuild || !survives(&old.from, &gone))
    {
        let (messages, from) = originals(session.key(), &items, old.cut, &gone)?;
        let mut replacement = old.clone();
        replacement.from = from;
        replacement.summary = if messages.is_empty() {
            "Earlier notes withdrawn.".into()
        } else {
            summarize(messages).await?
        };
        if replacement.summary.trim().is_empty() {
            return Err(Error::Empty);
        }
        if check(seat, &refs).await? != fresh {
            return Err(Error::Changed);
        }
        // The cut and its kept results are the same, and so is what they lack.
        let notice = crate::compact::notice(&items, &replacement.views);
        if !replacement.summary.ends_with(notice) {
            replacement.summary.push_str(notice);
        }
        replacement.reason = "withdrawal".into();
        replacement.marked = true;
        replacement.notes.retain(|n| survives(&n.from, &gone));
        withdrawn.redact(&mut replacement.summary);
        batch.push(Entry::Shortened(replacement));
    }
    if !batch.is_empty() {
        items.extend(session.record_batch(batch).await?);
    }
    let (format, request, reset) = replay(session.key(), &items)?;
    Ok((
        format,
        request,
        if withdrawn.pending {
            Some(Reset::Withdrawn)
        } else {
            reset
        },
    ))
}
