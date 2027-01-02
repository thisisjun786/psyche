// SPDX-License-Identifier: AGPL-3.0-only
//! `engine_status`: the model reads what `/debug` shows the person. It costs
//! nothing until the model asks, and a turn never carries it unasked.
use crate::{
    debug::Watch,
    protocol::{EngineCall, EngineState, Event, Tally, usage},
    windows::Windows,
};
use psys_kit::status::STATUS;
use psys_runtime::{WorkerReceipt, WorkerSpec};
use psys_session_journal::{Sessions, tools::Tools};
use psys_types::{ActResult, Block, ChildHow, Entry, Item, Json, SessionKey, Tool};
use serde_json::{Map, Value, json};
use std::{
    collections::BTreeSet,
    sync::{Arc, OnceLock},
};

/// Finished workers in one answer, the latest first.
const RECENT: usize = 5;

pub(crate) fn tool() -> Tool {
    Tool {
        name: STATUS.into(),
        // The names of the engines mean nothing to a session that never asks.
        about: "Read the state of your own engines: this session and its workers, memory, \
                corrections and check-ins. Use it only when asked about them or when one \
                seems to fail."
            .into(),
        schema: Json(
            json!({"type":"object","additionalProperties":false,"properties":{}}).to_string(),
        ),
    }
}

/// Everything an answer is read from.
pub(crate) struct Sources {
    pub watch: Arc<Watch>,
    pub db: Sessions,
    pub key: SessionKey,
    pub windows: Windows,
}

/// Serves the tool from the moment the engines are known.
#[derive(Default)]
pub(crate) struct Status(OnceLock<Sources>);

impl Status {
    pub fn bind(&self, sources: Sources) {
        // One session has one set of engines.
        let _ = self.0.set(sources);
    }
}

/// Serve the tool beside the session's others.
pub(crate) fn wrap(tools: Arc<dyn Tools>, status: Arc<Status>) -> Arc<dyn Tools> {
    psys_kit::status::wrap(tools, move || {
        let status = status.clone();
        Box::pin(async move {
            match status.0.get() {
                Some(sources) => ActResult::Completed(sources.read().await),
                None => ActResult::Failed("The engines are still starting.".into()),
            }
        })
    })
}

impl Sources {
    async fn read(&self) -> String {
        let mut all = Map::new();
        let Event::Debug {
            advisory,
            moirai,
            pieria,
            cradle,
            ..
        } = self.watch.look(0).await
        else {
            return String::new();
        };
        if let Some(line) = advisory {
            all.insert("advisory".into(), line.into());
        }
        all.insert("Icarus".into(), self.session());
        let off = || json!("off");
        all.insert(
            "Atropos".into(),
            moirai.map_or_else(off, |view| {
                filled(json!({
                    "state": word(view.state), "waiting_for": view.reason, "model": view.model,
                    "steps_done": view.done, "turns_pending": view.pending,
                    "last_call": view.latest.as_ref().map(call),
                }))
            }),
        );
        all.insert(
            "Lachesis".into(),
            pieria.map_or_else(off, |view| {
                filled(json!({
                    "state": if view.failures.is_some() { "failing" } else { "active" },
                    "failures_in_a_row": view.failures, "failing_because": view.reason,
                    "base_rules": "on", "model": view.model,
                    "corrections": if view.rules.is_some() { "on" } else { "off" },
                    "messages_read": view.messages,
                    "corrections_noticed": view.noticed,
                    "messages_to_judge": view.waiting,
                    "latest_correction": view.correction,
                    "rules_applied": view.rules, "rules_to_approve": view.proposed,
                    "check_ins": view.initiative.map_or(json!("off"), |now| json!(now)),
                    "last_call": view.latest.as_ref().map(call),
                }))
            }),
        );
        all.insert(
            "Clotho".into(),
            cradle.map_or_else(off, |view| {
                filled(json!({
                    "state": word(view.state), "waiting_for": view.reason, "model": view.model,
                    "steps_done": view.done, "last_call": view.latest.as_ref().map(call),
                    "follows": view.folder, "active_spaces": view.active, "recent": view.recent,
                }))
            }),
        );
        Value::Object(all).to_string()
    }

    /// The conversation itself, which is running while it asks.
    fn session(&self) -> Value {
        let items = self.db.current(&self.key).map(|entries| entries.items);
        let items = items.unwrap_or_default();
        let now = crate::live::recorded(&items);
        let mut tally = Tally::default();
        let used = items
            .iter()
            .filter(|item| matches!(item.event, Entry::Used(_)));
        used.filter_map(usage).for_each(|event| tally.add(&event));
        let window = now.as_ref().and_then(|now| self.windows.of(&now.model));
        let (running, recent) = workers(&items);
        filled(json!({
            "state": "running",
            "model": now.as_ref().map(|now| &now.model),
            "effort": now.as_ref().map(|now| &now.effort).filter(|effort| !effort.is_empty()),
            "context_tokens": tally.context,
            "context_percent": window.and_then(|window| percent(tally.context, window)),
            "cache_percent": cached(&tally),
            "output_tokens": tally.output,
            "workers_running": running,
            "workers_finished": recent,
        }))
    }
}

/// The workers that run now, and the latest that ended.
fn workers(items: &[Item]) -> (Vec<Value>, Vec<Value>) {
    let (mut running, mut recent) = (Vec::new(), Vec::new());
    // A program that calls tools also has a session, but is no worker.
    let delegated: BTreeSet<_> = WorkerReceipt::started(items).map(|(seq, _)| seq).collect();
    for (at, item) in items.iter().enumerate().rev() {
        let Entry::ChildStarted(start) = &item.event else {
            continue;
        };
        if !delegated.contains(&item.seq) {
            continue;
        }
        let end = items[at..].iter().find_map(|later| match &later.event {
            Entry::ChildSettled(end) if end.call_id == start.call_id => Some((end.how, later.at)),
            _ => None,
        });
        let name = name(&items[..at], item, &start.call_id);
        let session = &start.child.name;
        match end {
            None => running.push(json!({"name":name,"session":session})),
            Some((how, ended)) if recent.len() < RECENT => recent.push(json!({
                "name":name, "session":session, "result":result(how),
                "seconds": ended.0.saturating_sub(item.at.0) / 1000,
            })),
            Some(_) => (),
        }
    }
    (running, recent)
}

fn name(before: &[Item], start: &Item, call: &str) -> Option<String> {
    let answers = before.iter().rev().filter(|item| item.run == start.run);
    let mut calls = answers.filter_map(|item| match &item.event {
        Entry::Answer { answer, .. } => answer.blocks.iter().find_map(|block| match block {
            Block::Call { id, args, .. } if id == call => Some(&args.0),
            _ => None,
        }),
        _ => None,
    });
    WorkerSpec::parse(calls.next()?).map(|spec| spec.name)
}

fn result(how: ChildHow) -> &'static str {
    match how {
        ChildHow::Done => "done",
        ChildHow::Failed => "failed",
        ChildHow::Blocked => "blocked",
        ChildHow::Cut => "stopped",
        ChildHow::Unknown => "unknown",
    }
}

fn word(state: EngineState) -> &'static str {
    match state {
        EngineState::Running => "running",
        EngineState::Idle => "idle",
        EngineState::Waiting => "waiting",
        EngineState::Stopped => "stopped",
    }
}

fn call(call: &EngineCall) -> Value {
    filled(
        json!({"step":call.step,"model":call.model,"input_tokens":call.input,"output_tokens":call.output}),
    )
}

fn percent(part: u64, whole: u64) -> Option<u64> {
    part.saturating_mul(100).checked_div(whole)
}

fn cached(tally: &Tally) -> Option<u64> {
    percent(tally.read, tally.read + tally.plain + tally.written)
}

/// Leave out what is not known.
fn filled(mut value: Value) -> Value {
    if let Value::Object(fields) = &mut value {
        fields.retain(|_, field| !field.is_null());
    }
    value
}
