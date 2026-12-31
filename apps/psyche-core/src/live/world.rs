// SPDX-License-Identifier: AGPL-3.0-only
//! `psyche world`: moves the village without a conversation, and lets another program speak
//! for a character marked `outside`. Every step is committed on its own, so a stop at any
//! moment loses at most the step that was out.
use super::{
    Calls, JournalTalks, Wall,
    tiers::{self, Tiers},
};
use crate::{
    cli::{self, Exit},
    config,
    cradle::{Engine, Recollection, Shift, worker},
    index,
    pieria::Product,
    program::Failure,
};
use psys_model::{Clock, budget::Snapshot};
use psys_outlets::{
    BoxFuture,
    budget::{Charge, Completion, Task},
    commit::{Proposal, Step},
    run::{Asked, Private, Todo, Worker, WorkerError},
};
use psys_record::Sessions;
use psys_runtime::{
    drive::{Driver, DriverSeat, Outcome, Runner},
    host::private::PrivateHost,
};
use psys_types::{At, BudgetStop, CallKind, Cancel, Committed, Owner, Refusal};
use psys_world::life::{
    Guest, Living, Said,
    ledger::{Life, Running, Words},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    fs::File,
    io::{self, BufRead, BufReader, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, PoisonError, Weak,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::signal::unix::{SignalKind, signal};

/// The longest absence that is lived through day by day. An older one ends in a gap, as it does
/// when a conversation opens after it.
const LIVED: u64 = 7 * 24 * 3_600_000;
const MAX_FAILURES: u32 = 5;
const USAGE: &str =
    "expected world tick or world meet VISITOR RESIDENT, with --sessions DIR or --at UNIX_MS";

#[derive(Debug, PartialEq, Eq)]
struct Request {
    /// The visitor and whom they call on. Without them time just passes.
    pair: Option<(String, String)>,
    sessions: Option<PathBuf>,
    at: Option<u64>,
}

fn parse(args: &[String]) -> Result<Request, &'static str> {
    let mut words = vec![];
    let (mut sessions, mut at) = (None, None);
    let mut args = args.iter().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--sessions" if sessions.is_none() => {
                let dir = args.next().filter(|dir| !dir.trim().is_empty());
                sessions = Some(dir.ok_or(USAGE)?.into());
            }
            "--at" if at.is_none() => at = Some(cli::world_time(args.next().ok_or(USAGE)?)?),
            flag if flag.starts_with('-') => return Err(USAGE),
            word => words.push(word),
        }
    }
    let pair = match words.as_slice() {
        ["tick"] => None,
        ["meet", visitor, resident] => Some(((*visitor).into(), (*resident).into())),
        _ => return Err(USAGE),
    };
    Ok(Request { pair, sessions, at })
}

/// What the program on the other side of stdin said last.
#[derive(Default)]
struct Visitor {
    call: Mutex<Option<(String, String)>>,
    said: Mutex<Option<(String, u32, Said)>>,
}

impl Guest for Visitor {
    fn visits(&self) -> Option<(String, String)> {
        let call = self.call.lock().unwrap_or_else(PoisonError::into_inner);
        call.clone()
    }
    fn says(&self, meeting: &str, n: u32) -> Option<Said> {
        let said = self.said.lock().unwrap_or_else(PoisonError::into_inner);
        let (id, turn, said) = said.as_ref()?;
        (id == meeting && *turn == n).then(|| said.clone())
    }
}

/// The village at one moment of its own time, whatever the computer's clock says.
/// With `true` it also records that moment once nothing is due.
struct Moment<'a>(&'a Living, At, bool);

impl Worker for Moment<'_> {
    fn name(&self) -> &str {
        self.0.name()
    }
    fn next<'a>(
        &'a self,
        owner: &'a Owner,
        _: At,
    ) -> BoxFuture<'a, Result<Option<Todo>, WorkerError>> {
        if self.2 {
            return Box::pin(self.0.next_up_to(owner, self.1));
        }
        self.0.next(owner, self.1)
    }
    fn read(&self, step: &Step, asked: &[Asked<'_>]) -> Result<Vec<Proposal>, WorkerError> {
        self.0.read(step, asked)
    }
    fn shorter(&self, step: &Step, asked: &Private) -> Option<Private> {
        self.0.shorter(step, asked)
    }
    fn give_up(&self, step: &Step) -> Vec<Proposal> {
        self.0.give_up(step)
    }
}

enum Moved {
    /// The records of one step.
    Step(Vec<u64>),
    /// Nothing is due at this moment.
    Quiet,
}

struct Village {
    living: Living,
    visitor: Arc<Visitor>,
    owner: Owner,
    seat: Arc<dyn DriverSeat>,
    host: Arc<PrivateHost>,
    memories: Option<Arc<Recollection>>,
    cancel: Cancel,
    /// The world's time.
    clock: u64,
    /// The end of the last claim that a try of this process left behind.
    leased: u64,
    counted: bool,
    steps: u64,
}

fn stopped() -> Failure {
    Failure::new(Exit::Stopped, "stopped. What was recorded stays")
}

fn unreadable(_: WorkerError) -> Failure {
    Failure::new(Exit::Session, "cannot read the recorded world")
}

impl Village {
    async fn life(&self) -> Result<Life, Failure> {
        self.living.life().await.map_err(unreadable)
    }

    async fn rest(&self, time: Duration) -> Result<(), Failure> {
        tokio::select! {
            () = self.cancel.cancelled() => Err(stopped()),
            () = tokio::time::sleep(time) => Ok(()),
        }
    }

    /// Takes the next step that is due at `clock`.
    async fn step(&mut self) -> Result<Moved, Failure> {
        self.advance(false).await
    }

    async fn advance(&mut self, reach: bool) -> Result<Moved, Failure> {
        let mut failures = 0_u32;
        loop {
            if let Some(memories) = &self.memories {
                memories.refresh(&self.cancel).await;
            }
            let now = At(Wall.now().0.max(self.leased));
            let driver = Driver {
                seat: self.seat.clone(),
                host: Runner::Private(&self.host),
                owner: &self.owner,
                hold_ms: 30_000,
                max_tries: 3,
            };
            let moment = Moment(&self.living, At(self.clock), reach);
            let work = driver.work(&moment, now, &self.cancel).await;
            if work.lost_receipts != 0 {
                eprintln!(
                    "psyche: missing {} usage receipts for world",
                    work.lost_receipts
                );
            }
            let counted = std::mem::take(&mut self.counted);
            let mut asked = Duration::ZERO;
            let reason = match work.outcome {
                Outcome::Committed(Committed::Written(seqs) | Committed::Already(seqs)) => {
                    return Ok(Moved::Step(seqs));
                }
                Outcome::Already => return Ok(Moved::Step(vec![])),
                Outcome::Quiet => return Ok(Moved::Quiet),
                Outcome::Cancelled => return Err(stopped()),
                // The try that holds it was this one's own and is over, so there is nothing to
                // wait for. The seat has counted it.
                Outcome::Held(until) if counted => {
                    self.leased = until.0;
                    continue;
                }
                Outcome::Held(until) => {
                    eprintln!(
                        "psyche: waiting for world until {} (Unix milliseconds)",
                        until.0
                    );
                    let left = until.0.saturating_sub(now.0).max(1);
                    self.rest(Duration::from_millis(left)).await?;
                    continue;
                }
                Outcome::Unreadable => {
                    self.counted = true;
                    "unreadable answer"
                }
                Outcome::TimedOut => {
                    self.counted = true;
                    "ran out of time before a model call"
                }
                Outcome::ModelRefused(..) => {
                    self.counted = true;
                    "model refused the request"
                }
                Outcome::ModelFailed(_) => "model unavailable",
                Outcome::ModelLater { after_ms } => {
                    asked = Duration::from_millis(after_ms);
                    "model busy"
                }
                Outcome::BudgetDeferred(BudgetStop::Busy) | Outcome::Yielded => {
                    "background model busy"
                }
                Outcome::BudgetDeferred(reason) => {
                    return Err(Failure::new(
                        Exit::Failed,
                        format!("world deferred by background budget ({reason:?})"),
                    ));
                }
                Outcome::LocalPolicyBlock => {
                    return Err(Failure::new(Exit::Failed, "world stopped by local policy"));
                }
                Outcome::Halted(_) | Outcome::Refused(Refusal::Stopped) => {
                    return Err(Failure::new(
                        Exit::Failed,
                        "world stopped after three consecutive give-ups. Run this again to retry",
                    ));
                }
                Outcome::Worker(_) => "world could not select its step",
                Outcome::Unsure(_) => "engine storage could not confirm the step",
                Outcome::Refused(_) | Outcome::Committed(Committed::Refused(_)) => "step refused",
            };
            failures += 1;
            if failures >= MAX_FAILURES {
                return Err(Failure::new(
                    Exit::Failed,
                    format!("world could not finish its step ({reason}). It stays pending"),
                ));
            }
            eprintln!("psyche: world could not finish its step ({reason}). Will ask again.");
            let wait = Duration::from_secs(1 << (failures - 1)).max(asked);
            self.rest(wait).await?;
        }
    }

    /// When something is due next, seen from `clock`.
    async fn wake(&self) -> Result<Option<u64>, Failure> {
        let at = self.living.wake_at(&self.owner, At(self.clock)).await;
        Ok(at.map_err(unreadable)?.map(|at| at.0))
    }

    /// Lives through everything due up to `target`, each thing at its own time.
    async fn settle(&mut self, target: u64) -> Result<(), Failure> {
        loop {
            match self.step().await? {
                Moved::Step(_) => self.steps += 1,
                Moved::Quiet if self.clock >= target => break,
                Moved::Quiet => {
                    let next = self.wake().await?.unwrap_or(target);
                    self.clock = next.clamp(self.clock + 1, target);
                }
            }
        }
        // Otherwise a later command could still name an hour before this one.
        self.advance(true).await?;
        Ok(())
    }

    async fn tick(&mut self, target: u64, out: &mut impl Write) -> Result<Exit, Failure> {
        let (from, steps) = (self.clock, self.steps);
        let ended = self.settle(target).await;
        // Whatever stopped it, the steps so far are recorded.
        let life = self.life().await?;
        let guest = self.living.awaits(&life).map(|(meeting, ..)| meeting);
        emit(
            out,
            &json!({"event":"tick","from":from,"now":life.now,
                "steps":self.steps - steps,"settled":ended.is_ok(),
                "next":self.wake().await?,"waits_for_guest":guest}),
        )?;
        ended.map(|()| Exit::Success)
    }

    /// Goes to the resident, unless the two already stand together.
    async fn enter(
        &mut self,
        target: u64,
        (visitor, resident): (&str, &str),
    ) -> Result<(Running, bool), Failure> {
        let ours = |life: &Life| {
            let open = life.meeting.as_ref();
            open.is_some_and(|r| {
                let agents = &r.open.encounter.agents;
                agents.iter().any(|a| a == visitor) && agents.iter().any(|a| a == resident)
            })
        };
        let refused = |why: &str| Failure::new(Exit::Failed, format!("cannot call: {why}"));
        let mut life = self.life().await?;
        if ours(&life) {
            // The two are still in that hour, however long the visitor was away.
            self.clock = life.now;
        } else {
            self.settle(target).await?;
            life = self.life().await?;
        }
        let resumed = ours(&life);
        if !resumed {
            self.living
                .receives(&life, At(self.clock), visitor, resident)
                .map_err(refused)?;
            let call = |pair| {
                let mut call = self.visitor.call.lock();
                *call.as_deref_mut().unwrap_or(&mut None) = pair;
            };
            call(Some((visitor.into(), resident.into())));
            let arrived = self.step().await;
            self.visitor
                .call
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take();
            arrived?;
            life = self.life().await?;
            while !life.waiting.is_empty() && life.meeting.is_none() {
                self.step().await?;
                life = self.life().await?;
            }
        }
        match life.meeting.take() {
            Some(running) if resumed || running.open.encounter.agents.contains(&visitor.into()) => {
                Ok((running, resumed))
            }
            _ => Err(refused("they are in another talk")),
        }
    }

    async fn meet(
        &mut self,
        target: u64,
        pair: (&str, &str),
        reading: &AtomicBool,
        input: &mut impl BufRead,
        out: &mut impl Write,
    ) -> Result<Exit, Failure> {
        let (running, resumed) = self.enter(target, pair).await?;
        let open = &running.open;
        emit(
            out,
            &json!({"event":"opened","meeting":open.meeting,"at":open.at,
                "place":open.encounter.place,"people":open.encounter.agents,"resumed":resumed}),
        )?;
        let mut shown = 0;
        let mut last = vec![];
        loop {
            let life = self.life().await?;
            let same = |r: &&Running| r.open.meeting == open.meeting;
            let Some(running) = life.meeting.as_ref().filter(same) else {
                return self.closed(&open.meeting, &last, out).await;
            };
            for turn in running.turns.iter().filter(|t| t.n > shown) {
                emit(out, &spoken(turn.n, &turn.agent, turn.words.as_ref()))?;
            }
            shown = running.turns.last().map_or(shown, |t| t.n);
            if let Some((meeting, n, left)) = self.living.awaits(&life) {
                emit(
                    out,
                    &json!({"event":"your_turn","meeting":meeting,"n":n,"turns_left":left}),
                )?;
                // A signal ends the process here. No step is out while it waits for words.
                reading.store(true, Ordering::SeqCst);
                if self.cancel.is_cancelled() {
                    return Err(stopped());
                }
                let said = listen(input, out);
                reading.store(false, Ordering::SeqCst);
                let Some(said) = said? else {
                    emit(out, &json!({"event":"paused","meeting":meeting,"n":n}))?;
                    return Ok(Exit::NeedsAnswer);
                };
                let mut words = self
                    .visitor
                    .said
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                *words = Some((meeting, n, said));
            }
            match self.step().await? {
                Moved::Step(seqs) => last = seqs,
                Moved::Quiet => return Err(Failure::new(Exit::Failed, "the meeting stands still")),
            }
        }
    }

    async fn closed(
        &self,
        meeting: &str,
        last: &[u64],
        out: &mut impl Write,
    ) -> Result<Exit, Failure> {
        let mut end = Value::Null;
        if let Some(seq) = last.last() {
            let found = self.seat.read("world", &self.owner, seq - 1, 1).await;
            let found = found.map_err(|e| unreadable(WorkerError(e.0)))?;
            let body = found.first().map(|r| r.proposal.body.0.as_str());
            end = serde_json::from_str(body.unwrap_or("null")).unwrap_or_default();
        }
        emit(
            out,
            &json!({"event":"closed","meeting":meeting,"ending":end["ending"],
                "until":end["until"],"what":end["what"]}),
        )?;
        Ok(Exit::Success)
    }
}

fn emit(out: &mut impl Write, event: &Value) -> Result<(), Failure> {
    writeln!(out, "{event}")?;
    out.flush()?;
    Ok(())
}

fn spoken(n: u32, agent: &str, words: Option<&Words>) -> Value {
    json!({"event":"turn","n":n,"agent":agent,"silent":words.is_none(),
        "say":words.map_or("", |w| &w.say),"does":words.and_then(|w| w.does.as_ref()),
        "leaves":words.is_some_and(|w| w.leaves)})
}

/// The next line that is a turn. `None` once the input has ended.
fn listen(input: &mut impl BufRead, out: &mut impl Write) -> Result<Option<Said>, Failure> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Line {
        #[serde(default)]
        say: String,
        #[serde(default)]
        does: Option<String>,
        #[serde(default)]
        leaves: bool,
    }
    let mut line = String::new();
    loop {
        line.clear();
        if input.read_line(&mut line)? == 0 {
            return Ok(None);
        }
        if line.trim().is_empty() {
            continue;
        }
        let said = serde_json::from_str::<Line>(&line)
            .map_err(|_| r#"expected {"say":"...","does":"...","leaves":false}"#.to_owned())
            .and_then(|l| Said::new(&l.say, l.does.as_deref(), l.leaves).map_err(|e| e.0));
        match said {
            Ok(said) => return Ok(Some(said)),
            Err(why) => emit(out, &json!({"event":"error","message":why}))?,
        }
    }
}

/// The first signal lets the step that is out go back to the seat. While the command waits for
/// input, or at the second signal, the process ends at once.
fn signals(cancel: Cancel, reading: Arc<AtomicBool>) -> std::io::Result<()> {
    let mut interrupt = signal(SignalKind::interrupt())?;
    let mut terminate = signal(SignalKind::terminate())?;
    tokio::spawn(async move {
        loop {
            let exit = tokio::select! {
                Some(()) = interrupt.recv() => Exit::Stopped,
                Some(()) = terminate.recv() => Exit::Terminated,
                else => return,
            };
            if cancel.is_cancelled() || reading.load(Ordering::SeqCst) {
                std::process::exit(exit as i32);
            }
            cancel.cancel();
        }
    });
    Ok(())
}

/// Closes the world call that a killed process left open in its budget. Otherwise every later
/// command would be deferred for ever, because all of them share this one ledger. Whoever
/// holds the lock knows that the sender is gone. Its answer was never recorded and the call did
/// nothing else, so the step can be asked again once its claim runs out. What the call used is
/// unknown and is recorded so. Any other damage stays for the budget itself to refuse.
fn settle_abandoned(ledger: &Path) -> io::Result<bool> {
    let file = match File::options().read(true).append(true).open(ledger) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        file => file?,
    };
    // Going on without the lock could open what its holder leaves unsettled in the meantime.
    file.try_lock()?;
    let Ok(records) = Snapshot::read(BufReader::new(&file)) else {
        return Ok(false);
    };
    let task = json!(Task::World);
    let records = serde_json::to_value(&records)?;
    let last = records
        .as_array()
        .into_iter()
        .flatten()
        .rfind(|r| r["Started"]["task"] == task || r["Receipt"]["task"] == task);
    if last.is_none_or(|r| r["Started"].is_null()) {
        return Ok(false);
    }
    let charge = Charge {
        incomplete: true,
        ..Charge::default()
    };
    let receipt = json!([{"Receipt":{"task":task,"charge":charge,
        "completion":Completion::Interrupted}}]);
    // One write, so that another kill leaves a whole line or none.
    let mut line = vec![];
    serde_json::from_value::<Snapshot>(receipt)?.write_to(&mut line)?;
    (&file).write_all(&line)?;
    file.sync_data()?;
    Ok(true)
}

/// Whether the characters bring along what Moirai remembers, as in a conversation.
fn remembers() -> Result<bool, Failure> {
    let engines = config::engines(None).map_err(|e| Failure::new(Exit::Config, e))?;
    Ok(engines.iter().any(|name| name == "moirai") && super::switch_or("PSYCHE_MIND", true)?)
}

/// # Errors
/// Returns the reason the world cannot open or go on.
pub fn execute(
    args: &[String],
    input: &mut impl BufRead,
    out: &mut impl Write,
) -> Result<Exit, Failure> {
    let request = parse(args).map_err(|e| Failure::new(Exit::Usage, e))?;
    let invalid = |e: String| Failure::new(Exit::Config, e);
    let product = Product::load()?;
    if !product.world {
        return Err(Failure::new(Exit::Config, "the world is switched off"));
    }
    let home = config::home().map_err(|e| Failure::new(Exit::Config, e))?;
    let dir = request.sessions.unwrap_or_else(|| home.join("sessions"));
    let credentials = config::gateway().map_err(|e| Failure::new(Exit::Config, e))?;
    let calls = Calls::from_env().map_err(invalid)?;
    calls.probe().map_err(invalid)?;
    let model = config::model_with_default(None, product.agent.model.as_deref())
        .map_err(|e| Failure::new(Exit::Config, e))?;
    let (effort, thinking) = calls
        .chat_thinking()
        .unwrap_or_else(|| (product.agent.effort.clone().unwrap_or_default(), None));
    let plan = calls
        .plan(
            model.format,
            &model.model,
            &effort,
            thinking.as_ref(),
            calls.chat_max_output(),
        )
        .map_err(invalid)?;
    let mut hidden = credentials
        .map(config::Gateway::into_hidden)
        .unwrap_or_default();
    hidden.extend(calls.hidden());
    config::mask_keychain(&mut hidden).map_err(|e| Failure::new(Exit::Config, e))?;

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    let setting = std::env::var_os(crate::database::SETTING);
    let seat = rt.block_on(crate::seat::select(&dir, setting.as_deref(), &mut hidden))?;
    let key = index::session(&product.owner, "world");
    let abandoned = settle_abandoned(&dir.join(tiers::budget_name(&key)))
        .map_err(|_| Failure::new(Exit::Session, "cannot confirm the session model budget"))?;
    if abandoned {
        eprintln!("psyche: an earlier world command was killed during a model call. Going on.");
    }
    let tiers = Tiers::open(&dir, &key, plan, "world")?;
    let wall = Wall.now();
    let at = request.at.map_or(wall, At);
    let shift = Shift::to(at, wall);
    let memories = remembers()?.then(|| {
        let mind = super::memory_engine(
            seat.clone(),
            Arc::new(Sessions::at(&dir)),
            Arc::new(psys_cognition::mind::recall::MemoryView::default()),
            // It only reads and never asks a model.
            String::new(),
        );
        Arc::new(Recollection::new(mind, product.owner.clone(), shift))
    });
    let talks = JournalTalks {
        db: Sessions::at(&dir),
        key,
        // Nobody talks through this process.
        writer: Weak::new(),
    };
    let engine = worker(
        true,
        &home,
        &product.owner,
        seat.clone(),
        &tiers.profile(CallKind::World),
        Some(Arc::new(talks)),
        shift,
    )
    .map_err(|e| Failure::new(Exit::Config, e))?;
    let engine = engine.map(|(owner, engine)| {
        let engine = engine.with_meetings(tiers.profile(CallKind::WorldMeeting));
        (owner, engine.with_memories(memories.clone()))
    });
    let Some((owner, Engine::Living(living))) = engine else {
        return Err(Failure::new(
            Exit::Config,
            "cradle.json must describe people who live their own days",
        ));
    };
    let visitor = Arc::new(Visitor::default());
    let mut village = Village {
        living: living.with_guest(visitor.clone()),
        visitor,
        owner,
        seat,
        host: tiers.world(),
        memories,
        cancel: Cancel::default(),
        clock: 0,
        leased: 0,
        counted: false,
        steps: 0,
    };
    rt.block_on(async {
        let reading = Arc::new(AtomicBool::new(false));
        signals(village.cancel.clone(), reading.clone())?;
        let storage = |_| Failure::new(Exit::Session, "engine storage unavailable");
        let seat = village.seat.clone();
        seat.start("world").await.map_err(storage)?;
        let halted = seat.halted("world", &village.owner).await;
        if halted.map_err(storage)?.is_some() {
            seat.resume("world", &village.owner)
                .await
                .map_err(storage)?;
        }
        if let Some(memories) = &village.memories {
            // Nothing is indexed yet, so the first look takes longest.
            memories.open(&village.cancel).await;
        }
        let life = village.life().await?;
        if at.0 < life.now {
            return Err(Failure::new(
                Exit::Usage,
                format!(
                    "the world has already reached {}. It never goes back",
                    life.now
                ),
            ));
        }
        village.clock = life.now.max(at.0.saturating_sub(LIVED));
        match &request.pair {
            None => village.tick(at.0, out).await,
            Some((visitor, resident)) => {
                let pair = (visitor.as_str(), resident.as_str());
                village.meet(at.0, pair, &reading, input, out).await
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use psys_model::budget::{Budget, Limits};
    use psys_outlets::budget::Deferred;

    #[test]
    fn only_a_world_call_whose_process_is_gone_is_settled() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ledger");
        let limits = Limits {
            window_seconds: None,
            tokens: 10,
            cost_micros: None,
            calls: 3,
            retries: 0,
        };
        let open = || Arc::new(Budget::open(&path, limits).unwrap());
        assert!(!settle_abandoned(&path).unwrap());
        assert!(!path.exists());

        let budget = open();
        let sent = budget.begin(Task::World).unwrap();
        assert!(settle_abandoned(&path).is_err(), "its process still runs");
        drop((sent, budget));
        let stuck = open();
        assert_eq!(stuck.begin(Task::World).err(), Some(Deferred::Unconfirmed));
        drop(stuck);

        assert!(settle_abandoned(&path).unwrap());
        assert!(!settle_abandoned(&path).unwrap(), "settled twice");
        let budget = open();
        let used = budget.totals(Task::World);
        // The lost call still counts, and nobody claims to know what it cost.
        assert_eq!(used.calls, 1);
        assert!(used.incomplete && used.unknown_cost);
        for _ in 0..2 {
            let next = budget.begin(Task::World).unwrap();
            next.finish(Charge::default(), Completion::Completed);
        }
        assert_eq!(budget.begin(Task::World).err(), Some(Deferred::Calls));
        drop(budget);

        // A torn or foreign line is not ours to explain.
        for tail in [
            "{\"Started\":{\"task\":\"Wor",
            "{\"Started\":{\"task\":\"Memory\",\"at\":1}}\n",
        ] {
            let before = std::fs::read_to_string(&path).unwrap() + tail;
            std::fs::write(&path, &before).unwrap();
            assert!(!settle_abandoned(&path).unwrap());
            assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
            std::fs::write(&path, before.strip_suffix(tail).unwrap()).unwrap();
        }
    }

    fn words(words: &str) -> Result<Request, &'static str> {
        parse(&words.split(' ').map(String::from).collect::<Vec<_>>())
    }

    #[test]
    fn the_command_line_names_a_time_and_a_pair() {
        let tick = words("world tick --at 1772377200000 --sessions here").unwrap();
        assert_eq!((tick.at, tick.pair), (Some(1_772_377_200_000), None));
        assert_eq!(tick.sessions, Some("here".into()));
        let meet = words("world meet guest reed").unwrap();
        assert_eq!(meet.pair, Some(("guest".into(), "reed".into())));
        for wrong in [
            "world",
            "world tick now",
            "world meet guest",
            "world tick --at soon",
            "world tick --at 1772377200000000",
            "world tick --at 1 --at 2",
            "world tick --wait",
        ] {
            assert!(words(wrong).is_err(), "{wrong}");
        }
    }
}
