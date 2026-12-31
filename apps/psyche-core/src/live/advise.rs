// SPDX-License-Identifier: AGPL-3.0-only
//! `psyche advise`: the first room about real work. Its members answer alone, each from their own
//! evidence, and then the evidence is compared. What comes out is a proposal. `advise pair` asks
//! one model by itself for the same cost, the gate of decision 0012 for any further room.
use super::{
    steps::{Moved, Routed, Walk, routed, settle_abandoned, stopped},
    tiers::{self, Tiers},
};
use crate::{cli::Exit, config, index, pieria::Product, program::Failure};
use psys_model::{Clock, budget::Totals};
use psys_outlets::{
    BoxFuture,
    budget::Task,
    commit::Record,
    outlets::SourceRef,
    run::{Host, PrivateEnd, WorkerError},
};
use psys_types::{CallKind, CallProfile, Owner};
use psys_world::{
    Ended, Scene, Voice, Voices,
    space::{Advice, Evidence, Kernel, Matter, Protocol, Reality, Room, Space, alone, read_alone},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, atomic::AtomicBool},
    time::Duration,
};

const USAGE: &str = "expected advise FILE [--sessions DIR], advise forget MATTER [--sessions DIR] or advise pair FILE [--max-calls N]";
/// What a comparison may ask in all, unless the person allows more.
const MAX_CALLS: u64 = 100;
/// A model by itself is asked at most this often about one question.
const MAX_ALONE: u64 = 12;

#[derive(Debug, PartialEq, Eq)]
enum Action {
    Ask(PathBuf),
    /// Withdraws a question by the name its advice was printed with.
    Forget(String),
    /// The most calls of the whole comparison.
    Pair(PathBuf, u64),
}

#[derive(Debug, PartialEq, Eq)]
struct Request {
    action: Action,
    sessions: Option<PathBuf>,
}

fn parse(args: &[String]) -> Result<Request, &'static str> {
    let mut words = vec![];
    let (mut sessions, mut calls) = (None, None);
    let mut args = args.iter().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--sessions" if sessions.is_none() => {
                let dir = args.next().filter(|dir| !dir.trim().is_empty());
                sessions = Some(PathBuf::from(dir.ok_or(USAGE)?));
            }
            "--max-calls" if calls.is_none() => {
                let count = args.next().and_then(|n| n.parse().ok());
                calls = Some(count.filter(|n| *n > 0).ok_or(USAGE)?);
            }
            flag if flag != "-" && flag.starts_with('-') => return Err(USAGE),
            word => words.push(word),
        }
    }
    let action = match (words.as_slice(), &sessions, calls) {
        (["pair", file], None, calls) => Action::Pair(file.into(), calls.unwrap_or(MAX_CALLS)),
        (["forget", matter], _, None) => Action::Forget((*matter).into()),
        ([file], _, None) if !["pair", "forget"].contains(file) => Action::Ask(file.into()),
        _ => return Err(USAGE),
    };
    Ok(Request { action, sessions })
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Member {
    id: String,
    /// How they look at things. It is all a real room is told about anyone.
    #[serde(default)]
    perspective: String,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Item {
    id: String,
    text: String,
    /// Who sees it before the evidence is compared.
    #[serde(default)]
    to: Vec<String>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Question {
    id: String,
    question: String,
    /// When the decision is due, in Unix milliseconds.
    #[serde(default)]
    by: Option<u64>,
    #[serde(default = "members")]
    members: Vec<Member>,
    evidence: Vec<Item>,
    /// Only for a comparison: what the answer has to mention.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    expect: Vec<Expected>,
}

/// A condition in the evidence. An answer that uses none of these words has missed it.
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Expected {
    id: String,
    any: Vec<String>,
}

/// The question and each piece of evidence, by the name they can be withdrawn under.
fn source(matter: &str, part: &str) -> String {
    format!("advise/{matter}/{part}")
}

fn members() -> Vec<Member> {
    let member = |id: &str| Member {
        id: id.into(),
        perspective: String::new(),
    };
    vec![member("first"), member("second")]
}

impl Question {
    /// The same words make the same matter, so that asking again finds the earlier advice. Any
    /// change makes a new one.
    fn matter(&self, now: psys_types::At) -> Matter {
        let digest = Sha256::digest(json!(self).to_string());
        let id = format!(
            "{}-{}",
            self.id,
            base16ct::lower::encode_string(&digest[..4])
        );
        let source = |part: &str| SourceRef {
            id: source(&id, part),
            revision: 1,
        };
        let shared = self.evidence.iter().all(|item| item.to.is_empty());
        // Nobody said who knows what. Deal it out, or everyone would say the same.
        let deal = shared && self.evidence.len() >= self.members.len();
        let evidence = self.evidence.iter().enumerate().map(|(n, item)| Evidence {
            id: item.id.clone(),
            source: source(&item.id),
            text: item.text.clone(),
            to: match deal {
                true => vec![self.members[n % self.members.len()].id.clone()],
                false => item.to.clone(),
            },
        });
        Matter {
            at: now,
            by: self.by.map(psys_types::At),
            question: self.question.clone(),
            source: Some(source("question")),
            evidence: evidence.collect(),
            id,
        }
    }
}

/// The members as the file describes them. A real room asks for nothing more about anyone.
struct Described(Vec<Member>);

impl Voices for Described {
    fn read<'a>(&'a self, _: &'a Scene) -> BoxFuture<'a, Result<Vec<Voice>, WorkerError>> {
        let voice = |member: &Member| Voice {
            agent: member.id.clone(),
            perspective: member.perspective.clone(),
            ..Voice::default()
        };
        let voices = self.0.iter().map(voice).collect();
        Box::pin(async move { Ok(voices) })
    }
    /// Advice changes nobody. The person reads it, and it stays on record as a proposal.
    fn ended<'a>(&'a self, _: &'a Ended) -> BoxFuture<'a, Result<(), WorkerError>> {
        Box::pin(async { Ok(()) })
    }
}

/// The advisory room as the kernel holds it.
fn space() -> Space {
    Space::new("advisory", Reality::Real, Protocol::BlindRound).expect("a valid space")
}

fn invalid(error: &WorkerError) -> Failure {
    Failure::new(Exit::Usage, format!("invalid question: {}", error.0))
}

/// What one side of a comparison used.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
struct Spent {
    calls: u64,
    tokens: u64,
    /// `None` when the provider did not say.
    cost_micros: Option<u64>,
}

fn between(before: Totals, after: Totals) -> Spent {
    let known = !after.unknown_cost && after.cost_micros > before.cost_micros;
    Spent {
        calls: after.calls - before.calls,
        tokens: after.tokens - before.tokens,
        cost_micros: known.then(|| after.cost_micros - before.cost_micros),
    }
}

impl Spent {
    /// Whether this is at least the cost of `other`, in money if both are known.
    fn reached(self, other: Self) -> bool {
        match (self.cost_micros, other.cost_micros) {
            (Some(own), Some(other)) => own >= other,
            _ => self.tokens >= other.tokens,
        }
    }
}

struct Desk {
    walk: Walk,
    tiers: Tiers,
    profile: CallProfile,
}

enum Outcome {
    Advice(Advice),
    /// Why the room has none.
    None(String),
}

impl Desk {
    fn used(&self) -> Totals {
        self.tiers.budget.totals(Task::World)
    }

    /// Takes one question through the room. `before` runs before every step.
    async fn room(
        &mut self,
        question: &Question,
        on: bool,
        before: impl Fn(&Self) -> Result<(), Failure>,
    ) -> Result<(String, Outcome), Failure> {
        let matter = question.matter(super::Wall.now());
        let id = matter.id.clone();
        let ids = question.members.iter().map(|m| m.id.clone()).collect();
        let room = Room::new(
            space(),
            self.walk.owner.clone(),
            ids,
            self.walk.seat.clone(),
            self.profile.clone(),
            Arc::new(vec![matter]),
        );
        let room = room
            .map_err(|e| invalid(&e))?
            .with_voices(Arc::new(Described(question.members.clone())));
        let mut kernel = Kernel::default();
        let owner = self.walk.owner.clone();
        kernel
            .attach(space(), on, owner, room)
            .map_err(|e| invalid(&e))?;
        let Some(room) = kernel.running().next() else {
            return Err(Failure::new(
                Exit::Config,
                "the advisory room is switched off",
            ));
        };
        // A question that the room could never take is the person's to correct.
        let owner = self.walk.owner.clone();
        let first = psys_outlets::run::Worker::next(&room, &owner, super::Wall.now()).await;
        first.map_err(|e| invalid(&e))?;
        loop {
            before(self)?;
            if matches!(self.walk.step(&room).await?, Moved::Quiet) {
                break;
            }
        }
        Ok((id.clone(), self.outcome(&id).await?))
    }

    async fn outcome(&self, matter: &str) -> Result<Outcome, Failure> {
        let unreadable = |_| Failure::new(Exit::Session, "cannot read the recorded advice");
        let engine = space().engine();
        let mut last: Option<Record> = None;
        let mut after = 0;
        loop {
            let page = self.walk.seat.read(&engine, &self.walk.owner, after, 1024);
            let page = page.await.map_err(unreadable)?;
            let Some(end) = page.last().map(|record| record.seq) else {
                break;
            };
            after = end;
            let of = |record: &Record| record.key.0.split('/').next() == Some(matter);
            last = page.into_iter().rfind(of).or(last);
        }
        let Some(record) = last else {
            return Ok(Outcome::None("it was withdrawn".into()));
        };
        if let Some(advice) = Advice::of(&record) {
            return Ok(Outcome::Advice(advice));
        }
        let body: Value = serde_json::from_str(&record.proposal.body.0).unwrap_or_default();
        let why = body["why"].as_str();
        Ok(Outcome::None(why.map_or_else(
            || "the model gave no usable answer".into(),
            |why| format!("{why}. Ask one model instead"),
        )))
    }

    /// Asks one model with all of the evidence, and again about its own answer, until it has
    /// cost what the room did.
    async fn alone(
        &self,
        question: &Question,
        cost: Spent,
        before: impl Fn(&Self) -> Result<(), Failure>,
    ) -> Result<(Option<Advice>, Spent), Failure> {
        let matter = question.matter(super::Wall.now());
        let start = self.used();
        let mut answer = None;
        let (mut asked, mut failures) = (0, 0_u32);
        while asked < MAX_ALONE && (asked == 0 || !between(start, self.used()).reached(cost)) {
            before(self)?;
            let run = alone(
                &self.walk.owner,
                &matter,
                answer.as_ref(),
                &self.profile,
                CallKind::World,
            );
            let host: &dyn Host = self.walk.host.as_ref();
            let wait = match host.private(run, None, &self.walk.cancel).await.end {
                PrivateEnd::Answer(raw) => {
                    asked += 1;
                    failures = 0;
                    // An answer that cannot be read is paid for and does not replace a good one.
                    answer = read_alone(&matter, &raw.0).ok().or(answer);
                    continue;
                }
                PrivateEnd::Unreadable | PrivateEnd::TooLong | PrivateEnd::Refused(_) => {
                    asked += 1;
                    continue;
                }
                PrivateEnd::Cancelled => return Err(stopped()),
                PrivateEnd::LocalPolicyBlock => {
                    return Err(Failure::new(Exit::Failed, "stopped by local policy"));
                }
                PrivateEnd::BudgetDeferred(reason) => {
                    let why = format!("deferred by background budget ({reason:?})");
                    return Err(Failure::new(Exit::Failed, why));
                }
                PrivateEnd::ModelLater { after_ms } => Duration::from_millis(after_ms),
                PrivateEnd::Yielded | PrivateEnd::ModelFailed(_) => Duration::ZERO,
            };
            failures += 1;
            if failures >= 5 {
                return Err(Failure::new(Exit::Failed, "the model stays unavailable"));
            }
            let backoff = Duration::from_secs(1 << (failures - 1));
            self.walk.rest(wait.max(backoff)).await?;
        }
        Ok((answer, between(start, self.used())))
    }
}

/// How an answer did, by the same code for both sides.
#[derive(Debug, PartialEq, Eq, Serialize)]
struct Score {
    missed: Vec<String>,
    ungrounded: usize,
    points: usize,
}

fn score(expect: &[Expected], advice: Option<&Advice>) -> Score {
    let plain = |text: &str| {
        let words: Vec<_> = text.split_whitespace().collect();
        words.join(" ").to_lowercase()
    };
    let points: Vec<_> = advice
        .iter()
        .flat_map(|advice| advice.points.iter().chain(&advice.conditions))
        .collect();
    let mut said = plain(advice.map_or("", |advice| &advice.answer));
    for point in &points {
        said.push('\n');
        said.push_str(&plain(&point.claim));
        // Only a quote that was found says anything about the evidence.
        if point.grounded {
            said.push('\n');
            said.push_str(&plain(point.quote.as_deref().unwrap_or_default()));
        }
    }
    let missed = |one: &&Expected| !one.any.iter().any(|words| said.contains(&plain(words)));
    Score {
        missed: expect
            .iter()
            .filter(missed)
            .map(|one| one.id.clone())
            .collect(),
        ungrounded: points.iter().filter(|point| !point.grounded).count(),
        points: points.len(),
    }
}

fn emit(out: &mut impl Write, value: &Value) -> Result<(), Failure> {
    writeln!(out, "{value}")?;
    out.flush()?;
    Ok(())
}

/// Every case through the room and then past one model at the same cost.
async fn pair(
    desk: &mut Desk,
    cases: &[Question],
    max_calls: u64,
    out: &mut impl Write,
) -> Result<Exit, Failure> {
    let capped = |desk: &Desk| match desk.used().calls < max_calls {
        true => Ok(()),
        false => Err(Failure::new(
            Exit::Failed,
            format!("stopped at the limit of {max_calls} calls. Raise it with --max-calls"),
        )),
    };
    let mut sums = [(Spent::default(), 0, 0, 0); 2];
    for case in cases {
        let before = desk.used();
        let (_, outcome) = desk.room(case, true, capped).await?;
        let cost = between(before, desk.used());
        let (room, why) = match outcome {
            Outcome::Advice(advice) => (Some(advice), None),
            Outcome::None(why) => (None, Some(why)),
        };
        let (by_itself, spent) = desk.alone(case, cost, capped).await?;
        let mut line = json!({"case":case.id,"expected":case.expect.len()});
        let sides = [("room", room, cost), ("alone", by_itself, spent)];
        for ((name, advice, spent), sum) in sides.into_iter().zip(&mut sums) {
            let score = score(&case.expect, advice.as_ref());
            sum.0.calls += spent.calls;
            sum.0.tokens += spent.tokens;
            sum.1 += score.missed.len();
            sum.2 += score.ungrounded;
            sum.3 += usize::from(advice.is_none());
            line[name] = json!({"spent":spent,"score":score,"advice":advice});
        }
        if let Some(why) = why {
            line["room"]["why"] = json!(why);
        }
        emit(out, &line)?;
    }
    let sum = |(spent, missed, ungrounded, unanswered): (Spent, usize, usize, usize)| {
        json!({"calls":spent.calls,"tokens":spent.tokens,"missed":missed,
            "ungrounded":ungrounded,"unanswered":unanswered})
    };
    let expected: usize = cases.iter().map(|case| case.expect.len()).sum();
    emit(
        out,
        &json!({"cases":cases.len(),"expected":expected,"model":desk.profile.model,
            "effort":desk.profile.effort,"room":sum(sums[0]),"alone":sum(sums[1])}),
    )?;
    Ok(Exit::Success)
}

/// # Errors
/// Returns the reason the room cannot open or finish.
pub fn execute(
    args: &[String],
    input: &mut impl Read,
    out: &mut impl Write,
) -> Result<Exit, Failure> {
    let request = parse(args).map_err(|e| Failure::new(Exit::Usage, e))?;
    let on = super::switch_or("PSYCHE_ADVISORY", true)?;
    if !on {
        return Err(Failure::new(
            Exit::Config,
            "the advisory room is switched off",
        ));
    }
    let mut read = |file: &Path| {
        let mut text = String::new();
        if file.as_os_str() == "-" {
            input.read_to_string(&mut text)?;
        } else {
            text = std::fs::read_to_string(file)
                .map_err(|_| Failure::new(Exit::Usage, "cannot read the question file"))?;
        }
        Ok::<_, Failure>(text)
    };
    let wrong = |e: serde_json::Error| Failure::new(Exit::Usage, format!("invalid question: {e}"));
    let questions: Vec<Question> = match &request.action {
        Action::Pair(file, _) => serde_json::from_str(&read(file)?).map_err(wrong)?,
        Action::Ask(file) => vec![serde_json::from_str(&read(file)?).map_err(wrong)?],
        Action::Forget(_) => vec![],
    };
    if questions.iter().any(|q| q.members.len() < 2) {
        let why = "invalid question: a room needs two or more members";
        return Err(Failure::new(Exit::Usage, why));
    }

    let product = Product::load()?;
    // A comparison starts from nothing and leaves nothing behind.
    let scratch = match request.action {
        Action::Pair(..) => Some(tempfile::tempdir()?),
        _ => None,
    };
    let dir = match (&scratch, request.sessions) {
        (Some(scratch), _) => scratch.path().to_owned(),
        (None, Some(dir)) => dir,
        (None, None) => {
            let home = config::home().map_err(|e| Failure::new(Exit::Config, e))?;
            home.join("sessions")
        }
    };
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    let database = std::env::var_os(crate::database::SETTING).filter(|_| scratch.is_none());
    if let Action::Forget(matter) = &request.action {
        // Nothing here needs a model, so it works without one.
        let mut hidden = vec![];
        let seat = rt.block_on(crate::seat::select(&dir, database.as_deref(), &mut hidden))?;
        let gone = rt.block_on(seat.withdraw_source(&source(matter, "question")));
        gone.map_err(|_| Failure::new(Exit::Session, "the withdrawal was not confirmed"))?;
        emit(out, &json!({"matter":matter,"withdrawn":true}))?;
        return Ok(Exit::Success);
    }
    let Routed {
        plan,
        chat,
        mut hidden,
    } = routed(&product)?;
    let seat = rt.block_on(crate::seat::select(&dir, database.as_deref(), &mut hidden))?;
    let key = index::session(&product.owner, "advisory");
    let ledger = dir.join(tiers::budget_name(&key));
    settle_abandoned(&ledger)
        .map_err(|_| Failure::new(Exit::Session, "cannot confirm the session model budget"))?;
    let tiers = Tiers::open(&dir, &key, plan, "advisory")?;
    let owner = &product.owner;
    let owner = Owner::new(owner.product(), owner.person(), "advisory")
        .ok_or_else(|| Failure::new(Exit::Config, "invalid product owner"))?;
    let mut desk = Desk {
        walk: Walk::new(
            "the advisory room",
            owner,
            seat,
            tiers.advisory(&chat.model),
        ),
        profile: chat,
        tiers,
    };
    rt.block_on(async {
        let cancel = desk.walk.cancel.clone();
        super::world::signals(cancel, Arc::new(AtomicBool::new(false)))?;
        desk.walk.open(&space().engine()).await?;
        if let Action::Pair(_, max_calls) = request.action {
            return pair(&mut desk, &questions, max_calls, out).await;
        }
        let before = desk.used();
        let (matter, outcome) = desk.room(&questions[0], on, |_| Ok(())).await?;
        match outcome {
            Outcome::Advice(advice) => {
                let mut told = json!({"matter":matter,"standing":"proposal"});
                told["advice"] = json!(advice);
                told["spent"] = json!(between(before, desk.used()));
                emit(out, &told)?;
                Ok(Exit::Success)
            }
            Outcome::None(why) => Err(Failure::new(
                Exit::Failed,
                format!("the room has no advice: {why}"),
            )),
        }
    })
}

#[cfg(test)]
mod tests;
