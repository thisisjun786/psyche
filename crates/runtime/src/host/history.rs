// SPDX-License-Identifier: AGPL-3.0-only
//! Source checks around the model crate's journal projection.
use super::fallen;
use psys_outlets::replay::replay;
use psys_outlets::{commit::Commit, store::StoreError};
use psys_session_journal::{Session, Store, cover, quotes};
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
            .find(|item| matches!(&item.event, Entry::Used(r) if !r.beside() && r.reset == Some(Reset::Withdrawn)))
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
                    m.files.clear();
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
            } = &mut item.event
                && !survives(from, &gone)
            {
                *text = WITHDRAWN.into();
                *view = 0..text.len();
                gaps.clear();
                repeats.clear();
                files.clear();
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
        let spans = quotes(text, self.words.iter().map(String::as_str));
        cover(text, &spans);
    }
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

#[test]
fn a_copy_that_shares_text_with_a_rejected_one_is_still_removed() {
    let mut text = "x1234-1234-1234 and 1234-1234-1234".to_owned();
    Withdrawals {
        words: vec!["1234-1234".into()],
        ..Default::default()
    }
    .redact(&mut text);
    assert_eq!(text, format!("x1234-{WITHDRAWN} and {WITHDRAWN}"));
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
    match inspect(session, seat).await? {
        Preparation::Ready(request) => Ok(request),
        Preparation::Rebuild(view) => {
            let replacement = view.summarize(session.key(), summarize).await?;
            view.finish(session, seat, replacement).await
        }
    }
}

type Prepared = (Format, Request, Option<Reset>);

pub(crate) enum Preparation {
    Ready(Prepared),
    Rebuild(Rebuild),
}

/// A frozen projection for the session writer. Receipts and private progress
/// may be appended while this view is in use, but no new conversation lines.
pub(crate) struct Rebuild {
    pub items: Vec<Item>,
    pub gone: Gone,
    pub target: u64,
    pub previous: Shortened,
    refs: Vec<SourceRef>,
    pub fresh: Gone,
    withdrawn: Withdrawals,
}

pub(crate) async fn inspect<S: Store>(
    session: &mut Session<S>,
    seat: Option<&dyn Commit>,
) -> Result<Preparation, Error> {
    let borrowed = session.items()?;
    let mut gone = known(borrowed);
    let mut refs = sources(borrowed, &gone);
    if seat.is_some() {
        refs.extend(word_sources(session, borrowed, &gone));
    }
    let fresh = check(seat, &refs).await?;
    gone.extend(fresh.iter().cloned());
    if gone.is_empty() {
        return Ok(Preparation::Ready(replay(session.key(), borrowed)?));
    }
    let mut items = borrowed.to_vec();
    let withdrawn = Withdrawals::including(session, &mut items, &fresh);
    let last = items.iter().rev().find_map(|i| match &i.event {
        Entry::Shortened(s) => Some((i.seq, s)),
        _ => None,
    });
    if let Some((target, old)) = last
        && (withdrawn.rebuild || !survives(&old.from, &gone))
    {
        return Ok(Preparation::Rebuild(Rebuild {
            previous: old.clone(),
            items,
            gone,
            target,
            refs,
            fresh,
            withdrawn,
        }));
    }
    let request = publish(session, items, fresh, withdrawn.pending, None).await?;
    Ok(Preparation::Ready(request))
}

impl Rebuild {
    pub async fn verify(&self, seat: Option<&dyn Commit>) -> Result<(), Error> {
        if check(seat, &self.refs).await? != self.fresh {
            return Err(Error::Changed);
        }
        Ok(())
    }

    pub async fn summarize<F: Future<Output = Result<String, ModelError>>>(
        &self,
        key: &SessionKey,
        summarize: impl FnOnce(Vec<ConversationItem>) -> F,
    ) -> Result<Shortened, Error> {
        let old = &self.previous;
        let (messages, from) = originals(key, &self.items, old.cut, &self.gone)?;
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
        let notice = crate::compact::notice(&self.items, &replacement.views);
        if !replacement.summary.ends_with(notice) {
            replacement.summary.push_str(notice);
        }
        replacement.marked = true;
        replacement.notes.retain(|n| survives(&n.from, &self.gone));
        Ok(replacement)
    }

    pub async fn finish<S: Store>(
        self,
        session: &mut Session<S>,
        seat: Option<&dyn Commit>,
        mut replacement: Shortened,
    ) -> Result<Prepared, Error> {
        self.verify(seat).await?;
        // Keep the journal reason stable for both folded and excerpted handoffs.
        replacement.reason = "withdrawal".into();
        self.withdrawn.redact(&mut replacement.summary);
        publish(
            session,
            self.items,
            self.fresh,
            self.withdrawn.pending,
            Some(replacement),
        )
        .await
    }
}

async fn publish<S: Store>(
    session: &mut Session<S>,
    mut items: Vec<Item>,
    fresh: Gone,
    pending: bool,
    replacement: Option<Shortened>,
) -> Result<Prepared, Error> {
    let mut batch: Vec<_> = fresh
        .into_iter()
        .map(|source| Entry::Withdrawn { source })
        .collect();
    batch.extend(replacement.map(Entry::Shortened));
    if !batch.is_empty() {
        items.extend(session.record_batch(batch).await?);
    }
    let (format, request, reset) = replay(session.key(), &items)?;
    Ok((
        format,
        request,
        if pending {
            Some(Reset::Withdrawn)
        } else {
            reset
        },
    ))
}
