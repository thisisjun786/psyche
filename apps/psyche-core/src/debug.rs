// SPDX-License-Identifier: AGPL-3.0-only
//! What the background engines are doing, for a screen that asks every few
//! seconds. It only reads, and it answers from the last view rather than wait.
use crate::protocol::{
    CradleView, EngineCall, EngineState, Event, MoiraiView, PieriaView, RuleState,
};
use psys_kit::background::{Activities, Activity, Doing};
use psys_runtime::drive::receipts::{Attempt, FileReceipts};
use psys_types::{At, Owner};
use std::{
    path::Path,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

/// The names the engines have in the seat and in their receipts.
const MOIRAI: &str = "moirai";
const PIERIA: &str = "pieria";
const CRADLE: &str = "world";

/// How much of the end of a receipt file one view reads.
const TAIL: u64 = 256 * 1024;
/// How long a view waits for engine storage.
const PATIENCE: Duration = Duration::from_millis(200);
const SHOWN: usize = 80;

/// The model of each engine that runs in this process.
pub(crate) struct Models {
    pub moirai: Option<String>,
    pub cradle: Option<String>,
    pub pieria: bool,
}

/// When the turns of this session ended.
#[derive(Clone, Default)]
pub(crate) struct Turns(Arc<Mutex<Vec<At>>>);

impl Turns {
    pub fn ended(&self) {
        let now = SystemTime::now().duration_since(UNIX_EPOCH);
        let now = At(now.unwrap_or_default().as_millis() as u64);
        if let Ok(mut turns) = self.0.lock() {
            turns.push(now);
        }
    }

    /// How many ended since the engine last found nothing left to do.
    fn waiting(&self, caught_up: Option<At>) -> u64 {
        self.0.lock().map_or(0, |mut turns| {
            if let Some(at) = caught_up {
                turns.retain(|ended| *ended > at);
            }
            turns.len() as u64
        })
    }
}

pub(crate) struct Watch {
    activities: Activities,
    receipts: FileReceipts,
    owner: Owner,
    models: Models,
    turns: Turns,
    /// The last answer about corrections and contacts, for a slow storage.
    pieria: Mutex<PieriaView>,
}

impl Watch {
    pub fn new(activities: Activities, sessions: &Path, owner: Owner, models: Models) -> Self {
        Self {
            activities,
            receipts: FileReceipts::at(sessions),
            owner,
            models,
            turns: Turns::default(),
            pieria: Mutex::default(),
        }
    }

    pub fn turns(&self) -> Turns {
        self.turns.clone()
    }

    pub async fn look(
        &self,
        id: u64,
        rules: Option<&psys_behavior::habits::Habits>,
        room: Option<&psys_behavior::contacts::Room>,
    ) -> Event {
        // A file that cannot be read costs the numbers, never the view.
        let read = |owner: &Owner| self.receipts.recent(owner, TAIL).unwrap_or_default();
        let mine = read(&self.owner);
        let moirai = self.models.moirai.as_ref().map(|model| {
            let now = self.activities.of(MOIRAI).unwrap_or_default();
            let (state, reason) = state(now);
            Box::new(MoiraiView {
                state,
                reason,
                model: model.clone(),
                done: now.steps,
                pending: self.turns.waiting(now.caught_up),
                latest: latest(&mine, MOIRAI),
            })
        });
        let cradle = self.models.cradle.as_ref().map(|model| {
            let now = self.activities.of(CRADLE).unwrap_or_default();
            let (state, reason) = state(now);
            let world = crate::cradle::owner(&self.owner);
            Box::new(CradleView {
                state,
                reason,
                model: model.clone(),
                done: now.steps,
                latest: latest(&read(&world), CRADLE),
            })
        });
        let pieria = if self.models.pieria {
            let mut view = self.behavior(rules, room).await;
            view.latest = latest(&mine, PIERIA);
            Some(Box::new(view))
        } else {
            None
        };
        Event::Debug {
            id,
            moirai,
            pieria,
            cradle,
        }
    }

    async fn behavior(
        &self,
        rules: Option<&psys_behavior::habits::Habits>,
        room: Option<&psys_behavior::contacts::Room>,
    ) -> PieriaView {
        let mut view = self
            .pieria
            .lock()
            .map(|view| view.clone())
            .unwrap_or_default();
        if let Some(rules) = rules
            && let Ok(Ok(list)) = tokio::time::timeout(PATIENCE, rules.list()).await
        {
            let count = |wanted: fn(&psys_behavior::habits::RuleView) -> bool| {
                list.rules.iter().filter(|rule| wanted(rule)).count() as u64
            };
            view.rules = Some(count(|rule| rule.applies));
            view.proposed = Some(count(|rule| rule.state == RuleState::Proposed));
            view.correction = list.rules.last().map(|rule| short(&rule.change));
        }
        if let Some(room) = room
            && let Ok(Ok(now)) = tokio::time::timeout(PATIENCE, room.view()).await
        {
            view.initiative = Some(now.preference);
        }
        if let Ok(mut last) = self.pieria.lock() {
            last.clone_from(&view);
        }
        view
    }
}

fn state(now: Activity) -> (EngineState, Option<String>) {
    match now.doing {
        Doing::Working => (EngineState::Running, None),
        Doing::Idle => (EngineState::Idle, None),
        Doing::Waiting(why) => (EngineState::Waiting, Some(why.into())),
        Doing::Stopped => (EngineState::Stopped, None),
    }
}

fn latest(attempts: &[Attempt], engine: &str) -> Option<EngineCall> {
    let last = attempts.iter().rev().find(|a| a.engine == engine)?;
    let receipt = &last.receipt;
    let parts = [receipt.plain, receipt.read, receipt.written];
    Some(EngineCall {
        model: receipt
            .actual_model
            .clone()
            .unwrap_or_else(|| receipt.model.clone()),
        step: step(&last.step),
        ended_ms: receipt.ended_ms,
        input: parts
            .iter()
            .any(Option::is_some)
            .then(|| parts.into_iter().flatten().sum()),
        output: receipt.output,
    })
}

/// The first line of a text, short enough for one row.
fn short(text: &str) -> String {
    text.lines()
        .next()
        .unwrap_or_default()
        .chars()
        .take(SHOWN)
        .collect()
}

/// A step's key in words. Times and retry numbers in it mean nothing on a screen.
fn step(key: &str) -> String {
    let parts: Vec<&str> = key.split('/').collect();
    let words = match parts[..] {
        ["life", agent, day, what, ..] => format!("{agent}, day {day}, {what}"),
        ["day", agent, "named", what, ..] => format!("{agent}, {what}"),
        ["meet", _, pair, what, ..] => format!("{} meet, {what}", pair.replace('+', " and ")),
        ["meet", pair, what, ..] => {
            let pair = pair.split('@').next().unwrap_or(pair);
            format!("{} meet, {what}", pair.replace('+', " and "))
        }
        [first, ..] => first.into(),
        [] => String::new(),
    };
    short(&words)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_step_reads_as_words_without_its_times() {
        for (key, words) in [
            ("life/mina/3/wake", "mina, day 3, wake"),
            ("day/mina/named/diary/1700000000000", "mina, diary"),
            (
                "meet/1700000000000/mina+yuna/open",
                "mina and yuna meet, open",
            ),
            (
                "meet/mina+yuna@1700000000000/views",
                "mina and yuna meet, views",
            ),
            ("tick/1700000000000", "tick"),
            ("form/1/talk/1/0", "form"),
            ("judgment/1700000000000-12-0", "judgment"),
        ] {
            assert_eq!(step(key), words);
        }
    }

    #[test]
    fn a_turn_waits_until_a_later_scan_finds_nothing_due() {
        let turns = Turns::default();
        assert_eq!(turns.waiting(None), 0);
        turns.ended();
        assert_eq!(turns.waiting(None), 1);
        assert_eq!(turns.waiting(Some(At(1))), 1);
        assert_eq!(turns.waiting(Some(At(u64::MAX))), 0);
    }
}
