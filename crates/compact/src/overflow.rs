// SPDX-License-Identifier: MIT
//! Overflow recovery is a single model attempt over a known accepted prefix.
use crate::{Error, journal::outstanding};
use psyche_types::*;
use std::collections::BTreeSet;

pub(crate) type Views = Vec<(u64, std::ops::Range<usize>)>;
pub(crate) const NOTICE: &str =
    "\nTool results may be shortened. The full masked originals remain in the journal.";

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
                self.replacement.summary = text;
                for id in &self.replacement.anchors.open_calls {
                    self.replacement
                        .summary
                        .push_str(&format!("\nAwaiting a later result for call {id:?}"));
                }
            }
            Ok(_) => return Err(ModelError::Later { after_ms: None }),
            Err(ModelError::TooLong) => {}
            Err(e) => return Err(e),
        }
        if !self.replacement.views.is_empty() {
            self.replacement.summary.push_str(NOTICE);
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
    let prior = items.iter().rev().find_map(|i| match &i.event {
        Entry::Shortened(s) => Some((i.seq, s)),
        _ => None,
    });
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
        summary.clone_from(&s.summary);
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
    summary.push_str(
        "\nContext limit reached. Check the original record before relying on omitted details.",
    );
    for id in &anchors.open_calls {
        summary.push_str(&format!("\nAwaiting a later result for call {id:?}"));
    }
    let views = views(items, cut, &anchors, true)?;
    Ok(Recovery {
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
    for item in items {
        if let Entry::ToolResult { id, text, view, .. } | Entry::LateTool { id, text, view, .. } =
            &item.event
            && (item.seq > cut || protected.contains(id))
        {
            outputs.push((item.seq, text, view));
        }
    }
    let cap = 4096.min(16_384 / outputs.len().max(1));
    let mut ranges = vec![];
    for (seq, text, original) in outputs {
        let mut range = prior.get(&seq).copied().unwrap_or(original).clone();
        let shown = text.get(range.clone()).ok_or(Error::InvalidHistory)?;
        if shrink && shown.len() > cap {
            range.end = range.start + shown.floor_char_boundary(cap);
        }
        if range != *original {
            ranges.push((seq, range));
        }
    }
    Ok(ranges)
}
