// SPDX-License-Identifier: AGPL-3.0-only
//! The spaces this core attaches to Clotho. The village is described in cradle.json. An
//! array plans activities at fixed Unix millisecond times. Append to it so that a restart
//! reconstructs the same step keys. An object describes characters who choose their own days.
//! What the file says about how someone is counts only where the product does not declare
//! them, as the start that Lachesis gives them. Clotho itself never reads it.
use crate::pieria::people::Cast;
use psys_behavior::people::Person;
use psys_outlets::{
    At, BoxFuture, Owner,
    commit::{Commit, Proposal, Step},
    outlets::{Cx, Heard, HeardIn, Note, Plug, PlugError, Plugs, Required, SourceRef},
    run::{Asked, CallProfile, Private, Todo, Worker, WorkerError},
};
use psys_runtime::host::line::Rank;
use psys_world::{
    Activity, Day, Meeting, Participant, Schedule, World,
    life::{
        Living, News, VILLAGE,
        ledger::{Character as Villager, Outside, Place, Promise, Rules, Seed, Setting, Tie},
    },
    space::{Protocol, Reality, Space},
};
use serde::Deserialize;
use std::{collections::BTreeMap, fs, io::ErrorKind, path::Path, sync::Arc};

pub(crate) mod field;
pub(crate) mod issues;
pub(crate) mod later;
pub(crate) mod minutes;
pub(crate) mod opened;
mod remembered;
pub(crate) mod sieve;
pub(crate) mod spaces;
pub(crate) mod studio;
pub(crate) mod tending;
pub(crate) use remembered::{Fresh, Recollection};

/// Who goes first when several spaces want a model. A question in a room on real work comes from
/// a file of the person, so somebody waits for it. Nothing tells yet that a change is pressing.
pub(crate) fn rank(space: &Space) -> Rank {
    match (space.reality(), space.protocol()) {
        (Reality::Fiction, _) => Rank::Fiction,
        (Reality::Real, Protocol::Observe) => Rank::Everyday,
        // A question about a supposition comes from the same kind of file.
        (Reality::Hypothetical, Protocol::Observe) => Rank::Everyday,
        (Reality::Real | Reality::Hypothetical, _) => Rank::Asked,
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Character {
    agent_id: String,
    #[serde(default)]
    character: String,
    place: String,
    free: bool,
    #[serde(default)]
    stance: String,
}

/// Where everyone starts as the file has it. Someone described more than once is as the last
/// description says.
#[derive(Default)]
struct Starts(BTreeMap<String, Person>);

impl Starts {
    fn add(&mut self, agent: &str, character: String, voice: String) -> &mut Person {
        let person = self.0.entry(agent.into()).or_default();
        person.initial.personality = character;
        person.initial.tone = voice;
        person
    }
}

impl Character {
    /// Who takes part, and how they are toward `other`.
    fn participant(
        self,
        other: Option<&str>,
        cast: &Cast,
        people: &mut Starts,
    ) -> Result<Participant, String> {
        let unknown = self.character.trim().is_empty() && !cast.declares(&self.agent_id);
        if unknown || self.place.trim().is_empty() {
            return Err(format!(
                "cradle.json needs a character and a place for {:?}",
                self.agent_id
            ));
        }
        let person = people.add(&self.agent_id, self.character, String::new());
        match other {
            _ if self.stance.trim().is_empty() => {}
            Some(other) => {
                person.toward.insert(other.to_owned(), self.stance);
            }
            None => {
                let character = &mut person.initial.personality;
                *character = format!("{character}\n{}", self.stance).trim().into();
            }
        }
        Ok(Participant {
            agent_id: self.agent_id,
            place: self.place,
            free: self.free,
        })
    }
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Plan {
    Meet {
        at: u64,
        place: String,
        topic: String,
        participants: [Character; 2],
    },
    Day {
        name: String,
        agent: Character,
        slots: Vec<u64>,
        close: u64,
    },
}

impl Plan {
    fn activity(self, cast: &Cast, people: &mut Starts) -> Result<Activity, String> {
        Ok(match self {
            Self::Meet {
                at,
                place,
                topic,
                participants: [a, b],
            } => {
                let [first, second] = [a.agent_id.clone(), b.agent_id.clone()];
                Activity::Meet(Meeting {
                    at: At(at),
                    place,
                    topic,
                    participants: [
                        a.participant(Some(&second), cast, people)?,
                        b.participant(Some(&first), cast, people)?,
                    ],
                    basis: vec![],
                })
            }
            Self::Day {
                name,
                agent,
                slots,
                close,
            } => Activity::Journal(Day {
                name,
                agent: agent.participant(None, cast, people)?,
                slots: slots.into_iter().map(At).collect(),
                close: At(close),
                observations: vec![],
                basis: vec![],
            }),
        })
    }
}

/// Someone who lives in the village, with how they are when it begins.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Resident {
    #[serde(default)]
    character: String,
    #[serde(default)]
    voice: String,
    #[serde(flatten)]
    villager: Villager,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Bond {
    stance: String,
    #[serde(flatten)]
    tie: Tie,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Village {
    begin: u64,
    utc_offset_min: i32,
    cast: Vec<Resident>,
    places: Vec<Place>,
    #[serde(default)]
    travel_min: Vec<(String, String, u32)>,
    #[serde(default)]
    ties: Vec<Bond>,
    #[serde(default)]
    seeds: Vec<Seed>,
    #[serde(default)]
    promises: Vec<Promise>,
    /// The most turns one meeting takes.
    turns: Option<u32>,
}

enum File {
    Planned(Vec<Plan>),
    Living(Village),
}

impl File {
    fn read(home: &Path) -> Result<Option<Self>, String> {
        let bytes = match fs::read(home.join("cradle.json")) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(format!("cannot read cradle.json: {error}")),
        };
        // Each form is read by itself, because together they would only tell that neither fits.
        let list = bytes.iter().find(|byte| !byte.is_ascii_whitespace()) == Some(&b'[');
        let file = match list {
            true => serde_json::from_slice(&bytes).map(Self::Planned),
            false => serde_json::from_slice(&bytes).map(Self::Living),
        };
        file.map(Some)
            .map_err(|cause| format!("invalid cradle.json: {cause}"))
    }
}

impl Village {
    /// `space` is the one they live in, if it is not the village.
    fn start(
        self,
        owner: Owner,
        space: Option<&Space>,
        seat: Arc<dyn Commit>,
        profile: &CallProfile,
        cast: &Cast,
    ) -> Result<Living, String> {
        let file = space.map_or_else(
            || "cradle.json".to_owned(),
            |space| format!("spaces/{}.json", space.id()),
        );
        let mut rules = Rules::default();
        if let Some(turns) = self.turns {
            if !(2..=100).contains(&turns) {
                return Err(format!("{file} allows 2 to 100 turns"));
            }
            rules.turns = turns;
        }
        let mut people = Starts::default();
        for one in &self.cast {
            let id = &one.villager.id;
            if one.character.trim().is_empty() && !cast.declares(id) {
                return Err(format!(
                    "{file} needs a character for {id:?}, whom the product does not declare"
                ));
            }
            let person = people.add(id, one.character.clone(), one.voice.clone());
            let of = |bond: &&Bond| bond.tie.from == *id;
            let toward = self.ties.iter().filter(of);
            person.toward = toward
                .map(|bond| (bond.tie.toward.clone(), bond.stance.clone()))
                .collect();
        }
        let village = space.is_none().then(|| owner.clone());
        let voices = cast.voices(people.0, village);
        let setting = Setting {
            owner,
            profile: profile.clone(),
            begin: self.begin,
            utc_offset_min: self.utc_offset_min,
            cast: self.cast.into_iter().map(|one| one.villager).collect(),
            places: self.places,
            travel_min: self.travel_min,
            ties: self.ties.into_iter().map(|bond| bond.tie).collect(),
            seeds: self.seeds,
            promises: self.promises,
            rules,
        };
        let living = match space {
            Some(space) => Living::in_space(space, setting, seat),
            None => Living::new(setting, seat),
        };
        let living = living.map_err(|cause| format!("{file}: {}", cause.0))?;
        Ok(living.with_voices(Arc::new(voices)))
    }
}

/// The people of a space of their own, if its file describes some. A list holds the questions
/// for a room instead.
pub(crate) fn life(
    home: &Path,
    space: &Space,
    stream: &Owner,
    seat: Arc<dyn Commit>,
    profile: &CallProfile,
    cast: &Cast,
) -> Result<Option<Living>, String> {
    let bytes = match fs::read(crate::declared::question::path(home, space.id())) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("cannot read its file: {error}")),
    };
    if bytes.iter().find(|byte| !byte.is_ascii_whitespace()) != Some(&b'{') {
        return Ok(None);
    }
    let people: Village = serde_json::from_slice(&bytes).map_err(|cause| cause.to_string())?;
    let living = people.start(stream.clone(), Some(space), seat, profile, cast)?;
    Ok(Some(living))
}

/// The same for a story that somebody told in a conversation.
pub(crate) fn told(
    people: &serde_json::Value,
    space: &Space,
    stream: &Owner,
    seat: Arc<dyn Commit>,
    profile: &CallProfile,
    cast: &Cast,
) -> Result<Living, String> {
    let people = Village::deserialize(people).map_err(|cause| cause.to_string())?;
    people.start(stream.clone(), Some(space), seat, profile, cast)
}

pub(crate) enum Engine {
    Planned(Box<World>),
    Living(Box<Living>),
}

impl Engine {
    /// Meetings that are held go to a model of their own. Days and passing exchanges stay
    /// with the one the engine was opened with.
    pub(crate) fn with_meetings(self, profile: CallProfile) -> Self {
        match self {
            Self::Planned(world) => Self::Planned(Box::new(world.with_meetings(profile))),
            Self::Living(living) => Self::Living(Box::new(living.with_meetings(profile))),
        }
    }

    /// A planned world tells both sides of a meeting in one request, so only characters who
    /// live their own days, each asked alone, bring along what the person told them.
    pub(crate) fn with_memories(self, memories: Option<Arc<Recollection>>) -> Self {
        match (self, memories) {
            (Self::Living(living), Some(memories)) => {
                Self::Living(Box::new(living.with_memories(Arc::new(Fresh(memories)))))
            }
            (engine, _) => engine,
        }
    }
}

pub(crate) fn owner(person: &Owner) -> Owner {
    Owner::new(person.product(), person.person(), "world").expect("valid owner with fixed agent")
}

/// How far the world's clock is ahead of the computer's, in milliseconds. It moves World alone.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Shift(i64);

impl Shift {
    /// Makes it `at` in the world at `now` on this computer.
    pub(crate) fn to(at: At, now: At) -> Self {
        Self(at.0.cast_signed().saturating_sub(now.0.cast_signed()))
    }
    pub(crate) fn there(self, here: At) -> At {
        At(here.0.saturating_add_signed(self.0))
    }
    fn here(self, there: At) -> At {
        At(there.0.saturating_add_signed(self.0.saturating_neg()))
    }
}

/// A world that runs under a shifted clock. Its claims stay in the computer's time.
pub(crate) struct Shifted<W>(pub W, pub Shift);

impl<W: Worker> Worker for Shifted<W> {
    fn name(&self) -> &str {
        self.0.name()
    }
    fn next<'a>(
        &'a self,
        owner: &'a Owner,
        now: At,
    ) -> BoxFuture<'a, Result<Option<Todo>, WorkerError>> {
        self.0.next(owner, self.1.there(now))
    }
    fn wake_at<'a>(
        &'a self,
        owner: &'a Owner,
        now: At,
    ) -> BoxFuture<'a, Result<Option<At>, WorkerError>> {
        Box::pin(async move {
            let at = self.0.wake_at(owner, self.1.there(now)).await?;
            Ok(at.map(|at| self.1.here(at)))
        })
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

/// What the application's conversations tell World. The answers must be the
/// same after a restart.
pub(crate) trait Talks: Send + Sync {
    /// Notes this module left in any conversation with this character.
    fn told(&self) -> Result<Vec<Note>, String>;
    /// Whether the open conversation still shows a note of this module. A
    /// summary can take them away.
    fn shown(&self) -> Result<bool, String>;
    /// End times of exchanges that ran with World enabled, without their content.
    fn ended(&self) -> Result<Vec<(SourceRef, At)>, String>;
    fn talking(&self) -> Result<bool, String>;
}

/// One conversation is many exchanges. Those less than half an hour apart count
/// as one, named by the first. It is over once the quiet has lasted that long,
/// so a later exchange can never change one already told.
fn conversations(mut ended: Vec<(SourceRef, At)>, now: At) -> Vec<(SourceRef, At)> {
    const QUIET: u64 = 30 * 60_000;
    ended.sort_by(|a, b| (a.1, &a.0).cmp(&(b.1, &b.0)));
    let mut talks: Vec<(SourceRef, At)> = vec![];
    for (source, until) in ended {
        match talks.last_mut() {
            Some((_, last)) if until.0 - last.0 < QUIET => *last = until,
            _ => talks.push((source, until)),
        }
    }
    talks.retain(|(_, until)| until.0.saturating_add(QUIET) <= now.0);
    talks
}

struct Outlook {
    agent: String,
    talks: Arc<dyn Talks>,
    shift: Shift,
}

impl News for Outlook {
    fn items<'a>(&'a self, now: At) -> BoxFuture<'a, Result<Vec<Outside>, WorkerError>> {
        Box::pin(async move {
            let mut ended = self.talks.ended().map_err(WorkerError)?;
            for (_, at) in &mut ended {
                *at = self.shift.there(*at);
            }
            Ok(conversations(ended, now)
                .into_iter()
                .map(|(source, until)| Outside::Talked {
                    agent: self.agent.clone(),
                    source,
                    until: until.0,
                })
                .collect())
        })
    }
    fn try_talking(&self) -> Result<Vec<String>, WorkerError> {
        let busy = self.talks.talking().map_err(WorkerError)?;
        Ok(busy.then(|| self.agent.clone()).into_iter().collect())
    }
}

/// The day, as a session opened with it before [`HEARD`] carried it.
// Journals keep these names, so they stay as they were before Brand v1.1.
pub(crate) const TODAY: &str = "cradle.today";
pub(crate) const HEARD: &str = "cradle.heard";

/// Declare the character's plugs already registered here. The run stops when
/// one stays unavailable. They read what was delivered from the journal, so
/// they can be asked again and go first.
pub(crate) fn require(plugs: &mut Plugs) {
    // Unfinished runs in a journal are bound to this name.
    let required = Required::engine("Cradle").with_worker();
    if plugs.heard.iter().any(|plug| plug.name() == HEARD) {
        plugs.require(HEARD, required);
    }
}

/// One character's side of a conversation. It only reads the seat.
#[derive(Clone)]
pub(crate) struct Talk {
    living: Arc<Living>,
    agent: String,
    talks: Arc<dyn Talks>,
    shift: Shift,
}

impl Talk {
    /// `None` when the person is talking to nobody who lives in the village.
    pub(crate) fn new(
        home: &Path,
        owner: &Owner,
        seat: Arc<dyn Commit>,
        profile: &CallProfile,
        talks: Arc<dyn Talks>,
        cast: &Cast,
    ) -> Result<Option<Self>, String> {
        let agent = owner.agent().to_owned();
        let Some(File::Living(village)) = File::read(home)? else {
            return Ok(None);
        };
        if village
            .cast
            .iter()
            .all(|person| person.villager.id != agent)
        {
            return Ok(None);
        }
        let living = village.start(self::owner(owner), None, seat, profile, cast)?;
        Ok(Some(Self {
            living: Arc::new(living),
            agent,
            talks,
            shift: Shift::default(),
        }))
    }

    pub(crate) fn shifted(self, shift: Shift) -> Self {
        Self { shift, ..self }
    }
}

impl Plug<Heard> for Talk {
    fn name(&self) -> &str {
        HEARD
    }
    fn at<'a>(&'a self, _: &'a HeardIn, cx: &'a Cx) -> BoxFuture<'a, Result<Vec<Note>, PlugError>> {
        Box::pin(async {
            let told = self.talks.told().map_err(PlugError)?;
            let shown = self.talks.shown().map_err(PlugError)?;
            let mut sources: Vec<_> = told.iter().flat_map(|note| note.from.clone()).collect();
            let life = self.living.life().await.map_err(|e| PlugError(e.0))?;
            let now = self.shift.there(cx.now);
            // The day comes first, and gives the hour too.
            let day = (!shown)
                .then(|| self.living.today(&life, now, &self.agent))
                .flatten();
            sources.extend(day.iter().flat_map(|note| note.from.clone()));
            let news = self.living.tell(&life, now, &self.agent, &sources);
            let news = news.or_else(|| match day {
                Some(_) => None,
                None => self.living.later(&life, now, &self.agent, &told),
            });
            Ok(day
                .into_iter()
                .chain(news)
                .map(crate::note::background)
                .collect())
        })
    }
}

/// The village as the kernel holds it: always fiction, and its events stay when a source goes.
pub(crate) fn space() -> Space {
    let turns = Protocol::Turns {
        limit: Rules::default().turns,
    };
    Space::new(VILLAGE, Reality::Fiction, turns).expect("a valid space")
}

impl Engine {
    /// The models of single characters. The story of a plan is told by one model.
    pub fn with_profiles(
        self,
        profiles: BTreeMap<String, CallProfile>,
    ) -> Result<Self, WorkerError> {
        Ok(match self {
            Self::Living(living) => Self::Living(Box::new(living.with_profiles(profiles)?)),
            planned => planned,
        })
    }

    /// Lets the village run in this kernel, if it is on.
    pub fn attach(
        self,
        kernel: &mut psys_world::space::Kernel,
        space: Space,
        on: bool,
        owner: Owner,
        shift: Shift,
    ) -> Result<(), WorkerError> {
        match self {
            Self::Planned(world) => kernel.attach(space, on, owner, Shifted(*world, shift)),
            Self::Living(world) => kernel.attach(space, on, owner, Shifted(*world, shift)),
        }
    }
}

/// `None` means idle. The caller drives the returned worker under the returned
/// owner on the same seat, using the worker's engine name `world`.
pub(crate) fn worker(
    home: &Path,
    owner: &Owner,
    seat: Arc<dyn Commit>,
    profile: &CallProfile,
    talks: Option<Arc<dyn Talks>>,
    shift: Shift,
    cast: &Cast,
) -> Result<Option<(Owner, Engine)>, String> {
    let world = self::owner(owner);
    let engine = match File::read(home)? {
        None => return Ok(None),
        Some(File::Planned(plan)) if plan.is_empty() => return Ok(None),
        Some(File::Planned(plan)) => {
            let mut people = Starts::default();
            let activities = plan
                .into_iter()
                .map(|plan| plan.activity(cast, &mut people))
                .collect::<Result<_, _>>()?;
            let voices = cast.voices(people.0, Some(world.clone()));
            let schedule = Schedule::new(world.clone(), activities);
            let schedule = schedule.map_err(|cause| format!("cradle.json: {}", cause.0))?;
            let world = World::new(schedule, seat, profile.model.clone());
            let world = world.with_profile(profile.clone());
            Engine::Planned(Box::new(world.with_voices(Arc::new(voices))))
        }
        Some(File::Living(village)) => {
            let talks =
                talks.filter(|_| village.cast.iter().any(|p| p.villager.id == owner.agent()));
            let mut living = village.start(world.clone(), None, seat, profile, cast)?;
            if let Some(talks) = talks {
                let agent = owner.agent().to_owned();
                living = living.with_news(Arc::new(Outlook {
                    agent,
                    talks,
                    shift,
                }));
            }
            Engine::Living(Box::new(living))
        }
    };
    Ok(Some((world, engine)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use psys_outlets::{
        Cancel, Json,
        commit::Claimed,
        run::{Asked, Todo, Urgency, Worker},
    };
    use psys_runtime::drive::seat::FileSeat;
    use serde_json::json;
    use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

    #[test]
    fn what_the_person_asked_for_goes_before_everyday_work_and_that_before_fiction() {
        let of = |reality, protocol| rank(&Space::new("one", reality, protocol).unwrap());
        let ranks = [
            of(Reality::Real, Protocol::BlindRound),
            of(Reality::Real, Protocol::Observe),
            of(Reality::Fiction, Protocol::Observe),
        ];
        assert_eq!(ranks, [Rank::Asked, Rank::Everyday, Rank::Fiction]);
        assert!(ranks.is_sorted());
        assert_eq!(rank(&space()), Rank::Fiction, "the village");
    }

    fn profile() -> CallProfile {
        CallProfile {
            thinking: Some(Json(r#"{"type":"enabled","budget_tokens":2048}"#.into())),
            max_output: Some(3000),
            ..CallProfile::new("model", "medium")
        }
    }

    fn cast_of(seat: &Arc<FileSeat>) -> Cast {
        Cast::bare(seat.clone(), &crate::index::owner())
    }

    fn cast(id: &str) -> serde_json::Value {
        json!({"agent_id":id,"character":"test role","place":"here","free":true,"stance":""})
    }

    fn planned((owner, engine): (Owner, Engine)) -> (Owner, World) {
        match engine {
            Engine::Planned(world) => (owner, *world),
            Engine::Living(_) => panic!("an array is a plan"),
        }
    }

    fn village() -> serde_json::Value {
        let person = |id: &str| {
            json!({"id":id,"name":id,"character":"test role","voice":"plain",
                "home":"here","wakes":420,"sleeps":1380})
        };
        json!({"begin":0,"utc_offset_min":0,"cast":[person("a"), person("b")],
            "places":[{"id":"here","name":"Here"}]})
    }

    #[tokio::test]
    async fn an_object_starts_characters_who_choose_their_own_days() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let seat = Arc::new(FileSeat::open(home.join("seat")).unwrap());
        let load = |file: &serde_json::Value| {
            fs::write(home.join("cradle.json"), file.to_string()).unwrap();
            worker(
                home,
                &crate::index::owner(),
                seat.clone(),
                &profile(),
                None,
                Shift::default(),
                &cast_of(&seat),
            )
        };
        let Some((owner, Engine::Living(living))) = load(&village()).unwrap() else {
            panic!("expected a living village");
        };
        assert_eq!(owner.agent(), "world");
        seat.start(living.name()).await.unwrap();
        let waking = At(420 * 60_000);
        assert!(
            living
                .next(&owner, At(waking.0 - 1))
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(living.wake_at(&owner, At(0)).await.unwrap(), Some(waking));
        let Some(Todo::Ask(_, runs)) = living.next(&owner, waking).await.unwrap() else {
            panic!("expected a first morning");
        };
        assert_eq!(CallProfile::of(&runs.first), profile());
        assert_eq!(runs.first.call, Some(psys_types::CallKind::World));
        assert_eq!(runs.first.owner, owner);

        let mut unknown = village();
        unknown["cast"][0]["home"] = json!("nowhere");
        let why = |file: &serde_json::Value| load(file).err().expect("refused");
        assert_eq!(
            why(&unknown),
            r#"cradle.json: invalid setting: "a" has the home "nowhere", which is not in places"#
        );
        let mut misspelt = village();
        misspelt["promisses"] = json!([]);
        assert!(why(&misspelt).contains("unknown field `promisses`"));
        // Neither may a person or a tie have a field that nobody reads.
        let mut misspelt = village();
        misspelt["cast"][0]["wnats"] = json!([]);
        assert!(why(&misspelt).contains("`wnats`"), "{}", why(&misspelt));
        let mut tied = village();
        tied["ties"] = json!([{"from":"a","toward":"b","stance":"Old friends.","unsettled":null}]);
        assert!(load(&tied).unwrap().is_some());
        tied["ties"][0]["mood"] = json!("sour");
        assert!(why(&tied).contains("`mood`"), "{}", why(&tied));
    }

    #[tokio::test]
    async fn a_shifted_clock_moves_a_plan_too() {
        let dir = tempfile::tempdir().unwrap();
        let at = At(1_893_456_000_000);
        let plan = json!([{"kind":"meet","at":at.0,"place":"here","topic":"tea",
            "participants":[cast("a"),cast("b")]}]);
        fs::write(dir.path().join("cradle.json"), plan.to_string()).unwrap();
        let seat = Arc::new(FileSeat::open(dir.path().join("seat")).unwrap());
        let home = crate::index::owner();
        let shift = Shift::to(at, At(5000));
        let loaded = worker(
            dir.path(),
            &home,
            seat.clone(),
            &profile(),
            None,
            shift,
            &cast_of(&seat),
        );
        let (owner, world) = planned(loaded.unwrap().unwrap());
        seat.start("world").await.unwrap();
        let world = Shifted(world, shift);
        assert!(world.next(&owner, At(4999)).await.unwrap().is_none());
        assert_eq!(
            world.wake_at(&owner, At(4000)).await.unwrap(),
            Some(At(5000))
        );
        assert!(world.next(&owner, At(5000)).await.unwrap().is_some());
    }

    #[derive(Default)]
    struct Ledger(std::sync::Mutex<Vec<Note>>, AtomicBool);
    impl Talks for Ledger {
        fn told(&self) -> Result<Vec<Note>, String> {
            Ok(self.0.lock().unwrap().clone())
        }
        fn shown(&self) -> Result<bool, String> {
            Ok(!self.1.load(Relaxed) && !self.0.lock().unwrap().is_empty())
        }
        fn ended(&self) -> Result<Vec<(SourceRef, At)>, String> {
            let id = "talk/first".into();
            Ok(vec![(SourceRef { id, revision: 1 }, At(430 * 60_000))])
        }
        fn talking(&self) -> Result<bool, String> {
            Ok(true)
        }
    }

    #[tokio::test]
    async fn a_talk_hears_of_the_day_and_of_each_change_once() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let mut file = village();
        file["seeds"] = json!([{"agent":"a","day":0,"aim":"Map the garden."}]);
        fs::write(home.join("cradle.json"), file.to_string()).unwrap();
        let seat = Arc::new(FileSeat::open(home.join("seat")).unwrap());
        seat.start("world").await.unwrap();
        let person = |agent| Owner::new("psyche", "local", agent).unwrap();
        let talks = Arc::new(Ledger::default());
        let talk = |agent| {
            Talk::new(
                home,
                &person(agent),
                seat.clone(),
                &profile(),
                talks.clone(),
                &cast_of(&seat),
            )
            .unwrap()
        };
        assert!(talk("core").is_none(), "nobody of that name lives here");

        let load = worker(
            home,
            &person("a"),
            seat.clone(),
            &profile(),
            Some(talks.clone()),
            Shift::default(),
            &cast_of(&seat),
        );
        let Some((owner, Engine::Living(living))) = load.unwrap() else {
            panic!("expected a living village");
        };
        let mut kinds = vec![];
        for minute in [420, 430, 480] {
            let now = At(minute * 60_000);
            while let Some(todo) = living.next(&owner, now).await.unwrap() {
                let (step, proposals) = match todo {
                    Todo::Ready(step, proposals) => (step, proposals),
                    Todo::Ask(step, runs) => {
                        let plans = match step.key.0.as_str() {
                            "life/a/0/wake" => {
                                json!([{"move":"drop","plan":"seed#0","why":"It rained."}])
                            }
                            _ => json!([]),
                        };
                        let answer = Json(
                            json!({"tries":[{"at":"08:00","until":"09:00","place":"here",
                                "what":"Waters the roses.","with":[]}],
                                "plans":plans,"comments":[]})
                            .to_string(),
                        );
                        let asked = [Asked {
                            run: &runs.first,
                            answer: &answer,
                        }];
                        let read = living.read(&step, &asked).unwrap();
                        (step, read)
                    }
                };
                kinds.push(proposals[0].kind.clone());
                let Claimed::Yours(claim) = seat.claim(step, now, 100, 3).await.unwrap() else {
                    panic!("expected a claim");
                };
                seat.commit(claim, proposals).await.unwrap();
            }
        }
        // The two stand side by side, but one of them is talking with the person.
        assert_eq!(
            kinds,
            [
                "life_wake",
                "life_wake",
                "life_talked",
                "life_tick",
                "life_open"
            ]
        );

        let cx = Cx {
            utc_offset_min: None,
            now: At(0),
            deadline: At(1000),
            cancel: Cancel::default(),
        };
        let heard = HeardIn {
            owner: person("a"),
            session: "second".into(),
            words: "Good morning.".into(),
        };
        let a = talk("a").unwrap();
        let news = Plug::<Heard>::at(&a, &heard, &cx).await.unwrap();
        assert_eq!(news.len(), 2);
        assert!(news[0].text.contains("Waters the roses."));
        assert!(news[1].text.contains("Dropped: Map the garden. It rained."));
        talks.0.lock().unwrap().extend(news);
        let again = Plug::<Heard>::at(&talk("a").unwrap(), &heard, &cx).await;
        assert_eq!(again.unwrap(), [], "told twice");
        // The conversation goes on much later, long before the world gets there.
        let late = Cx {
            now: At(480 * 60_000 + 5 * 3_600_000),
            utc_offset_min: None,
            deadline: At(u64::MAX),
            cancel: Cancel::default(),
        };
        let hour = Plug::<Heard>::at(&a, &heard, &late).await.unwrap();
        assert!(
            hour[0]
                .text
                .contains("Now it is 1970-01-01 Thursday 13:00 there.")
        );
        // A summary took the day away. It comes back, but no old news does.
        talks.1.store(true, Relaxed);
        let reopened = Plug::<Heard>::at(&a, &heard, &late).await.unwrap();
        talks.1.store(false, Relaxed);
        assert_eq!(reopened.len(), 1);
        // Nothing was due since, so they are where they were.
        assert!(
            reopened[0]
                .text
                .contains("Now it is 1970-01-01 Thursday 13:00 there and you are at Here.")
        );
        talks.0.lock().unwrap().extend(hour);
        let again = Plug::<Heard>::at(&a, &heard, &late).await;
        assert_eq!(again.unwrap(), [], "the same hour twice");
        // Nobody else knows of a private aim.
        let b = Plug::<Heard>::at(&talk("b").unwrap(), &heard, &cx).await;
        assert_eq!(b.unwrap(), []);
    }

    #[test]
    fn exchanges_make_one_conversation_once_it_has_been_quiet() {
        let minute = |n: u64| At(n * 60_000);
        let run = |n: u64| {
            let id = format!("talk/{n}");
            (SourceRef { id, revision: 1 }, minute(n))
        };
        let told = |ended: &[u64], now| {
            conversations(ended.iter().map(|n| run(*n)).collect(), minute(now))
                .into_iter()
                .map(|(source, until)| (source.id, until.0 / 60_000))
                .collect::<Vec<_>>()
        };
        let runs = [40, 0, 20, 100];
        assert_eq!(told(&runs[..3], 69), []);
        let first = ("talk/0".to_owned(), 40);
        assert_eq!(told(&runs[..3], 70), std::slice::from_ref(&first));
        assert_eq!(told(&runs, 129), std::slice::from_ref(&first));
        assert_eq!(told(&runs, 130), [first, ("talk/100".to_owned(), 100)]);
        // Half an hour apart is already the next one.
        assert_eq!(told(&[0, 30], 60).len(), 2);
    }

    #[test]
    fn a_missing_or_empty_plan_is_idle_and_a_wrong_one_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let seat = Arc::new(FileSeat::open(home.join("seat")).unwrap());
        let load = || {
            worker(
                home,
                &crate::index::owner(),
                seat.clone(),
                &profile(),
                None,
                Shift::default(),
                &cast_of(&seat),
            )
        };
        assert!(load().unwrap().is_none());
        fs::write(home.join("cradle.json"), "[]").unwrap();
        assert!(load().unwrap().is_none());
        fs::write(home.join("cradle.json"), r#"[{"kind":"day"}]"#).unwrap();
        assert!(load().is_err());
    }

    #[tokio::test]
    async fn meeting_resumes_from_the_committed_open_under_the_world_owner() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let plan = json!([{
            "kind":"meet", "at":10, "place":"here", "topic":"test",
            "participants":[cast("b"), cast("a")]
        }]);
        fs::write(home.join("cradle.json"), plan.to_string()).unwrap();
        let seat = Arc::new(FileSeat::open(home.join("seat")).unwrap());
        let caller = crate::index::owner();
        let load = || {
            planned(
                worker(
                    home,
                    &caller,
                    seat.clone(),
                    &profile(),
                    None,
                    Shift::default(),
                    &cast_of(&seat),
                )
                .unwrap()
                .unwrap(),
            )
        };
        let (owner, world) = load();
        assert_eq!(owner.product(), caller.product());
        assert_eq!(owner.person(), caller.person());
        assert_eq!(owner.agent(), "world");
        seat.start(world.name()).await.unwrap();
        assert!(world.next(&owner, At(9)).await.unwrap().is_none());
        let Some(Todo::Ready(step, proposals)) = world.next(&owner, At(10)).await.unwrap() else {
            panic!("expected a meeting opening");
        };
        let [proposal] = proposals.as_slice() else {
            panic!("expected one meeting opening");
        };
        assert_eq!(proposal.kind, "world_open");
        let Claimed::Yours(claim) = seat.claim(step, At(10), 100, 3).await.unwrap() else {
            panic!("expected a claim");
        };
        seat.commit(claim, proposals).await.unwrap();
        let (owner, resumed) = load();
        let Some(Todo::Ask(step, runs)) = resumed.next(&owner, At(10)).await.unwrap() else {
            panic!("expected a private run");
        };
        assert_eq!(step.key.0, "meet/a+b@10/1");
        assert_eq!(runs.first.owner, owner);
        assert_eq!(CallProfile::of(&runs.first), profile());
        assert_eq!(runs.first.call, Some(psys_types::CallKind::World));
        assert_eq!(runs.first.urgency, Urgency::Idle);
    }

    #[tokio::test]
    async fn day_name_survives_reload_and_slots_must_precede_close() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let seat = Arc::new(FileSeat::open(home.join("seat")).unwrap());
        let load = |close: u64| {
            let plan = json!([{
                "kind":"day","name":"first watch","agent":cast("a"),"slots":[1],"close":close
            }]);
            fs::write(home.join("cradle.json"), plan.to_string()).unwrap();
            worker(
                home,
                &crate::index::owner(),
                seat.clone(),
                &profile(),
                None,
                Shift::default(),
                &cast_of(&seat),
            )
        };
        seat.start("world").await.unwrap();
        for _ in 0..2 {
            let (owner, world) = planned(load(2).unwrap().unwrap());
            let Some(Todo::Ask(step, _)) = world.next(&owner, At(1)).await.unwrap() else {
                panic!("expected the named day's first slot");
            };
            assert_eq!(step.key.0, "day/a/named/first watch/1");
        }
        assert!(load(1).err().unwrap().starts_with("cradle.json: "));
        assert!(load(0).err().unwrap().starts_with("cradle.json: "));
    }
}
