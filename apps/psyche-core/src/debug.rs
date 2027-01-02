// SPDX-License-Identifier: AGPL-3.0-only
//! What the background engines are doing, for a screen that asks every few
//! seconds. It only reads, and it answers from the last view rather than wait.
use crate::{
    pieria::host::Bench,
    protocol::{
        ClothoView, EngineCall, EngineState, Event, MoiraiView, PieriaView, RuleState, SpaceView,
    },
};
use psys_kit::{
    background::{Activities, Activity, Doing},
    judgments::Missing,
};
use psys_outlets::{
    judgment::{FallbackReason, JudgmentError},
    seat::DriverSeat,
};
use psys_runtime::drive::receipts::{Attempt, FileReceipts};
use psys_types::{At, Owner};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

/// The names the engines have in the seat and in their receipts.
const MOIRAI: &str = "moirai";
const PIERIA: &str = "pieria";
pub(crate) const WORLD: &str = "world";

/// How much of the end of a receipt file one view reads.
const TAIL: u64 = 256 * 1024;
/// How long a view waits for engine storage.
const PATIENCE: Duration = Duration::from_millis(200);
const SHOWN: usize = 80;
/// One failed attempt is ordinary. This many in a row are worth a line.
const FAILURES: u32 = 2;

/// The model of each engine that runs in this process.
pub(crate) struct Models {
    pub moirai: Option<String>,
    pub clotho: Option<Clotho>,
    pub pieria: Option<Bench>,
}

/// What of Clotho runs here: the village or the space that watches the work.
#[derive(Clone)]
pub(crate) struct Clotho {
    /// Its name in the seat and in the receipts.
    pub engine: String,
    pub owner: Owner,
    pub model: String,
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

/// What one session tells about its background engines.
pub(crate) struct Watch {
    pub activities: Activities,
    pub receipts: FileReceipts,
    pub owner: Owner,
    pub models: Models,
    pub seat: Arc<dyn DriverSeat>,
    pub rules: Option<Arc<psys_behavior::habits::Habits>>,
    pub contacts: Option<Arc<crate::pieria::contacts::Contacts>>,
    pub turns: Turns,
    /// Counts the turns that memory leaves for a later request.
    pub memory: Option<psys_cognition::mind::engine::Engine>,
    pub last: Last,
    /// Every space, once the engines run.
    pub spaces: crate::clotho::spaces::Spaces,
}

/// Earlier answers of engine storage, for when it is slow or has nothing new.
#[derive(Default)]
pub(crate) struct Last {
    pieria: Mutex<PieriaView>,
    spaces: Mutex<Vec<SpaceView>>,
    /// The steps an engine had finished, and the give-ups in a row after them.
    given_up: Mutex<BTreeMap<String, (u64, u32)>>,
}

impl Watch {
    pub async fn look(&self, id: u64) -> Event {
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
                pending: {
                    let left = (self.memory.as_ref()).and_then(|mind| mind.waiting(&self.owner));
                    let seen = left.map(|left| left.seen).or(now.caught_up);
                    left.map_or(0, |left| left.runs as u64) + self.turns.waiting(seen)
                },
                latest: latest(&mine, MOIRAI),
            })
        });
        let spaces = self.spaces().await;
        let clotho = match &self.models.clotho {
            Some(clotho) => Some(clotho.clone()),
            None => self.opened(&spaces),
        };
        let cradle = clotho.map(|clotho| {
            let now = self.activities.of(&clotho.engine).unwrap_or_default();
            let (state, reason) = state(now);
            Box::new(ClothoView {
                state,
                reason,
                model: clotho.model.clone(),
                done: now.steps,
                latest: latest(&read(&clotho.owner), &clotho.engine),
                folder: spaces
                    .iter()
                    .find(|one| one.kind == "watch" && one.is_active())
                    .and(self.spaces.desk())
                    .map(|desk| desk.all.folder.clone()),
                active: spaces.iter().filter(|one| one.is_active()).count() as u64,
                recent: (spaces.iter())
                    .max_by_key(|one| one.latest_ms)
                    .and_then(|one| one.latest.clone()),
            })
        });
        let pieria = if let Some(bench) = &self.models.pieria {
            let mut view = self.behavior().await;
            view.model = Some(bench.judge.model().into());
            let steps = self.activities.of(PIERIA).unwrap_or_default();
            (view.failures, view.reason) = failing(bench.last.missed(), steps);
            // A judge that is no text model leaves no receipt of this engine.
            view.latest = latest(&mine, PIERIA)
                .into_iter()
                .chain(judged(bench))
                .max_by_key(|call| call.ended_ms);
            Some(Box::new(view))
        } else {
            None
        };
        Event::Debug {
            id,
            advisory: self.advisory().await,
            moirai,
            pieria,
            cradle,
        }
    }

    /// What was opened by talking, where nothing else of Clotho runs. The latest stands for all.
    fn opened(&self, spaces: &[SpaceView]) -> Option<Clotho> {
        let desk = self.spaces.desk()?;
        let opened = spaces.iter().filter(|one| one.opened_by != "product");
        let one = opened.max_by_key(|one| (one.is_active(), one.latest_ms))?;
        Some(Clotho {
            engine: format!("{}{}", psys_outlets::stream::SPACE, one.id),
            owner: crate::declared::owner(&one.id, &desk.all.catalog.home).ok()?,
            model: desk.profile.model.clone(),
        })
    }

    /// Every space as it stood when engine storage last answered in time.
    async fn spaces(&self) -> Vec<SpaceView> {
        let Some(desk) = self.spaces.desk() else {
            return vec![];
        };
        let now = tokio::time::timeout(PATIENCE, desk.all.list()).await;
        let Ok(mut last) = self.last.spaces.lock() else {
            return vec![];
        };
        if let Ok(Ok(now)) = now {
            *last = now;
        }
        last.clone()
    }

    /// One line about the engines that keep failing. `None` while all is well.
    pub async fn advisory(&self) -> Option<String> {
        let mut lines = Vec::new();
        let memory = self.models.moirai.as_ref().map(|_| (MOIRAI, &self.owner));
        let clotho = self.models.clotho.as_ref().map(|c| (&*c.engine, &c.owner));
        for (name, runs) in [("Atropos", memory), ("Clotho", clotho)] {
            if let Some((engine, owner)) = runs {
                let now = self.activities.of(engine).unwrap_or_default();
                let given_up = self.given_up(engine, owner, now.steps).await;
                lines.extend(trouble(name, now, given_up));
            }
        }
        (!lines.is_empty()).then(|| lines.join(" "))
    }

    /// The seat counts the steps that ended without a usable answer. Each one
    /// also ends as a step here, so an unchanged count needs no second read.
    async fn given_up(&self, engine: &str, owner: &Owner, steps: u64) -> u32 {
        let last = self.last.given_up.lock();
        let last = last.ok().and_then(|all| all.get(engine).copied());
        if let Some((at, count)) = last
            && at == steps
        {
            return count;
        }
        let read = self.seat.give_ups(engine, owner);
        match tokio::time::timeout(PATIENCE, read).await {
            Ok(Ok(count)) => {
                if let Ok(mut all) = self.last.given_up.lock() {
                    all.insert(engine.into(), (steps, count));
                }
                count
            }
            _ => last.map_or(0, |(_, count)| count),
        }
    }

    async fn behavior(&self) -> PieriaView {
        let rules = self.rules.as_deref();
        let room = self.contacts.as_ref().map(|contacts| &*contacts.room);
        let mut view = self
            .last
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
            view.messages = Some(list.heard.messages);
            view.noticed = Some(list.heard.corrections);
            view.waiting = Some(list.heard.waiting);
            view.correction = list.rules.last().map(|rule| short(&rule.change));
        }
        if let Some(room) = room
            && let Ok(Ok(now)) = tokio::time::timeout(PATIENCE, room.view()).await
        {
            view.initiative = Some(now.preference);
        }
        if let Ok(mut last) = self.last.pieria.lock() {
            last.clone_from(&view);
        }
        view
    }
}

fn trouble(name: &str, now: Activity, given_up: u32) -> Option<String> {
    let why = match now.doing {
        Doing::Waiting(why) => format!(" ({why})"),
        _ => String::new(),
    };
    if now.failures >= FAILURES {
        let times = now.failures;
        return Some(format!("{name} has failed {times} times in a row{why}."));
    }
    match given_up {
        0 => None,
        1 => Some(format!("{name} gave up on its last step{why}.")),
        n => Some(format!("{name} gave up on its last {n} steps{why}.")),
    }
}

/// How often in a row the behavior engine got nothing, from its judge or in its
/// own steps, and why. Nothing for a single failure.
fn failing(judge: Option<(u32, Missing)>, steps: Activity) -> (Option<u32>, Option<String>) {
    let judged = judge.map(|(times, why)| (times, Some(missing(why))));
    let worked = match steps.doing {
        Doing::Waiting(why) => (steps.failures, Some(why)),
        _ => (steps.failures, None),
    };
    let worst = judged.into_iter().chain([worked]);
    let worst = worst.filter(|(times, _)| *times >= FAILURES);
    let (times, why) = worst.max_by_key(|(times, _)| *times).unzip();
    (times, why.flatten().map(Into::into))
}

fn missing(why: Missing) -> &'static str {
    match why {
        Missing::Answer(FallbackReason::Unconfigured) => "no model is set up",
        Missing::Answer(FallbackReason::TimedOut) => "the model did not answer in time",
        Missing::Answer(FallbackReason::BudgetDeferred(_)) => "its budget is used up",
        Missing::Answer(FallbackReason::UnsupportedPrimitive) => {
            "the model does not take these questions"
        }
        Missing::Answer(FallbackReason::InvalidResponse) => "the model sent an unusable answer",
        Missing::Batch(JudgmentError::InvalidRequest) => "the question was not valid",
        _ => "the model is unavailable",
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
        input: total(parts),
        output: receipt.output,
    })
}

/// What was sent, whether or not a cache had it. `None` if nobody counted.
fn total(parts: [Option<u64>; 3]) -> Option<u64> {
    let known = parts.iter().any(Option::is_some);
    known.then(|| parts.into_iter().flatten().sum())
}

/// The latest judgment since this process opened.
fn judged(bench: &Bench) -> Option<EngineCall> {
    let (at, usage) = bench.last.get()?;
    let tokens = usage.tokens;
    let parts = [tokens.input, tokens.cache_read, tokens.cache_write];
    Some(EngineCall {
        model: tokens.model.unwrap_or_else(|| bench.judge.model().into()),
        step: "judgment".into(),
        ended_ms: at.0,
        input: total(parts),
        output: tokens.output,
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
    fn only_a_streak_of_failures_brings_a_line() {
        let now = |failures, doing| Activity {
            doing,
            failures,
            ..Activity::default()
        };
        let busy = Doing::Waiting("model busy");
        for (activity, given_up, line) in [
            (now(0, Doing::Idle), 0, None),
            // A single failure is retried without a word.
            (now(1, busy), 0, None),
            (
                now(3, busy),
                1,
                Some("Atropos has failed 3 times in a row (model busy)."),
            ),
            (
                now(0, Doing::Idle),
                1,
                Some("Atropos gave up on its last step."),
            ),
            (
                now(1, busy),
                2,
                Some("Atropos gave up on its last 2 steps (model busy)."),
            ),
        ] {
            assert_eq!(trouble("Atropos", activity, given_up).as_deref(), line);
        }
    }

    #[test]
    fn behavior_says_how_often_in_a_row_it_got_nothing_and_why() {
        let steps = |failures, doing| Activity {
            doing,
            failures,
            ..Activity::default()
        };
        let down = Missing::Answer(FallbackReason::Transient);
        let late = Missing::Answer(FallbackReason::TimedOut);
        let told = |judge, steps| {
            let (times, why) = failing(judge, steps);
            (times, why.unwrap_or_default())
        };
        let well = steps(0, Doing::Idle);
        assert_eq!(told(None, well), (None, String::new()));
        // A single failure is retried without a word.
        assert_eq!(told(Some((1, down)), well), (None, String::new()));
        let cause = "the model is unavailable".to_owned();
        assert_eq!(told(Some((5, down)), well), (Some(5), cause));
        let cause = "the model did not answer in time".to_owned();
        let busy = steps(2, Doing::Waiting("model busy"));
        assert_eq!(told(Some((3, late)), busy), (Some(3), cause));
        let cause = "model busy".to_owned();
        assert_eq!(told(Some((1, late)), busy), (Some(2), cause));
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
