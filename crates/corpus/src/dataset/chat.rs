// SPDX-License-Identifier: AGPL-3.0-only
//! Conversations as chat messages: what the model had before it, and what it
//! then said and did in one turn.
use super::{meta, verdict};
use crate::export::{Example, Told, facts};
use psys_outlets::corpus::{Outcome, Reaction, StepKind};
use psys_types::PENDING_RESULT;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// One turn that is whole: everything it says is there.
struct Turn<'a> {
    example: &'a Example,
    prompt: Vec<Value>,
    completion: Vec<Value>,
    good: Option<bool>,
    last: &'a Told,
}

impl Turn<'_> {
    fn meta(&self) -> Value {
        let mut meta = meta(self.example, self.last);
        let same = |told: &&Told| {
            told.step.kind == StepKind::Model && told.step.turn == self.last.step.turn
        };
        if let Some(call) = self.example.steps.iter().rev().find(same)
            && let Some(call) = &call.step.call
        {
            meta["route"] = call.route().into();
            meta["model"] = call.model().into();
        }
        meta
    }
}

/// One line for each turn that nobody turned down, and for each judgment.
pub fn completions(examples: &[Example]) -> Vec<(&str, Value)> {
    let mut lines = Vec::new();
    for example in examples {
        let root = &*example.episode.lineage.root;
        for turn in turns(example) {
            if turn.good != Some(false) {
                let meta = turn.meta();
                let line = json!({
                    "prompt": turn.prompt, "completion": turn.completion, "meta": meta,
                });
                lines.push((root, line));
            }
        }
        let judgments = example.steps.iter().filter_map(|told| {
            let line = judgment(example, told)?;
            Some((root, line))
        });
        lines.extend(judgments);
    }
    lines
}

fn judgment(example: &Example, told: &Told) -> Option<Value> {
    let step = &told.step;
    if step.kind != StepKind::Judgment || step.outcome != Outcome::Done {
        return None;
    }
    let about = |step: &_| step == &told.step.address;
    let mut said = example.signals.iter();
    if said.any(|one| one.step.as_ref().is_some_and(about) && verdict(&one.reaction) == Some(false))
    {
        return None;
    }
    let prompt = words(told, "prompt")?;
    let answer = facts(step)["answer"].take();
    answer.is_object().then(|| {
        json!({
            "prompt": [{"role": "user", "content": prompt}],
            "completion": [{"role": "assistant", "content": answer.to_string()}],
            "meta": meta(example, told),
        })
    })
}

/// One line for each two answers to the same prompt in one lineage, of which a
/// person or a check took one and turned the other down.
pub fn pairs(examples: &[Example]) -> Vec<(&str, Value)> {
    // In the order of their first answer.
    let mut places: HashMap<(&str, String), usize> = HashMap::new();
    let mut groups: Vec<(&str, Vec<Turn>)> = Vec::new();
    for example in examples {
        let root = &*example.episode.lineage.root;
        for turn in turns(example)
            .into_iter()
            .filter(|turn| turn.good.is_some())
        {
            let place = *places.entry((root, same(&turn.prompt))).or_insert_with(|| {
                groups.push((root, Vec::new()));
                groups.len() - 1
            });
            groups[place].1.push(turn);
        }
    }
    let mut lines = Vec::new();
    for (root, turns) in groups {
        for good in turns.iter().filter(|turn| turn.good == Some(true)) {
            for bad in turns.iter().filter(|turn| turn.good == Some(false)) {
                if same(&good.completion) == same(&bad.completion) {
                    continue;
                }
                let line = json!({
                    "prompt": good.prompt, "chosen": good.completion, "rejected": bad.completion,
                    "meta": {"root": root, "chosen": good.meta(), "rejected": bad.meta()},
                });
                lines.push((root, line));
            }
        }
    }
    lines
}

/// The same for two runs that said the same things. A provider numbers the
/// calls of each run in its own way.
fn same(messages: &[Value]) -> String {
    let mut names = HashMap::new();
    let mut messages = messages.to_vec();
    let mut rename = |id: &mut Value| {
        let next = names.len();
        *id = (*names.entry(id.to_string()).or_insert(next)).into();
    };
    for message in &mut messages {
        for call in message["tool_calls"].as_array_mut().into_iter().flatten() {
            rename(&mut call["id"]);
        }
        if message["role"] == "tool" {
            rename(&mut message["tool_call_id"]);
        }
    }
    Value::from(messages).to_string()
}

fn words<'a>(told: &'a Told, role: &str) -> Option<&'a str> {
    let refs = told.step.refs.iter().zip(&told.words);
    let mut found = refs.filter(|(reference, _)| reference.role == role);
    found.next().and_then(|(_, words)| words.as_deref())
}

/// A message with its place in the journal.
type Placed = (u64, Value);

/// What the model has read so far, and what still waits for it.
#[derive(Default)]
struct Read<'a> {
    before: Vec<Placed>,
    /// Words that arrived while the agent worked, by the number of their message.
    queued: HashMap<u64, &'a str>,
    /// Calls that the model was told to wait for.
    pending: BTreeSet<String>,
    /// Their results, until a step says that the model reads them.
    late: Vec<Placed>,
    /// What the last summary left of the results it shortened, by their place.
    less: HashMap<u64, &'a str>,
}

/// The turns of a conversation with all that the model had before it, up to the
/// first one that something is missing from. What follows that one was said with
/// something in mind that is not here.
fn turns(example: &Example) -> Vec<Turn<'_>> {
    // What a fork said came from words that are steps of another conversation.
    let forked = |told: &Told| facts(&told.step)["inherited"].is_u64();
    if example.steps.iter().any(forked) {
        return Vec::new();
    }
    let system = example
        .steps
        .iter()
        .find_map(|told| words(told, "instructions"));
    let system = system.map(|text| json!({"role": "system", "content": text}));
    let mut order: Vec<u64> = Vec::new();
    let mut by_turn: BTreeMap<u64, Vec<&Told>> = BTreeMap::new();
    for told in &example.steps {
        let Some(turn) = told.step.turn.filter(|_| !told.step.kind.advises()) else {
            continue;
        };
        let steps = by_turn.entry(turn).or_default();
        if steps.is_empty() {
            order.push(turn);
        }
        steps.push(told);
    }
    // A turn that is missing as a whole left no step to find it by.
    let first_gap = example.gaps.iter().flatten().min().copied();
    let verdicts = Verdicts::of(example, &order);
    let mut so_far = Read::default();
    let mut turns = Vec::new();
    for turn in order {
        if first_gap.is_some_and(|gap| gap <= turn) {
            break;
        }
        let Some(said) = so_far.turn(&by_turn[&turn]) else {
            break;
        };
        let by_model = |(_, message): &Placed| message["role"] == "assistant";
        // What came after the last answer is for the next turn.
        let end = said.iter().rposition(by_model).map_or(0, |last| last + 1);
        let asked = said[..end].iter().position(by_model).unwrap_or(end);
        let (prompt, completion) = said[..end].split_at(asked);
        let answers = by_turn[&turn].iter().rev();
        let last = answers
            .copied()
            .find(|told| told.step.kind == StepKind::Answer && told.step.outcome == Outcome::Done);
        if let Some(last) = last.filter(|_| finished(completion)) {
            let message = |placed: &Placed| so_far.shown(placed);
            let mut all: Vec<_> = system.iter().cloned().collect();
            all.extend(so_far.before.iter().chain(prompt).map(message));
            turns.push(Turn {
                example,
                prompt: all,
                completion: completion.iter().map(message).collect(),
                good: verdicts.about(turn),
                last,
            });
        }
        so_far.before.extend(said);
    }
    turns
}

impl<'a> Read<'a> {
    /// A message as the last request had it.
    fn shown(&self, (place, message): &Placed) -> Value {
        let mut message = message.clone();
        if let Some(words) = self.less.get(place) {
            let content = message["content"].as_str().unwrap_or_default();
            // A late result begins with a line that says which call it is of.
            let head = content.lines().next();
            message["content"] = match head.filter(|_| message["role"] == "user") {
                Some(head) => format!("{head}\n{words}").into(),
                None => (*words).into(),
            };
        }
        message
    }

    /// The messages of one turn. A summary in it takes the place of what it
    /// covers. `None` if words are missing that the model had or said.
    fn turn(&mut self, steps: &[&'a Told]) -> Option<Vec<Placed>> {
        let mut said: Vec<Placed> = Vec::new();
        for told in steps {
            let step = &told.step;
            let place = step.address.position;
            let facts = facts(step);
            for line in facts["brought"].as_array().into_iter().flatten() {
                let came = |(place, _): &mut Placed| Some(*place) == line.as_u64();
                said.extend(self.late.extract_if(.., came));
            }
            // Cut off or refused. No later request has it.
            if step.kind == StepKind::Answer && step.outcome != Outcome::Done {
                continue;
            }
            // A picture is not text. Without it the answer makes no sense.
            let refs = step.refs.iter().zip(&told.words);
            let mut shown = refs.filter(|(reference, _)| reference.role != "made_from");
            if shown.any(|(_, words)| words.is_none()) {
                return None;
            }
            let call = facts["call"].to_string();
            let message = match step.kind {
                StepKind::Words => {
                    let words = words(told, "words")?;
                    // Older steps do not say when the model got them.
                    if let Some(message) = facts["message"].as_u64() {
                        self.queued.insert(message, words);
                        continue;
                    }
                    user(words)
                }
                StepKind::Stage => match facts["stage"].as_str() {
                    Some("placed") => {
                        let message = facts["message"].as_u64();
                        match message.and_then(|message| self.queued.remove(&message)) {
                            Some(words) => user(words),
                            None => continue,
                        }
                    }
                    Some("pending") => {
                        self.pending.insert(call);
                        result(&facts, PENDING_RESULT)
                    }
                    // The model reads it between the words of the person.
                    _ => match words(told, "note") {
                        Some(note) => user(note),
                        None => continue,
                    },
                },
                StepKind::Answer => answer(told, &facts)?,
                StepKind::Tool => {
                    let words = words(told, "result")?;
                    if self.pending.remove(&call) {
                        let tool = facts["tool"].as_str().unwrap_or("tool");
                        let id = facts["call"].as_str().unwrap_or_default();
                        let text = format!("{tool} ({id}) {:?}\n{words}", step.outcome);
                        self.late.push((place, user(&text)));
                        continue;
                    }
                    result(&facts, words)
                }
                StepKind::Compaction => {
                    let through = facts["through"].as_u64()?;
                    let kept = facts["kept"].as_array();
                    let stays = |(place, _): &Placed| {
                        let kept = || kept.is_some_and(|kept| kept.contains(&(*place).into()));
                        *place > through || kept()
                    };
                    self.before.retain(stays);
                    said.retain(stays);
                    self.late.retain(stays);
                    let refs = step.refs.iter().zip(&told.words);
                    let less = refs.filter(|(reference, _)| reference.role == "narrowed");
                    let lines = facts["narrowed"].as_array().into_iter().flatten();
                    let less = lines
                        .zip(less)
                        .filter_map(|(line, (_, words))| Some((line.as_u64()?, words.as_deref()?)));
                    self.less = less.collect();
                    let notes = step.refs.iter().zip(&told.words);
                    let notes = notes.filter(|(reference, _)| reference.role == "note");
                    let notes = notes.filter_map(|(_, words)| words.as_deref());
                    let front = std::iter::once(words(told, "summary")?).chain(notes);
                    // No line has this place, so the next summary replaces them.
                    let front: Vec<_> = front.map(|words| (0, user(words))).collect();
                    self.before.splice(0..0, front);
                    continue;
                }
                _ => continue,
            };
            said.push((place, message));
        }
        Some(said)
    }
}

fn user(words: &str) -> Value {
    json!({"role": "user", "content": words})
}

fn result(facts: &Value, words: &str) -> Value {
    json!({
        "role": "tool", "tool_call_id": facts["call"], "name": facts["tool"], "content": words,
    })
}

fn answer(told: &Told, facts: &Value) -> Option<Value> {
    let (mut text, mut calls) = (String::new(), Vec::new());
    for (reference, words) in told.step.refs.iter().zip(&told.words) {
        let words = words.as_deref()?;
        match &*reference.role {
            "answer" => text.push_str(words),
            "call" => {
                // Before the names of calls were recorded, nothing tells which
                // result belongs to which.
                let id = facts["call_ids"].get(calls.len())?;
                let tool = facts["calls"].get(calls.len())?;
                calls.push(json!({
                    "id": id, "type": "function",
                    "function": {"name": tool, "arguments": words},
                }));
            }
            _ => {}
        }
    }
    let mut message = json!({"role": "assistant", "content": text});
    if !calls.is_empty() {
        message["tool_calls"] = calls.into();
    }
    Some(message)
}

/// Whether a turn ends in words, with a result for every call before them.
fn finished(completion: &[Placed]) -> bool {
    let mut open = BTreeSet::new();
    for (_, message) in completion {
        for call in message["tool_calls"].as_array().into_iter().flatten() {
            open.insert(call["id"].to_string());
        }
        if message["role"] == "tool" {
            open.remove(&message["tool_call_id"].to_string());
        }
    }
    open.is_empty()
        && completion.last().is_some_and(|(_, last)| {
            last["role"] == "assistant"
                && last["content"]
                    .as_str()
                    .is_some_and(|text| !text.is_empty())
        })
}

/// What people thought of the answers.
struct Verdicts {
    of: BTreeMap<u64, bool>,
    every: Option<bool>,
}

impl Verdicts {
    fn of(example: &Example, order: &[u64]) -> Self {
        let mut verdicts = Self {
            of: BTreeMap::new(),
            every: None,
        };
        for signal in &example.signals {
            let Some(good) = verdict(&signal.reaction) else {
                continue;
            };
            let about = signal.step.as_ref().map(|about| {
                let mut steps = example.steps.iter();
                steps.find(|told| told.step.address == *about)
            });
            let turn = match (about, &signal.reaction) {
                // A yes or no to a question of the agent is not about its answer.
                (Some(Some(told)), _) if told.step.kind == StepKind::Answer => told.step.turn,
                (Some(_), _) => None,
                (None, Reaction::Feedback { .. }) => {
                    verdicts.every = Some(good);
                    None
                }
                // The words that corrected it came right after it.
                (None, Reaction::Corrected) => {
                    let words = example.steps.iter().rev().find(|told| {
                        told.step.kind == StepKind::Words && told.step.at <= signal.at
                    });
                    let at = words.and_then(|told| told.step.turn);
                    let at = order.iter().position(|turn| Some(*turn) == at);
                    at.and_then(|at| at.checked_sub(1)).map(|at| order[at])
                }
                (None, _) => None,
            };
            if let Some(turn) = turn {
                // One no outweighs every yes.
                let known = verdicts.of.entry(turn).or_insert(good);
                *known &= good;
            }
        }
        verdicts
    }

    fn about(&self, turn: u64) -> Option<bool> {
        self.of.get(&turn).copied().or(self.every)
    }
}
