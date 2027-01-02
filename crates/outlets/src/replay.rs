// SPDX-License-Identifier: AGPL-3.0-only
//! Project a durable journal into the next request without running any outlets.
use crate::media;
use psys_types::*;
use std::{
    borrow::Cow,
    collections::{HashMap, HashSet, VecDeque},
};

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
            blocks: std::iter::once(Block::Text(run.input.clone()))
                .chain(run.files.iter().map(|file| Block::Media {
                    file: file.clone(),
                    data: None,
                }))
                .collect(),
        }],
        shape: Some(run.shape.clone()),
    }
}

/// Select the last distinct request in this run. Failed attempts at the
/// current request must never become their own previous breakpoint.
pub fn previous(items: &[Item], run: RunId, request: u64) -> Option<&Receipt> {
    for item in items.iter().rev() {
        if let Entry::Used(receipt) = &item.event
            && !receipt.beside()
        {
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

    fn deliver(&mut self, late: &mut Vec<(String, &[FileRef])>) {
        for (message, files) in late.drain(..) {
            self.flush();
            self.words(&message, files);
        }
    }

    fn words(&mut self, text: &str, files: &[FileRef]) {
        if self.has_words || matches!(self.user.first(), Some(Block::Result { .. })) {
            self.flush();
        }
        // Files go before the words about them, as providers advise. Only the
        // sender fills in their contents.
        self.user.extend(files.iter().map(|file| Block::Media {
            file: file.clone(),
            data: None,
        }));
        self.user.push(Block::Text(text.to_owned()));
        self.has_words = true;
    }

    /// Providers want the results of one answer side by side, so their files
    /// follow the last of them.
    fn attach(&mut self, returned: &mut Vec<(&str, &str, &[FileRef])>) {
        for (tool, id, files) in returned.drain(..) {
            self.user.push(Block::Text(format!(
                "[Output of {tool} ({id}), not a message from the user:]"
            )));
            self.user.extend(files.iter().map(|file| Block::Media {
                file: file.clone(),
                data: None,
            }));
        }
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

/// Where the words that this source names entered the conversation. A line of
/// another session that a note cites can have the same number.
fn placement(key: &SessionKey, before: &[Item], source: &SourceRef) -> Option<u64> {
    let (line, _) = source.id.strip_prefix("line/")?.rsplit_once('/')?;
    let (session, seq) = line.rsplit_once('/')?;
    let at = before
        .binary_search_by_key(&seq.parse().ok()?, |item| item.seq)
        .ok()?;
    let Entry::Words(words) = &before[at].event else {
        return None;
    };
    // A fork names an earlier line by the session it was copied from. The caller
    // has already replaced the words if they are the ones withdrawn.
    let own = words.text == output::WITHDRAWN
        || serde_json::from_str::<serde_json::Value>(session)
            .is_ok_and(|session| session["name"] == key.name.as_str());
    let cited = || {
        before
            .iter()
            .any(|item| matches!(&item.event, Entry::Note(_, note) if note.from.contains(source)))
    };
    if !own && cited() {
        return None;
    }
    before[at..].iter().find_map(|item| {
        matches!(item.event, Entry::Placed(id) if id == words.id).then_some(item.seq)
    })
}

/// Whether the model stops writing with this entry, so that it can read what
/// came meanwhile.
#[must_use]
pub fn ends_attempt(event: &Entry) -> bool {
    use events::Event;
    matches!(
        event,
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
            })
    )
}

/// Whether later requests repeat this answer.
#[must_use]
pub fn complete(answer: &Answer) -> bool {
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
    // A provider can use a call ID again once its result is in. The number of
    // the last group that has an ID tells which of its calls is meant.
    let mut latest = HashMap::new();
    let mut required = Vec::new();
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
                    latest.extend(ids.iter().map(|id| (*id, groups.len())));
                    calls.extend(ids);
                    groups.push(vec![item.seq]);
                }
            }
            // A placeholder fills a wire slot, but the work is still open.
            Entry::Pending { id } => {
                deferred.insert(id);
                if let Some(entries) = groups.last_mut() {
                    entries.push(item.seq);
                }
            }
            Entry::ToolResult { id, .. }
            | Entry::LateTool { id, .. }
            | Entry::ChildSettled(ChildSettled { call_id: id, .. }) => {
                calls.retain(|call| *call != id);
                let late = deferred.remove(id);
                if !late && let Some(entries) = groups.last_mut() {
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
                    required.push(latest.get(id).copied());
                    if late {
                        keep.insert(item.seq);
                    }
                }
            }
            Entry::Question { id, call_id, .. } => {
                questions.push((*id, latest.get(call_id).copied()));
            }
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
    required.extend(calls.into_iter().map(|id| latest.get(id).copied()));
    required.extend(questions.into_iter().map(|(_, group)| group));
    for group in required {
        let entries = group.ok_or_else(|| invalid("summary anchor has no recorded call"))?;
        keep.extend(&groups[entries]);
    }
    Ok(keep)
}

/// Entries at or before the cut of this summary that a request still repeats
/// in full. None if the summary does not fit the record.
#[must_use]
pub fn kept(items: &[Item], summary: &Shortened) -> HashSet<u64> {
    retained(items, summary).unwrap_or_default()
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

/// How a child started, as far as its result has to say it.
#[derive(Default)]
struct Started<'a> {
    /// Set if a later call can continue it.
    session: Option<&'a str>,
    fallback: Option<&'a str>,
}

/// A child's result, the model it did not get and the session that a later
/// call can continue.
fn settled(end: &ChildSettled, start: Option<&Started>) -> String {
    let mut text = end.result.clone();
    let mut add = |line: String| {
        if !text.is_empty() {
            text.push_str("\n\n");
        }
        text.push_str(&line);
    };
    if let Some(why) = start.and_then(|start| start.fallback) {
        add(format!("[model fallback: {why}]"));
    }
    if let Some(child) = start.and_then(|start| start.session)
        && end.how != ChildHow::Unknown
    {
        add(format!("[child session: {child}]"));
    }
    text
}

/// What a request under this summary carries for each result in its `views`, in
/// their order. None for a view that fits no result.
#[must_use]
pub fn narrowed(items: &[Item], summary: &Shortened) -> Vec<Option<String>> {
    let display = output::Display::new(opening(items), Some(summary)).over(items);
    let views = summary.views.iter().map(|(seq, _)| {
        let at = items.binary_search_by_key(seq, |item| item.seq).ok()?;
        display.result(&items[at]).map(Cow::into_owned)
    });
    views.collect()
}

fn opening(items: &[Item]) -> Option<&Opening> {
    items.iter().find_map(|item| match &item.event {
        Entry::Opened(opening) => Some(&**opening),
        _ => None,
    })
}

/// The results of tools and child sessions by their line, each in the words
/// that a request without a summary carries.
#[must_use]
pub fn results(items: &[Item]) -> HashMap<u64, String> {
    let opening = opening(items);
    let display = output::Display::new(opening, None).over(items);
    let (mut tools, mut children) = (HashMap::new(), HashMap::new());
    let mut results = HashMap::new();
    for item in items {
        match &item.event {
            Entry::Answer { answer, .. } => {
                tools.extend(answer.blocks.iter().filter_map(|block| match block {
                    Block::Call { id, tool, .. } => Some((id, tool)),
                    _ => None,
                }));
            }
            Entry::ChildStarted(start) => {
                let defined = opening.map_or(&[][..], |opening| &opening.tools);
                let tool = tools.get(&start.call_id);
                let named = tool.is_some_and(|tool| continues(defined, tool));
                let started = Started {
                    session: named.then_some(start.child.name.as_str()),
                    fallback: start.route.as_ref().and_then(|r| r.fallback.as_deref()),
                };
                children.insert(&start.call_id, started);
            }
            Entry::ChildSettled(child) => {
                results.insert(item.seq, settled(child, children.get(&child.call_id)));
            }
            _ => {
                let shown = display.result(item);
                results.extend(shown.map(|text| (item.seq, text.into_owned())));
            }
        }
    }
    results
}

/// A summary can only describe a file, so name the ones it took out of the
/// request and the entry that holds each.
fn summarized_files(items: &[Item], cut: u64, keep: &HashSet<u64>) -> Option<Block> {
    let mut arrived = HashMap::new();
    let mut lines = String::new();
    let mut list = |seq, files: &[FileRef]| {
        for file in files {
            lines.push_str(&format!("\n- {} · entry {seq}", media::describe(file)));
        }
    };
    for item in items.iter().take_while(|item| item.seq <= cut) {
        match &item.event {
            Entry::Words(words) if !words.files.is_empty() => {
                arrived.insert(words.id, (item.seq, &words.files));
            }
            Entry::Placed(id) => {
                let Some((seq, files)) = arrived.remove(id) else {
                    continue;
                };
                list(seq, files);
            }
            // A file that came back from the record has its own entry above,
            // and one that the request keeps is not gone.
            Entry::ToolResult { from, files, .. } | Entry::LateTool { from, files, .. }
                if from.is_empty() && !keep.contains(&item.seq) =>
            {
                list(item.seq, files);
            }
            _ => {}
        }
    }
    (!lines.is_empty()).then(|| {
        Block::Text(format!(
            "Files of the summarized messages. They are not attached any more.{lines}"
        ))
    })
}

/// Replay a range of original groups without any handoff. Earlier lines still
/// supply arrivals and pending calls. Signed history belongs to its old prefix.
pub fn original_messages(
    items: &[Item],
    first: u64,
    fallen: &[SourceRef],
    display: &output::Display<'_>,
) -> Result<Vec<ConversationItem>, ModelError> {
    let open = opening(items).ok_or_else(|| invalid("missing opening"))?;
    conversation(
        items,
        &open.tools,
        None,
        display,
        &fallen.iter().collect(),
        first,
        (Some(u64::MAX), &[]),
    )
}

fn conversation<'a>(
    items: &'a [Item],
    tools: &[Tool],
    summary: Option<(&Shortened, usize)>,
    display: &output::Display<'_>,
    fallen: &HashSet<&SourceRef>,
    first: u64,
    (changed, edits): (Option<u64>, &[Edit]),
) -> Result<Vec<ConversationItem>, ModelError> {
    let mut c = Conversation::default();
    let mut pending: VecDeque<(&String, &String)> = VecDeque::new();
    let mut deferred = HashMap::new();
    let mut arrivals = HashMap::new();
    let mut late_messages = Vec::new();
    let mut returned = Vec::new();
    let mut children = HashMap::new();
    let mut answering = false;
    let mut keep = HashSet::new();
    if let Some((s, index)) = summary {
        if !s.valid_views(&items[..index], &[]) {
            return Err(invalid("invalid protected result view"));
        }
        keep = retained(items, s)?;
        c.user.push(Block::Text(s.summary.clone()));
        c.user.extend(summarized_files(items, s.cut, &keep));
        for note in &s.notes {
            c.note(note, fallen);
        }
        c.flush();
    }
    let attached = |item: &'a Item| match &item.event {
        Entry::ToolResult { from, files, .. } | Entry::LateTool { from, files, .. }
            if !withdrawn(from, fallen) =>
        {
            files.as_slice()
        }
        _ => &[],
    };
    // The sweep that empties a quoting result can come after this request.
    let shown = |item, from: &[SourceRef]| {
        if withdrawn(from, fallen) {
            return Ok(output::WITHDRAWN.into());
        }
        display
            .result(item)
            .ok_or_else(|| invalid("invalid tool view"))
    };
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
            event if ends_attempt(event) => answering = false,
            _ => {}
        }
        let include = item.seq >= first
            && summary.is_none_or(|(s, _)| item.seq > s.cut || keep.contains(&item.seq));
        match &item.event {
            Entry::ChildStarted(start) => {
                let tool = pending
                    .iter()
                    .find_map(|(id, tool)| (*id == &start.call_id).then_some(tool))
                    .or_else(|| deferred.get(&start.call_id));
                let named = tool.is_some_and(|tool| continues(tools, tool));
                let fallback = start.route.as_ref().and_then(|r| r.fallback.as_deref());
                children.insert(
                    start.call_id.as_str(),
                    Started {
                        session: named.then_some(start.child.name.as_str()),
                        fallback,
                    },
                );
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
                        Entry::LateTool { how, from, .. } => {
                            format!("{tool} ({id}) {how:?}\n{}", shown(item, from)?)
                        }
                        Entry::ChildSettled(child) => {
                            let shown = settled(child, children.get(id.as_str()));
                            format!("{tool} ({id}) {:?}\n{shown}", child.how)
                        }
                        _ => unreachable!(),
                    };
                    // A child can settle during a newer batch. Its recorded
                    // message follows that batch's last provider result slot.
                    late_messages.push((message, attached(item)));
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
                        Entry::ToolResult { how, from, .. } => {
                            (shown(item, from)?, *how != How::Done)
                        }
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
                    let files = attached(item);
                    if !files.is_empty() {
                        returned.push((tool.as_str(), id.as_str(), files));
                    }
                }
                if pending.is_empty() {
                    c.attach(&mut returned);
                }
            }
            Entry::Words(words) => {
                if arrivals.insert(words.id, Some(words)).is_some() {
                    return Err(invalid("duplicate message identifier"));
                }
            }
            Entry::Placed(_) | Entry::Note(_, _) if !pending.is_empty() => {
                return Err(invalid("words or notes before all tool results"));
            }
            Entry::Placed(id) => {
                let words = arrivals
                    .get_mut(id)
                    .and_then(Option::take)
                    .ok_or_else(|| invalid("placement without unplaced words"))?;
                if include {
                    c.words(&words.shown(), &words.files);
                }
            }
            Entry::Note(_, note) if include => c.note(note, fallen),
            // One beside the conversation can come between two tool results.
            Entry::Used(receipt) if receipt.beside() => {}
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
            Entry::Used(receipt) if !receipt.beside() => reset = None,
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
                                && match &i.event {
                                    Entry::Note(_, n) => affected(&n.from),
                                    Entry::ToolResult { from, .. }
                                    | Entry::LateTool { from, .. } => affected(from),
                                    _ => false,
                                }
                        })
                        .map(|i| i.seq)
                };
                // The caller replaces the words themselves and reports that
                // reset. Here only the signatures that covered them end.
                if let Some(at) = placement(key, &rest[..index], source)
                    && !front
                    && summary.is_none_or(|s| at > s.cut)
                {
                    edits.push(Edit { at, by: item.seq });
                }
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
        &output::Display::new(Some(open), summary).over(items),
        &fallen,
        0,
        (changed, &edits),
    )?;
    Ok((format, request, reset))
}
