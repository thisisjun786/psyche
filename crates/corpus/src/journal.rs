// SPDX-License-Identifier: AGPL-3.0-only
//! The steps of a session, from its journal. The words stay in the journal. A
//! step has their address and short facts about them.
use crate::{Batch, export::Found, print::hex, sha256};
use psys_outlets::corpus::{
    Address, Called, Episode, EpisodeKind, Lineage, Module, Observation, Origin, Original, Outcome,
    Reaction, Reference, Signal, Step, StepKind, Target,
};
use psys_outlets::{
    replay::{complete, ends_attempt, kept, narrowed, replay, results},
    wire::{Dialect, encode},
};
use psys_types::{
    Block, ChildHow, Delivery, Entry, FileRef, How, Item, Json, Owner, QuestionId, QuestionWhy,
    Receipt, Request, Reset, RunId, SessionKey, Shortened, SourceRef, Stop, events::Event,
};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

/// The episode of a session and the stream of its steps, which have one name.
/// `seat` is the ledger of the folder that the journal is in, because another
/// folder can have a session of the same name.
#[must_use]
pub fn episode_id(seat: &str, key: &SessionKey) -> String {
    let owner = &key.owner;
    let parts = json!([
        seat,
        owner.product(),
        owner.person(),
        owner.agent(),
        key.name
    ]);
    format!("session/{parts}")
}

/// The session that a source such as `line/{session}/{seq}/{part}` belongs to.
#[must_use]
pub fn session_of(seat: &str, source: &str) -> Option<String> {
    key_of(source).map(|key| episode_id(seat, &key))
}

/// The same session by its key.
#[must_use]
pub fn key_of(source: &str) -> Option<SessionKey> {
    let rest = source.strip_prefix("line/")?;
    let (rest, _part) = rest.rsplit_once('/')?;
    let (identity, _seq) = rest.rsplit_once('/')?;
    let identity: Value = serde_json::from_str(identity).ok()?;
    let part = |name: &str| identity.get(name)?.as_str();
    Some(SessionKey {
        owner: Owner::new(part("product")?, part("person")?, part("agent")?)?,
        name: part("name")?.into(),
    })
}

/// Names a question that the person asked in this session by the hash of its words. They
/// stand in the journal, so nothing keeps a copy of them that outlives the line.
#[must_use]
pub fn question(key: &SessionKey, words: &str) -> SourceRef {
    let owner = &key.owner;
    let parts = json!([owner.product(), owner.person(), owner.agent(), key.name]);
    SourceRef {
        id: format!("asked/{parts}/{}", hex(&sha256(words.as_bytes()))),
        revision: 1,
    }
}

/// The session and the hash of the words that [`question`] named.
#[must_use]
pub fn asked_in(source: &str) -> Option<(SessionKey, &str)> {
    let (parts, hash) = source.strip_prefix("asked/")?.rsplit_once('/')?;
    let [product, person, agent, name]: [String; 4] = serde_json::from_str(parts).ok()?;
    let owner = Owner::new(&product, &person, &agent)?;
    Some((SessionKey { owner, name }, hash))
}

/// The name of the session that [`episode_id`] gave this episode, if it is one
/// of this ledger.
#[must_use]
pub fn name_of(seat: &str, episode: &str) -> Option<String> {
    let parts = episode.strip_prefix("session/")?;
    let [of, _, _, _, name]: [String; 5] = serde_json::from_str(parts).ok()?;
    (of == seat).then_some(name)
}

/// What a source of this name points to. Names are unique within one ledger, so
/// the address begins with that of `seat`.
#[must_use]
pub fn original(source: &SourceRef, seat: &str) -> Target {
    let store = match source.id.split(['/', ':']).next() {
        Some("line" | "run" | "asked") => Original::Session,
        Some("record") => Original::Record,
        Some("capture" | "screen") => Original::Capture,
        Some("git") => Original::Git,
        _ => Original::Ingest,
    };
    let id = format!("{seat}/{}", source.id);
    let revision = source.revision;
    Target::Original(store, SourceRef { id, revision })
}

fn refer(role: &'static str, target: Target) -> Reference {
    Reference {
        role: role.into(),
        target,
    }
}

/// The episode of a session, from the line that opened it. A delegated task has
/// the same root as the conversation it came from, whose lineage is `parent`.
#[must_use]
pub fn episode(
    seat: &str,
    key: &SessionKey,
    items: &[Item],
    parent: Option<&Lineage>,
) -> Option<Episode> {
    let id = episode_id(seat, key);
    let first = items.first()?;
    let delegated = matches!(&first.event, Entry::Opened(o) if o.parent.is_some());
    let lineage = match parent {
        Some(parent) => {
            let origin = match parent.origin {
                Origin::Person => Origin::Agent,
                other => other,
            };
            Lineage {
                origin,
                ..parent.clone()
            }
        }
        None if delegated => Lineage::top(&id, Origin::Agent),
        None => Lineage::top(&id, Origin::Person),
    };
    Some(Episode {
        owner: key.owner.clone(),
        module: Module::Icarus,
        kind: if delegated {
            EpisodeKind::Delegation
        } else {
            EpisodeKind::Conversation
        },
        lineage,
        at: first.at,
        id,
    })
}

/// The steps of a session, page by page.
pub struct Pages<'a> {
    session: &'a Session<'a>,
    rest: std::slice::Iter<'a, Item>,
    after: u64,
    limit: usize,
    so_far: SoFar,
    /// Where each question so far was asked, by its run and id.
    questions: HashMap<(RunId, QuestionId), Address>,
}

/// What a step says about the lines before it.
#[derive(Default)]
struct SoFar {
    /// The tool of each call.
    tools: HashMap<String, String>,
    /// How many calls of the last answer have no result.
    open: usize,
    /// The calls whose result the model was told to wait for.
    deferred: HashSet<String>,
    /// Whether the model writes, so that what comes now waits.
    answering: bool,
    /// Results that came after all, and that the model has not read.
    waiting: Vec<u64>,
    /// Those that it reads before the next step.
    brought: Vec<u64>,
}

impl SoFar {
    /// Go past this line as [`replay`] does.
    fn pass(&mut self, item: &Item) {
        if !silent(&item.event) {
            self.brought.clear();
        }
        match &item.event {
            Entry::Loop(Event::Ready { .. }) => {
                if self.open == 0 {
                    self.brought.append(&mut self.waiting);
                }
                self.answering = true;
            }
            event if ends_attempt(event) => self.answering = false,
            _ => {}
        }
        match &item.event {
            Entry::Answer { answer, .. } if complete(answer) => {
                let calls = answer.blocks.iter();
                self.open = calls.filter(|b| matches!(b, Block::Call { .. })).count();
            }
            Entry::LateTool { id, .. } => {
                self.deferred.remove(id);
                self.waiting.push(item.seq);
            }
            Entry::ChildSettled(child) if self.deferred.remove(&child.call_id) => {
                self.waiting.push(item.seq);
            }
            Entry::Pending { id } => {
                self.deferred.insert(id.clone());
                self.open = self.open.saturating_sub(1);
            }
            Entry::ToolResult { .. } | Entry::ChildSettled(_) => {
                self.open = self.open.saturating_sub(1);
            }
            _ => {}
        }
        if !self.answering && self.open == 0 {
            self.brought.append(&mut self.waiting);
        }
    }
}

/// Bookkeeping of the run. What it is about has a step of its own.
fn silent(event: &Entry) -> bool {
    matches!(
        event,
        Entry::Loop(_) | Entry::Withdrawn { .. } | Entry::RebuildProgress { .. }
    )
}

/// The words at each address of a conversation, by the line and part that
/// [`Session::source`] gets. A result is there as the model read it.
#[must_use]
pub fn words(items: &[Item]) -> Vec<(&Item, usize, String)> {
    let mut results = results(items);
    let mut all = Vec::new();
    for item in items {
        let mut add = |part, text: &str| all.push((item, part, text.to_owned()));
        match &item.event {
            Entry::Opened(opening) if opening.tail.is_empty() => add(0, &opening.fixed),
            Entry::Opened(opening) => add(0, &format!("{}\n\n{}", opening.fixed, opening.tail)),
            Entry::Words(message) => add(0, &message.text),
            Entry::Note(_, note) => add(0, &note.text),
            Entry::Answer { answer, .. } => {
                for (part, block) in answer.blocks.iter().enumerate() {
                    match block {
                        Block::Text(text) => add(part, text),
                        Block::Call { args, .. } => add(part, &args.0),
                        _ => {}
                    }
                }
            }
            Entry::ToolResult { text, .. } | Entry::LateTool { text, .. } => {
                add(0, results.remove(&item.seq).as_ref().unwrap_or(text));
            }
            Entry::ChildSettled(child) => {
                add(
                    0,
                    results.remove(&item.seq).as_ref().unwrap_or(&child.result),
                );
            }
            Entry::Question { call, .. } => add(0, &call.args),
            Entry::Shortened(shortened) => {
                add(0, &shortened.summary);
                let less = narrowed(items, shortened);
                let notes = shortened.notes.iter().map(|note| Some(note.text.clone()));
                for (part, text) in (1..).zip(less.into_iter().chain(notes)) {
                    if let Some(text) = text {
                        add(part, &text);
                    }
                }
            }
            _ => {}
        }
    }
    all
}

impl Iterator for Pages<'_> {
    type Item = Batch;

    fn next(&mut self) -> Option<Batch> {
        let session = self.session;
        let episode = session.episode()?;
        let mut signals = Vec::new();
        let mut steps = Vec::new();
        while steps.len() < self.limit {
            let Some(item) = self.rest.next() else {
                break;
            };
            match &item.event {
                Entry::Answer { answer, .. } => {
                    for block in &answer.blocks {
                        if let Block::Call { id, tool, .. } = block {
                            self.so_far.tools.insert(id.clone(), tool.clone());
                        }
                    }
                }
                Entry::Question { id, .. } => {
                    self.questions
                        .insert((item.run, *id), session.address(item));
                }
                _ => {}
            }
            if item.seq <= self.after {
                self.so_far.pass(item);
                continue;
            }
            if let Entry::QuestionClosed { id, yes } = &item.event {
                let reaction = if *yes {
                    Reaction::Accepted
                } else {
                    Reaction::Rejected
                };
                signals.push(Signal {
                    id: format!("{}#{}", episode.id, item.seq),
                    revision: item.revision,
                    episode: episode.id.clone(),
                    step: self.questions.get(&(item.run, *id)).cloned(),
                    reaction,
                    at: item.at,
                });
            }
            steps.extend(session.step(item, &self.so_far));
            self.so_far.pass(item);
        }
        if steps.is_empty() {
            return None;
        }
        Some(Batch {
            observations: vec![Observation { episode, steps }],
            signals,
        })
    }
}

/// A session as its journal tells it.
pub struct Session<'a> {
    /// The ledger of its folder.
    pub seat: &'a str,
    pub key: &'a SessionKey,
    pub items: &'a [Item],
    /// Lines up to here were copied from another conversation by a fork. They
    /// are steps of that one.
    pub inherited: u64,
    /// The lineage of the conversation that gave this task, if it is one.
    pub parent: Option<&'a Lineage>,
    /// The address of a part of an item, as the rest of Psyche names it.
    pub source: &'a (dyn Fn(&Item, usize) -> SourceRef + Sync),
}

impl Session<'_> {
    /// The episode of this session.
    #[must_use]
    pub fn episode(&self) -> Option<Episode> {
        episode(self.seat, self.key, self.items, self.parent)
    }

    /// What came after line `after`, in pages of about `limit` steps. All pages
    /// together walk the journal once.
    #[must_use]
    pub fn pages(&self, after: Option<u64>, limit: usize) -> Pages<'_> {
        Pages {
            session: self,
            rest: self.items.iter(),
            after: after.unwrap_or(0).max(self.inherited),
            limit,
            so_far: SoFar::default(),
            questions: HashMap::new(),
        }
    }

    fn address(&self, item: &Item) -> Address {
        Address {
            stream: episode_id(self.seat, self.key),
            position: item.seq,
            revision: item.revision,
        }
    }

    /// The lines up to the cut of a summary that the model still reads in full.
    fn beside(&self, item: &Item, summary: &Shortened) -> Vec<u64> {
        let end = self.items.partition_point(|one| one.seq < item.seq);
        let before = &self.items[..end];
        let mut lines: Vec<_> = kept(before, summary).into_iter().collect();
        lines.sort_unstable();
        lines
    }

    fn step(&self, item: &Item, so_far: &SoFar) -> Option<Step> {
        let tools = &so_far.tools;
        let here = |role, part| refer(role, original(&(self.source)(item, part), self.seat));
        let from = |sources: &[SourceRef]| -> Vec<Reference> {
            let made = sources.iter().map(|source| original(source, self.seat));
            made.map(|target| refer("made_from", target)).collect()
        };
        let mut call = None;
        let (kind, outcome, body, refs) = match &item.event {
            Entry::Opened(opening) => {
                let tools: Vec<_> = opening.tools.iter().map(|tool| &tool.name).collect();
                let body = json!({
                    "stage": "opened", "model": opening.model, "effort": opening.effort,
                    "format": opening.format.name(), "lane": opening.lane.0,
                    "max_output": opening.max_output, "tools": tools,
                });
                let refs = vec![here("instructions", 0)];
                (StepKind::Stage, Outcome::Done, body, refs)
            }
            Entry::Words(message) => {
                let delivery = match message.delivery {
                    Delivery::Immediate => "immediate",
                    Delivery::Boundary => "boundary",
                    Delivery::FollowUp => "follow_up",
                };
                let body = json!({
                    "chars": message.text.chars().count(), "delivery": delivery,
                    "message": message.id.0,
                });
                let mut refs = vec![here("words", 0)];
                refs.extend(files(&message.files));
                (StepKind::Words, Outcome::Done, body, refs)
            }
            // The model reads words here. They can have waited since an earlier turn.
            Entry::Placed(message) => {
                let body = json!({"stage": "placed", "message": message.0});
                (StepKind::Stage, Outcome::Done, body, Vec::new())
            }
            // The model reads that the result comes later.
            Entry::Pending { id } => {
                let body = json!({"stage": "pending", "tool": tools.get(id), "call": id});
                (StepKind::Stage, Outcome::Done, body, Vec::new())
            }
            Entry::Note(plug, note) => {
                let body = json!({
                    "stage": "note", "plug": plug, "chars": note.text.chars().count(),
                });
                let mut refs = vec![here("note", 0)];
                refs.extend(from(&note.from));
                (StepKind::Stage, Outcome::Done, body, refs)
            }
            Entry::Answer {
                request,
                attempt,
                answer,
            } => {
                let mut refs = Vec::new();
                let (mut calls, mut ids) = (Vec::new(), Vec::new());
                for (part, block) in answer.blocks.iter().enumerate() {
                    match block {
                        Block::Text(_) => refs.push(here("answer", part)),
                        Block::Call { tool, id, .. } => {
                            calls.push(tool);
                            ids.push(id);
                            refs.push(here("call", part));
                        }
                        _ => {}
                    }
                }
                let outcome = match answer.end {
                    Some(Stop::CutOff) => Outcome::Cut,
                    Some(Stop::Refused) => Outcome::Blocked,
                    Some(Stop::Done | Stop::Calls) => Outcome::Done,
                    None => Outcome::Unknown,
                };
                let mut body = json!({
                    "request": request, "attempt": attempt, "calls": calls, "call_ids": ids,
                    "stop": answer.native_stop,
                });
                if self.inherited > 0 {
                    body["inherited"] = self.inherited.into();
                }
                (StepKind::Answer, outcome, body, refs)
            }
            Entry::Used(receipt) => {
                let (made, outcome, body) = model(receipt);
                call = Some(made);
                (StepKind::Model, outcome, body, Vec::new())
            }
            Entry::ToolResult {
                id,
                text,
                how,
                from: lines,
                files: named,
                ..
            }
            | Entry::LateTool {
                id,
                text,
                how,
                from: lines,
                files: named,
                ..
            } => {
                let body = json!({
                    "tool": tools.get(id), "call": id, "chars": text.chars().count(),
                    "late": matches!(item.event, Entry::LateTool { .. }),
                });
                let mut refs = vec![here("result", 0)];
                refs.extend(from(lines));
                refs.extend(files(named));
                (StepKind::Tool, tool(*how), body, refs)
            }
            Entry::Question { why, call, .. } => {
                let why = match why {
                    QuestionWhy::Permission => "permission",
                    QuestionWhy::Unknown => "unknown_outcome",
                };
                let body = json!({"stage": "question", "why": why, "tool": call.tool});
                (StepKind::Stage, Outcome::Done, body, vec![here("call", 0)])
            }
            Entry::QuestionClosed { yes, .. } => {
                let body = json!({"stage": "question_closed", "yes": yes});
                let outcome = if *yes {
                    Outcome::Done
                } else {
                    Outcome::Dismissed
                };
                (StepKind::Stage, outcome, body, Vec::new())
            }
            Entry::Shortened(shortened) => {
                let body = json!({
                    "through": shortened.cut, "reason": shortened.reason,
                    "chars": shortened.summary.chars().count(),
                    "kept": self.beside(item, shortened),
                    "narrowed": shortened.views.iter().map(|(seq, _)| seq).collect::<Vec<_>>(),
                });
                let mut refs = vec![here("summary", 0)];
                // From then on the model reads less of these results.
                let views = shortened.views.len();
                refs.extend((1..=views).map(|part| here("narrowed", part)));
                let notes = (views + 1..).take(shortened.notes.len());
                refs.extend(notes.map(|part| here("note", part)));
                refs.extend(from(&shortened.from));
                (StepKind::Compaction, Outcome::Done, body, refs)
            }
            Entry::PlugFailed { plug, outlet, why } => {
                let body = json!({"stage": "plug", "plug": plug, "outlet": outlet, "why": why});
                (StepKind::Stage, Outcome::Failed, body, Vec::new())
            }
            Entry::ModelChanged {
                model,
                effort,
                reason,
                ..
            } => {
                let body = json!({
                    "stage": "model_changed", "model": model, "effort": effort, "reason": reason,
                });
                (StepKind::Stage, Outcome::Done, body, Vec::new())
            }
            Entry::ChildStarted(child) => {
                let body = json!({
                    "stage": "delegated", "episode": episode_id(self.seat, &child.child),
                    "call": child.call_id,
                });
                (StepKind::Stage, Outcome::Done, body, Vec::new())
            }
            Entry::ChildSettled(child) => {
                let outcome = match child.how {
                    ChildHow::Done => Outcome::Done,
                    ChildHow::Failed => Outcome::Failed,
                    ChildHow::Blocked => Outcome::Blocked,
                    ChildHow::Cut => Outcome::Cut,
                    ChildHow::Unknown => Outcome::Unknown,
                };
                let body = json!({
                    "tool": tools.get(&child.call_id), "call": child.call_id,
                    "chars": child.result.chars().count(),
                });
                (StepKind::Tool, outcome, body, vec![here("result", 0)])
            }
            Entry::Retrying { after_ms, reason } => {
                let body = json!({"after_ms": after_ms, "reason": reason});
                (StepKind::Retry, Outcome::Failed, body, Vec::new())
            }
            Entry::Ended { why, .. } => {
                let body = json!({"stage": "ended", "why": why});
                (StepKind::Stage, Outcome::Done, body, Vec::new())
            }
            Entry::Loop(_) | Entry::Withdrawn { .. } | Entry::RebuildProgress { .. } => {
                return None;
            }
        };
        let mut body = body;
        if !so_far.brought.is_empty() {
            body["brought"] = json!(so_far.brought);
        }
        Some(Step {
            address: self.address(item),
            module: Module::Icarus,
            kind,
            turn: Some(item.run.0),
            call,
            outcome,
            body: Json(body.to_string()),
            refs,
            at: item.at,
        })
    }
}

/// How a host sends the requests of a session.
pub struct Sender<'a> {
    /// What it sends for this session ([`psys_outlets::wire::affinity`]).
    pub affinity: &'a str,
    /// Those that the connection may have spoken.
    pub dialects: &'a [Dialect<'a>],
    /// What the host adds to a request on its way.
    pub guide: &'a (dyn Fn(&mut Request) + Sync),
}

/// The front of the request behind the receipt in line `seq`, made again from
/// the journal as it was recorded. A host answers
/// [`Originals::prompt`](crate::export::Originals::prompt) with it.
///
/// - [`Found::Text`] has the front with the hash of the receipt. Without one it
///   is the request that the journal tells today, which then fails that check.
/// - [`Found::Gone`] means that a message of this conversation was deleted since.
/// - [`Found::Here`] means that the line has no request that a journal can tell,
///   such as a summary that was made beside the conversation.
#[must_use]
pub fn front(key: &SessionKey, items: &[Item], seq: u64, sender: &Sender<'_>) -> Found {
    let at = items.iter().position(|item| item.seq == seq);
    let Some((at, Entry::Used(receipt))) = at.map(|at| (at, &items[at].event)) else {
        return Found::Here;
    };
    if receipt.beside() || receipt.front_len == 0 {
        return Found::Here;
    }
    let used = |item: &Item| matches!(item.event, Entry::Used(_));
    let first = items[..at]
        .iter()
        .rposition(used)
        .map_or(1, |last| last + 1);
    let mut today = None;
    // What was said while the model wrote stands before its receipt and was not
    // in the request.
    for end in (first..=at).rev() {
        let Ok((format, mut request, _)) = replay(key, &items[..end]) else {
            continue;
        };
        (sender.guide)(&mut request);
        for dialect in sender.dialects {
            let Ok(wire) = encode(&request, format, sender.affinity, None, *dialect) else {
                continue;
            };
            let front = wire.plain.get(..receipt.front_len);
            if let Some(front) = front.filter(|front| sha256(front) == receipt.front) {
                return Found::Text(String::from_utf8_lossy(front).into_owned());
            }
            today.get_or_insert(wire.plain);
        }
    }
    let deleted = |item: &Item| matches!(item.event, Entry::Withdrawn { .. });
    match today {
        _ if items.iter().any(deleted) => Found::Gone,
        Some(plain) => Found::Text(String::from_utf8_lossy(&plain).into_owned()),
        None => Found::Here,
    }
}

fn files(named: &[FileRef]) -> impl Iterator<Item = Reference> {
    named.iter().map(|file| {
        let source = SourceRef {
            id: file.sha256.clone(),
            revision: 0,
        };
        refer("file", Target::Original(Original::File, source))
    })
}

fn tool(how: How) -> Outcome {
    match how {
        How::Done => Outcome::Done,
        How::Failed => Outcome::Failed,
        How::Blocked => Outcome::Blocked,
        How::Cut => Outcome::Cut,
        How::Unknown => Outcome::Unknown,
    }
}

/// Which connection and model answered, how it went and what it took.
pub(crate) fn model(receipt: &Receipt) -> (Called, Outcome, Value) {
    let name = receipt.actual_model.as_deref().unwrap_or(&receipt.model);
    let called = Called::new(receipt.route.as_deref(), Some(name));
    let failed = receipt.rejected || receipt.http_status.is_some();
    let outcome = if failed {
        Outcome::Failed
    } else if receipt.first_piece_ms.is_none() {
        Outcome::Unknown
    } else {
        Outcome::Done
    };
    let reset = receipt.reset.map(|reset| match reset {
        Reset::Shortened => "shortened",
        Reset::ModelChanged => "model_changed",
        Reset::Withdrawn => "withdrawn",
    });
    let body = json!({
        "request": receipt.request, "attempt": receipt.attempt, "asked_model": receipt.model,
        "format": receipt.format.name(), "account": receipt.account,
        "sent_ms": receipt.sent_ms, "first_piece_ms": receipt.first_piece_ms,
        "ended_ms": receipt.ended_ms, "input": receipt.plain, "cache_read": receipt.read,
        "cache_write": receipt.written, "output": receipt.output, "cost_usd": receipt.cost_usd,
        "http_status": receipt.http_status, "reset": reset,
        "front_len": receipt.front_len, "front": hex(&receipt.front),
    });
    (called, outcome, body)
}
