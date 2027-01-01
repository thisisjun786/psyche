// SPDX-License-Identifier: AGPL-3.0-only
//! From words said in a project folder to what the agent does in the village and back out
//! of it, over the real journal, seat, Moirai and world.
use super::*;
use crate::{
    clotho::{Engine as World, Recollection, Shift, worker},
    live::Wall,
};
use psys_model::Clock as _;
use psys_types::{CallKind, CallProfile};
use psys_world::Memories;

const DAY: u64 = 86_400_000;
const MINUTE: u64 = 60_000;
const TEA: &str = "I prefer tea to coffee in the morning.";
const DREAM: &str = "I am learning to swim before the summer.";
const SHED: &str = "I use the password tulip-bulb for the shed.";

impl Bench {
    /// The person's memories as the village may see them, read now.
    async fn brought(&self, shift: Shift) -> Arc<Recollection> {
        let mind = self.engine(&self.folder("project_beta"));
        let memories = Recollection::new(mind, self.owner.clone(), shift);
        memories.refresh(&Cancel::default()).await;
        Arc::new(memories)
    }

    /// The agent and Bea wake up in the same room.
    fn village(&self, begin: u64) {
        let person = |id: &str| {
            json!({"id":id,"name":id,"character":"Keeps tide records.","voice":"Plain.",
                "home":"here","wakes":420,"sleeps":1380})
        };
        let file = json!({"begin":begin,"utc_offset_min":0,
            "cast":[person(self.owner.agent()), person("bea")],
            "places":[{"id":"here","name":"Here"}]});
        std::fs::write(self.dir.path().join("cradle.json"), file.to_string()).unwrap();
    }

    fn world(&self, memories: Option<Arc<Recollection>>) -> (Owner, impl Worker + use<>) {
        let light = CallProfile::new("light", "low");
        let home = self.dir.path();
        let shift = Shift::default();
        let cast = crate::pieria::people::Cast::bare(self.seat(), &self.owner);
        let opened = worker(home, &self.owner, self.seat(), &light, None, shift, &cast);
        let (owner, engine) = opened.unwrap().unwrap();
        let engine = engine
            .with_meetings(CallProfile::new("strong", "high"))
            .with_memories(memories);
        let World::Living(living) = engine else {
            panic!("expected a living village");
        };
        (owner, *living)
    }
}

async fn detail(memories: &Recollection, owner: &Owner, at: At) -> Option<String> {
    let memory = memories.recall(owner, at).await.unwrap();
    memory.map(|memory| {
        assert!(memory.detail.len() <= 512);
        assert_eq!(memory.sources.len(), memory.detail.lines().count());
        memory.detail
    })
}

#[tokio::test]
async fn the_village_gets_what_the_person_said_of_themselves_and_nothing_of_a_project() {
    let bench = Bench::new();
    let alpha = bench.folder("project_alpha");
    let before = Wall.now();
    let mut said = vec![FACT, SHED, HABIT, DREAM, TEA];
    let many: Vec<_> = (0..12)
        .map(|n| format!("I enjoy walk number {n} along the river when it is quiet there."))
        .collect();
    let lines = bench.talk(&alpha, "first", &said).await;
    bench.learn(&alpha).await;
    let now = Wall.now();
    let agent = &bench.owner;

    let memories = bench.brought(Shift::default()).await;
    let known = detail(&memories, agent, now).await.unwrap();
    assert_eq!(known.lines().count(), 2, "{known}");
    // A way of working is no small talk, so it stays out as well.
    assert!(known.contains(TEA) && known.contains(DREAM), "{known}");
    // Bea never met the person, and nobody knows a thing before it was said.
    let bea = Owner::new(agent.product(), agent.person(), "bea").unwrap();
    assert_eq!(detail(&memories, &bea, now).await, None);
    assert_eq!(detail(&memories, agent, At(before.0 - 1)).await, None);
    // A village a year ahead still counts the present as its own hour.
    let ahead = At(now.0 + 365 * DAY);
    let later = bench.brought(Shift::to(ahead, now)).await;
    assert_eq!(detail(&later, agent, ahead).await, Some(known));
    assert_eq!(detail(&later, agent, At(ahead.0 - DAY)).await, None);

    // However much there is, only whole statements within the limit go along.
    said = many.iter().map(String::as_str).collect();
    bench.talk(&alpha, "second", &said).await;
    bench.learn(&alpha).await;
    memories.refresh(&Cancel::default()).await;
    let full = detail(&memories, agent, Wall.now()).await.unwrap();
    assert!(full.len() > 256, "{full}");
    assert!(full.lines().all(|line| many.iter().any(|m| m == line)));

    // A forgotten statement is gone at the next look, before any new extraction.
    let memories = bench.brought(Shift::default()).await;
    assert!(memories.recall(agent, now).await.unwrap().is_some());
    bench.forget("first", &lines[3].source).await;
    memories.refresh(&Cancel::default()).await;
    let left = detail(&memories, agent, now).await.unwrap();
    assert_eq!(left, TEA);
    // An abandoned look leaves nothing behind that could be out of date.
    let gone = Cancel::default();
    gone.cancel();
    memories.refresh(&gone).await;
    assert_eq!(detail(&memories, agent, now).await, None);
}

#[tokio::test]
async fn a_talk_moves_the_agents_day_and_meeting_and_its_words_stay_out_of_the_village() {
    let bench = Bench::new();
    let alpha = bench.folder("project_alpha");
    let lines = bench.talk(&alpha, "first", &[FACT, SHED, DREAM]).await;
    bench.learn(&alpha).await;
    let begin = (Wall.now().0 / DAY + 1) * DAY;
    bench.village(begin);
    let seat = bench.seat();
    seat.start("world").await.unwrap();
    let agent = bench.owner.agent().to_owned();

    let mut asked = vec![];
    let mut spoke = 0;
    'day: for minute in [420, 480, 481] {
        let now = At(begin + minute * MINUTE);
        loop {
            // Every step opens the world again, as a restarted program does.
            let (owner, world) = bench.world(Some(bench.brought(Shift::default()).await));
            let Some(todo) = world.next(&owner, now).await.unwrap() else {
                break;
            };
            let (step, proposals) = match todo {
                Todo::Ready(step, proposals) => (step, proposals),
                Todo::Ask(step, runs) => {
                    let mut own = false;
                    for run in runs.iter() {
                        let mine = run.lane.0.ends_with(&format!("/{agent}"));
                        assert_eq!(run.input.contains(DREAM), mine, "{}", run.lane.0);
                        for never in ["4711", "tulip"] {
                            assert!(!run.input.contains(never), "{never}");
                        }
                        let meets = run.label != "life_day";
                        let (kind, model) = match meets {
                            true => (CallKind::WorldMeeting, "strong"),
                            false => (CallKind::World, "light"),
                        };
                        assert_eq!((run.call, run.model.as_str()), (Some(kind), model));
                        asked.push((run.label.clone(), mine));
                        own |= mine;
                    }
                    let answer = |text: &str| {
                        Json(
                            match runs.first.label.as_str() {
                                "life_day" => json!({"tries":[{"at":"08:00","until":"09:00",
                                "place":"here","what":text,"with":[]}],"plans":[],"comments":[]}),
                                _ => json!({"say":text,"does":null,"offer":null,"answer":null,
                                "mentions":[],"leaves":false}),
                            }
                            .to_string(),
                        )
                    };
                    let read = |text: &str| {
                        let answer = answer(text);
                        let run = &runs.first;
                        world.read(
                            &step,
                            &[Asked {
                                run,
                                answer: &answer,
                            }],
                        )
                    };
                    if own {
                        let refused = read(DREAM).unwrap_err();
                        assert!(refused.0.contains("copied private memory"), "{refused:?}");
                    }
                    if runs.first.label == "world_turn" {
                        spoke += 1;
                        if spoke > 2 {
                            break 'day;
                        }
                    }
                    let read = read("Holds their breath over a bowl of water.").unwrap();
                    (step, read)
                }
            };
            let Claimed::Yours(claim) = seat.claim(step, now, 100, 3).await.unwrap() else {
                panic!("expected a claim");
            };
            let written = seat.commit(claim, proposals).await.unwrap();
            assert!(matches!(written, Committed::Written(_)));
        }
    }
    for kind in ["life_day", "world_turn"] {
        for mine in [true, false] {
            assert!(asked.contains(&(kind.into(), mine)), "{kind} {mine}");
        }
    }
    let village = Owner::new(bench.owner.product(), bench.owner.person(), "world").unwrap();
    let records = seat.read("world", &village, 0, 100).await.unwrap();
    assert!(records.len() > 4);
    let written: String = records.iter().map(|r| r.proposal.body.0.as_str()).collect();
    assert!(written.contains("Holds their breath"));
    for private in ["learning to swim", "4711", "tulip"] {
        assert!(!written.contains(private), "{private}");
    }

    // Forgetting while a request is out refuses its answer, and the next one knows nothing.
    let now = At(begin + 482 * MINUTE);
    let mut step = None;
    for _ in 0..2 {
        let (owner, world) = bench.world(Some(bench.brought(Shift::default()).await));
        let Some(Todo::Ask(chosen, runs)) = world.next(&owner, now).await.unwrap() else {
            panic!("the talk goes on");
        };
        if runs.first.input.contains(DREAM) {
            step = Some((world, chosen));
            break;
        }
        let answer = Json(
            json!({"say":"Hello.","does":null,"offer":null,"answer":null,
            "mentions":[],"leaves":false})
            .to_string(),
        );
        let run = &runs.first;
        let read = world.read(
            &chosen,
            &[Asked {
                run,
                answer: &answer,
            }],
        );
        let Claimed::Yours(claim) = seat.claim(chosen, now, 100, 3).await.unwrap() else {
            panic!("expected a claim");
        };
        seat.commit(claim, read.unwrap()).await.unwrap();
    }
    let (world, step) = step.expect("the agent speaks every other turn");
    let Claimed::Yours(claim) = seat.claim(step.clone(), now, 100, 3).await.unwrap() else {
        panic!("expected a claim");
    };
    bench.forget("first", &lines[2].source).await;
    let refused = seat.commit(claim, world.give_up(&step)).await.unwrap();
    assert!(matches!(refused, Committed::Refused(_)), "{refused:?}");
    let (owner, world) = bench.world(Some(bench.brought(Shift::default()).await));
    let Some(Todo::Ask(_, runs)) = world.next(&owner, now).await.unwrap() else {
        panic!("the talk goes on without it");
    };
    assert!(!runs.first.input.contains(DREAM));
    assert!(!runs.first.instructions.contains("remembered is what"));
}
