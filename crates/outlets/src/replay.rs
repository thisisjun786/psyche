// SPDX-License-Identifier: AGPL-3.0-only
//! Project a durable journal into the next request without running any outlets.
use psys_types::*;
use std::collections::{HashMap, HashSet, VecDeque};

fn invalid(reason: &str) -> ModelError {
    ModelError::Fatal(reason.into())
}

/// A private run shares both the front and the account with its lane.
/// A limit set on the run replaces the host's `max_output`.
pub fn private_request(run: &Private, max_output: u32) -> Request {
    Request {
        model: run.model.clone(),
        effort: run.effort.clone(),
        thinking: run.thinking.clone(),
        max_output: run.max_output.unwrap_or(max_output),
        lane: run.lane.clone(),
        affinity: Affinity::Lane(run.lane.clone()),
        tools: run
            .looks
            .iter()
            .map(|look| Tool {
                name: look.name.clone(),
                about: look.about.clone(),
                schema: look.schema.clone(),
            })
            .collect(),
        instructions: Instructions {
            fixed: run.instructions.clone(),
            session: String::new(),
        },
        messages: vec![ConversationItem {
            role: Role::User,
            blocks: vec![Block::Text(run.input.clone())],
        }],
        shape: Some(run.shape.clone()),
    }
}

/// Select the last distinct request in this run. Failed attempts at the
/// current request must never become their own previous breakpoint.
pub fn previous(items: &[Item], run: RunId, request: u64) -> Option<&Receipt> {
    for item in items.iter().rev() {
        if let Entry::Used(receipt) = &item.event {
            if item.run == run && receipt.request == request {
                if receipt.reset.is_some() {
                    return None;
                }
                continue;
            }
            return Some(receipt);
        }
    }
    None
}

fn withdrawn(sources: &[SourceRef], fallen: &HashSet<&SourceRef>) -> bool {
    sources.iter().any(|s| fallen.contains(s))
}

// A receipt seals the current message even when the attempt produced no answer.
// Otherwise a new note after a failure could change the previous request.
#[derive(Default)]
struct Conversation {
    messages: Vec<ConversationItem>,
    user: Vec<Block>,
    has_words: bool,
}

impl Conversation {
    fn flush(&mut self) {
        if !self.user.is_empty() {
            self.messages.push(ConversationItem {
                role: Role::User,
                blocks: std::mem::take(&mut self.user),
            });
        }
        self.has_words = false;
    }

    fn deliver(&mut self, late: &mut Vec<String>) {
        for message in late.drain(..) {
            self.flush();
            self.words(&message);
        }
    }

    fn words(&mut self, text: &str) {
        if self.has_words || matches!(self.user.first(), Some(Block::Result { .. })) {
            self.flush();
        }
        self.user.push(Block::Text(text.to_owned()));
        self.has_words = true;
    }

    fn note(&mut self, note: &Note, fallen: &HashSet<&SourceRef>) {
        if !withdrawn(&note.from, fallen) {
            self.user.push(Block::Text(note.text.clone()));
        }
    }
}

// A Responses message carries its visible output in the same object as its
// provider-specific ID and phase. Keep the output when leaving that model.
fn migrate(blocks: &[Block]) -> Result<Vec<Block>, ModelError> {
    let mut visible = Vec::new();
    for block in blocks {
        match block {
            Block::Opaque { provider, raw, .. } if provider == Format::Responses.name() => {
                let value: serde_json::Value = serde_json::from_str(&raw.0)
                    .map_err(|_| invalid("invalid recorded Responses item"))?;
                if value["type"] == "message" && value["role"] == "assistant" {
                    for part in value["content"].as_array().into_iter().flatten() {
                        if part["type"] == "output_text"
                            && let Some(text) = part["text"].as_str()
                        {
                            visible.push(Block::Text(text.into()));
                        }
                    }
                }
            }
            Block::Opaque { .. } => {}
            Block::Call { id, tool, args, .. } => visible.push(Block::Call {
                id: id.clone(),
                item_id: None,
                tool: tool.clone(),
                args: args.clone(),
            }),
            _ => visible.push(block.clone()),
        }
    }
    Ok(visible)
}

/// Items that a later edit has changed. Everything answered after `at` and
/// before `by` followed content that this request no longer repeats.
#[derive(Clone, Copy)]
struct Edit {
    at: u64,
    by: u64,
}

/// Claude signs its thinking together with everything before it and refuses the
/// request if that changed. The words and calls of the answer remain valid.
fn unsigned(blocks: &[Block]) -> Vec<Block> {
    #[derive(serde::Deserialize)]
    struct Kind {
        r#type: String,
    }
    let thinking = |block: &&Block| {
        matches!(block, Block::Opaque { provider, raw, .. }
            if provider == Format::Messages.name()
                && serde_json::from_str::<Kind>(&raw.0)
                    .is_ok_and(|item| matches!(item.r#type.as_str(), "thinking" | "redacted_thinking")))
    };
    let kept = blocks.iter().filter(|block| !thinking(block));
    kept.cloned().collect()
}

fn complete(answer: &Answer) -> bool {
    matches!(answer.end, Some(Stop::Done | Stop::Calls))
}

/// Keep an anchored call with its entire assistant message and sibling results.
/// The provider requires the result group to follow that message intact.
fn retained(items: &[Item], summary: &Shortened) -> Result<HashSet<u64>, ModelError> {
    let mut keep = HashSet::new();
    let mut calls = Vec::new();
    let mut deferred = HashSet::new();
    let mut unknown = Vec::new();
    let mut questions = Vec::new();
    let mut groups = Vec::new();
    for item in items.iter().take_while(|item| item.seq <= summary.cut) {
        match &item.event {
            Entry::Answer { answer, .. } if complete(answer) => {
                let ids: Vec<_> = answer
                    .blocks
                    .iter()
                    .filter_map(|b| match b {
                        Block::Call { id, .. } => Some(id),
                        _ => None,
                    })
                    .collect();
                if !ids.is_empty() {
                    calls.extend(ids.iter().copied());
                    groups.push((ids, vec![item.seq]));
                }
            }
            // A placeholder fills a wire slot, but the work is still open.
            Entry::Pending { id } => {
                deferred.insert(id);
                if let Some((_, entries)) = groups.last_mut() {
                    entries.push(item.seq);
                }
            }
            Entry::ToolResult { id, .. }
            | Entry::LateTool { id, .. }
            | Entry::ChildSettled(ChildSettled { call_id: id, .. }) => {
                calls.retain(|call| *call != id);
                let late = deferred.remove(id);
                if !late && let Some((_, entries)) = groups.last_mut() {
                    entries.push(item.seq);
                }
                if matches!(
                    &item.event,
                    Entry::ToolResult {
                        how: How::Unknown,
                        ..
                    } | Entry::LateTool {
                        how: How::Unknown,
                        ..
                    } | Entry::ChildSettled(ChildSettled {
                        how: ChildHow::Unknown,
                        ..
                    })
                ) {
                    unknown.push(id);
                    if late {
                        keep.insert(item.seq);
                    }
                }
            }
            Entry::Question { id, call_id, .. } => questions.push((*id, call_id)),
            Entry::QuestionClosed { id, .. } => questions.retain(|(q, _)| q != id),
            _ => {}
        }
    }
    let anchors = &summary.anchors;
    if !calls.iter().copied().eq(&anchors.open_calls)
        || !unknown.iter().copied().eq(&anchors.unknown_outcomes)
        || !questions
            .iter()
            .map(|(id, _)| id.0)
            .eq(anchors.unanswered_questions.iter().copied())
    {
        return Err(invalid(
            "summary anchors disagree with outstanding work at cut",
        ));
    }
    let mut required: HashSet<_> = calls
        .into_iter()
        .chain(questions.into_iter().map(|(_, id)| id))
        .chain(unknown)
        .collect();
    for (ids, entries) in groups {
        let mut anchored = false;
        for id in ids {
            anchored |= required.remove(id);
        }
        if anchored {
            keep.extend(entries);
        }
    }
    if !required.is_empty() {
        return Err(invalid("summary anchor has no recorded call"));
    }
    Ok(keep)
}

/// Whether a tool can continue the child that an earlier call to it started. A
/// session keeps the definitions it opened with, so an older one stays as it was.
fn continues(tools: &[Tool], name: &str) -> bool {
    tools.iter().any(|tool| {
        tool.name == name
            && serde_json::from_str::<serde_json::Value>(&tool.schema.0)
                .is_ok_and(|schema| schema["properties"]["resume"].is_object())
    })
}

/// A child's result, and the session that a later call can continue.
fn settled(end: &ChildSettled, child: Option<&&str>) -> String {
    match child {
        Some(child) if end.how != ChildHow::Unknown => {
            let gap = if end.result.is_empty() { "" } else { "\n\n" };
            format!("{}{gap}[child session: {child}]", end.result)
        }
        _ => end.result.clone(),
    }
}

fn conversation(
    items: &[Item],
    tools: &[Tool],
    summary: Option<(&Shortened, usize)>,
    fallen: &HashSet<&SourceRef>,
    changed: Option<u64>,
    edits: &[Edit],
) -> Result<Vec<ConversationItem>, ModelError> {
    let mut c = Conversation::default();
    let mut pending: VecDeque<(&String, &String)> = VecDeque::new();
    let mut deferred = HashMap::new();
    let mut arrivals = HashMap::new();
    let mut late_messages = Vec::new();
    let mut children = HashMap::new();
    let mut answering = false;
    let mut keep = HashSet::new();
    let mut views = HashMap::new();
    if let Some((s, index)) = summary {
        if !s.valid_views(&items[..index], &[]) {
            return Err(invalid("invalid protected result view"));
        }
        views.extend(s.views.iter().map(|(seq, range)| (*seq, range)));
        keep = retained(items, s)?;
        c.user.push(Block::Text(s.summary.clone()));
        for note in &s.notes {
            c.note(note, fallen);
        }
        c.flush();
    }
    for item in items {
        // Ready seals the input. A receipt may precede the answer, so it
        // cannot release outcomes that arrived while the model was working.
        use events::Event;
        match &item.event {
            Entry::Loop(Event::Ready { .. }) => {
                if pending.is_empty() {
                    c.deliver(&mut late_messages);
                }
                c.flush();
                answering = true;
            }
            Entry::Answer { .. }
            | Entry::Ended { .. }
            | Entry::Loop(
                Event::PowerOn
                | Event::Stop
                | Event::Failed { .. }
                | Event::CutOff { .. }
                | Event::Said {
                    delivery: Delivery::Immediate,
                    ..
                },
            )
            | Entry::Words(Message {
                delivery: Delivery::Immediate,
                ..
            }) => answering = false,
            _ => {}
        }
        let include = summary.is_none_or(|(s, _)| item.seq > s.cut || keep.contains(&item.seq));
        match &item.event {
            Entry::ChildStarted(start) => {
                let tool = pending
                    .iter()
                    .find_map(|(id, tool)| (*id == &start.call_id).then_some(tool))
                    .or_else(|| deferred.get(&start.call_id));
                if tool.is_some_and(|tool| continues(tools, tool)) {
                    children.insert(start.call_id.as_str(), start.child.name.as_str());
                } else {
                    children.remove(start.call_id.as_str());
                }
            }
            Entry::Answer { answer, .. } if complete(answer) => {
                if !pending.is_empty() {
                    return Err(invalid("answer before all tool results"));
                }
                for block in &answer.blocks {
                    if let Block::Call { id, tool, .. } = block {
                        if pending.iter().any(|(call, _)| *call == id) || deferred.contains_key(id)
                        {
                            return Err(invalid("duplicate call identifier"));
                        }
                        pending.push_back((id, tool));
                    }
                }
                if include {
                    c.flush();
                    let blocks = if changed.is_some_and(|seq| item.seq < seq) {
                        migrate(&answer.blocks)?
                    } else if edits
                        .iter()
                        .any(|edit| edit.at < item.seq && item.seq < edit.by)
                    {
                        unsigned(&answer.blocks)
                    } else {
                        answer.blocks.clone()
                    };
                    if !blocks.is_empty() {
                        c.messages.push(ConversationItem {
                            role: Role::Assistant,
                            blocks,
                        });
                    }
                }
            }
            Entry::LateTool { id, .. } | Entry::ChildSettled(ChildSettled { call_id: id, .. })
                if deferred.contains_key(id) =>
            {
                let tool = deferred.remove(id).unwrap();
                if include {
                    let message = match &item.event {
                        Entry::LateTool {
                            text, how, view, ..
                        } => {
                            let range = views.get(&item.seq).copied().unwrap_or(view);
                            let shown = output::shown(text, view, range)
                                .ok_or_else(|| invalid("invalid tool view"))?;
                            format!("{tool} ({id}) {how:?}\n{shown}")
                        }
                        Entry::ChildSettled(child) => {
                            let shown = settled(child, children.get(id.as_str()));
                            format!("{tool} ({id}) {:?}\n{shown}", child.how)
                        }
                        _ => unreachable!(),
                    };
                    // A child can settle during a newer batch. Its recorded
                    // message follows that batch's last provider result slot.
                    late_messages.push(message);
                }
            }
            Entry::LateTool { .. } => return Err(invalid("late result without pending call")),
            Entry::Pending { id }
            | Entry::ToolResult { id, .. }
            | Entry::ChildSettled(ChildSettled { call_id: id, .. }) => {
                let Some((call, tool)) = pending.pop_front() else {
                    return Err(invalid("tool result without call"));
                };
                if call != id {
                    return Err(invalid("tool result does not match the next call"));
                }
                if matches!(item.event, Entry::Pending { .. }) {
                    deferred.insert(id, tool);
                }
                if include {
                    let (text, error) = match &item.event {
                        Entry::Pending { .. } => (PENDING_RESULT.into(), false),
                        Entry::ToolResult {
                            text, how, view, ..
                        } => (
                            output::shown(
                                text,
                                view,
                                views.get(&item.seq).copied().unwrap_or(view),
                            )
                            .ok_or_else(|| invalid("invalid tool view"))?,
                            *how != How::Done,
                        ),
                        Entry::ChildSettled(child) => {
                            let shown = settled(child, children.get(id.as_str()));
                            (shown.into(), child.how != ChildHow::Done)
                        }
                        _ => unreachable!(),
                    };
                    c.user.push(Block::Result {
                        id: id.clone(),
                        text: text.into_owned(),
                        error,
                    });
                }
            }
            Entry::Words(words) => {
                if arrivals.insert(words.id, Some(&words.text)).is_some() {
                    return Err(invalid("duplicate message identifier"));
                }
            }
            Entry::Placed(_) | Entry::Note(_, _) if !pending.is_empty() => {
                return Err(invalid("words or notes before all tool results"));
            }
            Entry::Placed(id) => {
                let text = arrivals
                    .get_mut(id)
                    .and_then(Option::take)
                    .ok_or_else(|| invalid("placement without unplaced words"))?;
                if include {
                    c.words(text);
                }
            }
            Entry::Note(_, note) if include => c.note(note, fallen),
            Entry::Used(_) | Entry::Ended { .. } => c.flush(),
            _ => {}
        }
        if !answering && pending.is_empty() {
            c.deliver(&mut late_messages);
        }
    }
    if !pending.is_empty() {
        return Err(ModelError::Later { after_ms: None });
    }
    // A journal ending mid-attempt has no answer to place ahead of these.
    c.deliver(&mut late_messages);
    c.flush();
    Ok(c.messages)
}

/// Return the next request and the most recent reset since the last receipt.
pub fn replay(
    key: &SessionKey,
    items: &[Item],
) -> Result<(Format, Request, Option<Reset>), ModelError> {
    let Some((
        Item {
            event: Entry::Opened(open),
            ..
        },
        rest,
    )) = items.split_first()
    else {
        return Err(invalid("missing opening"));
    };
    if key.owner != open.affinity.owner {
        return Err(invalid("affinity belongs to another owner"));
    }
    let mut format = open.format;
    let mut request = Request {
        model: open.model.clone(),
        effort: open.effort.clone(),
        thinking: open.thinking.clone(),
        lane: open.lane.clone(),
        affinity: Affinity::Session(open.affinity.clone()),
        max_output: open.max_output,
        tools: open.tools.clone(),
        shape: open.shape.clone(),
        instructions: Instructions {
            fixed: open.fixed.clone(),
            session: open.tail.clone(),
        },
        messages: vec![],
    };
    let mut reset = None;
    let mut changed = None;
    let mut summary: Option<&Shortened> = None;
    let mut summary_index = 0;
    let mut fallen = HashSet::new();
    let mut edits = Vec::new();
    let mut previous = items[0].seq;
    for (index, item) in rest.iter().enumerate() {
        if item.seq <= previous {
            return Err(invalid("journal sequence out of order"));
        }
        previous = item.seq;
        match &item.event {
            Entry::Opened(_) => return Err(invalid("duplicate opening")),
            Entry::Used(_) => reset = None,
            Entry::ModelChanged {
                model,
                format: new_format,
                effort,
                thinking,
                ..
            } => {
                format = *new_format;
                request.model.clone_from(model);
                request.effort.clone_from(effort);
                request.thinking.clone_from(thinking);
                changed = Some(item.seq);
                reset = Some(Reset::ModelChanged);
            }
            Entry::Shortened(s) => {
                if items[..=index]
                    .binary_search_by_key(&s.cut, |i| i.seq)
                    .is_err()
                {
                    return Err(invalid("summary cut is not a previous journal item"));
                }
                if !withdrawn(&s.from, &fallen) {
                    summary = Some(s);
                    summary_index = index;
                    edits.push(Edit {
                        at: 0,
                        by: item.seq,
                    });
                    // Replacing a withdrawn summary is part of the same reset
                    // until a receipt seals the rebuilt request.
                    if reset != Some(Reset::Withdrawn) {
                        reset = Some(Reset::Shortened);
                    }
                }
            }
            Entry::Withdrawn { source } if !fallen.contains(source) => {
                let affected =
                    |refs: &[SourceRef]| !withdrawn(refs, &fallen) && refs.contains(source);
                let invalidated = summary.is_some_and(|s| affected(&s.from));
                let front = invalidated
                    || summary.is_some_and(|s| s.notes.iter().any(|n| affected(&n.from)));
                // The first place that reads differently from now on.
                let at = if front {
                    Some(0)
                } else {
                    rest[..index]
                        .iter()
                        .find(|i| {
                            summary.is_none_or(|s| i.seq > s.cut)
                                && matches!(&i.event, Entry::Note(_, n) if affected(&n.from))
                        })
                        .map(|i| i.seq)
                };
                if invalidated {
                    summary = None;
                }
                if let Some(at) = at {
                    reset = Some(Reset::Withdrawn);
                    edits.push(Edit { at, by: item.seq });
                }
                fallen.insert(source);
            }
            _ => {}
        }
    }
    // Models that take a budget do not check what came before. In the middle of
    // their tool use they even insist on getting the thinking back.
    if crate::thinking::budget(request.thinking.as_ref()).is_some() {
        edits.clear();
    }
    request.messages = conversation(
        rest,
        &open.tools,
        summary.map(|s| (s, summary_index)),
        &fallen,
        changed,
        &edits,
    )?;
    Ok((format, request, reset))
}
