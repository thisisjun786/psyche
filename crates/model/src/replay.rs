// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Project a durable journal into the next request without running any outlets.
use psyche_types::*;
use std::collections::{HashSet, VecDeque};

fn invalid(reason: &str) -> ModelError {
    ModelError::Fatal(reason.into())
}

/// A private run shares both the front and the account with its lane.
pub fn private_request(run: &Private, max_output: u32) -> Request {
    Request {
        model: run.model.clone(),
        effort: run.effort.clone(),
        thinking: None,
        max_output,
        lane: run.lane.clone(),
        affinity: Affinity::Lane(run.lane.clone()),
        tools: vec![],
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

fn withdrawn(sources: &[SourceRef], fallen: &HashSet<&str>) -> bool {
    sources.iter().any(|s| fallen.contains(s.id.as_str()))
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

    fn words(&mut self, text: &str) {
        if self.has_words || matches!(self.user.first(), Some(Block::Result { .. })) {
            self.flush();
        }
        self.user.push(Block::Text(text.to_owned()));
        self.has_words = true;
    }

    fn note(&mut self, note: &Note, fallen: &HashSet<&str>) {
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

fn complete(answer: &Answer) -> bool {
    matches!(answer.end, Some(Stop::Done | Stop::Calls))
}

/// Keep an anchored call with its entire assistant message and sibling results.
/// The provider requires the result group to follow that message intact.
fn retained(items: &[Item], summary: &Shortened) -> Result<HashSet<u64>, ModelError> {
    let mut keep = HashSet::new();
    let mut calls = VecDeque::new();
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
            Entry::ToolResult { .. } | Entry::ChildSettled(_) => {
                calls.pop_front();
                if let Some((_, entries)) = groups.last_mut() {
                    entries.push(item.seq);
                }
            }
            Entry::Question { id, call_id, .. } => questions.push((*id, call_id)),
            Entry::QuestionClosed { id, .. } => questions.retain(|(q, _)| q != id),
            _ => {}
        }
    }
    let anchors = &summary.anchors;
    if !calls.iter().copied().eq(&anchors.open_calls)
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
        .chain(&anchors.unknown_outcomes)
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

fn conversation(
    items: &[Item],
    summary: Option<&Shortened>,
    fallen: &HashSet<&str>,
    changed: Option<u64>,
) -> Result<Vec<ConversationItem>, ModelError> {
    let mut c = Conversation::default();
    let mut pending = VecDeque::new();
    let mut keep = HashSet::new();
    if let Some(s) = summary {
        keep = retained(items, s)?;
        c.user.push(Block::Text(s.summary.clone()));
        for note in &s.notes {
            c.note(note, fallen);
        }
        c.flush();
    }
    for item in items {
        let include = summary.is_none_or(|s| item.seq > s.cut || keep.contains(&item.seq));
        match &item.event {
            Entry::Answer { answer, .. } if complete(answer) => {
                if !pending.is_empty() {
                    return Err(invalid("answer before all tool results"));
                }
                for block in &answer.blocks {
                    if let Block::Call { id, .. } = block {
                        if pending.contains(&id) {
                            return Err(invalid("duplicate call identifier"));
                        }
                        pending.push_back(id);
                    }
                }
                if include {
                    c.flush();
                    let blocks = if changed.is_some_and(|seq| item.seq < seq) {
                        migrate(&answer.blocks)?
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
            Entry::ToolResult { id, text, .. }
            | Entry::ChildSettled(ChildSettled {
                call_id: id,
                result: text,
                ..
            }) => {
                if pending.pop_front() != Some(id) {
                    return Err(invalid("tool result does not match the next call"));
                }
                if include {
                    let error = !matches!(
                        &item.event,
                        Entry::ToolResult { how: How::Done, .. }
                            | Entry::ChildSettled(ChildSettled {
                                how: ChildHow::Done,
                                ..
                            })
                    );
                    let text = match &item.event {
                        Entry::ToolResult { view, .. } => text
                            .get(view.clone())
                            .ok_or_else(|| invalid("invalid tool view"))?,
                        _ => text.as_str(),
                    };
                    c.user.push(Block::Result {
                        id: id.clone(),
                        text: text.to_owned(),
                        error,
                    });
                }
            }
            Entry::Words(_) | Entry::Note(_, _) if !pending.is_empty() => {
                return Err(invalid("words or notes before all tool results"));
            }
            Entry::Words(words) if include => c.words(&words.text),
            Entry::Note(_, note) if include => c.note(note, fallen),
            Entry::Used(_) | Entry::Ended { .. } => c.flush(),
            _ => {}
        }
    }
    if !pending.is_empty() {
        return Err(ModelError::Later { after_ms: None });
    }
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
    let mut fallen = HashSet::new();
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
                    reset = Some(Reset::Shortened);
                }
            }
            Entry::Withdrawn { source } if !fallen.contains(source.as_str()) => {
                let affected = |refs: &[SourceRef]| {
                    !withdrawn(refs, &fallen) && refs.iter().any(|s| s.id == *source)
                };
                let invalidated = summary.is_some_and(|s| affected(&s.from));
                let removed = summary.is_some_and(|s| s.notes.iter().any(|n| affected(&n.from)))
                    || rest[..index].iter().any(|i| {
                        summary.is_none_or(|s| i.seq > s.cut)
                            && matches!(&i.event, Entry::Note(_, n) if affected(&n.from))
                    });
                if invalidated {
                    summary = None;
                }
                if removed || invalidated {
                    reset = Some(Reset::Withdrawn);
                }
                fallen.insert(source.as_str());
            }
            _ => {}
        }
    }
    request.messages = conversation(rest, summary, &fallen, changed)?;
    Ok((format, request, reset))
}
