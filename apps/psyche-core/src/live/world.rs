// SPDX-License-Identifier: AGPL-3.0-only
//! `psyche world`: moves the village without a conversation, and lets another program speak
//! for a character marked `outside`. Every step is committed on its own, so a stop at any
//! moment loses at most the step that was out.
use super::{
    JournalTalks, Wall,
    steps::{Moved, Routed, Walk, routed, settle_abandoned, stopped},
    tiers::{self, Tiers},
};
use crate::{
    cli::{self, Exit},
    clotho::{Engine, Recollection, Shift, worker},
    config, index,
    pieria::Product,
    program::Failure,
};
use psys_model::Clock;
use psys_outlets::{
    BoxFuture,
    commit::{Proposal, Step},
    run::{Asked, Private, Todo, Worker, WorkerError},
};
use psys_session_journal::Sessions;
use psys_types::{At, CallKind, Cancel, Owner};
use psys_world::life::{
    Guest, Living, Said,
    ledger::{Life, Running, Words},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    io::{BufRead, Write},
    path::PathBuf,
    sync::{
        Arc, Mutex, PoisonError, Weak,
        atomic::{AtomicBool, Ordering},
    },
};
use tokio::signal::unix::{SignalKind, signal};

/// The longest absence that is lived through day by day. An older one ends in a gap, as it does
/// when a conversation opens after it.
const LIVED: u64 = 7 * 24 * 3_600_000;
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

struct Village {
    living: Living,
    visitor: Arc<Visitor>,
    walk: Walk,
    /// The world's time.
    clock: u64,
    steps: u64,
}

fn unreadable(_: WorkerError) -> Failure {
    Failure::new(Exit::Session, "cannot read the recorded world")
}

impl Village {
    async fn life(&self) -> Result<Life, Failure> {
        self.living.life().await.map_err(unreadable)
    }

    /// Takes the next step that is due at `clock`.
    async fn step(&mut self) -> Result<Moved, Failure> {
        self.advance(false).await
    }

    async fn advance(&mut self, reach: bool) -> Result<Moved, Failure> {
        let moment = Moment(&self.living, At(self.clock), reach);
        self.walk.step(&moment).await
    }

    /// When something is due next, seen from `clock`.
    async fn wake(&self) -> Result<Option<u64>, Failure> {
        let at = self.living.wake_at(&self.walk.owner, At(self.clock)).await;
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
                if self.walk.cancel.is_cancelled() {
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
            let found = self
                .walk
                .seat
                .read("world", &self.walk.owner, seq - 1, 1)
                .await;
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
pub(super) fn signals(cancel: Cancel, reading: Arc<AtomicBool>) -> std::io::Result<()> {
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

/// Whether the characters bring along what Moirai remembers, as in a conversation.
fn remembers(product: &Product) -> Result<bool, Failure> {
    let engines = product.engines(None)?;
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
    let product = Product::load()?;
    // The command names the village itself, so only a declared core has to open one.
    if !product.world || product.declared(None)?.is_some() && !product.village(None)? {
        return Err(Failure::new(Exit::Config, "the world is switched off"));
    }
    let home = config::home().map_err(|e| Failure::new(Exit::Config, e))?;
    let dir = request.sessions.unwrap_or_else(|| home.join("sessions"));
    let Routed {
        plan, mut hidden, ..
    } = routed(&product)?;

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    let setting = std::env::var_os(crate::database::SETTING);
    let crate::seat::Selected {
        seat,
        policy,
        views,
        ..
    } = rt.block_on(crate::seat::select_for_chat(
        &dir,
        setting.as_deref(),
        &mut hidden,
    ))?;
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
    let memories = remembers(&product)?.then(|| {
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
    let cast = super::cast(&product, &dir, seat.clone(), policy, views)?;
    let engine = worker(
        &home,
        &product.owner,
        seat.clone(),
        &tiers.profile(CallKind::World),
        Some(Arc::new(talks)),
        shift,
        &cast,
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
        walk: Walk::new("world", owner, seat, tiers.world()),
        clock: 0,
        steps: 0,
    };
    rt.block_on(async {
        let reading = Arc::new(AtomicBool::new(false));
        signals(village.walk.cancel.clone(), reading.clone())?;
        village.walk.open("world").await?;
        if let Some(memories) = &memories {
            // Nothing is indexed yet, so the first look takes longest.
            memories.open(&village.walk.cancel).await;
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
