// SPDX-License-Identifier: AGPL-3.0-only
//! A room where agents with different evidence or private drafts work on one matter at a time.
//! The core brings the matter, and what comes out is a proposal to it.
mod answers;
mod evidence;
mod minutes;
mod order;
mod state;
mod stop;

pub use answers::{Advice, Dispute, Point, Supposition};
pub use evidence::{Evidence, Matter, Passed, check};
pub use minutes::{End, Minute, Minutes};
pub use order::{Floor, Opening, Talk};
pub use stop::Stop;

use super::{Missed, Protocol, Reality, Space, Withdrawal, ask};
use crate::{
    draw::memory,
    life::{group::Reaction, ledger::AgentId},
    schedule::valid_id,
    stream::{Fold, Seen, Stream, source},
    voices::{Ended, Minds, Scene, Voice, Voices, Voicing},
};
use order::{Order, Took};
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
    /// Which of these it brought are no longer about how things are. Once the original behind a
    /// matter has another version, what a room came to is history and no news.
    fn overtaken<'a>(
        &'a self,
        matters: &'a [String],
    ) -> BoxFuture<'a, Result<BTreeSet<String>, WorkerError>> {
        let _ = matters;
        Box::pin(async { Ok(BTreeSet::new()) })
    }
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
const OVER: [&str; 6] = [
    "space_advice",
    "space_revisions",
    "space_missed",
    // Earlier releases declined a matter on which every member had the same evidence.
    "space_declined",
    "space_gave_up",
    STOPPED,
];

/// Somebody ended the matter. Nothing of it is current from then on, whatever comes late.
const STOPPED: &str = "space_stopped";

/// Whether this record leaves nothing of its matter to tell. What a room could not finish on
/// real work is told. A supposition that failed says nothing about anything.
fn void(space: &Space, kind: &str) -> bool {
    kind == STOPPED || kind == "space_gave_up" && space.reality() == Reality::Hypothetical
}

/// Of these, the ends of a scene that had begun.
const ENDED: [&str; 3] = ["space_advice", "space_revisions", "space_gave_up"];

/// The step last chosen, with everything needed to read its answer.
struct Chosen {
    step: Step,
    stage: Stage,
    matter: Matter,
    /// Whose turn it is, in a stage for one.
    speaker: Option<AgentId>,
    /// The evidence behind the opinions that are compared.
    behind: BTreeSet<String>,
    at: At,
}

/// The turn of a matter that was last settled. Asking again could pick someone else.
struct Settled {
    matter: String,
    turn: u32,
    speaker: Option<AgentId>,
}

/// What stands of one matter so far.
#[derive(Clone, Default)]
struct Progress {
    /// Emptied once it is over. Nobody reads them again.
    records: Vec<(Record, Value)>,
    over: bool,
    /// It was stopped, or nothing of it counts.
    void: bool,
}

impl Progress {
    fn of(&self, kind: &str) -> impl Iterator<Item = &Value> {
        self.records
            .iter()
            .filter(move |(record, _)| record.proposal.kind == kind)
            .map(|(_, body)| body)
    }
    fn turns(&self) -> Vec<Took<'_>> {
        self.of(Stage::Turn(0).kind())
            .filter_map(|turn| {
                Some(Took {
                    by: turn["by"].as_str()?,
                    say: turn["say"].as_str().unwrap_or_default(),
                    done: turn["done"] == true,
                })
            })
            .collect()
    }
    fn begun(&self) -> bool {
        !self.records.is_empty()
    }
}

/// What was said in the open, and what it rests on.
fn heard(matter: &Matter, progress: &Progress) -> (Vec<Value>, Vec<SourceRef>) {
    let said = progress
        .of(Stage::Turn(0).kind())
        .map(|turn| json!({"by":turn["by"],"say":turn["say"]}));
    let records = progress.records.iter();
    let records = records.map(|(record, _)| source(record.seq));
    (
        said.collect(),
        matter.source.iter().cloned().chain(records).collect(),
    )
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
        let progress = self.matters.entry(id.into()).or_default();
        if progress.void {
            return Ok(());
        }
        if void(&self.space, kind) {
            progress.void = true;
            self.ended.take_if(|(ended, ..)| *ended == id);
        } else if ENDED.contains(&kind) {
            let what = body["answer"].as_str().map(str::to_owned);
            self.ended = Some((id.into(), source(record.seq), what));
        }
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
    /// Who speaks through another model than the one of the room.
    profiles: BTreeMap<AgentId, CallProfile>,
    agenda: Arc<dyn Agenda>,
    voices: Voicing,
    /// What people call the members, beside their IDs.
    names: BTreeMap<AgentId, String>,
    floor: Option<Arc<dyn Floor>>,
    settled: Mutex<Option<Settled>>,
    /// Called once for each scene that ended, with the record of the last one in `rung`.
    ended: Box<dyn Fn() + Send + Sync>,
    rung: Mutex<Option<SourceRef>>,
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
            profiles: BTreeMap::new(),
            agenda,
            voices: Voicing::default(),
            names: BTreeMap::new(),
            floor: None,
            settled: Mutex::new(None),
            ended: Box::new(|| {}),
            rung: Mutex::new(None),
            chosen: Mutex::new(None),
        })
    }

    /// Who the members are. Without it they have only their names.
    #[must_use]
    pub fn with_voices(mut self, voices: Arc<dyn Voices>) -> Self {
        self.voices = Voicing::from(voices);
        self
    }

    /// The model of single members, by ID. Everyone else and the comparison use the one of the
    /// room.
    ///
    /// # Errors
    /// Refuses a model for someone who is not here.
    pub fn with_profiles(
        mut self,
        profiles: BTreeMap<AgentId, CallProfile>,
    ) -> Result<Self, WorkerError> {
        if let Some(id) = profiles.keys().find(|id| !self.members.contains(id)) {
            return Err(WorkerError(format!("a model for {id}, who is not here")));
        }
        self.profiles = profiles;
        Ok(self)
    }

    /// What the members call each other, by ID. Who is called by name answers next.
    #[must_use]
    pub fn with_names(mut self, names: BTreeMap<AgentId, String>) -> Self {
        self.names = names;
        self
    }

    /// Who judges which of three or more has something to add. Two simply take turns.
    #[must_use]
    pub fn with_floor(mut self, floor: Arc<dyn Floor>) -> Self {
        self.floor = Some(floor);
        self
    }

    /// Calls `ended` when a matter is over, so that whoever reads [`Minutes`] need not wait.
    #[must_use]
    pub fn on_ended(mut self, ended: impl Fn() + Send + Sync + 'static) -> Self {
        self.ended = Box::new(ended);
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

    fn group(&self) -> bool {
        self.members.len() > 2
    }

    /// Who takes turn `n`. `None` if nobody has anything to add or all of them agree.
    async fn speaker(
        &self,
        matter: &Matter,
        progress: &Progress,
        n: u32,
    ) -> Result<Option<AgentId>, WorkerError> {
        let settled = || self.settled.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(last) = &*settled()
            && (last.matter.as_str(), last.turn) == (matter.id.as_str(), n)
        {
            return Ok(last.speaker.clone());
        }
        let speaker = match self.agreed(matter, progress).await {
            true => None,
            false => self.next_speaker(matter, progress, n).await,
        };
        *settled() = Some(Settled {
            matter: matter.id.clone(),
            turn: n,
            speaker: speaker.clone(),
        });
        Ok(speaker)
    }

    async fn next_speaker(&self, matter: &Matter, progress: &Progress, n: u32) -> Option<AgentId> {
        if !self.group() {
            let turn = usize::try_from(n.saturating_sub(1)).unwrap_or_default();
            return Some(self.members[turn % self.members.len()].clone());
        }
        let turns = progress.turns();
        let order = Order::new(&self.members, &turns);
        let ids = self.members.iter().map(|id| (id.as_str(), id.as_str()));
        let names = self.members.iter().filter_map(|id| {
            let name = self.names.get(id)?;
            Some((id.as_str(), name.as_str()))
        });
        let people: Vec<_> = ids.chain(names).collect();
        let direct = order
            .overdue()
            .or_else(|| order.named(&matter.question, &people));
        let speaker = match direct {
            Some(id) => Some(id),
            None => {
                let judged = self.judged(matter, progress, &order).await;
                order.pick(&judged)
            }
        };
        speaker.map(str::to_owned)
    }

    /// Whether the product says that everyone spoke and came to the same answer. In any doubt
    /// the talk goes on.
    async fn agreed(&self, matter: &Matter, progress: &Progress) -> bool {
        let turns = progress.turns();
        let spoke = |id: &AgentId| turns.iter().any(|turn| turn.by == id);
        let Some(floor) = &self.floor else {
            return false;
        };
        if !self.members.iter().all(spoke) {
            return false;
        }
        let (said, sources) = heard(matter, progress);
        let evidence = json!({"question":matter.question,"turns":said}).to_string();
        let talk = Talk {
            evidence: &evidence,
            sources: &sources,
        };
        floor.settled(talk).await == Some(true)
    }

    /// What the product says of each who may speak. It stops at the first who clearly should.
    async fn judged<'a>(
        &self,
        matter: &Matter,
        progress: &Progress,
        order: &Order<'a>,
    ) -> Vec<(&'a str, Option<Reaction>)> {
        let eligible = order.eligible();
        let Some(floor) = self.floor.as_ref().filter(|_| eligible.len() > 1) else {
            return eligible.into_iter().map(|id| (id, None)).collect();
        };
        let (said, sources) = heard(matter, progress);
        let mut judged = vec![];
        for agent in eligible {
            let name = self.names.get(agent).map_or(agent, String::as_str);
            let evidence = json!({"agent":name,"question":matter.question,"turns":said});
            let evidence = evidence.to_string();
            let opening = Opening {
                agent,
                evidence: &evidence,
                sources: &sources,
            };
            let reaction = floor.reaction(opening).await;
            judged.push((agent, reaction));
            if reaction.is_some_and(|r| r.warranted && r.relevance >= 1.0) {
                break;
            }
        }
        judged
    }

    /// The next stage of a matter that is not over.
    fn stage(&self, progress: &Progress) -> Stage {
        let has = |kind| progress.of(kind).next().is_some();
        match self.space.protocol() {
            Protocol::Turns { limit } => {
                let turns = progress.turns();
                let more = if self.group() {
                    !Order::new(&self.members, &turns).eligible().is_empty()
                } else {
                    let quiet = turns.iter().rev().take_while(|turn| turn.done).count();
                    quiet < self.members.len()
                };
                match u32::try_from(turns.len()) {
                    Ok(n) if n < limit && more => Stage::Turn(n + 1),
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
            let last = {
                let mut rung = self.rung.lock().unwrap_or_else(PoisonError::into_inner);
                rung.replace(record.clone())
            };
            if last.as_ref() != Some(record) {
                (self.ended)();
            }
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
            let end = format!("{}/{}", matter.id, Stage::Advice.key());
            if !seen.finished.contains(&key) && !seen.finished.contains(&end) {
                open.push((matter, progress, stage, key));
            }
        }
        let questions = open.iter().filter_map(|(m, ..)| m.source.clone());
        let gone = self.fallen(questions.collect()).await?;
        open.retain(|(m, ..)| m.source.as_ref().is_none_or(|s| !gone.contains(s)));
        // What was begun is finished first.
        open.sort_by_key(|(_, progress, ..)| !progress.begun());
        // A matter that is due right now was not missed.
        let waits = open.iter().filter(|(_, progress, ..)| !progress.begun());
        let newest = waits.map(|(m, ..)| m.at).filter(|at| *at < now).max();
        if let Some((mut matter, progress, mut stage, mut key)) = open.into_iter().next() {
            let late = |after_ms: u64| now.0.saturating_sub(matter.at.0) > after_ms;
            let missed = match self.space.missed() {
                Missed::CatchUp => false,
                Missed::Once => newest.is_some_and(|newest| matter.at < newest),
                Missed::Skip { after_ms } => late(after_ms),
            };
            if !progress.begun() && missed {
                let body = json!({"due":matter.at.0});
                return Ok(Some(self.note(&seen, &matter, "missed", body, now)));
            }
            let evidence = matter.evidence.iter().map(|item| item.source.clone());
            let gone = self.fallen(evidence.collect()).await?;
            matter.evidence.retain(|item| !gone.contains(&item.source));
            if !seen.finished.contains("made") {
                return Ok(Some(self.made(&seen, now)));
            }
            let mut speaker = None;
            if let Stage::Turn(n) = stage {
                speaker = self.speaker(&matter, progress, n).await?;
                if speaker.is_none() {
                    stage = Stage::Advice;
                    key = format!("{}/{}", matter.id, stage.key());
                }
            }
            return self
                .prepare(&seen, matter, progress, (stage, speaker), key, now)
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
        let proposal = self.proposal(&kind, Some(matter), body, now, vec![]);
        let key = format!("{}/{what}", matter.id);
        Todo::Ready(self.step(seen, key, vec![]), vec![proposal])
    }

    fn proposal(
        &self,
        kind: &str,
        matter: Option<&Matter>,
        mut body: Value,
        at: At,
        basis: Vec<SourceRef>,
    ) -> Proposal {
        body["v"] = json!(1);
        body["space"] = json!(self.space.id());
        body["reality"] = json!(self.space.reality());
        body["standing"] = json!("proposal");
        if let Some(matter) = matter {
            body["matter"] = json!(matter.id);
            if let Some(cause) = &matter.cause {
                body["cause"] = json!(cause);
            }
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
        (stage, speaker): (Stage, Option<AgentId>),
        key: String,
        now: At,
    ) -> Result<Todo, WorkerError> {
        let voices = self
            .voices
            .begin(&self.scene(&matter.id), self.seat.as_ref())
            .await?;
        let voice = |id: &str| voices.iter().find(|voice| voice.agent == id);
        let runs = self.requests(&matter, progress, (stage, speaker.as_deref()), &voice)?;
        let mut basis = matter.sources();
        basis.extend(
            progress
                .records
                .iter()
                .map(|(record, _)| source(record.seq)),
        );
        // Only what its people were shown. Feelings stay out of work, and so a mood that is
        // withdrawn later never takes finished work along.
        basis.extend(Minds::sources(&voices, self.space.reality()));
        basis.sort();
        basis.dedup();
        let step = self.step(seen, key, basis);
        *self.chosen.lock().unwrap_or_else(PoisonError::into_inner) = Some(Chosen {
            step: step.clone(),
            stage,
            behind: match stage {
                Stage::Advice => answers::behind(&matter, progress.of(Stage::Opinions.kind())),
                _ => BTreeSet::new(),
            },
            matter,
            speaker,
            at: now,
        });
        Ok(Todo::Ask(step, runs))
    }

    fn send(&self, request: ask::Request<'_>) -> Private {
        let reality = self.space.reality();
        let own = request.agent.and_then(|id| self.profiles.get(id));
        let profile = own.unwrap_or(&self.profile);
        ask::run(&self.owner, reality, profile, CallKind::World, request)
    }

    fn requests<'a>(
        &self,
        matter: &Matter,
        progress: &Progress,
        (stage, speaker): (Stage, Option<&str>),
        voice: &dyn Fn(&str) -> Option<&'a Voice>,
    ) -> Result<Runs, WorkerError> {
        // Each request is put together from what its reader may see, never cut from a whole.
        let own = |name: &str, id: &str, task: &str, points, schema, more: Value| {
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
                talk: name == "space_turn",
                schema,
                input,
                files: matter.files(Some(id)),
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
                let turns: Vec<_> = progress.of(stage.kind()).collect();
                let (so_far, turns) = state::shown(&turns);
                let limit = match self.space.protocol() {
                    Protocol::Turns { limit } => limit,
                    _ => n,
                };
                // From what stays to what changes with every turn.
                let mut more = json!({});
                let id = speaker.ok_or_else(|| WorkerError("no speaker".into()))?;
                let mut task = if self.group() {
                    let people = self.members.iter();
                    let people = people.map(|id| json!({"id":id,"name":self.names.get(id)}));
                    more["people"] = people.collect();
                    ask::GROUP_TURN
                } else {
                    ask::TURN
                }
                .to_owned();
                if let Some(so_far) = so_far {
                    more["so_far"] = so_far;
                }
                more["turns"] = json!(turns);
                more["turns_left"] = json!(limit.saturating_sub(n) + 1);
                let long = state::long(limit);
                if long {
                    task = format!("{task} {}", ask::MARKS);
                }
                vec![own("space_turn", id, &task, false, ask::turn(long), more)]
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
                    talk: false,
                    schema: ask::comparison(),
                    input,
                    files: matter.files(None),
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

    fn answer(&self, step: &Step, asked: &[Asked<'_>]) -> Result<Proposal, WorkerError> {
        let held = self.chosen.lock().unwrap_or_else(PoisonError::into_inner);
        let chosen = held
            .as_ref()
            .filter(|chosen| chosen.step == *step)
            .ok_or_else(|| WorkerError("space state lost".into()))?;
        let Chosen {
            stage,
            matter,
            speaker,
            behind,
            ..
        } = chosen;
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
            Stage::Turn(n) => {
                let id = speaker.as_deref();
                let id = id.ok_or_else(|| WorkerError("no speaker".into()))?;
                let mut said = answers::turn(matter, id, &asked[0].answer.0)?;
                if *n == 1 {
                    said["question"] = json!(matter.question);
                    said["by_when"] = json!(matter.by.map(|at| at.0));
                }
                said
            }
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
            Stage::Advice => answers::advice(matter, behind, &asked[0].answer.0)?,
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
        Ok(self.proposal(stage.kind(), Some(matter), body, chosen.at, basis))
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
            let matter = Some(&chosen.matter);
            self.proposal("space_gave_up", matter, body, chosen.at, vec![])
        };
        chosen.map(proposal).into_iter().collect()
    }
}
