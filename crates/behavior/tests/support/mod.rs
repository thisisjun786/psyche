// SPDX-License-Identifier: AGPL-3.0-only
//! A core in memory for Pieria's stateful parts: a seat, a clock, a
//! conversation and a scripted judge. No runtime and no product is involved.
#![allow(dead_code)]
use psys_behavior::host::{Conversation, Host, Judges, Moment, Store, Switched};
use psys_outlets::{
    At, BoxFuture, Cancel, Json, Owner, commit::*, judgment::*, outlets::SourceRef,
    seat::SessionSeat,
};
use psys_types::{Note, Seen, SessionKey};
use std::{
    collections::BTreeSet,
    sync::{Arc, Mutex},
    task::Poll,
};

/// Tuesday 2026-12-29, 12:00 UTC.
pub const NOON: u64 = 1_798_545_600_000;
pub const MINUTE: u64 = 60_000;

pub fn owner() -> Owner {
    Owner::new("desk", "sam", "ada").unwrap()
}

pub fn session(name: &str) -> SessionKey {
    SessionKey {
        owner: owner(),
        name: name.into(),
    }
}

pub fn line(id: &str) -> SourceRef {
    SourceRef {
        id: id.into(),
        revision: 1,
    }
}

#[derive(Default)]
struct Data {
    records: Vec<Record>,
    finished: Vec<(u64, Step)>,
    withdrawn: BTreeSet<String>,
    /// In the order in which they fell.
    fallen: Vec<String>,
    seq: u64,
    fence: u64,
    /// The stream that cannot be written right now.
    broken: Option<String>,
}

impl Data {
    /// A record falls with whatever it was made from.
    fn stands(&self, id: &str) -> bool {
        let seq = id.strip_prefix("record:").and_then(|n| n.parse().ok());
        let whole = |seq: u64| {
            let row = self.records.iter().find(|r| r.seq == seq);
            row.is_some_and(|r| r.proposal.made_from.iter().all(|s| self.stands(&s.id)))
        };
        !self.withdrawn.contains(id) && seq.is_none_or(whole)
    }

    fn latest(&self, step: &Step) -> u64 {
        let same = |(_, s): &&(u64, Step)| s.engine == step.engine && s.owner == step.owner;
        self.finished.iter().rfind(same).map_or(0, |(seq, _)| *seq)
    }

    fn done(&self, step: &Step) -> bool {
        let same =
            |s: &Step| (&s.engine, &s.owner, &s.key) == (&step.engine, &step.owner, &step.key);
        self.finished.iter().any(|(_, s)| same(s))
    }
}

/// Only what Pieria relies on. The outlet's own tests cover the rest.
#[derive(Default)]
pub struct Seat(Mutex<Data>);

impl Seat {
    /// How many steps were committed.
    pub fn count(&self) -> usize {
        self.0.lock().unwrap().finished.len()
    }

    /// Let every write to one stream fail until it is repaired with `None`.
    pub fn fail(&self, stream: Option<&str>) {
        self.0.lock().unwrap().broken = stream.map(str::to_owned);
    }

    /// The stream of every record of this kind, standing or not.
    pub fn streams(&self, kind: &str) -> Vec<String> {
        let data = self.0.lock().unwrap();
        let rows = data.records.iter().filter(|r| r.proposal.kind == kind);
        let mut streams: Vec<_> = rows.map(|r| r.owner.agent().to_owned()).collect();
        streams.dedup();
        streams
    }
}

impl RecordReader for Seat {
    fn read<'a>(
        &'a self,
        engine: &'a str,
        owner: &'a Owner,
        after: u64,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<Record>, Unsure>> {
        let data = self.0.lock().unwrap();
        let found = data.records.iter().filter(|r| {
            r.engine == engine
                && r.owner == *owner
                && r.seq > after
                && data.stands(&format!("record:{}", r.seq))
        });
        let found: Vec<_> = found.take(limit).cloned().collect();
        Box::pin(async { Ok(found) })
    }

    fn done<'a>(
        &'a self,
        engine: &'a str,
        owner: &'a Owner,
        after: u64,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<(u64, StepKey)>, Unsure>> {
        let data = self.0.lock().unwrap();
        let mine =
            |(seq, s): &&(u64, Step)| s.engine == engine && s.owner == *owner && *seq > after;
        let found = data.finished.iter().filter(mine).take(limit);
        let found: Vec<_> = found.map(|(seq, s)| (*seq, s.key.clone())).collect();
        Box::pin(async { Ok(found) })
    }

    fn fallen<'a>(
        &'a self,
        sources: &'a [SourceRef],
    ) -> BoxFuture<'a, Result<Vec<SourceRef>, Unsure>> {
        let data = self.0.lock().unwrap();
        let gone = sources.iter().filter(|s| !data.stands(&s.id));
        let gone: Vec<_> = gone.cloned().collect();
        Box::pin(async { Ok(gone) })
    }

    fn fallen_since<'a>(
        &'a self,
        after: u64,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<(u64, SourceRef)>, Unsure>> {
        let data = self.0.lock().unwrap();
        let fallen = (1..).zip(data.fallen.iter().map(|id| line(id)));
        let found: Vec<_> = fallen.filter(|(n, _)| *n > after).take(limit).collect();
        Box::pin(async { Ok(found) })
    }
}

impl Commit for Seat {
    fn claim<'a>(
        &'a self,
        step: Step,
        _: At,
        _: u64,
        _: u8,
    ) -> BoxFuture<'a, Result<Claimed, Unsure>> {
        let mut data = self.0.lock().unwrap();
        if data.broken.as_deref() == Some(step.owner.agent()) {
            return Box::pin(async { Err(Unsure("down".into())) });
        }
        let claimed = if data.done(&step) {
            Claimed::Already
        } else if !step.basis.iter().all(|s| data.stands(&s.id)) {
            Claimed::No(Refusal::Withdrawn)
        } else {
            data.fence += 1;
            Claimed::Yours(Claim::issue(step, 1, data.fence))
        };
        Box::pin(async { Ok(claimed) })
    }

    fn release<'a>(&'a self, _: Claim) -> BoxFuture<'a, Result<(), Unsure>> {
        Box::pin(async { Ok(()) })
    }

    fn commit<'a>(
        &'a self,
        claim: Claim,
        proposals: Vec<Proposal>,
    ) -> BoxFuture<'a, Result<Committed, Unsure>> {
        let mut data = self.0.lock().unwrap();
        let step = claim.step().clone();
        let mut cited = step
            .basis
            .iter()
            .chain(proposals.iter().flat_map(|p| &p.made_from));
        let result = if data.done(&step) {
            Committed::Already(vec![])
        } else if step.seen.is_some_and(|seen| seen != data.latest(&step)) {
            Committed::Refused(Refusal::Changed)
        } else if !cited.all(|s| data.stands(&s.id)) {
            Committed::Refused(Refusal::Withdrawn)
        } else {
            let mut seqs = vec![];
            for proposal in proposals {
                data.seq += 1;
                seqs.push(data.seq);
                let seq = data.seq;
                data.records.push(Record {
                    seq,
                    engine: step.engine.clone(),
                    owner: step.owner.clone(),
                    key: step.key.clone(),
                    proposal,
                });
            }
            let last = data.seq;
            data.finished.push((last, step));
            Committed::Written(seqs)
        };
        Box::pin(async { Ok(result) })
    }

    fn stop<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<u64, Unsure>> {
        unreachable!("only the core stops an engine")
    }

    fn start<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<u64, Unsure>> {
        Box::pin(async { Ok(1) })
    }
}

impl SessionSeat for Seat {
    fn withdraw_source<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<(), Unsure>> {
        let mut data = self.0.lock().unwrap();
        data.withdrawn.insert(id.into());
        let records = data.records.iter().map(|r| format!("record:{}", r.seq));
        let gone = [id.to_owned()].into_iter().chain(records);
        let gone = gone.filter(|id| !data.stands(id) && !data.fallen.contains(id));
        let gone: Vec<_> = gone.collect();
        data.fallen.extend(gone);
        Box::pin(async { Ok(()) })
    }
}

/// A clock that moves only when somebody sleeps or a test sets it.
pub struct Clock {
    now: Mutex<u64>,
    pub offset: Mutex<Option<i32>>,
    /// Words the person has excluded since.
    pub excluded: Mutex<Vec<String>>,
    pub reports: Mutex<Vec<String>>,
}

impl Clock {
    pub fn set(&self, at: u64) {
        *self.now.lock().unwrap() = at;
    }

    pub fn pass(&self, ms: u64) {
        let mut now = self.now.lock().unwrap();
        *now = now.saturating_add(ms);
    }
}

impl Host for Clock {
    fn now(&self) -> At {
        At(*self.now.lock().unwrap())
    }

    fn utc_offset_min(&self, _: At) -> Option<i32> {
        *self.offset.lock().unwrap()
    }

    fn sleep(&self, ms: u64) -> BoxFuture<'_, ()> {
        let mut waited = false;
        // Let whoever drives the test look at the clock in between.
        Box::pin(std::future::poll_fn(move |cx| {
            if std::mem::replace(&mut waited, true) {
                self.pass(ms);
                return Poll::Ready(());
            }
            cx.waker().wake_by_ref();
            Poll::Pending
        }))
    }

    fn permitted(&self, text: &str) -> Option<String> {
        let excluded = self.excluded.lock().unwrap();
        let kept = excluded
            .iter()
            .fold(text.to_owned(), |t, word| t.replace(word, ""));
        Some(kept)
    }

    fn report(&self, line: &str) {
        self.reports.lock().unwrap().push(line.into());
    }
}

/// The open conversation. Each message gets its own source.
#[derive(Default)]
pub struct Talk {
    pub parent: Option<String>,
    pub moment: Mutex<Moment>,
    pub notes: Mutex<Vec<(String, Note)>>,
    pub switches: Mutex<Vec<Switched>>,
    pub answered: Mutex<Option<String>>,
}

impl Talk {
    pub fn say(&self, id: &str, words: &str) -> SourceRef {
        let mut moment = self.moment.lock().unwrap();
        moment.through += 1;
        moment.lines.push(format!("person: {words:?}"));
        moment.sources.push(line(id));
        line(id)
    }
}

impl Conversation for Talk {
    fn parent(&self) -> Option<String> {
        self.parent.clone()
    }

    fn latest(&self) -> Result<Option<SourceRef>, String> {
        Ok(self.moment.lock().unwrap().sources.last().cloned())
    }

    fn notes(&self) -> Result<Vec<(String, Note)>, String> {
        Ok(self.notes.lock().unwrap().clone())
    }

    fn answered(&self) -> Result<Option<String>, String> {
        Ok(self.answered.lock().unwrap().clone())
    }

    fn switches(&self, since: Option<&str>) -> Result<Vec<Switched>, String> {
        let sources = self.moment.lock().unwrap().sources.clone();
        let at = |id: &str| sources.iter().position(|s| s.id == id);
        let mut switches = self.switches.lock().unwrap().clone();
        if let Some(since) = since {
            switches
                .retain(|s| at(since).is_some_and(|since| at(&s.before.source.id) > Some(since)));
        }
        Ok(switches)
    }

    fn moment(&self) -> Result<Moment, &'static str> {
        Ok(self.moment.lock().unwrap().clone())
    }
}

type Answer = dyn Fn(&JudgmentQuestion) -> JudgmentOutcome + Send + Sync;

/// In a question whether a message ends a standing rule.
pub const ENDS: &str = "Does their new message end it";
/// In a question how far a sentence reaches, answered with one of three.
pub const REACHES: &str = "What does this sentence ask about the agent's own";
/// In a question whether a reply agrees, answered with one of three.
pub const AGREES: &str = "whether to keep";

/// A sure pick of one of three options.
pub fn pick(option: usize) -> Judgment {
    let mut probabilities = vec![0.02; 3];
    probabilities[option] = 0.96;
    Judgment::Choice { probabilities }
}

/// Answers each question from a script and keeps every prompt.
#[derive(Clone)]
pub struct Script {
    answer: Arc<Answer>,
    pub asked: Arc<Mutex<Vec<String>>>,
}

impl Script {
    pub fn new(
        answer: impl Fn(&JudgmentQuestion) -> JudgmentOutcome + Send + Sync + 'static,
    ) -> Self {
        Self {
            answer: Arc::new(answer),
            asked: Arc::default(),
        }
    }

    /// Nobody answers.
    pub fn away() -> Self {
        Self::new(|_| Err(FallbackReason::Unconfigured))
    }

    /// The same view of everything: 1.0 agrees, 0.0 does not. Only a standing
    /// rule never ends, or each message would end them all.
    pub fn always(yes: f32) -> Self {
        Self::new(move |q| {
            let yes = if q.prompt.contains(ENDS) { 0.0 } else { yes };
            Ok(match &q.primitive {
                Primitive::Choice { .. } => Judgment::Choice {
                    probabilities: vec![yes, 1.0 - yes],
                },
                _ => Judgment::Noul { yes },
            })
        })
    }

    /// A judge that understands these sentences: which ask for something that
    /// lasts, which correct the agent, and which message ends which rule.
    pub fn reading(
        later: &'static [&str],
        here: &'static [&str],
        ends: &'static [(&str, &str)],
    ) -> Self {
        let quoted = |prompt: &str, label: &str, text: &str| {
            prompt.contains(&format!("{label}: {:?}", text.to_owned()))
        };
        Self::new(move |q| {
            let said = |text: &&&str| quoted(&q.prompt, "Sentence", text);
            Ok(if q.prompt.contains(REACHES) {
                let reach = match () {
                    () if later.iter().any(|text| said(&text)) => 0,
                    () if here.iter().any(|text| said(&text)) => 1,
                    () => 2,
                };
                pick(reach)
            } else if q.prompt.contains(ENDS) {
                let ended = ends.iter().any(|(rule, message)| {
                    quoted(&q.prompt, "person", rule) && quoted(&q.prompt, "New message", message)
                });
                Judgment::Noul {
                    yes: f32::from(u8::from(ended)),
                }
            } else {
                Judgment::Noul { yes: 0.0 }
            })
        })
    }

    pub fn answer(&self, question: &JudgmentQuestion) -> JudgmentOutcome {
        (self.answer)(question)
    }

    pub fn calls(&self) -> usize {
        self.asked.lock().unwrap().len()
    }

    /// How many questions held these words.
    pub fn asked(&self, part: &str) -> usize {
        let asked = self.asked.lock().unwrap();
        asked.iter().filter(|prompt| prompt.contains(part)).count()
    }
}

impl JudgmentOutlet for Script {
    fn judge<'a>(
        &'a self,
        request: JudgmentBatchRequest,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Vec<JudgmentOutcome>, JudgmentError>> {
        let prompts = request.questions.iter().map(|q| q.prompt.clone());
        self.asked.lock().unwrap().extend(prompts);
        let answers = request.questions.iter().map(|q| (self.answer)(q)).collect();
        Box::pin(async { Ok(answers) })
    }
}

impl Judges for Script {
    fn snapshot(
        &self,
        visibility: String,
        _: Vec<SourceRef>,
    ) -> (JudgmentScope, Box<dyn JudgmentOutlet>) {
        let scope = JudgmentScope {
            owner: owner(),
            visibility_scope: visibility,
            reference_timestamp: At(0),
            source_revision: 1,
            model_path: "judge".into(),
            deadline: At(u64::MAX),
        };
        (scope, Box::new(self.clone()))
    }

    fn min_confidence(&self) -> f32 {
        0.7
    }
}

/// One person's desk: the same seat and clock for every session on it.
pub struct Desk {
    pub seat: Arc<Seat>,
    pub clock: Arc<Clock>,
}

impl Desk {
    pub fn new() -> Self {
        Self {
            seat: Arc::default(),
            clock: Arc::new(Clock {
                now: Mutex::new(NOON),
                offset: Mutex::new(Some(0)),
                excluded: Mutex::default(),
                reports: Mutex::default(),
            }),
        }
    }

    pub fn store(&self) -> Store {
        Store::new(self.seat.clone())
    }

    pub fn host(&self) -> Arc<dyn Host> {
        self.clock.clone()
    }

    /// Standing rows of one kind, as they are stored.
    pub fn rows(&self, kind: &str) -> Vec<String> {
        let data = self.seat.0.lock().unwrap();
        let rows = data
            .records
            .iter()
            .filter(|r| r.proposal.kind == kind && data.stands(&format!("record:{}", r.seq)));
        rows.map(|r| r.proposal.body.0.clone()).collect()
    }
}

/// A row the way an older version wrote it.
pub fn old_row(kind: &str, body: &str, from: Option<&str>) -> Proposal {
    Proposal {
        kind: kind.into(),
        at: At(NOON),
        body: Json(body.into()),
        made_from: from.into_iter().map(line).collect(),
    }
}

/// Texts by plug name, as the model reads them.
pub fn texts(notes: &[Note]) -> Vec<&str> {
    assert!(notes.iter().all(|n| n.seen == Seen::ModelOnly));
    notes.iter().map(|n| n.text.as_str()).collect()
}
