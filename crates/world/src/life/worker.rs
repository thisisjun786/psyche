// SPDX-License-Identifier: AGPL-3.0-only
//! Joins the parts into one worker for the runtime driver.
use super::{
    KIND, bond, book::Book, clock, day, guest, guest::Guest, known, ledger::*, meet, post, reach,
};
use crate::{
    Memories,
    context::{Brought, Keepsakes},
    draw::memory,
    space::{Reality, Space, Withdrawal},
    stream::{Seen, Stream, number, source},
    voices::{Ended, Minds, Scene, Spoke, Took, Voices, Voicing},
};
use psys_outlets::{
    At, BoxFuture, Json, Owner,
    commit::{Commit, Proposal, Record, Step, StepKey},
    outlets::{Note, SourceRef},
    run::{Asked, CallProfile, Private, Todo, Worker, WorkerError},
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex},
};

/// What the product knows from outside World. Read on every wake.
pub trait News: Send + Sync {
    /// Everything so far, in any order. Items already recorded are recognized by their source.
    fn items<'a>(&'a self, now: At) -> BoxFuture<'a, Result<Vec<Outside>, WorkerError>>;
    /// Characters in a conversation with the person right now. They start no meeting.
    fn talking(&self) -> Vec<AgentId> {
        Vec::new()
    }
    /// A host reading a journal can fail to confirm availability. Propagate
    /// that failure before proposing a meeting or asking for any dialogue.
    fn try_talking(&self) -> Result<Vec<AgentId>, WorkerError> {
        Ok(self.talking())
    }
}

/// The step last chosen, with everything needed to read its answer.
struct Chosen {
    step: Step,
    book: Arc<Book>,
    due: Due,
    at: Ms,
    minds: Minds,
}

/// The space of the first life, which keeps the stream it always had. Every other life has a
/// space of its own. All of them are fiction.
pub const VILLAGE: &str = "village";
/// The worker and the stream of the village.
const WORLD: &str = "world";

pub struct Living {
    /// The name of its worker and of its stream.
    name: String,
    /// The ID of its space.
    space: String,
    setting: Arc<Setting>,
    seat: Arc<dyn Commit>,
    news: Option<Arc<dyn News>>,
    memories: Keepsakes,
    voices: Voicing,
    guest: Option<Arc<dyn Guest>>,
    meetings: Option<CallProfile>,
    profiles: BTreeMap<AgentId, CallProfile>,
    stream: Stream<Book>,
    chosen: Mutex<Option<Chosen>>,
}

fn lost<T>(_: T) -> WorkerError {
    WorkerError("life state lost".into())
}

impl Living {
    /// # Errors
    /// Refuses a setting whose names could make two step keys alike or point nowhere.
    pub fn new(setting: Setting, seat: Arc<dyn Commit>) -> Result<Self, WorkerError> {
        if setting.owner.agent() != WORLD {
            return Err(WorkerError("invalid setting: expected world owner".into()));
        }
        Self::with(WORLD.into(), VILLAGE.into(), setting, seat)
    }

    /// A life in a space of its own, with its own stream. Any number of them can run side by
    /// side. The owner of `setting` is the stream of this space.
    ///
    /// # Errors
    /// Refuses a space that is not fiction, the village, and whatever [`Self::new`] refuses.
    pub fn in_space(
        space: &Space,
        setting: Setting,
        seat: Arc<dyn Commit>,
    ) -> Result<Self, WorkerError> {
        let refuse = |why: &str| Err(WorkerError(format!("the space {}: {why}", space.id())));
        if space.reality() != Reality::Fiction {
            return refuse("a life is always fiction");
        }
        if space.withdrawal() != Withdrawal::Keep {
            return refuse("a life goes on from what happened, so it keeps its events");
        }
        if space.id() == VILLAGE || setting.owner.agent() == WORLD {
            return refuse("the village keeps its own stream");
        }
        Self::with(space.engine(), space.id().into(), setting, seat)
    }

    fn with(
        name: String,
        space: String,
        setting: Setting,
        seat: Arc<dyn Commit>,
    ) -> Result<Self, WorkerError> {
        check(&setting)?;
        let setting = Arc::new(setting);
        let book = Book::new(setting.clone());
        Ok(Self {
            stream: Stream::new(name.clone(), setting.owner.clone(), book),
            name,
            space,
            setting,
            seat,
            news: None,
            memories: Keepsakes::default(),
            voices: Voicing::default(),
            guest: None,
            meetings: None,
            profiles: BTreeMap::new(),
            chosen: Mutex::new(None),
        })
    }

    #[must_use]
    pub fn with_news(mut self, news: Arc<dyn News>) -> Self {
        self.news = Some(news);
        self
    }

    #[must_use]
    pub fn with_memories(mut self, memories: Arc<dyn Memories>) -> Self {
        self.memories = Keepsakes::from(memories);
        self
    }

    /// Who the people here are. Without it they have only their names.
    #[must_use]
    pub fn with_voices(mut self, voices: Arc<dyn Voices>) -> Self {
        self.voices = Voicing::from(voices);
        self
    }

    /// Asks for held meetings, their turns and how they ended, with these settings as
    /// [`CallKind::WorldMeeting`]. Days and passing exchanges keep the setting's own.
    #[must_use]
    pub fn with_meetings(mut self, profile: CallProfile) -> Self {
        self.meetings = Some(profile);
        self
    }

    /// The model of single characters, by ID, for whatever each of them is asked alone. What is
    /// told of several at once keeps the other settings.
    ///
    /// # Errors
    /// Refuses a model for someone who does not live here.
    pub fn with_profiles(
        mut self,
        profiles: BTreeMap<AgentId, CallProfile>,
    ) -> Result<Self, WorkerError> {
        let here = |id: &AgentId| self.setting.cast.iter().any(|one| one.id == *id);
        if let Some(id) = profiles.keys().find(|id| !here(id)) {
            return Err(WorkerError(format!("a model for {id}, who is not here")));
        }
        self.profiles = profiles;
        Ok(self)
    }

    /// Lets characters marked `outside` call on others. Without it their open meeting waits
    /// until the grace period is over, and then they count as gone.
    #[must_use]
    pub fn with_guest(mut self, guest: Arc<dyn Guest>) -> Self {
        self.guest = Some(guest);
        self
    }

    /// Whether `visitor` could call on `resident` at `now`, with everything due before it done.
    ///
    /// # Errors
    /// Says in plain words why not.
    pub fn receives(
        &self,
        life: &Life,
        now: At,
        visitor: &str,
        resident: &str,
    ) -> Result<(), &'static str> {
        guest::call(
            &self.setting,
            life,
            now.0.max(life.now),
            (visitor, resident),
        )
        .map(|_| ())
    }

    /// What the world as recorded in `life` waits for in a guest's meeting: its id, the number
    /// of the turn that is theirs, and how many turns are left with it.
    pub fn awaits(&self, life: &Life) -> Option<(MeetingId, u32, u32)> {
        match meet::due(&self.setting, life) {
            Some(Due::Turn { meeting, n, agent })
                if self.setting.person(&agent).is_some_and(|p| p.outside) =>
            {
                let left = self.setting.rules.turns.saturating_sub(n.saturating_sub(1));
                Some((meeting, n, left))
            }
            _ => None,
        }
    }

    /// The world as its records have it. Only records added since the last read are read.
    pub async fn life(&self) -> Result<Life, WorkerError> {
        Ok(self.read_book().await?.state.life.clone())
    }

    /// What `agent` has to tell the person who comes back. `told` holds the
    /// sources of the notes already given in earlier conversations.
    /// `now` is the hour of the conversation, which the world may not have reached yet.
    pub fn tell(&self, life: &Life, now: At, agent: &str, told: &[SourceRef]) -> Option<Note> {
        let told: BTreeSet<Seq> = told.iter().filter_map(number).collect();
        reach::tell(&self.setting, life, now.0, agent, &told)
    }

    /// Where `agent` is and what they last did today, for a conversation that is about to start.
    /// `now` is its hour, which the world may not have reached yet.
    pub fn today(&self, life: &Life, now: At, agent: &str) -> Option<Note> {
        reach::today(&self.setting, life, now.0, agent)
    }

    /// The hour, for a conversation that goes on after the hour in the notes `told` has passed.
    pub fn later(&self, life: &Life, now: At, agent: &str, told: &[Note]) -> Option<Note> {
        reach::later(&self.setting, life, now.0, agent, told)
    }

    /// Shared meetings and matters held by `from` concerning `toward`, oldest first.
    pub fn why(&self, life: &Life, from: &str, toward: &str) -> Vec<Seq> {
        bond::trace(life, from, toward)
    }

    fn owned(&self, owner: &Owner) -> Result<(), WorkerError> {
        if *owner == self.setting.owner {
            Ok(())
        } else {
            Err(WorkerError("wrong world owner".into()))
        }
    }

    async fn read_book(&self) -> Result<Seen<Book>, WorkerError> {
        self.stream.read(self.seat.as_ref()).await
    }

    async fn outside(
        &self,
        now: At,
        finished: &BTreeSet<String>,
    ) -> Result<Vec<Outside>, WorkerError> {
        let Some(news) = &self.news else {
            return Ok(Vec::new());
        };
        let mut items = news.items(now).await?;
        let sources: Vec<_> = items.iter().map(|item| item.source().clone()).collect();
        // The step of a withdrawn item is done but left no record, so it would be chosen for ever.
        let fallen = self
            .seat
            .fallen(&sources)
            .await
            .map_err(|e| WorkerError(e.0))?;
        items.retain(|item| {
            !fallen.contains(item.source()) && !finished.contains(&Due::Outside(item.clone()).key())
        });
        Ok(items)
    }

    /// What of it still stands for this step. Something forgotten in the middle of a scene is
    /// gone from its next request.
    async fn remember(
        &self,
        minds: &[AgentId],
        brought: Vec<Brought>,
        basis: &mut Vec<SourceRef>,
    ) -> Result<Vec<(AgentId, String)>, WorkerError> {
        let mut remembered = Vec::new();
        for (agent, note) in brought {
            if !minds.contains(&agent) {
                continue;
            }
            let fallen = self
                .seat
                .fallen(&note.sources)
                .await
                .map_err(|e| WorkerError(e.0))?;
            if fallen.is_empty() {
                remembered.push((agent, note.detail));
                basis.extend(note.sources);
            }
        }
        Ok(remembered)
    }

    fn proposal(
        &self,
        body: &Body,
        at: Ms,
        made_from: Vec<SourceRef>,
    ) -> Result<Proposal, WorkerError> {
        let mut value = serde_json::to_value(body).map_err(|e| WorkerError(e.to_string()))?;
        let kind = value["kind"]
            .as_str()
            .map(|kind| format!("{KIND}{kind}"))
            .ok_or_else(|| WorkerError("record without a kind".into()))?;
        value["v"] = json!(VERSION);
        if self.space != VILLAGE {
            value["space"] = json!(self.space);
            value["reality"] = json!(Reality::Fiction);
        }
        Ok(Proposal {
            kind,
            at: At(at),
            body: Json(value.to_string()),
            made_from,
        })
    }

    /// The next step like `Worker::next`, and once nothing is due any more a last one that
    /// records `now` itself. A caller that moves time on its own needs it, or the world could
    /// later be told an hour it has already passed. In a guest's open meeting time stands still.
    pub async fn next_up_to(&self, owner: &Owner, now: At) -> Result<Option<Todo>, WorkerError> {
        self.owned(owner)?;
        self.choose(now, true).await
    }

    async fn choose(&self, now: At, reach: bool) -> Result<Option<Todo>, WorkerError> {
        let seen = self.read_book().await?;
        let (life, finished) = (&seen.state.life, &seen.finished);
        if let Some(ended) = &life.ended {
            self.voices.end(&told(&self.space, ended)).await?;
        }
        let outside = self.outside(now, finished).await?;
        let meeting = meet::due(&self.setting, life);
        let time = now.0.max(life.now);
        let guest = self.guest.as_deref();
        let words = guest::turn(&self.setting, life, meeting.as_ref(), guest, time);
        if words == Some(None) {
            return Ok(None);
        }
        let due = clock::next(&self.setting, life, meeting, &outside, now.0).or_else(|| {
            // A refused call is the host's to notice, with `receives`.
            let (visitor, resident) = guest?.visits()?;
            let encounter = guest::call(&self.setting, life, time, (&visitor, &resident)).ok()?;
            Some(Due::Visit {
                at: time,
                encounter,
            })
        });
        let here = (reach && life.now < time).then_some(Due::Reach { at: time });
        let Some(due) = due.or(here) else {
            return Ok(None);
        };
        let at = clock::instant(life, &due);
        // A finished step is due again only when a record was withdrawn. It is passed
        // over under a new key, so that nobody writes what was withdrawn a second time.
        let key = due.key();
        let again = finished.contains(&key);
        let key = std::iter::once(key.clone())
            .chain((1..).map(|n| format!("{key}/after/{n}")))
            .find(|key| !finished.contains(key))
            .ok_or_else(|| lost(()))?;
        let mut step = Step {
            engine: self.name().into(),
            owner: self.setting.owner.clone(),
            key: StepKey(key),
            basis: vec![],
            seen: Some(seen.last),
        };
        let mut made_from = vec![];
        let ready = match &due {
            Due::Tick { at } => Some(Body::Tick(super::judge::tick(&self.setting, life, *at))),
            Due::Visit { at, encounter } => Some(guest::arrive(*at, Some(encounter))),
            Due::Reach { at } => Some(guest::arrive(*at, None)),
            Due::Open { at, encounter } | Due::Chat { at, encounter } => {
                let talking = self
                    .news
                    .as_ref()
                    .map(|n| n.try_talking())
                    .transpose()?
                    .unwrap_or_default();
                let open = meet::open(&self.setting, life, *at, encounter, &talking);
                // A light exchange that can happen is one question, with nothing to open.
                let light = matches!(due, Due::Chat { .. }) && open.held;
                match (light, again) {
                    (false, _) => Some(Body::Open(open)),
                    (true, true) => Some(meet::give_up(&self.setting, life, &due)),
                    (true, false) => None,
                }
            }
            Due::Outside(Outside::Words {
                source,
                author,
                to,
                text,
                at,
            }) => {
                made_from.push(source.clone());
                Some(Body::In(In {
                    source: source.id.clone(),
                    revision: source.revision,
                    author: author.clone(),
                    to: to.clone(),
                    text: text.clone(),
                    at: *at,
                }))
            }
            Due::Outside(Outside::Talked { agent, until, .. }) => Some(Body::Talked(Talked {
                agent: agent.clone(),
                until: *until,
            })),
            Due::Gap { from, to } => Some(Body::Gap(Gap {
                from: *from,
                to: *to,
            })),
            // Nobody said a word, so there is nothing to ask about.
            Due::Close { .. } if !life.meeting.as_ref().is_some_and(meet::spoken) => {
                Some(meet::give_up(&self.setting, life, &due))
            }
            Due::Wake { .. } | Due::Rethink { .. } | Due::Sleep { .. } if again => {
                Some(day::give_up(&self.setting, life, &due))
            }
            Due::Turn { .. } | Due::Close { .. } if again => {
                Some(meet::give_up(&self.setting, life, &due))
            }
            Due::Turn { .. } => words.flatten(),
            _ => None,
        };
        if let Some(body) = ready {
            step.basis = said(life, &due);
            step.basis.extend(made_from.iter().cloned());
            let proposal = self.proposal(&body, at, made_from)?;
            return Ok(Some(Todo::Ready(step, vec![proposal])));
        }
        let scene = scene(&self.space, life, &due);
        let voices = self.voices.begin(&scene, self.seat.as_ref()).await?;
        let brought = self
            .memories
            .bring(&self.setting.owner, &scene, At(at))
            .await?;
        let minds = minds(&self.setting, life, &due);
        step.basis = said(life, &due);
        step.basis
            .extend(outside_words(life, &due, &minds).into_keys().map(source));
        step.basis.extend(Minds::sources(&voices, Reality::Fiction));
        let minds = Minds {
            voices,
            remembered: self.remember(&minds, brought, &mut step.basis).await?,
        };
        step.basis.sort();
        step.basis.dedup();
        let mut runs = match &due {
            Due::Wake { .. } | Due::Rethink { .. } | Due::Sleep { .. } => {
                day::ask(&self.setting, life, &due, &minds)?
            }
            _ => meet::ask(&self.setting, life, &due, &minds)?,
        };
        if let Some(profile) = &self.meetings
            && matches!(due, Due::Turn { .. } | Due::Close { .. })
        {
            crate::patience::meeting(&mut runs.first, profile);
            for run in &mut runs.others {
                crate::patience::meeting(run, profile);
            }
        }
        for run in std::iter::once(&mut *runs.first).chain(&mut runs.others) {
            let who = run.lane.0.strip_prefix(run.label.as_str());
            let who = who.and_then(|who| who.strip_prefix('/'));
            if let Some(profile) = who.and_then(|who| self.profiles.get(who)) {
                crate::patience::own(run, profile);
            }
        }
        *self.chosen.lock().map_err(lost)? = Some(Chosen {
            step: step.clone(),
            book: seen.state.clone(),
            due,
            at,
            minds,
        });
        Ok(Some(Todo::Ask(step, runs)))
    }

    fn answer(&self, step: &Step, asked: Option<&[Asked<'_>]>) -> Result<Proposal, WorkerError> {
        let held = self.chosen.lock().map_err(lost)?;
        let Chosen {
            book,
            due,
            at,
            minds: asking,
            ..
        } = held
            .as_ref()
            .filter(|chosen| &chosen.step == step)
            .ok_or_else(|| lost(()))?;
        let life = &book.life;
        let daily = matches!(
            due,
            Due::Wake { .. } | Due::Rethink { .. } | Due::Sleep { .. }
        );
        let body = match (asked, daily) {
            (Some(asked), true) => day::read(&self.setting, life, due, asked)?,
            (Some(asked), false) => meet::read(&self.setting, life, due, asked)?,
            (None, true) => day::give_up(&self.setting, life, due),
            (None, false) => meet::give_up(&self.setting, life, due),
        };
        // Check the prose together so a quote split over two sources also counts.
        // A fallback has no new prose and must be able to finish the step.
        if asked.is_some() {
            let mut notes: Vec<_> = asking
                .remembered
                .iter()
                .flat_map(|(_, text)| text.lines())
                .collect();
            notes.extend(outside_words(life, due, &minds(&self.setting, life, due)).into_values());
            if !notes.is_empty() {
                let mut written =
                    serde_json::to_value(&body).map_err(|e| WorkerError(e.to_string()))?;
                omit_ledger_fields(&mut written);
                if memory::copied(&written, &notes, &[]) {
                    return Err(WorkerError(memory::REASON.into()));
                }
            }
        }
        // What they read stays with the step only: taking it back leaves their day as it was.
        self.proposal(&body, *at, vec![])
    }
}

/// Check new prose only. Keys, accepted agreements, the old step in a
/// rewording and scheduled attempts all come from existing records.
fn omit_ledger_fields(value: &mut Value) {
    match value {
        Value::Object(fields) => {
            if fields.get("plan").is_some_and(Value::is_string) {
                // A moved offer reuses its aim. Dated attempts take their text
                // from the plan, whose new wording is checked separately.
                fields.remove("aim");
                // A Worded move can confirm the old text verbatim. Only
                // exempt that field when it exactly matches the stored step.
                let unchanged = fields.get("move").and_then(Value::as_str) == Some("worded")
                    && fields.get("step").and_then(|step| step.get("what")) == fields.get("what");
                if fields.contains_key("with") || unchanged {
                    fields.remove("what");
                }
            }
            // Accepted offers come from turns that were checked. What was read from a guest's
            // words is new prose.
            if let Some(Value::Array(agreed)) = fields.get_mut("agreed") {
                agreed.retain(|offer| offer["basis"].is_object());
                if !agreed.is_empty() {
                    let read = Value::Array(std::mem::take(agreed));
                    fields.insert("read".into(), read);
                }
            }
            fields.retain(|key, _| {
                !matches!(
                    key.as_str(),
                    "kind"
                        | "agreed"
                        | "step"
                        | "agent"
                        | "agents"
                        | "meeting"
                        | "plan"
                        | "place"
                        | "matter"
                        | "with"
                        | "toward"
                        | "from"
                        | "sought_by"
                        | "joined"
                )
            });
            fields.values_mut().for_each(omit_ledger_fields);
        }
        Value::Array(items) => items.iter_mut().for_each(omit_ledger_fields),
        _ => {}
    }
}

/// The scene a step that asks belongs to: a whole talk, or one look at one's own day.
fn scene(space: &str, life: &Life, due: &Due) -> Scene {
    let (id, agents) = match (due, &life.meeting) {
        (Due::Turn { .. } | Due::Close { .. }, Some(running)) => (
            running.open.meeting.clone(),
            running.open.encounter.people().cloned().collect(),
        ),
        (Due::Chat { at, encounter }, _) => (meeting_id(*at, encounter), encounter.agents.to_vec()),
        (Due::Wake { agent, .. } | Due::Rethink { agent, .. } | Due::Sleep { agent, .. }, _) => {
            (due.key(), vec![agent.clone()])
        }
        _ => (due.key(), vec![]),
    };
    of(space, id, agents)
}

fn of(space: &str, id: String, agents: Vec<AgentId>) -> Scene {
    Scene {
        id,
        space: space.into(),
        reality: Reality::Fiction,
        agents,
    }
}

fn told(space: &str, ended: &Finished) -> Ended {
    // How someone speaks to another is told of a talk between two.
    let spoke = |(from, how): &(AgentId, String)| {
        let mut others = ended.agents.iter().filter(|id| *id != from);
        match (others.next(), others.next()) {
            (Some(toward), None) => Some(Spoke {
                from: from.clone(),
                toward: toward.clone(),
                how: how.clone(),
            }),
            _ => None,
        }
    };
    let took = |(agent, text): &(AgentId, String)| Took {
        agent: agent.clone(),
        text: text.clone(),
    };
    Ended {
        scene: of(space, ended.meeting.clone(), ended.agents.clone()),
        record: source(ended.record),
        what: ended.what.clone(),
        spoke: ended.spoke.iter().filter_map(spoke).collect(),
        took: ended.took.iter().map(took).collect(),
        held: ended.held,
    }
}

impl Ended {
    /// The end of a talk in a life as its record tells it, or `None` for any other record.
    /// Whoever keeps the voices can read back what it was told before a restart.
    #[must_use]
    pub fn of(record: &Record) -> Option<Self> {
        // A meeting that somebody planned.
        if let Some(planned) = crate::schedule::ended(record).ok()? {
            return Some(planned);
        }
        let body = super::body(record).ok()??;
        let held = matches!(body, Body::Close(_));
        let (meeting, what, sides, joined) = match body {
            Body::Close(close) => (close.meeting, close.what, close.sides, close.joined),
            Body::Chat(chat) => (chat.meeting, chat.what, vec![], vec![]),
            _ => return None,
        };
        let (a, b) = meeting.rsplit('/').next()?.split_once('+')?;
        let mut agents = vec![a.to_owned(), b.to_owned()];
        agents.extend(joined);
        let space = record.engine.strip_prefix(psys_outlets::stream::SPACE);
        Some(told(
            space.unwrap_or(VILLAGE),
            &Finished {
                agents,
                record: record.seq,
                what,
                took: (sides.iter())
                    .filter_map(|side| Some((side.agent.clone(), side.took.clone()?)))
                    .collect(),
                spoke: sides
                    .into_iter()
                    .filter_map(|side| Some((side.agent, side.spoke?)))
                    .collect(),
                held,
                meeting: meeting.clone(),
            },
        ))
    }
}

/// The characters whose own mind a step asks.
fn minds(setting: &Setting, life: &Life, due: &Due) -> Vec<AgentId> {
    match due {
        Due::Wake { agent, .. }
        | Due::Rethink { agent, .. }
        | Due::Sleep { agent, .. }
        | Due::Turn { agent, .. } => vec![agent.clone()],
        Due::Close { .. } => life
            .meeting
            .iter()
            .flat_map(|running| running.open.encounter.people().cloned())
            .filter(|id| setting.person(id).is_some_and(|p| !p.outside))
            .collect(),
        _ => Vec::new(),
    }
}

/// The lines a turn answers or an ending is made of. Withdrawing one while the step is out
/// refuses the commit. Afterwards the step stands without it.
fn said(life: &Life, due: &Due) -> Vec<SourceRef> {
    match (due, &life.meeting) {
        (Due::Turn { .. } | Due::Close { .. }, Some(running)) => {
            running.records.iter().map(|seq| source(*seq)).collect()
        }
        _ => Vec::new(),
    }
}

/// Check only words shown in this request. An unread post for another
/// morning or a letter to somebody else must not affect this step.
fn outside_words<'a>(life: &'a Life, due: &Due, minds: &[AgentId]) -> BTreeMap<Seq, &'a str> {
    let mut words = BTreeMap::new();
    let mut posts = match due {
        Due::Wake { agent, .. } => post::unread(life, agent),
        Due::Sleep { agent, .. } => post::posted(life, agent),
        _ => vec![],
    };
    for agent in minds {
        let mut shown = known::recent(life, agent);
        if let Due::Rethink { about, .. } = due {
            shown.extend(known::news(life, agent, about));
        }
        for k in shown {
            match k.how {
                How::Told { .. } => {
                    words.insert(k.seq, k.what.as_str());
                }
                How::Read { .. } => posts.push(k.event),
                _ => {}
            }
        }
    }
    for id in posts {
        if let Some(post) = life.posts.get(&id).filter(|p| p.source.is_some()) {
            words.insert(id, post.text.as_str());
        }
    }
    words
}

impl Worker for Living {
    fn name(&self) -> &str {
        &self.name
    }

    fn next<'a>(
        &'a self,
        owner: &'a Owner,
        now: At,
    ) -> BoxFuture<'a, Result<Option<Todo>, WorkerError>> {
        Box::pin(async move {
            self.owned(owner)?;
            self.choose(now, false).await
        })
    }

    fn wake_at<'a>(
        &'a self,
        owner: &'a Owner,
        now: At,
    ) -> BoxFuture<'a, Result<Option<At>, WorkerError>> {
        Box::pin(async move {
            self.owned(owner)?;
            let seen = self.read_book().await?;
            let life = &seen.state.life;
            let outside = self.outside(now, &seen.finished).await?;
            let meeting = meet::due(&self.setting, life);
            if let Some(at) = guest::leaves_at(&self.setting, life, meeting.as_ref()) {
                return Ok(Some(At(at.max(now.0.saturating_add(1)))));
            }
            Ok(clock::wake_at(&self.setting, life, meeting.as_ref(), &outside, now.0).map(At))
        })
    }

    fn read(&self, step: &Step, asked: &[Asked<'_>]) -> Result<Vec<Proposal>, WorkerError> {
        Ok(vec![self.answer(step, Some(asked))?])
    }

    /// Drops the older half of what the character has in mind.
    fn shorter(&self, _: &Step, asked: &Private) -> Option<Private> {
        fn halve(value: &mut Value) -> bool {
            match value {
                Value::Object(fields) => fields.iter_mut().any(|(name, value)| match value {
                    Value::Array(items) if name == "recent" && items.len() > 1 => {
                        items.drain(..items.len().div_ceil(2));
                        true
                    }
                    _ => halve(value),
                }),
                Value::Array(items) => items.iter_mut().any(halve),
                _ => false,
            }
        }
        let mut input: Value = serde_json::from_str(&asked.input).ok()?;
        halve(&mut input).then(|| Private {
            input: input.to_string(),
            ..asked.clone()
        })
    }

    fn give_up(&self, step: &Step) -> Vec<Proposal> {
        // Without the chosen step there is nothing true to record, and an
        // empty batch still finishes the key.
        self.answer(step, None).into_iter().collect()
    }
}

fn check(setting: &Setting) -> Result<(), WorkerError> {
    let refuse = |why: &str| Err(WorkerError(format!("invalid setting: {why}")));
    let sound = |id: &str| crate::schedule::valid_id(id) && !id.contains('#');
    let mut people = BTreeSet::new();
    let mut places = BTreeSet::new();
    if !setting
        .places
        .iter()
        .all(|p| sound(&p.id) && places.insert(p.id.as_str()))
    {
        return refuse("place id");
    }
    if !setting
        .cast
        .iter()
        .all(|c| sound(&c.id) && people.insert(c.id.as_str()))
    {
        return refuse("character id");
    }
    for c in &setting.cast {
        if !places.contains(c.home.as_str()) {
            let (id, home) = (&c.id, &c.home);
            return refuse(&format!(
                "{id:?} has the home {home:?}, which is not in places"
            ));
        }
        if c.wakes >= 1440 || c.sleeps >= 1440 || c.wakes == c.sleeps {
            return refuse(&format!("the hours of {:?}", c.id));
        }
    }
    let windows = setting.places.iter().flat_map(|p| &p.open);
    if windows
        .into_iter()
        .any(|(from, to)| *from >= 1440 || *to > 1440 || from == to)
    {
        return refuse("opening hours");
    }
    let known = |id: &String| people.contains(id.as_str());
    let ties = setting
        .ties
        .iter()
        .all(|t| known(&t.from) && known(&t.toward) && t.from != t.toward);
    let promises = setting.promises.iter().all(|p| {
        p.agents.len() > 1
            && p.agents.iter().all(known)
            && p.agents.iter().collect::<BTreeSet<_>>().len() == p.agents.len()
            && places.contains(p.next.place.as_str())
    });
    let roads = setting
        .travel_min
        .iter()
        .all(|(a, b, _)| places.contains(a.as_str()) && places.contains(b.as_str()));
    if !ties || !promises || !roads || !setting.seeds.iter().all(|s| known(&s.agent)) {
        return refuse("reference to someone or somewhere unknown");
    }
    if setting.rules.min_sleep_ms > 24 * 3_600_000 {
        return refuse("a night longer than a day");
    }
    if setting.rules.turns == 0 {
        return refuse("a meeting needs a turn");
    }
    Ok(())
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod arrival;

#[cfg(test)]
mod bridge;
