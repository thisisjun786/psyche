// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Source checks around the model crate's journal projection.
use super::fallen;
use psyche_model::replay::replay;
use psyche_outlets::{commit::Commit, store::StoreError};
use psyche_record::{Session, Store};
use psyche_types::*;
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

pub(super) type Gone = BTreeSet<SourceRef>;

pub(super) fn known(items: &[Item]) -> Gone {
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

pub(super) fn sources(items: &[Item], gone: &Gone) -> Vec<SourceRef> {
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
    let items = session.items()?;
    let mut gone = known(&items);
    let refs = sources(&items, &gone);
    let fresh = check(seat, &refs).await?;
    gone.extend(fresh.iter().cloned());
    let last = items.iter().rev().find_map(|i| match &i.event {
        Entry::Shortened(s) => Some(s),
        _ => None,
    });
    let mut batch: Vec<_> = fresh
        .iter()
        .cloned()
        .map(|source| Entry::Withdrawn { source })
        .collect();
    if let Some(old) = last
        && !survives(&old.from, &gone)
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
        replacement.reason = "withdrawal".into();
        replacement.notes.retain(|n| survives(&n.from, &gone));
        batch.push(Entry::Shortened(replacement));
    }
    if batch.is_empty() {
        return Ok(replay(session.key(), &items)?);
    }
    session.record_batch(batch).await?;
    let items = session.items()?;
    Ok(replay(session.key(), &items)?)
}
