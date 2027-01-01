// SPDX-License-Identifier: AGPL-3.0-only
//! A room where agents with different evidence or private drafts work on one matter at a time.
//! The core brings the matter, and what comes out is a proposal to it.
mod answers;
mod evidence;

pub use answers::{Advice, Dispute, Point};
pub use evidence::{Evidence, Matter, check};

use super::{Missed, Protocol, Reality, Space, Withdrawal, ask};
use crate::{
    draw::memory,
    life::ledger::AgentId,
    schedule::valid_id,
    stream::{Fold, Seen, Stream},
    voices::{Ended, Minds, Scene, Voice, Voices, Voicing},
};
use psys_outlets::{
    At, BoxFuture, Json, Owner,
    commit::{Commit, Proposal, Record, Step, StepKey},
    outlets::SourceRef,
    run::{Asked, CallKind, CallProfile, Private, Runs, Todo, Worker, WorkerError},
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex, PoisonError},
};

/// What a core puts before a room. It returns the same matters after a restart. A finished one
/// may stay in the list.
pub trait Agenda: Send + Sync {
    fn matters(&self, now: At) -> BoxFuture<'_, Result<Vec<Matter>, WorkerError>>;
}

impl Agenda for Vec<Matter> {
    fn matters(&self, _: At) -> BoxFuture<'_, Result<Vec<Matter>, WorkerError>> {
        Box::pin(async { Ok(self.clone()) })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    Opinions,
    Turn(u32),
    Drafts,
    Critiques,
    Revisions,
    Advice,
}

impl Stage {
    fn key(self) -> String {
        match self {
            Self::Opinions => "opinions".into(),
            Self::Turn(n) => format!("turn/{n}"),
            Self::Drafts => "drafts".into(),
            Self::Critiques => "critiques".into(),
            Self::Revisions => "revisions".into(),
            Self::Advice => "advice".into(),
        }
    }
    fn kind(self) -> &'static str {
        match self {
            Self::Opinions => "space_opinions",
            Self::Turn(_) => "space_turn",
            Self::Drafts => "space_drafts",
            Self::Critiques => "space_critiques",
            Self::Revisions => "space_revisions",
            Self::Advice => "space_advice",
        }
    }
}

/// A matter with one of these is over.
const OVER: [&str; 5] = [
    "space_advice",
    "space_revisions",
    "space_missed",
    "space_declined",
    "space_gave_up",
];

/// Of these, the ends of a scene that had begun.
const ENDED: [&str; 3] = ["space_advice", "space_revisions", "space_gave_up"];

/// The step last chosen, with everything needed to read its answer.
struct Chosen {
    step: Step,
    stage: Stage,
    matter: Matter,
    at: At,
}

/// What stands of one matter so far.
#[derive(Clone, Default)]
struct Progress {
    /// Emptied once it is over. Nobody reads them again.
    records: Vec<(Record, Value)>,
    over: bool,
}

impl Progress {
    fn of(&self, kind: &str) -> impl Iterator<Item = &Value> {
        self.records
            .iter()
            .filter(move |(record, _)| record.proposal.kind == kind)
            .map(|(_, body)| body)
    }
    fn begun(&self) -> bool {
        !self.records.is_empty()
    }
}

/// What a room has done so far, matter by matter.
#[derive(Clone)]
struct Log {
    space: Space,
    matters: BTreeMap<String, Progress>,
    /// The last scene that ended: its matter, its record and what came of it.
    ended: Option<(String, SourceRef, Option<String>)>,
}

impl Fold for Log {
    fn add(&mut self, record: Record) -> Result<(), WorkerError> {
        let body = super::body(&self.space, &record)?;
        let id = record.key.0.split('/').next().unwrap_or_default();
        let kind = record.proposal.kind.as_str();
        if ENDED.contains(&kind) {
            let what = body["answer"].as_str().map(str::to_owned);
            self.ended = Some((id.into(), source(&record), what));
        }
        let progress = self.matters.entry(id.into()).or_default();
        progress.over |= OVER.contains(&kind);
        if progress.over {
            progress.records = Vec::new();
        } else {
            progress.records.push((record, body));
        }
        Ok(())
    }
}

pub struct Room {
    space: Space,
    name: String,
    owner: Owner,
    members: Vec<AgentId>,
    seat: Arc<dyn Commit>,
    stream: Stream<Log>,
    profile: CallProfile,
    agenda: Arc<dyn Agenda>,
    voices: Voicing,
    chosen: Mutex<Option<Chosen>>,
}

impl Room {
    /// # Errors
    /// Refuses a room for one, two members of the same name and a space that only observes.
    pub fn new(
        space: Space,
        owner: Owner,
        members: Vec<AgentId>,
        seat: Arc<dyn Commit>,
        profile: CallProfile,
        agenda: Arc<dyn Agenda>,
    ) -> Result<Self, WorkerError> {
        let refuse = |why: &str| Err(WorkerError(format!("invalid room: {why}")));
        if space.protocol() == Protocol::Observe {
            return refuse("observing needs no members");
        }
        let names: BTreeSet<_> = members.iter().filter(|id| valid_id(id)).collect();
        if members.len() < 2 || names.len() != members.len() {
            return refuse("expected two or more members with names of their own");
        }
        let nothing = Log {
            space: space.clone(),
            matters: BTreeMap::new(),
            ended: None,
        };
        Ok(Self {
            name: space.engine(),
            stream: Stream::new(space.engine(), owner.clone(), nothing),
            space,
            owner,
            members,
            seat,
            profile,
            agenda,
            voices: Voicing::default(),
            chosen: Mutex::new(None),
        })
    }

    /// Who the members are. Without it they have only their names.
    #[must_use]
    pub fn with_voices(mut self, voices: Arc<dyn Voices>) -> Self {
        self.voices = Voicing::from(voices);
        self
    }

    pub fn space(&self) -> &Space {
        &self.space
    }

    fn scene(&self, matter: &str) -> Scene {
        Scene {
            id: format!("{}/{matter}", self.name),
            space: self.space.id().into(),
            reality: self.space.reality(),
            agents: self.members.clone(),
        }
    }

    /// The next stage of a matter that is not over.
    fn stage(&self, progress: &Progress) -> Stage {
        let has = |kind| progress.of(kind).next().is_some();
        match self.space.protocol() {
            Protocol::Turns { limit } => {
                let turns: Vec<_> = progress.of(Stage::Turn(0).kind()).collect();
                let quiet = turns.iter().rev().take_while(|t| t["done"] == true).count();
                match u32::try_from(turns.len()) {
                    Ok(n) if n < limit && quiet < self.members.len() => Stage::Turn(n + 1),
                    _ => Stage::Advice,
                }
            }
            Protocol::DraftCritiqueRevise if has(Stage::Critiques.kind()) => Stage::Revisions,
            Protocol::DraftCritiqueRevise if has(Stage::Drafts.kind()) => Stage::Critiques,
            Protocol::DraftCritiqueRevise => Stage::Drafts,
            Protocol::BlindRound | Protocol::Observe if has(Stage::Opinions.kind()) => {
                Stage::Advice
            }
            Protocol::BlindRound | Protocol::Observe => Stage::Opinions,
        }
    }

    /// Which of these no longer stand.
    async fn fallen(&self, sources: Vec<SourceRef>) -> Result<BTreeSet<SourceRef>, WorkerError> {
        if sources.is_empty() {
            return Ok(BTreeSet::new());
        }
        let fallen = self.seat.fallen(&sources).await;
        Ok(fallen.map_err(|e| WorkerError(e.0))?.into_iter().collect())
    }

    async fn choose(&self, now: At) -> Result<Option<Todo>, WorkerError> {
        let seen = self.stream.read(self.seat.as_ref()).await?;
        if let Some((matter, record, what)) = &seen.state.ended {
            let ended = Ended {
                scene: self.scene(matter),
                record: record.clone(),
                what: what.clone(),
                spoke: vec![],
                took: vec![],
                held: false,
            };
            self.voices.end(&ended).await?;
        }
        let mut matters = self.agenda.matters(now).await?;
        evidence::check(&matters, &self.members)?;
        matters.retain(|matter| matter.at <= now);
        matters.sort_by(|a, b| (a.at, &a.id).cmp(&(b.at, &b.id)));

        let untouched = Progress::default();
        let mut open = Vec::new();
        for matter in matters {
            let progress = seen.state.matters.get(&matter.id).unwrap_or(&untouched);
            if progress.over {
                continue;
            }
            let stage = self.stage(progress);
            // A finished step whose record is gone was withdrawn, and the matter with it. The
            // core can bring it again under another name.
            let key = format!("{}/{}", matter.id, stage.key());
            if !seen.finished.contains(&key) {
                open.push((matter, progress, stage, key));
            }
        }
        let questions = open.iter().filter_map(|(m, ..)| m.source.clone());
        let gone = self.fallen(questions.collect()).await?;
        open.retain(|(m, ..)| m.source.as_ref().is_none_or(|s| !gone.contains(s)));
        // What was begun is finished first.
        open.sort_by_key(|(_, progress, ..)| !progress.begun());
        let newest = open.iter().map(|(m, ..)| (m.at, m.id.clone())).max();
        if let Some((mut matter, progress, stage, key)) = open.into_iter().next() {
            let late = |after_ms: u64| now.0.saturating_sub(matter.at.0) > after_ms;
            let missed = match self.space.missed() {
                Missed::CatchUp => false,
                Missed::Latest { after_ms } => {
                    late(after_ms) && newest != Some((matter.at, matter.id.clone()))
                }
                Missed::Skip { after_ms } => late(after_ms),
            };
            let fresh = !progress.begun();
            if fresh && missed {
                let body = json!({"due":matter.at.0});
                return Ok(Some(self.note(&seen, &matter, "missed", body, now)));
            }
            let evidence = matter.evidence.iter().map(|item| item.source.clone());
            let gone = self.fallen(evidence.collect()).await?;
            matter.evidence.retain(|item| !gone.contains(&item.source));
            // Several opinions on the same evidence are one opinion.
            if fresh && stage == Stage::Opinions && matter.alike(&self.members) {
                let body = json!({"why":"every member has the same evidence"});
                return Ok(Some(self.note(&seen, &matter, "declined", body, now)));
            }
            if !seen.finished.contains("made") {
                return Ok(Some(self.made(&seen, now)));
            }
            return self
                .prepare(&seen, matter, progress, stage, key, now)
                .await
                .map(Some);
        }
        Ok(None)
    }

    fn step(&self, seen: &Seen<Log>, key: String, basis: Vec<SourceRef>) -> Step {
        Step {
            engine: self.name.clone(),
            owner: self.owner.clone(),
            key: StepKey(key),
            basis,
            seen: Some(seen.last),
        }
    }

    /// The first record of a space. Its reality is settled from then on.
    fn made(&self, seen: &Seen<Log>, now: At) -> Todo {
        let body = json!({"withdrawal":self.space.withdrawal()});
        let proposal = self.proposal("space_made", None, body, now, vec![]);
        Todo::Ready(self.step(seen, "made".into(), vec![]), vec![proposal])
    }

    fn note(&self, seen: &Seen<Log>, matter: &Matter, what: &str, body: Value, now: At) -> Todo {
        let kind = format!("space_{what}");
        let proposal = self.proposal(&kind, Some(&matter.id), body, now, vec![]);
        let key = format!("{}/{what}", matter.id);
        Todo::Ready(self.step(seen, key, vec![]), vec![proposal])
    }

    fn proposal(
        &self,
        kind: &str,
        matter: Option<&str>,
        mut body: Value,
        at: At,
        basis: Vec<SourceRef>,
    ) -> Proposal {
        body["v"] = json!(1);
        body["space"] = json!(self.space.id());
        body["reality"] = json!(self.space.reality());
        body["standing"] = json!("proposal");
        if let Some(matter) = matter {
            body["matter"] = json!(matter);
        }
        let made_from = match self.space.withdrawal() {
            Withdrawal::RemoveDerived => basis,
            Withdrawal::Keep => {
                if !basis.is_empty() {
                    let ids: Vec<_> = basis.iter().map(|source| &source.id).collect();
                    body["basis"] = json!(ids);
                }
                vec![]
            }
        };
        Proposal {
            kind: kind.into(),
            at,
            body: Json(body.to_string()),
            made_from,
        }
    }

    async fn prepare(
        &self,
        seen: &Seen<Log>,
        matter: Matter,
        progress: &Progress,
        stage: Stage,
        key: String,
        now: At,
    ) -> Result<Todo, WorkerError> {
        let voices = self
            .voices
            .begin(&self.scene(&matter.id), self.seat.as_ref())
            .await?;
        let voice = |id: &str| voices.iter().find(|voice| voice.agent == id);
        let runs = self.requests(&matter, progress, stage, &voice)?;
        let mut basis = matter.sources();
        basis.extend(progress.records.iter().map(|(record, _)| source(record)));
        // Only what its people were shown. Feelings stay out of work, and so a mood that is
        // withdrawn later never takes finished work along.
        basis.extend(Minds::sources(&voices, self.space.reality()));
        basis.sort();
        basis.dedup();
        let step = self.step(seen, key, basis);
        *self.chosen.lock().unwrap_or_else(PoisonError::into_inner) = Some(Chosen {
            step: step.clone(),
            stage,
            matter,
            at: now,
        });
        Ok(Todo::Ask(step, runs))
    }

    fn send(&self, request: ask::Request<'_>) -> Private {
        let reality = self.space.reality();
        ask::run(
            &self.owner,
            reality,
            &self.profile,
            CallKind::World,
            request,
        )
    }

    fn requests<'a>(
        &self,
        matter: &Matter,
        progress: &Progress,
        stage: Stage,
        voice: &dyn Fn(&str) -> Option<&'a Voice>,
    ) -> Result<Runs, WorkerError> {
        // Each request is put together from what its reader may see, never cut from a whole.
        let own = |name, id: &str, task, points, schema, more: Value| {
            let mut input = matter.shown(Some(id));
            if let (Some(input), Value::Object(more)) = (input.as_object_mut(), more) {
                input.extend(more);
            }
            self.send(ask::Request {
                name,
                agent: Some(id),
                voice: voice(id),
                task,
                points,
                schema,
                input,
            })
        };
        let drafts = || -> Vec<(&str, &str)> {
            progress
                .of(Stage::Drafts.kind())
                .flat_map(|body| body["drafts"].as_array().into_iter().flatten())
                .filter_map(|draft| Some((draft["by"].as_str()?, draft["draft"].as_str()?)))
                .collect()
        };
        let runs: Vec<Private> = match stage {
            Stage::Opinions => self
                .members
                .iter()
                .map(|id| {
                    let schema = ask::opinion();
                    own("space_opinion", id, ask::OPINION, true, schema, json!({}))
                })
                .collect(),
            Stage::Turn(n) => {
                let turns: Vec<_> = progress
                    .of(stage.kind())
                    .map(|t| json!({"by":t["by"],"say":t["say"],"evidence":t["evidence"]}))
                    .collect();
                let limit = match self.space.protocol() {
                    Protocol::Turns { limit } => limit,
                    _ => n,
                };
                let more = json!({"turns":turns,"turns_left":limit.saturating_sub(n) + 1});
                let id = self.speaker(n);
                vec![own("space_turn", id, ask::TURN, false, ask::turn(), more)]
            }
            Stage::Drafts => self
                .members
                .iter()
                .map(|id| {
                    let schema = ask::draft();
                    own("space_draft", id, ask::DRAFT, false, schema, json!({}))
                })
                .collect(),
            Stage::Critiques => self
                .members
                .iter()
                .map(|id| {
                    let others: Vec<_> = drafts()
                        .into_iter()
                        .filter(|(by, _)| by != id)
                        .map(|(by, draft)| json!({"by":by,"draft":draft}))
                        .collect();
                    let more = json!({"drafts":others});
                    let schema = ask::critique();
                    own("space_critique", id, ask::CRITIQUE, false, schema, more)
                })
                .collect(),
            Stage::Revisions => self
                .members
                .iter()
                .map(|id| {
                    let mine = drafts().into_iter().find(|(by, _)| by == id);
                    let notes: Vec<_> = progress
                        .of(Stage::Critiques.kind())
                        .flat_map(|body| body["notes"].as_array().into_iter().flatten())
                        .filter(|note| note["of"] == id.as_str())
                        .map(|note| json!({"by":note["by"],"points":note["points"]}))
                        .collect();
                    let more = json!({"draft":mine.map(|(_, draft)| draft),"notes":notes});
                    let schema = ask::revision();
                    own("space_revision", id, ask::REVISE, false, schema, more)
                })
                .collect(),
            Stage::Advice => {
                let mut input = matter.shown(None);
                let said = match self.space.protocol() {
                    Protocol::Turns { .. } => progress
                        .of(Stage::Turn(0).kind())
                        .map(|t| json!({"by":t["by"],"say":t["say"],"evidence":t["evidence"]}))
                        .collect(),
                    _ => progress
                        .of(Stage::Opinions.kind())
                        .flat_map(|body| body["opinions"].as_array().cloned().unwrap_or_default())
                        .collect::<Vec<_>>(),
                };
                input["contributions"] = json!(said);
                vec![self.send(ask::Request {
                    name: "space_advice",
                    agent: None,
                    voice: None,
                    task: ask::COMPARE,
                    points: true,
                    schema: ask::comparison(),
                    input,
                })]
            }
        };
        let mut runs = runs.into_iter();
        let first = runs.next().ok_or_else(|| WorkerError("no member".into()))?;
        Ok(Runs {
            first: Box::new(first),
            others: runs.collect(),
        })
    }

    fn speaker(&self, n: u32) -> &str {
        let turn = usize::try_from(n.saturating_sub(1)).unwrap_or_default();
        &self.members[turn % self.members.len()]
    }

    fn answer(&self, step: &Step, asked: &[Asked<'_>]) -> Result<Proposal, WorkerError> {
        let held = self.chosen.lock().unwrap_or_else(PoisonError::into_inner);
        let chosen = held
            .as_ref()
            .filter(|chosen| chosen.step == *step)
            .ok_or_else(|| WorkerError("space state lost".into()))?;
        let Chosen { stage, matter, .. } = chosen;
        let expected = match stage {
            Stage::Turn(_) | Stage::Advice => 1,
            _ => self.members.len(),
        };
        if asked.len() != expected {
            return Err(WorkerError("expected one answer from each member".into()));
        }
        let mut body = match stage {
            Stage::Opinions => {
                let opinions = self.each(asked, |id, raw| answers::opinion(matter, id, raw))?;
                json!({"question":matter.question,"by_when":matter.by.map(|at| at.0),
                    "opinions":opinions})
            }
            Stage::Turn(n) => answers::turn(matter, self.speaker(*n), &asked[0].answer.0)?,
            Stage::Drafts => {
                let drafts = self.each(asked, answers::draft)?;
                json!({"question":matter.question,"drafts":drafts})
            }
            Stage::Critiques => {
                let notes =
                    self.each(asked, |id, raw| answers::critique(&self.members, id, raw))?;
                let notes: Vec<_> = notes
                    .into_iter()
                    .flat_map(|notes| notes.as_array().cloned().unwrap_or_default())
                    .collect();
                json!({"notes":notes})
            }
            Stage::Revisions => {
                json!({"drafts":self.each(asked, answers::revision)?})
            }
            Stage::Advice => answers::advice(matter, &asked[0].answer.0)?,
        };
        if self.space.withdrawal() == Withdrawal::Keep {
            // The event outlives its influences, so it may not carry their words. A question
            // from nowhere cannot be withdrawn.
            answers::unquoted(&mut body);
            let mut notes: Vec<_> = matter.evidence.iter().map(|e| e.text.as_str()).collect();
            let mut free = vec![];
            if matter.source.is_some() {
                notes.push(&matter.question);
                if let Some(body) = body.as_object_mut() {
                    body.remove("question");
                }
            } else {
                free.push(matter.question.as_str());
            }
            if memory::copied(&body, &notes, &free) {
                return Err(WorkerError(memory::REASON.into()));
            }
        }
        let basis = step.basis.clone();
        Ok(self.proposal(stage.kind(), Some(&matter.id), body, chosen.at, basis))
    }

    fn each(
        &self,
        asked: &[Asked<'_>],
        read: impl Fn(&str, &str) -> Result<Value, WorkerError>,
    ) -> Result<Vec<Value>, WorkerError> {
        let answers = self.members.iter().zip(asked);
        answers.map(|(id, a)| read(id, &a.answer.0)).collect()
    }
}

fn source(record: &Record) -> SourceRef {
    SourceRef {
        id: format!("record:{}", record.seq),
        revision: 1,
    }
}

impl Worker for Room {
    fn name(&self) -> &str {
        &self.name
    }
    fn next<'a>(
        &'a self,
        owner: &'a Owner,
        now: At,
    ) -> BoxFuture<'a, Result<Option<Todo>, WorkerError>> {
        Box::pin(async move {
            if *owner != self.owner {
                return Err(WorkerError("wrong space owner".into()));
            }
            self.choose(now).await
        })
    }
    /// The next time the core set for a matter. The room sets none itself.
    fn wake_at<'a>(
        &'a self,
        _: &'a Owner,
        now: At,
    ) -> BoxFuture<'a, Result<Option<At>, WorkerError>> {
        Box::pin(async move {
            let matters = self.agenda.matters(now).await?;
            Ok(matters.iter().map(|m| m.at).filter(|at| *at > now).min())
        })
    }
    fn read(&self, step: &Step, asked: &[Asked<'_>]) -> Result<Vec<Proposal>, WorkerError> {
        Ok(vec![self.answer(step, asked)?])
    }
    fn shorter(&self, _: &Step, _: &Private) -> Option<Private> {
        None
    }
    fn give_up(&self, step: &Step) -> Vec<Proposal> {
        let held = self.chosen.lock().unwrap_or_else(PoisonError::into_inner);
        let chosen = held.as_ref().filter(|chosen| chosen.step == *step);
        let proposal = |chosen: &Chosen| {
            let body = json!({"stage":chosen.stage.key()});
            let id = Some(chosen.matter.id.as_str());
            self.proposal("space_gave_up", id, body, chosen.at, vec![])
        };
        chosen.map(proposal).into_iter().collect()
    }
}
