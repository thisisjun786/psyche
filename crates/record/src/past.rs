// SPDX-License-Identifier: AGPL-3.0-only
//! An ended stretch changes revision when evidence arrives or is withdrawn.
//! A surviving line retains its original identity.
use crate::Sessions;
use psys_outlets::{
    BoxFuture,
    past::{By, GroupedStretch, Line, LineGroup, Past, Stretch, What},
};
use psys_types::*;
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    sync::Arc,
};

mod outline;
pub(super) use outline::{Journal, Outlines, Want};
#[cfg(test)]
mod tests;

/// Arrival alone does not put queued words into a conversation.
pub(super) fn placements(items: &[Item]) -> HashMap<MessageId, u64> {
    items
        .iter()
        .filter_map(|item| match item.event {
            Entry::Placed(id) => Some((id, item.seq)),
            _ => None,
        })
        .collect()
}

pub(super) fn withdrawals(items: &[Item]) -> HashSet<SourceRef> {
    let mut fallen = HashSet::new();
    for item in items {
        if let Entry::Withdrawn { source } = &item.event {
            fallen.insert(source.clone());
        }
    }
    fallen
}

/// Keep human-readable Responses messages without exposing opaque reasoning.
/// The part of a [`crate::Session::line_source`] counts the blocks that this
/// leaves, so call it before counting them.
pub fn visible(answer: &mut Answer) {
    let mut blocks = Vec::new();
    for block in std::mem::take(&mut answer.blocks) {
        match block {
            Block::Opaque { provider, raw, .. } => {
                if provider == Format::Responses.name()
                    && let Ok(value) = serde_json::from_str::<serde_json::Value>(&raw.0)
                    && value["type"] == "message"
                    && value["role"] == "assistant"
                    && let Some(parts) = value["content"].as_array()
                {
                    for part in parts {
                        let field = match part["type"].as_str() {
                            Some("output_text") => "text",
                            Some("refusal") => "refusal",
                            _ => continue,
                        };
                        if let Some(text) = part[field].as_str() {
                            blocks.push(Block::Text(text.to_owned()));
                        }
                    }
                }
            }
            other => blocks.push(other),
        }
    }
    answer.blocks = blocks;
}

pub(super) fn line_source(session: &str, seq: u64, part: usize, revision: u64) -> SourceRef {
    SourceRef {
        id: format!("line/{session}/{seq}/{part}"),
        revision,
    }
}

/// What a source names without its part. An answer changes as a whole.
pub(super) fn entry_of(source: &SourceRef) -> &str {
    source
        .id
        .rsplit_once('/')
        .map_or(&source.id, |(entry, _)| entry)
}

/// The conversation of this owner and the entry that a line names.
pub(super) fn place_of(owner: &Owner, source: &SourceRef) -> Option<(String, u64)> {
    let (session, seq) = entry_of(source).strip_prefix("line/")?.rsplit_once('/')?;
    let session: serde_json::Value = serde_json::from_str(session).ok()?;
    let key = SessionKey {
        owner: owner.clone(),
        name: session["name"].as_str()?.to_owned(),
    };
    (session == crate::identity(&key)).then_some(())?;
    Some((key.name, seq.parse().ok()?))
}

/// The source of one part of an item, under the session that first recorded it.
pub(super) fn source_of(
    key: &SessionKey,
    origins: &[(u64, String)],
    seq: u64,
    part: usize,
    revision: u64,
) -> SourceRef {
    let mut key = key.clone();
    if let Some((_, name)) = origins.iter().find(|(end, _)| seq <= *end) {
        key.name.clone_from(name);
    }
    line_source(&crate::identity(&key).to_string(), seq, part, revision)
}

/// What the agent wrote or did after seeing a lost line can repeat it in any
/// wording, so it is lost too, and so is what another session made of that.
/// A handoff clears a conversation only if no such reply went into it.
/// The person's own words always stay.
fn repeated(key: &SessionKey, journal: &Journal, fallen: &HashSet<SourceRef>) -> Vec<SourceRef> {
    let session = |name: &str| {
        let key = SessionKey {
            owner: key.owner.clone(),
            name: name.into(),
        };
        crate::identity(&key).to_string()
    };
    let own = session(&key.name);
    let origins: Vec<_> = journal
        .origins
        .iter()
        .map(|(end, name)| (*end, session(name)))
        .collect();
    let withdrawn: HashMap<_, _> = journal
        .items
        .iter()
        .filter_map(|i| match &i.event {
            Entry::Withdrawn { source } => Some((source, i.seq)),
            _ => None,
        })
        .collect();
    const NEVER: u64 = u64::MAX;
    // The last lost line, and when a handoff could first have left it out.
    let mut held: Option<(u64, u64)> = None;
    let mut queued = HashMap::new();
    let mut calls = HashSet::new();
    let mut found = Vec::new();
    for item in &journal.items {
        let origin = origins
            .iter()
            .find(|(end, _)| *end >= item.seq)
            .map_or(&own, |(_, id)| id);
        let line = |part| line_source(origin, item.seq, part, item.revision);
        // The source keeps its arrival ID. Only replies after placement
        // could have seen it, even if a handoff intervened.
        let first = match &item.event {
            Entry::Words(m) => {
                queued.insert(m.id, line(0));
                continue;
            }
            Entry::Placed(id) => {
                let Some(source) = queued.remove(id) else {
                    continue;
                };
                source
            }
            _ => line(0),
        };
        let cited: &[SourceRef] = match &item.event {
            Entry::Note(_, note) => &note.from,
            _ => &[],
        };
        for source in cited.iter().chain([&first]) {
            if fallen.contains(source) {
                let known = withdrawn.get(source).copied().unwrap_or(NEVER);
                held = Some((item.seq, held.map_or(known, |(_, at)| at.max(known))));
            }
        }
        match &item.event {
            Entry::Shortened(s)
                if held.is_some_and(|(last, known)| s.cut >= last && item.seq > known) =>
            {
                held = None;
            }
            Entry::Answer { answer, .. } if held.is_some() => {
                // Hide even a partial echo, but only a replayed answer can
                // carry it through a later handoff.
                if matches!(answer.end, Some(Stop::Done | Stop::Calls)) {
                    held = Some((item.seq, NEVER));
                }
                let mut answer = answer.clone();
                visible(&mut answer);
                for (part, block) in answer.blocks.into_iter().enumerate() {
                    match block {
                        Block::Text(_) => found.push(line(part)),
                        Block::Call { id, .. } if answer.end == Some(Stop::Calls) => {
                            calls.insert(id);
                        }
                        _ => {}
                    }
                }
            }
            Entry::ToolResult { id, .. }
            | Entry::LateTool { id, .. }
            | Entry::ChildSettled(ChildSettled { call_id: id, .. })
                if calls.contains(id) =>
            {
                found.push(first);
            }
            _ => {}
        }
    }
    found
}

/// Follow lost lines through every session whose notes repeat them.
fn spread(journals: &[(SessionKey, Arc<Journal>)], fallen: &mut HashSet<SourceRef>) {
    if fallen.is_empty() {
        return;
    }
    let mut citing = HashMap::<&SourceRef, Vec<usize>>::new();
    for (i, (_, journal)) in journals.iter().enumerate() {
        for item in &journal.items {
            if let Entry::Note(_, note) = &item.event {
                for source in &note.from {
                    citing.entry(source).or_default().push(i);
                }
            }
        }
    }
    let mut open: BTreeSet<_> = (0..journals.len()).collect();
    // Finish a round before reading a session again, or a chain of citations
    // would read the first sessions once for every later one.
    while !open.is_empty() {
        for i in std::mem::take(&mut open) {
            let (key, journal) = &journals[i];
            for source in repeated(key, journal, fallen) {
                if let Some(next) = citing.get(&source)
                    && !fallen.contains(&source)
                {
                    open.extend(next);
                }
                fallen.insert(source);
            }
        }
    }
}

struct CallSite {
    run: RunId,
    tool: String,
    args: Json,
    exchange: Option<u64>,
}

fn stretches(
    key: &SessionKey,
    journal: Journal,
    fallen: &HashSet<SourceRef>,
    cleared: &HashSet<String>,
    readable_through: &HashMap<String, u64>,
) -> Result<Vec<(GroupedStretch, At)>, Unsure> {
    let mut runs = HashMap::new();
    let mut calls = HashMap::<String, CallSite>::new();
    // A handoff may be appended well after its inclusive cut. Equal-cut
    // rebuilds replace text without changing the partition.
    let cuts: Vec<_> = journal
        .items
        .iter()
        .filter_map(|i| match &i.event {
            Entry::Shortened(s) => Some(s.cut),
            _ => None,
        })
        .collect();
    let mut ends = HashMap::new();
    let placed = placements(&journal.items);
    let session = crate::identity(key).to_string();
    let mut origins = journal
        .origins
        .into_iter()
        .map(|(end, name)| {
            (
                end,
                readable_through.get(&name).copied().unwrap_or(0),
                crate::identity(&SessionKey {
                    owner: key.owner.clone(),
                    name,
                })
                .to_string(),
            )
        })
        .peekable();
    for item in journal.items {
        while origins.peek().is_some_and(|(end, ..)| *end < item.seq) {
            origins.next();
        }
        let unavailable = origins.peek().is_some_and(|(_, last, _)| *last < item.seq);
        let origin = origins.peek().map(|(_, _, id)| id);
        // The writer may have reopened for another run before the result.
        let call = match &item.event {
            Entry::ToolResult { id, .. } | Entry::LateTool { id, .. } => calls.get(id),
            Entry::ChildSettled(child) => calls.get(&child.call_id),
            _ => None,
        };
        let run = call.map_or(item.run, |c| c.run);
        let exchange = match &item.event {
            Entry::Words(m) => placed.get(&m.id).copied(),
            _ => call.and_then(|c| c.exchange),
        }
        .unwrap_or(item.seq);
        let GroupedStretch { stretch, groups } =
            runs.entry(run).or_insert_with(|| GroupedStretch {
                groups: vec![],
                stretch: Stretch {
                    source: SourceRef {
                        id: format!("run/{session}/{}", run.0),
                        revision: 1,
                    },
                    session: key.name.clone(),
                    lines: vec![],
                },
            });
        let deleted = crate::cleared(&item);
        let mut add = |part: usize, what: What| {
            // Publish at Ended even if a pending tool never returns. Count
            // a later addition separately from any subsequent withdrawal.
            if ends.contains_key(&run) {
                stretch.source.revision += 1;
            }
            let source = line_source(origin.unwrap_or(&session), item.seq, part, item.revision);
            let dependencies = match &what {
                What::Noted { from, .. } => from.as_slice(),
                _ => &[],
            };
            // A note quotes what it cites, so it goes with a deleted line.
            if unavailable
                || deleted
                || dependencies.iter().any(|s| cleared.contains(entry_of(s)))
                || dependencies
                    .iter()
                    .chain([&source])
                    .any(|s| fallen.contains(s))
            {
                // Different journals have unrelated counters. Count each lost line once.
                stretch.source.revision += 1;
            } else {
                let before = cuts.partition_point(|cut| *cut < exchange);
                groups.push(LineGroup {
                    after_cut: cuts[..before].last().copied().unwrap_or_default(),
                    exchange,
                });
                stretch.lines.push(Line {
                    source,
                    of: None,
                    at: item.at,
                    utc_offset_min: journal.offsets[item.seq as usize - 1],
                    what,
                });
            }
        };
        let mut result = |id: String, how: How, text: String| -> Result<(), Unsure> {
            let CallSite { tool, args, .. } = calls
                .remove(&id)
                .ok_or_else(|| Unsure("missing original call".into()))?;
            // The lines it repeats are here already, under their own source.
            if tool == psys_types::output::LOOK_BACK {
                return Ok(());
            }
            add(
                0,
                What::Did {
                    tool,
                    args,
                    how,
                    text,
                },
            );
            Ok(())
        };
        match item.event {
            // Older readers included undelivered arrivals. Invalidate that
            // revision so a rebuilt view also drops the unsent words.
            Entry::Words(m) if !placed.contains_key(&m.id) => stretch.source.revision += 1,
            Entry::Words(m) => add(
                0,
                What::Said {
                    by: By::wrote(&m),
                    text: m.text,
                },
            ),
            Entry::Note(plug, n) => add(
                0,
                What::Noted {
                    plug,
                    text: n.text,
                    from: n.from,
                },
            ),
            Entry::Answer { mut answer, .. } => {
                visible(&mut answer);
                for (i, block) in answer.blocks.into_iter().enumerate() {
                    match block {
                        Block::Text(text) => add(
                            i,
                            What::Said {
                                by: By::Agent,
                                text,
                            },
                        ),
                        Block::Call { id, tool, args, .. } if answer.end == Some(Stop::Calls) => {
                            calls.insert(
                                id,
                                CallSite {
                                    run,
                                    tool,
                                    args,
                                    exchange: Some(item.seq),
                                },
                            );
                        }
                        _ => {}
                    }
                }
            }
            // Pending closes the immediate exchange. A later settlement
            // belongs to its own position, still in the proposing run.
            Entry::Pending { id } => {
                if let Some(call) = calls.get_mut(&id) {
                    call.exchange = None;
                }
            }
            Entry::ToolResult { id, text, how, .. } | Entry::LateTool { id, text, how, .. } => {
                result(id, how, text)?
            }
            Entry::ChildSettled(child) => {
                let how = match child.how {
                    ChildHow::Done => How::Done,
                    ChildHow::Failed => How::Failed,
                    ChildHow::Cut => How::Cut,
                    ChildHow::Unknown => How::Unknown,
                    ChildHow::Blocked => How::Blocked,
                };
                result(child.call_id, how, child.result)?;
            }
            Entry::Ended { .. } if origin.is_none() => {
                ends.insert(run, item.at);
            }
            _ => {}
        }
    }
    Ok(runs
        .into_iter()
        .filter_map(|(run, s)| ends.get(&run).map(|at| (s, *at)))
        .collect())
}

/// The session a stretch belongs to, as [`stretches`] wrote it into the ID.
fn session_of(source: &SourceRef) -> Option<&str> {
    Some(source.id.strip_prefix("run/")?.rsplit_once('/')?.0)
}

/// The session of a stretch and its run as a number. Runs can end in the same
/// millisecond, and as text run 10 would come before run 9.
fn turn_of(source: &SourceRef) -> Option<(&str, u64)> {
    let (session, run) = source.id.strip_prefix("run/")?.rsplit_once('/')?;
    Some((session, run.parse().ok()?))
}

impl Sessions {
    /// Every ended run without its words, or with `wanted` the sessions of those stretches in
    /// full. Withdrawals and copies cross sessions, so both consult every journal's outline.
    fn read_past(
        &self,
        owner: &Owner,
        wanted: Option<&[SourceRef]>,
    ) -> Result<Vec<(GroupedStretch, At)>, Unsure> {
        let wanted: Option<HashSet<_>> =
            wanted.map(|sources| sources.iter().filter_map(session_of).collect());
        if wanted.as_ref().is_some_and(HashSet::is_empty) {
            return Ok(vec![]);
        }
        let full = |key: &SessionKey| {
            wanted
                .as_ref()
                .is_some_and(|w| w.contains(crate::identity(key).to_string().as_str()))
        };
        let journals = self
            .outlined(owner, |key| match full(key) {
                true => Want::Full,
                false => Want::Outline,
            })
            .map_err(|e| Unsure(format!("cannot read session: {e:?}")))?;
        let mut fallen = HashSet::new();
        let mut cleared = HashSet::new();
        // Only trust copies covered by the same snapshots that supplied withdrawals.
        let mut readable_through = HashMap::new();
        for (key, journal) in &journals {
            if let Some(last) = journal.last {
                readable_through.insert(key.name.clone(), last);
            }
            fallen.extend(journal.fallen.iter().cloned());
            cleared.extend(journal.cleared(key));
        }
        spread(&journals, &mut fallen);
        let mut history = Vec::new();
        for (key, journal) in journals {
            // The agent wrote a delegated task and its result returns to the
            // conversation that asked. Neither is something the person said.
            if journal.delegated || wanted.is_some() && !full(&key) {
                continue;
            }
            let journal = Arc::unwrap_or_clone(journal);
            if let Ok(runs) = stretches(&key, journal, &fallen, &cleared, &readable_through) {
                history.extend(runs);
            }
        }
        history.sort_by(|(a, t), (b, u)| {
            let (a, b) = (&a.stretch.source, &b.stretch.source);
            t.cmp(u).then_with(|| turn_of(a).cmp(&turn_of(b)))
        });
        Ok(history)
    }
}

impl Sessions {
    /// The line that a memory names as its source, word for word. `None` if it was
    /// deleted or changed since, or belongs to somebody else.
    ///
    /// # Errors
    /// The conversations cannot be read.
    pub fn line(&self, owner: &Owner, source: &SourceRef) -> Result<Option<Line>, Unsure> {
        let Some((name, _)) = place_of(owner, source) else {
            return Ok(None);
        };
        let key = SessionKey {
            owner: owner.clone(),
            name,
        };
        // Any run of this conversation stands for all of them.
        let run = SourceRef {
            id: format!("run/{}/0", crate::identity(&key)),
            revision: 1,
        };
        let runs = self.read_past(owner, Some(&[run]))?;
        let mut lines = runs.into_iter().flat_map(|(run, _)| run.stretch.lines);
        Ok(lines.find(|line| line.source == *source))
    }
}

impl Past for Sessions {
    fn gone<'a>(
        &'a self,
        owner: &'a Owner,
        sources: &'a [SourceRef],
    ) -> BoxFuture<'a, Result<Vec<SourceRef>, Unsure>> {
        Box::pin(async move {
            self.deleted(owner, sources)
                .map_err(|e| Unsure(format!("cannot read session: {e:?}")))
        })
    }
    fn ended<'a>(
        &'a self,
        owner: &'a Owner,
    ) -> BoxFuture<'a, Result<Vec<(SourceRef, At)>, Unsure>> {
        Box::pin(async move {
            Ok(self
                .read_past(owner, None)?
                .into_iter()
                .map(|(s, at)| (s.stretch.source, at))
                .collect())
        })
    }
    fn stretch<'a>(
        &'a self,
        owner: &'a Owner,
        source: &'a SourceRef,
    ) -> BoxFuture<'a, Result<Option<Stretch>, Unsure>> {
        Box::pin(async move {
            let found = self.stretches(owner, std::slice::from_ref(source)).await?;
            Ok(found.into_iter().next())
        })
    }
    fn stretches<'a>(
        &'a self,
        owner: &'a Owner,
        sources: &'a [SourceRef],
    ) -> BoxFuture<'a, Result<Vec<Stretch>, Unsure>> {
        Box::pin(async move {
            Ok(self
                .grouped_stretches(owner, sources)
                .await?
                .into_iter()
                .map(|s| s.stretch)
                .collect())
        })
    }
    fn grouped_stretches<'a>(
        &'a self,
        owner: &'a Owner,
        sources: &'a [SourceRef],
    ) -> BoxFuture<'a, Result<Vec<GroupedStretch>, Unsure>> {
        Box::pin(async move {
            let wanted: HashSet<_> = sources.iter().collect();
            Ok(self
                .read_past(owner, Some(sources))?
                .into_iter()
                .map(|(s, _)| s)
                .filter(|s| wanted.contains(&s.stretch.source))
                .collect())
        })
    }
}
