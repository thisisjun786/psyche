// SPDX-License-Identifier: AGPL-3.0-only
//! The Agent Trajectory Interchange Format 2.0, in its form of whole
//! trajectories (<https://atif.harborframework.com/spec/v2.0.md>). What it has no
//! field for stands under [`OURS`] in `extensions`.
use super::verdict;
use crate::export::{Example, Told, facts};
use psys_outlets::corpus::{Outcome, Reaction, Step, StepKind};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};

/// The name of our own fields.
const OURS: &str = "https://github.com/thisisjun786/psyche/corpus";

/// The first line of every file.
pub fn meta() -> Value {
    json!({
        "type": "meta",
        "meta": {"schema_version": "ATIF-v2.0", "document_type": "trajectories"},
    })
}

/// The lines of each episode, with its root.
pub fn trajectories(examples: &[Example]) -> Vec<(&str, Vec<Value>)> {
    let mut told = HashSet::new();
    let mut all = Vec::new();
    for example in examples {
        // A parent has to stand before its child in the same file.
        let parent = example.episode.lineage.replay_of.as_deref();
        let parent = parent.filter(|parent| told.contains(parent));
        all.push((&*example.episode.lineage.root, trajectory(example, parent)));
        told.insert(&*example.episode.id);
    }
    all
}

fn trajectory(example: &Example, parent: Option<&str>) -> Vec<Value> {
    let episode = &example.episode;
    let lineage = &episode.lineage;
    let steps = steps(example);
    let mut agent = Map::new();
    let name = episode.owner.agent();
    let name = if name.is_empty() { "agent" } else { name };
    agent.insert("name".into(), name.into());
    let opened = example
        .steps
        .iter()
        .find(|told| facts(&told.step)["stage"] == "opened");
    if let Some(opened) = opened {
        let facts = facts(&opened.step);
        let mut model = Map::new();
        put(&mut model, "name", facts["model"].as_str());
        let effort = facts["effort"].as_str().filter(|effort| !effort.is_empty());
        put(&mut model, "reasoning_effort", effort);
        agent.insert("model".into(), model.into());
        let instructions = texts(opened, "instructions").next();
        put(&mut agent, "system_instructions", instructions);
        let tools = facts["tools"].as_array().into_iter().flatten();
        let tools: Vec<_> = tools.map(|name| json!({"name": name})).collect();
        if !tools.is_empty() {
            agent.insert("tools".into(), tools.into());
        }
    }
    let signals = example.signals.iter().map(|signal| {
        let reason = match &signal.reaction {
            Reaction::Feedback { reason, .. } => reason.as_deref(),
            _ => None,
        };
        let about = signal.step.as_ref();
        json!({
            "kind": signal.reaction.name(), "good": verdict(&signal.reaction), "reason": reason,
            "position": about.map(|about| about.position), "at": time(signal.at.0),
        })
    });
    let mut body = json!({
        "agent": agent, "step_count": steps.len(), "start_time": time(episode.at.0),
        "extensions": {OURS: {
            "module": episode.module.name(), "kind": episode.kind.name(),
            "origin": lineage.origin.name(), "generation": lineage.generation,
            "replay_of": lineage.replay_of, "root": lineage.root, "job": lineage.job,
            "signals": signals.collect::<Vec<_>>(), "whole": example.gaps.is_empty(),
        }},
    });
    if !steps.is_empty() {
        body["first_step_id"] = 1.into();
    }
    if let Some(parent) = parent {
        body["parent_trajectory_id"] = parent.into();
        body["parent_reason"] = "retry".into();
    }
    let head = json!({"type": "trajectory", "trajectory_id": episode.id, "trajectory": body});
    let steps = (1_u64..).zip(steps).map(|(number, mut step)| {
        step.insert("step_id".into(), number.into());
        json!({"type": "step", "trajectory_id": episode.id, "step": step})
    });
    std::iter::once(head).chain(steps).collect()
}

fn put(map: &mut Map<String, Value>, name: &str, value: Option<impl Into<Value>>) {
    if let Some(value) = value {
        map.insert(name.into(), value.into());
    }
}

fn texts<'a>(told: &'a Told, role: &'a str) -> impl Iterator<Item = &'a str> {
    let refs = told.step.refs.iter().zip(&told.words);
    let mine = refs.filter(move |(reference, _)| reference.role == role);
    mine.filter_map(|(_, words)| words.as_deref())
}

/// A request of a turn and its attempt, which an answer shares with its receipt.
fn attempt(step: &Step, facts: &Value) -> (Option<u64>, Option<u64>, Option<u64>) {
    (
        step.turn,
        facts["request"].as_u64(),
        facts["attempt"].as_u64(),
    )
}

/// The steps without their numbers. A receipt goes into its answer, and the
/// result of a tool into its call.
fn steps(example: &Example) -> Vec<Map<String, Value>> {
    let (mut receipts, mut answered) = (HashMap::new(), HashSet::new());
    for step in example.steps.iter().map(|told| &told.step) {
        let facts = facts(step);
        match step.kind {
            StepKind::Model => _ = receipts.insert(attempt(step, &facts), (step, facts)),
            StepKind::Answer => _ = answered.insert(attempt(step, &facts)),
            _ => {}
        }
    }
    let mut steps: Vec<Map<String, Value>> = Vec::new();
    // Where the last call of this name is. A provider can use one twice.
    let mut calls: HashMap<String, (usize, usize)> = HashMap::new();
    let mut names = HashSet::new();
    for told in &example.steps {
        let step = &told.step;
        let facts = facts(step);
        match step.kind {
            StepKind::Model if answered.contains(&attempt(step, &facts)) => {}
            StepKind::Answer => {
                let (content, actions) = answer_parts(told, &facts, &mut names);
                for (place, call) in facts["call_ids"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .enumerate()
                {
                    if let Some(call) = call.as_str().filter(|_| place < actions.len()) {
                        calls.insert(call.to_owned(), (steps.len(), place));
                    }
                }
                let mut made = plain(told, &facts, "agent", content);
                if !actions.is_empty() {
                    made.insert("actions".into(), actions.into());
                }
                put(&mut made, "stop_reason", stop(step.outcome, &facts));
                if let Some((receipt, facts)) = receipts.get(&attempt(step, &facts)) {
                    measured(&mut made, receipt, facts);
                }
                steps.push(made);
            }
            StepKind::Tool => {
                let call = facts["call"].as_str().and_then(|call| calls.get(call));
                let output: Vec<_> = texts(told, "result").map(text).collect();
                let failed = !matches!(step.outcome, Outcome::Done | Outcome::Unknown);
                if let Some((at, place)) = call
                    && let Some(action) = steps[*at]["actions"].get_mut(*place)
                    && action["output"].is_null()
                {
                    action["output"] = output.into();
                    action["end_time"] = time(step.at.0).into();
                    action["extensions"] = ours(step, &facts);
                    if failed {
                        action["errored"] = true.into();
                    }
                    continue;
                }
                // Its call is not here, or it has an early result already.
                let name = facts["tool"].as_str().filter(|name| !name.is_empty());
                let id = fresh(&mut names, facts["call"].as_str().unwrap_or("call"), step);
                let mut action = json!({
                    "action_id": id, "name": name.unwrap_or("tool"), "output": output,
                });
                if failed {
                    action["errored"] = true.into();
                }
                let mark = vec![json!({"type": "action", "action_id": id})];
                let mut made = plain(told, &facts, "agent", mark);
                made.insert("actions".into(), vec![action].into());
                steps.push(made);
            }
            StepKind::Compaction => {
                let mut made = plain(told, &facts, "system", Vec::new());
                let mut compaction = Map::new();
                put(&mut compaction, "summary", texts(told, "summary").next());
                let reason = facts["reason"].as_str().filter(|reason| !reason.is_empty());
                put(&mut compaction, "trigger", reason);
                made.insert("compaction".into(), compaction.into());
                steps.push(made);
            }
            kind => {
                let source = match kind {
                    StepKind::Words => "user",
                    StepKind::Model | StepKind::Screen | StepKind::Message => "agent",
                    _ => "system",
                };
                // The instructions stand in the agent, and originals that
                // something was made from are not what it says.
                let refs = told.step.refs.iter().zip(&told.words);
                let said =
                    refs.filter(|(one, _)| !matches!(&*one.role, "instructions" | "made_from"));
                let content = said.filter_map(|(_, words)| words.as_deref().map(text));
                let mut made = plain(told, &facts, source, content.collect());
                if kind == StepKind::Model {
                    measured(&mut made, step, &facts);
                }
                steps.push(made);
            }
        }
    }
    steps
}

fn text(words: &str) -> Value {
    json!({"type": "text", "text": words})
}

fn plain(told: &Told, facts: &Value, source: &str, content: Vec<Value>) -> Map<String, Value> {
    let step = &told.step;
    let mut made = Map::new();
    made.insert("source".into(), source.into());
    made.insert("start_time".into(), time(step.at.0).into());
    if !content.is_empty() {
        made.insert("content".into(), content.into());
    }
    if let Some(call) = &step.call {
        let model = json!({"name": call.model(), "provider": call.route()});
        made.insert("model".into(), model);
    }
    made.insert("extensions".into(), ours(step, facts));
    made
}

fn ours(step: &Step, facts: &Value) -> Value {
    json!({OURS: {
        "module": step.module.name(), "kind": step.kind.name(), "turn": step.turn,
        "position": step.address.position, "outcome": step.outcome.name(), "facts": facts,
    }})
}

/// A name that no other action of this trajectory has.
fn fresh(names: &mut HashSet<String>, name: &str, step: &Step) -> String {
    let name = if name.is_empty() { "call" } else { name };
    let mut own = name.to_owned();
    let mut more = 0;
    while !names.insert(own.clone()) {
        own = format!("{name}#{}.{more}", step.address.position);
        more += 1;
    }
    own
}

fn answer_parts(
    told: &Told,
    facts: &Value,
    names: &mut HashSet<String>,
) -> (Vec<Value>, Vec<Value>) {
    let (mut content, mut actions) = (Vec::new(), Vec::<Value>::new());
    for (reference, words) in told.step.refs.iter().zip(&told.words) {
        match &*reference.role {
            "answer" => content.extend(words.as_deref().map(text)),
            "call" => {
                let place = actions.len();
                let id = facts["call_ids"].get(place).and_then(Value::as_str);
                let id = fresh(names, id.unwrap_or("call"), &told.step);
                let name = facts["calls"].get(place).and_then(Value::as_str);
                let name = name.filter(|name| !name.is_empty()).unwrap_or("tool");
                let mut action = json!({"action_id": id, "name": name});
                if let Some(words) = words {
                    let read = serde_json::from_str::<Value>(words).ok();
                    // A model can write arguments that are no object.
                    let read = read.filter(Value::is_object);
                    action["arguments"] = read.unwrap_or_else(|| json!({"text": words}));
                }
                content.push(json!({"type": "action", "action_id": id}));
                actions.push(action);
            }
            _ => {}
        }
    }
    (content, actions)
}

fn stop(outcome: Outcome, facts: &Value) -> Option<&'static str> {
    let calls = facts["calls"]
        .as_array()
        .is_some_and(|calls| !calls.is_empty());
    match outcome {
        Outcome::Done if calls => Some("tools"),
        Outcome::Done => Some("completed"),
        Outcome::Cut => Some("max_tokens"),
        Outcome::Blocked => Some("refused"),
        _ => None,
    }
}

/// What a receipt says about the answer.
fn measured(made: &mut Map<String, Value>, receipt: &Step, facts: &Value) {
    if let Some(call) = &receipt.call {
        let model = json!({"name": call.model(), "provider": call.route()});
        made.insert("model".into(), model);
    }
    let mut metrics = Map::new();
    let count = |name: &str| facts[name].as_u64();
    // Ours counts what was read from a cache apart, and this format does not.
    if let Some(plain) = count("input") {
        let (read, written) = (count("cache_read"), count("cache_write"));
        let all = plain + read.unwrap_or(0) + written.unwrap_or(0);
        metrics.insert("input_tokens".into(), all.into());
        put(&mut metrics, "cache_read_tokens", read);
        put(&mut metrics, "cache_write_tokens", written);
    }
    put(&mut metrics, "output_tokens", count("output"));
    let cost = facts["cost_usd"]
        .as_str()
        .and_then(|cost| cost.parse::<f64>().ok());
    if let Some(cost) = cost.filter(|cost| cost.is_finite() && *cost >= 0.0) {
        metrics.insert("cost_usd".into(), cost.into());
        metrics.insert("cost_source".into(), "reported".into());
    }
    let since = |name: &str| count(name)?.checked_sub(count("sent_ms")?);
    put(
        &mut metrics,
        "time_to_first_token_ms",
        since("first_piece_ms"),
    );
    put(&mut metrics, "duration_ms", since("ended_ms"));
    if !metrics.is_empty() {
        made.insert("metrics".into(), metrics.into());
    }
}

/// Milliseconds since 1970 as RFC 3339 in UTC.
fn time(ms: u64) -> String {
    let (days, ms) = (ms / 86_400_000, ms % 86_400_000);
    // Count in years that begin in March, so that a leap day comes last.
    let days = days + 719_468;
    let (era, day) = (days / 146_097, days % 146_097);
    let year = (day - day / 1_460 + day / 36_524 - day / 146_096) / 365;
    let day = day - (365 * year + year / 4 - year / 100);
    let month = (5 * day + 2) / 153;
    let date = day - (153 * month + 2) / 5 + 1;
    let (month, next) = if month < 10 {
        (month + 3, 0)
    } else {
        (month - 9, 1)
    };
    let year = era * 400 + year + next;
    let (hour, minute) = (ms / 3_600_000, ms / 60_000 % 60);
    let (second, ms) = (ms / 1_000 % 60, ms % 1_000);
    format!("{year:04}-{month:02}-{date:02}T{hour:02}:{minute:02}:{second:02}.{ms:03}Z")
}

#[cfg(test)]
mod tests {
    use super::time;

    #[test]
    fn a_moment_is_written_in_utc() {
        for (ms, text) in [
            (0, "1970-01-01T00:00:00.000Z"),
            (951_782_400_000, "2000-02-29T00:00:00.000Z"),
            (1_798_848_000_123, "2027-01-02T00:00:00.123Z"),
            (4_107_542_399_999, "2100-02-28T23:59:59.999Z"),
            (4_107_542_400_000, "2100-03-01T00:00:00.000Z"),
        ] {
            assert_eq!(time(ms), text);
        }
    }
}
