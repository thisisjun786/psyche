// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Optional local world in cradle.json. An array plans activities at fixed Unix
//! millisecond times. Append to it so that a restart reconstructs the same step
//! keys. An object describes characters who choose their own days.
use crate::listing::Posted;
use psyche_outlets::{
    At, BoxFuture, Owner,
    commit::Commit,
    outlets::{Cx, Heard, HeardIn, Note, Opening, OpeningIn, Plug, PlugError, SourceRef},
    posts::Posts,
    run::WorkerError,
};
use psyche_world::{
    Activity, Day, Meeting, Participant, Schedule, World,
    life::{
        Living, News,
        ledger::{Character as Villager, Outside, Place, Promise, Rules, Seed, Setting, Tie},
    },
};
use serde::Deserialize;
use std::{collections::BTreeMap, fs, io::ErrorKind, path::Path, sync::Arc};

mod note;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Character {
    agent_id: String,
    character: String,
    place: String,
    free: bool,
    stance: String,
}

impl Character {
    fn participant(self) -> Result<Participant, &'static str> {
        if self.character.trim().is_empty() || self.place.trim().is_empty() {
            return Err("cradle.json requires character and place");
        }
        Ok(Participant {
            agent_id: self.agent_id,
            character: self.character,
            place: self.place,
            free: self.free,
            stance: self.stance,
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
    fn activity(self) -> Result<Activity, &'static str> {
        Ok(match self {
            Self::Meet {
                at,
                place,
                topic,
                participants: [a, b],
            } => Activity::Meet(Meeting {
                at: At(at),
                place,
                topic,
                participants: [a.participant()?, b.participant()?],
                basis: vec![],
            }),
            Self::Day {
                name,
                agent,
                slots,
                close,
            } => Activity::Journal(Day {
                name,
                agent: agent.participant()?,
                slots: slots.into_iter().map(At).collect(),
                close: At(close),
                observations: vec![],
                basis: vec![],
            }),
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Village {
    begin: u64,
    utc_offset_min: i32,
    cast: Vec<Villager>,
    places: Vec<Place>,
    #[serde(default)]
    travel_min: Vec<(String, String, u32)>,
    #[serde(default)]
    ties: Vec<Tie>,
    #[serde(default)]
    seeds: Vec<Seed>,
    #[serde(default)]
    promises: Vec<Promise>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum File {
    Planned(Vec<Plan>),
    Living(Village),
}

impl File {
    fn read(home: &Path) -> Result<Option<Self>, &'static str> {
        let bytes = match fs::read(home.join("cradle.json")) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err("cannot read cradle.json"),
        };
        serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|_| "invalid cradle.json")
    }
}

impl Village {
    fn start(
        self,
        owner: Owner,
        seat: Arc<dyn Commit>,
        model: &str,
    ) -> Result<Living, &'static str> {
        let setting = Setting {
            owner,
            model: model.to_owned(),
            begin: self.begin,
            utc_offset_min: self.utc_offset_min,
            cast: self.cast,
            places: self.places,
            travel_min: self.travel_min,
            ties: self.ties,
            seeds: self.seeds,
            promises: self.promises,
            rules: Rules::default(),
        };
        Living::new(setting, seat).map_err(|_| "invalid Cradle village")
    }
}

pub(crate) enum Engine {
    Planned(Box<World>),
    Living(Box<Living>),
}

pub(crate) fn owner(person: &Owner) -> Owner {
    Owner::new(person.product(), person.person(), "world").expect("valid owner with fixed agent")
}

/// What the application's conversations tell World. The answers must be the
/// same after a restart.
pub(crate) trait Talks: Send + Sync {
    /// Notes this module left in any conversation with this character.
    fn told(&self) -> Result<Vec<Note>, String>;
    /// Every conversation that has ended, without its content.
    fn ended(&self) -> Result<Vec<(SourceRef, At)>, String>;
    fn talking(&self) -> bool;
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

#[derive(Default)]
struct Outlook {
    /// Only when the character the person talks to lives in the village.
    talks: Option<(String, Arc<dyn Talks>)>,
    posts: Option<Arc<dyn Posts>>,
}

impl News for Outlook {
    fn items<'a>(&'a self, now: At) -> BoxFuture<'a, Result<Vec<Outside>, WorkerError>> {
        Box::pin(async move {
            let mut items = vec![];
            if let Some((agent, talks)) = &self.talks {
                let ended = talks.ended().map_err(WorkerError)?;
                items.extend(
                    conversations(ended, now)
                        .into_iter()
                        .map(|(source, until)| Outside::Talked {
                            agent: agent.clone(),
                            source,
                            until: until.0,
                        }),
                );
            }
            if let Some(posts) = &self.posts {
                let posts = posts.posts().await;
                let posts = posts.map_err(|e| WorkerError(format!("cannot read posts: {e:?}")))?;
                items.extend(posts.into_iter().map(|post| Outside::Words {
                    source: post.source,
                    author: "person".into(),
                    to: vec![],
                    text: post.text,
                    at: post.at.0,
                }));
            }
            Ok(items)
        })
    }
    fn talking(&self) -> Vec<String> {
        self.talks
            .iter()
            .filter(|(_, talks)| talks.talking())
            .map(|(agent, _)| agent.clone())
            .collect()
    }
}

/// One character's side of a conversation. It only reads the seat.
#[derive(Clone)]
pub(crate) struct Talk {
    living: Arc<Living>,
    agent: String,
    talks: Arc<dyn Talks>,
}

impl Talk {
    /// `None` when the person is talking to nobody who lives in the village.
    pub(crate) fn new(
        home: &Path,
        owner: &Owner,
        seat: Arc<dyn Commit>,
        model: &str,
        talks: Arc<dyn Talks>,
    ) -> Result<Option<Self>, &'static str> {
        let agent = owner.agent().to_owned();
        let Some(File::Living(village)) = File::read(home)? else {
            return Ok(None);
        };
        if village.cast.iter().all(|person| person.id != agent) {
            return Ok(None);
        }
        let living = village.start(self::owner(owner), seat, model)?;
        Ok(Some(Self {
            living: Arc::new(living),
            agent,
            talks,
        }))
    }
}

impl Plug<Opening> for Talk {
    fn name(&self) -> &str {
        "cradle.today"
    }
    fn at<'a>(
        &'a self,
        _: &'a OpeningIn,
        _: &'a Cx,
    ) -> BoxFuture<'a, Result<Vec<Note>, PlugError>> {
        Box::pin(async {
            let life = self.living.life().await.map_err(|e| PlugError(e.0))?;
            let note = self.living.today(&life, &self.agent);
            Ok(note.map(note::background).into_iter().collect())
        })
    }
}

impl Plug<Heard> for Talk {
    fn name(&self) -> &str {
        "cradle.heard"
    }
    fn at<'a>(&'a self, _: &'a HeardIn, _: &'a Cx) -> BoxFuture<'a, Result<Vec<Note>, PlugError>> {
        Box::pin(async {
            let told = self.talks.told().map_err(PlugError)?;
            let told: Vec<_> = told.into_iter().flat_map(|note| note.from).collect();
            let life = self.living.life().await.map_err(|e| PlugError(e.0))?;
            let note = self.living.tell(&life, &self.agent, &told);
            Ok(note.map(note::background).into_iter().collect())
        })
    }
}

/// What stands on the timeline, oldest first: posts and the comments under them.
/// It reads the village without giving it any work, so no model is needed.
pub(crate) async fn timeline(
    home: &Path,
    person: &Owner,
    seat: Arc<dyn Commit>,
    posts: &dyn Posts,
) -> Result<Vec<Posted>, String> {
    let village = match File::read(home)? {
        Some(File::Living(village)) => Some(village),
        _ => None,
    };
    let (mut names, mut lived) = (BTreeMap::new(), BTreeMap::new());
    if let Some(village) = village {
        names.extend(village.cast.iter().map(|p| (p.id.clone(), p.name.clone())));
        let living = village.start(self::owner(person), seat, "")?;
        lived = living.life().await.map_err(|e| e.0)?.posts;
    }
    let name = |id: &String| names.get(id).unwrap_or(id).clone();
    let mut shown = vec![];
    let mut comments = BTreeMap::new();
    for post in lived.into_values() {
        let below = post.comments.iter();
        let below: Vec<_> = below
            .map(|(who, at, text)| (name(who), *at, text.clone()))
            .collect();
        match post.source {
            Some((source, _)) => {
                comments.insert(source, below);
            }
            None => shown.push(Posted {
                number: None,
                at: post.at,
                author: name(&post.author),
                text: post.text,
                comments: below,
            }),
        }
    }
    // Read last, so that nothing taken back in the meantime is shown.
    let own = posts.posts().await;
    for post in own.map_err(|e| format!("cannot read posts: {e:?}"))? {
        shown.push(Posted {
            number: Some(post.id),
            at: post.at.0,
            author: "you".into(),
            text: post.text,
            comments: comments.remove(&post.source.id).unwrap_or_default(),
        });
    }
    shown.sort_by_key(|post| (post.at, post.number));
    Ok(shown)
}

/// `None` means idle. The caller drives the returned worker under the returned
/// owner on the same seat, using the worker's engine name `world`.
pub(crate) fn worker(
    enabled: bool,
    home: &Path,
    owner: &Owner,
    seat: Arc<dyn Commit>,
    model: &str,
    talks: Option<Arc<dyn Talks>>,
    posts: Option<Arc<dyn Posts>>,
) -> Result<Option<(Owner, Engine)>, &'static str> {
    if !enabled {
        return Ok(None);
    }
    let world = self::owner(owner);
    let engine = match File::read(home)? {
        None => return Ok(None),
        Some(File::Planned(plan)) if plan.is_empty() => return Ok(None),
        Some(File::Planned(plan)) => {
            let activities = plan
                .into_iter()
                .map(Plan::activity)
                .collect::<Result<_, _>>()?;
            let schedule =
                Schedule::new(world.clone(), activities).map_err(|_| "invalid Cradle schedule")?;
            Engine::Planned(Box::new(World::new(schedule, seat, model.to_owned())))
        }
        Some(File::Living(village)) => {
            let talks = talks.filter(|_| village.cast.iter().any(|p| p.id == owner.agent()));
            let talks = talks.map(|talks| (owner.agent().to_owned(), talks));
            let living = village.start(world.clone(), seat, model)?;
            Engine::Living(Box::new(
                living.with_news(Arc::new(Outlook { talks, posts })),
            ))
        }
    };
    Ok(Some((world, engine)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use psyche_outlets::{
        Cancel, Json,
        commit::Claimed,
        run::{Asked, Todo, Urgency, Worker},
    };
    use psyche_runtime::drive::seat::FileSeat;
    use serde_json::json;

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
                true,
                home,
                &crate::index::owner(),
                seat.clone(),
                "model",
                None,
                None,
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
        assert_eq!(
            (runs.first.owner, runs.first.model),
            (owner, "model".into())
        );

        let mut unknown = village();
        unknown["cast"][0]["home"] = json!("nowhere");
        assert_eq!(load(&unknown).err(), Some("invalid Cradle village"));
        let mut misspelt = village();
        misspelt["promisses"] = json!([]);
        assert_eq!(load(&misspelt).err(), Some("invalid cradle.json"));
    }

    #[derive(Default)]
    struct Ledger(std::sync::Mutex<Vec<Note>>);
    impl Talks for Ledger {
        fn told(&self) -> Result<Vec<Note>, String> {
            Ok(self.0.lock().unwrap().clone())
        }
        fn ended(&self) -> Result<Vec<(SourceRef, At)>, String> {
            let id = "talk/first".into();
            Ok(vec![(SourceRef { id, revision: 1 }, At(430 * 60_000))])
        }
        fn talking(&self) -> bool {
            true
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
        let talk =
            |agent| Talk::new(home, &person(agent), seat.clone(), "model", talks.clone()).unwrap();
        assert!(talk("core").is_none(), "nobody of that name lives here");

        let load = worker(
            true,
            home,
            &person("a"),
            seat.clone(),
            "model",
            Some(talks.clone()),
            None,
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
        let opening = OpeningIn {
            owner: person("a"),
            session: "second".into(),
        };
        let heard = HeardIn {
            owner: person("a"),
            session: "second".into(),
            words: "Good morning.".into(),
        };
        let a = talk("a").unwrap();
        let today = Plug::<Opening>::at(&a, &opening, &cx).await.unwrap();
        assert!(today[0].text.contains("Waters the roses."));
        let news = Plug::<Heard>::at(&a, &heard, &cx).await.unwrap();
        assert!(news[0].text.contains("Dropped: Map the garden. It rained."));
        talks.0.lock().unwrap().extend(news);
        let again = Plug::<Heard>::at(&talk("a").unwrap(), &heard, &cx).await;
        assert_eq!(again.unwrap(), [], "told twice");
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
    fn disabled_ignores_bad_input_and_missing_or_empty_is_idle() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let seat = Arc::new(FileSeat::open(home.join("seat")).unwrap());
        let load = |enabled| {
            worker(
                enabled,
                home,
                &crate::index::owner(),
                seat.clone(),
                "model",
                None,
                None,
            )
        };
        assert!(load(true).unwrap().is_none());
        fs::write(home.join("cradle.json"), "[]").unwrap();
        assert!(load(true).unwrap().is_none());
        fs::write(home.join("cradle.json"), r#"[{"kind":"day"}]"#).unwrap();
        assert!(load(false).unwrap().is_none());
        assert!(load(true).is_err());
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
                worker(true, home, &caller, seat.clone(), "model", None, None)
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
        assert_eq!(runs.first.model, "model");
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
                true,
                home,
                &crate::index::owner(),
                seat.clone(),
                "model",
                None,
                None,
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
        assert_eq!(load(1).err(), Some("invalid Cradle schedule"));
        assert_eq!(load(0).err(), Some("invalid Cradle schedule"));
    }

    const HOUR: u64 = 3_600_000;

    /// Lives through everything due by `until`. Whoever reads a post says so under it.
    async fn live(seat: &Arc<FileSeat>, living: &Living, owner: &Owner, until: u64) {
        while let Some(todo) = living.next(owner, At(until)).await.unwrap() {
            let (step, proposals) = match todo {
                Todo::Ready(step, proposals) => (step, proposals),
                Todo::Ask(step, runs) => {
                    let input: serde_json::Value = serde_json::from_str(&runs.first.input).unwrap();
                    let posts = input["posts"].as_array().into_iter().flatten();
                    let comments: Vec<_> = posts
                        .map(|p| json!({"post":p["seq"],"text":"I saw it too."}))
                        .collect();
                    let plan =
                        json!({"move":"new","purpose":"Mend the private fence.","next":null});
                    let answer = if step.key.0.ends_with("/sleep") {
                        json!({"went":[],"summary":"Private thoughts.","post":"Fog again.",
                            "shifts":[],"matters":[]})
                    } else {
                        json!({"tries":[],"plans":[plan],"comments":comments})
                    };
                    let answer = Json(answer.to_string());
                    let asked = [Asked {
                        run: &runs.first,
                        answer: &answer,
                    }];
                    let read = living.read(&step, &asked).unwrap();
                    (step, read)
                }
            };
            let Claimed::Yours(claim) = seat.claim(step, At(until), 100, 3).await.unwrap() else {
                panic!("expected a claim");
            };
            seat.commit(claim, proposals).await.unwrap();
        }
    }

    #[tokio::test]
    async fn the_person_posts_a_character_answers_and_taking_it_back_leaves_their_day() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let person = Owner::new("psyche", "local", "core").unwrap();
        let seat = Arc::new(FileSeat::open(home.join("seat")).unwrap());
        seat.start("world").await.unwrap();
        let db = psyche_record::Sessions::at(home.join("sessions"));
        let posts = Arc::new(crate::timeline::Timeline::new(db, &person, seat.clone()));
        let unread = posts.post("Never mind.".into()).await.unwrap();
        let kept = posts.post("The lamp is lit.".into()).await.unwrap();
        // Everyone gets up an hour from now and goes to bed at the seventeenth.
        let begin = unread.at.0 / 60_000 * 60_000;
        let minute = |hours: u64| (begin + hours * HOUR) / 60_000 % 1440;
        let mut file = village();
        file["begin"] = json!(begin);
        for who in file["cast"].as_array_mut().unwrap() {
            (who["wakes"], who["sleeps"]) = (json!(minute(1)), json!(minute(17)));
            who["name"] = json!(who["id"].as_str().unwrap().to_uppercase());
        }
        fs::write(home.join("cradle.json"), file.to_string()).unwrap();
        let shown = async || {
            timeline(home, &person, seat.clone(), posts.as_ref())
                .await
                .unwrap()
        };
        let texts = |shown: &[Posted]| -> Vec<_> { shown.iter().map(|p| p.text.clone()).collect() };
        assert_eq!(texts(&shown().await), ["Never mind.", "The lamp is lit."]);
        posts.withdraw(unread.id).await.unwrap();

        let load = worker(
            true,
            home,
            &person,
            seat.clone(),
            "model",
            None,
            Some(posts.clone()),
        );
        let Some((owner, Engine::Living(living))) = load.unwrap() else {
            panic!("expected a living village");
        };
        live(&seat, &living, &owner, begin + HOUR).await;
        let [post] = &shown().await[..] else {
            panic!("a post taken back before anyone read it appeared")
        };
        assert_eq!((post.number, post.author.as_str()), (Some(kept.id), "you"));
        let said = |who: &str| (who.to_owned(), begin + HOUR, "I saw it too.".to_owned());
        assert_eq!(post.comments, [said("A"), said("B")]);

        live(&seat, &living, &owner, begin + 17 * HOUR).await;
        let night = shown().await;
        assert_eq!(
            texts(&night),
            ["The lamp is lit.", "Fog again.", "Fog again."]
        );
        assert_eq!((night[1].number, night[1].author.as_str()), (None, "A"));
        assert!(!format!("{night:?}").contains("rivate"));

        let plans = living.life().await.unwrap().plans;
        assert_eq!(plans.len(), 2);
        posts.withdraw(kept.id).await.unwrap();
        assert_eq!(texts(&shown().await), ["Fog again.", "Fog again."]);
        assert_eq!(living.life().await.unwrap().plans, plans);
    }
}
