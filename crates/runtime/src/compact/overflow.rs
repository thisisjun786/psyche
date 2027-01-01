// SPDX-License-Identifier: AGPL-3.0-only
//! Overflow recovery is a single model attempt over a known accepted prefix.
use super::{Error, journal::outstanding};
use psys_types::*;
use std::collections::BTreeSet;

pub(crate) type Views = Vec<(u64, std::ops::Range<usize>)>;
const SHORTENED: &str = "\nTool results may be shortened.";
const LIMIT: &str = "\nContext limit reached. Details are missing here.";
const WAITING: &str = "Awaiting a later result for call ";
const LOOK_BACK: &str = "\nEarlier messages and tool results are only summarized or shortened here. Use look_back to find and read their exact text.";
/// The most tool output that a cut keeps, together and for each result.
const ROOM: usize = 16 * 1024;
const MOST: usize = 4 * 1024;

/// A handoff without the lines added at the end of its cut. Every cut states its
/// own, so a call that has settled since is not called open. The same words
/// further up belong to the handoff.
fn words(summary: &str) -> String {
    let mut kept = summary;
    while let Some(at) = kept.rfind('\n') {
        let line = &kept[at..];
        let waiting = line[1..]
            .strip_prefix(WAITING)
            .is_some_and(|id| id.starts_with('"') && id.ends_with('"'));
        if !waiting && ![LIMIT, SHORTENED, LOOK_BACK].contains(&line) {
            break;
        }
        kept = &kept[..at];
    }
    kept.into()
}

/// The calls open at a cut whose result has not come since. One that arrived
/// follows the handoff.
pub(crate) fn waiting(items: &[Item], anchors: &Anchors) -> String {
    let now = outstanding(items).open_calls;
    let open = anchors.open_calls.iter().filter(|id| now.contains(id));
    open.map(|id| format!("\n{WAITING}{id:?}")).collect()
}

fn looks_back(items: &[Item]) -> bool {
    matches!(items.first().map(|item| &item.event), Some(Entry::Opened(o)) if output::looks_back(o))
}

/// What a handoff says about the text it leaves out. Name the tool only in a
/// session that has it.
pub(crate) fn notice(items: &[Item], views: &[(u64, std::ops::Range<usize>)]) -> &'static str {
    match (looks_back(items), views.is_empty()) {
        (true, _) => LOOK_BACK,
        (false, false) => SHORTENED,
        (false, true) => "",
    }
}

/// Pass the actual replay of the last accepted request and its last sequence.
/// `room` excludes its input and the reserved output tokens.
pub struct Accepted<'a> {
    pub through: u64,
    pub request: &'a Request,
    pub room: u64,
}

pub struct Recovery {
    pub through: u64,
    request: Option<Request>,
    replacement: Shortened,
    waiting: String,
    notice: &'static str,
}

impl Recovery {
    /// These ranges are fixed before the summary attempt, even on refusal.
    pub fn views(&self) -> &[(u64, std::ops::Range<usize>)] {
        &self.replacement.views
    }

    pub fn request(&self) -> Option<&Request> {
        self.request.as_ref()
    }

    /// No second attempt after a length refusal. Propagate other failures.
    pub fn finish(
        mut self,
        reply: Result<String, ModelError>,
        notes: Vec<Note>,
    ) -> Result<Shortened, ModelError> {
        match reply {
            Ok(text) if self.request.is_some() && !text.trim().is_empty() => {
                self.replacement.summary = text + &self.waiting;
            }
            Ok(_) => return Err(ModelError::Later { after_ms: None }),
            Err(ModelError::TooLong) => {}
            Err(e) => return Err(e),
        }
        if !self.replacement.summary.ends_with(self.notice) {
            self.replacement.summary.push_str(self.notice);
        }
        self.replacement.notes = notes;
        Ok(self.replacement)
    }
}

/// Restore the acknowledged request from its original items, never by
/// trimming an already rejected request. Later items stay in the tail.
pub fn recover(
    items: &[Item],
    accepted: Option<Accepted<'_>>,
    measure: impl FnOnce(&ConversationItem) -> u64,
) -> Result<Recovery, Error> {
    let through = items.last().ok_or(Error::NoProgress)?.seq;
    let prior = super::replay::latest(items)?;
    if let Some((seq, s)) = prior
        && s.reason == "request too long"
        && !items.iter().any(|item| {
            item.seq > seq
                && matches!(
                    item.event,
                    Entry::Answer { .. }
                        | Entry::Placed(_)
                        | Entry::Note(..)
                        | Entry::ModelChanged { .. }
                        | Entry::ToolResult { .. }
                        | Entry::LateTool { .. }
                        | Entry::ChildSettled(_)
                )
        })
    {
        return Err(Error::StillTooLong);
    }
    if let Some((_, s)) = prior
        && items
            .iter()
            .any(|i| matches!(&i.event,Entry::Withdrawn{source} if s.from.contains(source)))
    {
        return Err(Error::RebuildRequired);
    }
    let mut from = BTreeSet::new();
    let mut summary = String::new();
    let mut cut = items.first().ok_or(Error::NoProgress)?.seq;
    if let Some((_, s)) = prior {
        summary = words(&s.summary);
        from.extend(s.from.iter().cloned());
        cut = s.cut;
    }
    let mut request = None;
    if let Some(a) = accepted {
        let index = items
            .binary_search_by_key(&a.through, |i| i.seq)
            .map_err(|_| Error::InvalidHistory)?;
        if items[index + 1..].iter().any(|i| {
            matches!(
                i.event,
                Entry::Withdrawn { .. } | Entry::ModelChanged { .. } | Entry::Shortened(_)
            )
        }) {
            return Err(Error::InvalidHistory);
        }
        let prompt=ConversationItem{role:Role::User,blocks:vec![Block::Text(
            "Summarize the accepted history only. Keep the goal, prohibitions, decisions, identifiers, unresolved work and uncertain outcomes. Do not use tools.".into()
        )]};
        cut = a.through;
        if measure(&prompt) <= a.room {
            let mut next = a.request.clone();
            next.messages.push(prompt);
            request = Some(next);
            let fallen: BTreeSet<_> = items
                .iter()
                .filter_map(|i| match &i.event {
                    Entry::Withdrawn { source } => Some(source),
                    _ => None,
                })
                .collect();
            let mut include = |n: &Note| {
                if !n.from.iter().any(|s| fallen.contains(s)) {
                    from.extend(n.from.iter().cloned());
                }
            };
            if let Some((_, s)) = prior {
                for n in &s.notes {
                    include(n);
                }
            }
            for i in &items[..=index] {
                if let Entry::Note(_, n) = &i.event
                    && prior.is_none_or(|(_, s)| i.seq > s.cut)
                {
                    include(n);
                }
            }
        }
    }
    let upto = items.partition_point(|i| i.seq <= cut);
    let anchors = outstanding(&items[..upto]);
    let waiting = waiting(items, &anchors);
    summary.push_str(LIMIT);
    summary.push_str(&waiting);
    let views = views(items, cut, &anchors, true)?;
    Ok(Recovery {
        notice: notice(items, &views),
        waiting,
        through,
        request,
        replacement: Shortened {
            cut,
            summary,
            from: from.into_iter().collect(),
            notes: vec![],
            anchors,
            reason: "request too long".into(),
            views,
            marked: true,
        },
    })
}

/// Result sequences distinguish repeated call IDs on both sides of the cut.
pub(crate) fn views(
    items: &[Item],
    cut: u64,
    anchors: &Anchors,
    shrink: bool,
) -> Result<Views, Error> {
    use std::collections::BTreeMap;
    // Only the surviving tail and anchored calls share the byte budget.
    let prefix = &items[..items.partition_point(|i| i.seq <= cut)];
    let mut required: BTreeSet<_> = anchors
        .open_calls
        .iter()
        .chain(&anchors.unknown_outcomes)
        .collect();
    for item in prefix {
        if let Entry::Question { id, call_id, .. } = &item.event
            && anchors.unanswered_questions.contains(&id.0)
        {
            required.insert(call_id);
        }
    }
    let mut protected = required.clone();
    for item in prefix {
        if let Entry::Answer { answer, .. } = &item.event
            && answer
                .blocks
                .iter()
                .any(|b| matches!(b,Block::Call{id,..} if required.contains(id)))
        {
            protected.extend(answer.blocks.iter().filter_map(|b| match b {
                Block::Call { id, .. } => Some(id),
                _ => None,
            }));
        }
    }
    let mut outputs = Vec::new();
    let prior: BTreeMap<_, _> = items
        .iter()
        .rev()
        .find_map(|item| match &item.event {
            Entry::Shortened(s) => Some(s.views.iter().map(|(seq, r)| (*seq, r))),
            _ => None,
        })
        .into_iter()
        .flatten()
        .collect();
    let ends = ends(items);
    for item in items {
        if let Entry::ToolResult {
            id,
            text,
            view,
            gaps,
            repeats,
            ..
        }
        | Entry::LateTool {
            id,
            text,
            view,
            gaps,
            repeats,
            ..
        } = &item.event
            && (item.seq > cut || protected.contains(id))
        {
            let shown = prior.get(&item.seq).copied().unwrap_or(view);
            if text.get(shown.clone()).is_none() {
                return Err(Error::InvalidHistory);
            }
            // What a gap already leaves out takes no room. A repetition can
            // come back, because the cut may take its source.
            let gaps = output::lasting(gaps, repeats);
            let size = output::kept(shown, &gaps);
            outputs.push((item.seq, text, (view, gaps), shown, size));
        }
    }
    let cap = share(outputs.iter().map(|(.., size)| *size).collect());
    // Leave out so little only if there is no room for it. The mark in its
    // place is about as long.
    let whole = cap + output::MARK;
    let sizes = outputs.iter().map(|(.., size)| *size);
    let all: usize = sizes
        .map(|size| if size > whole { cap } else { size })
        .sum();
    let most = if all > ROOM { cap } else { whole };
    let mut ranges = vec![];
    for (seq, text, (original, gaps), shown, size) in outputs {
        let mut range = shown.clone();
        if shrink && size > most {
            range = output::narrow(text, original, shown, &gaps, ends.contains(&seq), cap)
                .ok_or(Error::InvalidHistory)?;
        }
        if range != *original {
            ranges.push((seq, range));
        }
    }
    Ok(ranges)
}

/// Results whose last part matters most, by sequence.
pub(crate) fn ends(items: &[Item]) -> BTreeSet<u64> {
    let mut calls = std::collections::HashMap::new();
    let mut ends = BTreeSet::new();
    for item in items {
        match &item.event {
            Entry::Answer { answer, .. } => {
                for block in &answer.blocks {
                    if let Block::Call { id, tool, .. } = block {
                        calls.insert(id.as_str(), tool.as_str());
                    }
                }
            }
            Entry::ToolResult { id, how, .. } | Entry::LateTool { id, how, .. }
                if output::keeps_end(calls.get(id.as_str()).copied(), *how) =>
            {
                ends.insert(item.seq);
            }
            _ => {}
        }
    }
    ends
}

/// What one result may keep. Short results leave their part to the long ones.
fn share(mut sizes: Vec<usize>) -> usize {
    sizes.sort_unstable();
    let mut room = ROOM;
    for (index, size) in sizes.iter().enumerate() {
        let part = room / (sizes.len() - index);
        if *size > part {
            return part.min(MOST);
        }
        room -= size;
    }
    MOST
}
