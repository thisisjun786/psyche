// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Optional local world in cradle.json. An array plans activities at fixed Unix
//! millisecond times. Append to it so that a restart reconstructs the same step
//! keys. An object describes characters who choose their own days.
use psyche_outlets::{At, Owner, commit::Commit};
use psyche_world::{
    Activity, Day, Meeting, Participant, Schedule, World,
    life::{
        Living,
        ledger::{Character as Villager, Place, Promise, Rules, Seed, Setting, Tie},
    },
};
use serde::Deserialize;
use std::{fs, io::ErrorKind, path::Path, sync::Arc};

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

pub(crate) enum Engine {
    Planned(Box<World>),
    Living(Box<Living>),
}

pub(crate) fn owner(person: &Owner) -> Owner {
    Owner::new(person.product(), person.person(), "world").expect("valid owner with fixed agent")
}

/// `None` means idle. The caller drives the returned worker under the returned
/// owner on the same seat, using the worker's engine name `world`.
pub(crate) fn worker(
    enabled: bool,
    home: &Path,
    owner: &Owner,
    seat: Arc<dyn Commit>,
    model: &str,
) -> Result<Option<(Owner, Engine)>, &'static str> {
    if !enabled {
        return Ok(None);
    }
    let bytes = match fs::read(home.join("cradle.json")) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err("cannot read cradle.json"),
    };
    let file: File = serde_json::from_slice(&bytes).map_err(|_| "invalid cradle.json")?;
    let world = self::owner(owner);
    let engine = match file {
        File::Planned(plan) if plan.is_empty() => return Ok(None),
        File::Planned(plan) => {
            let activities = plan
                .into_iter()
                .map(Plan::activity)
                .collect::<Result<_, _>>()?;
            let schedule =
                Schedule::new(world.clone(), activities).map_err(|_| "invalid Cradle schedule")?;
            Engine::Planned(Box::new(World::new(schedule, seat, model.to_owned())))
        }
        File::Living(village) => {
            let setting = Setting {
                owner: world.clone(),
                model: model.to_owned(),
                begin: village.begin,
                utc_offset_min: village.utc_offset_min,
                cast: village.cast,
                places: village.places,
                travel_min: village.travel_min,
                ties: village.ties,
                seeds: village.seeds,
                promises: village.promises,
                rules: Rules::default(),
            };
            let living = Living::new(setting, seat).map_err(|_| "invalid Cradle village")?;
            Engine::Living(Box::new(living))
        }
    };
    Ok(Some((world, engine)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use psyche_outlets::{
        commit::Claimed,
        run::{Todo, Urgency, Worker},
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
            worker(true, home, &crate::index::owner(), seat.clone(), "model")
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

    #[test]
    fn disabled_ignores_bad_input_and_missing_or_empty_is_idle() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let seat = Arc::new(FileSeat::open(home.join("seat")).unwrap());
        let load = |enabled| worker(enabled, home, &crate::index::owner(), seat.clone(), "model");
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
                worker(true, home, &caller, seat.clone(), "model")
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
            worker(true, home, &crate::index::owner(), seat.clone(), "model")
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
}
