// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use psys_outlets::{
    At, Json,
    commit::{Claimed, Commit, Proposal, RecordReader, Step, StepKey},
    conduct::Initial,
    outlets::SourceRef,
};

use psys_world::{Spoke, space::Reality};
use serde_json::json;

/// The clock alone. Nothing is excluded.
pub(super) struct Plain;
impl Host for Plain {
    fn now(&self) -> At {
        At(1_000)
    }
    fn utc_offset_min(&self, _: At) -> Option<i32> {
        None
    }
    fn sleep(&self, _: u64) -> BoxFuture<'_, ()> {
        Box::pin(async {})
    }
}

fn scene(agents: &[&str]) -> Scene {
    Scene {
        id: "scene".into(),
        space: "village".into(),
        reality: Reality::Fiction,
        agents: agents.iter().map(|agent| (*agent).into()).collect(),
    }
}

/// Commits how `a` spoke to `b` by the end of a meeting. Old records call it a manner.
async fn close(seat: &dyn Commit, world: &Owner, at: u64, field: &str, how: &str) -> u64 {
    let mut side = json!({"agent":"a","told":[],"heard":[],"matters":[]});
    side[field] = json!(how);
    let body = json!({"v":2,"kind":"close","meeting":format!("meet/{at}/a+b"),"at":at,
        "until":at,"ending":"left","what":null,"agreed":[],"sides":[side]});
    let step = Step {
        engine: "world".into(),
        owner: world.clone(),
        key: StepKey(at.to_string()),
        basis: vec![],
        seen: None,
    };
    let Claimed::Yours(claim) = seat.claim(step, At(at), 100, 3).await.unwrap() else {
        panic!("expected a claim");
    };
    let proposal = Proposal {
        kind: "life_close".into(),
        at: At(at),
        body: Json(body.to_string()),
        made_from: vec![SourceRef {
            id: how.into(),
            revision: 1,
        }],
    };
    seat.commit(claim, vec![proposal]).await.unwrap();
    let rows = seat.read("world", world, 0, 100).await.unwrap();
    rows.last().unwrap().seq
}

fn person(perspective: &str, tone: &str, toward: &[(&str, &str)]) -> Person {
    Person {
        initial: Initial {
            personality: perspective.into(),
            tone: tone.into(),
            ..Initial::default()
        },
        toward: toward
            .iter()
            .map(|(other, text)| ((*other).into(), (*text).into()))
            .collect(),
    }
}

fn gardener() -> BTreeMap<String, Person> {
    let person = person("Gardener.", "Plain.", &[("b", "Old friends.")]);
    [("a".to_owned(), person)].into()
}

async fn of_a(voices: &Spoken) -> Voice {
    let read = voices.read(&scene(&["a", "b"])).await.unwrap();
    let [a] = read.try_into().unwrap();
    a
}

#[tokio::test]
async fn everyone_speaks_as_the_last_meeting_left_them_and_lachesis_keeps_it() {
    let dir = tempfile::tempdir().unwrap();
    let seat = Arc::new(crate::seat::open(dir.path().join("seat")).unwrap());
    seat.start("world").await.unwrap();
    let world = Owner::new("psyche", "local", "world").unwrap();
    let home = Owner::new("psyche", "local", "core").unwrap();
    let open = || Cast::bare(seat.clone(), &home).voices(gardener(), Some(world.clone()));
    let voices = open();
    let a = of_a(&voices).await;
    assert_eq!((&*a.perspective, &*a.tone), ("Gardener.", "Plain."));
    assert_eq!(a.toward["b"].closeness.as_deref(), Some("Old friends."));
    assert_eq!(a.toward["b"].spoke, None);
    let b = voices.read(&scene(&["b"])).await.unwrap();
    assert!(b.is_empty(), "nobody described b");

    // A record from before Lachesis heard of a talk, read by the next process.
    close(seat.as_ref(), &world, 1, "manner", "First names.").await;
    let voices = open();
    let spoke = async |voices: &Spoken| of_a(voices).await.toward["b"].spoke.clone();
    assert_eq!(spoke(&voices).await.as_deref(), Some("First names."));

    // The end of a scene is told once, and the next one hears of it.
    let seq = close(seat.as_ref(), &world, 2, "spoke", "Nicknames.").await;
    let ended = Ended {
        scene: scene(&["a", "b"]),
        record: SourceRef {
            id: format!("record:{seq}"),
            revision: 1,
        },
        what: None,
        spoke: vec![Spoke {
            from: "a".into(),
            toward: "b".into(),
            how: "Nicknames.".into(),
        }],
    };
    assert_eq!(spoke(&voices).await.as_deref(), Some("First names."));
    voices.ended(&ended).await.unwrap();
    voices.ended(&ended).await.unwrap();
    assert_eq!(spoke(&voices).await.as_deref(), Some("Nicknames."));
    // A restart finds both talks told already.
    assert_eq!(spoke(&open()).await.as_deref(), Some("Nicknames."));
    let relation = Owner::new("psyche", "local", "@relation:1:a:b").unwrap();
    let rows = seat.read("pieria", &relation, 0, 9).await.unwrap();
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().all(|row| {
        row.proposal.kind == "lachesis_address" && row.proposal.made_from.is_empty()
    }));
    // Toward nobody else, and b has a way of its own.
    let other = Owner::new("psyche", "local", "@relation:1:b:a").unwrap();
    assert!(seat.read("pieria", &other, 0, 9).await.unwrap().is_empty());

    // What a forgotten talk said is gone, and what it had replaced is back.
    seat.withdraw_source("Nicknames.").await.unwrap();
    assert_eq!(spoke(&voices).await.as_deref(), Some("First names."));
}

#[tokio::test]
async fn a_product_decides_who_its_agents_are_and_a_file_only_fills_in() {
    let dir = tempfile::tempdir().unwrap();
    let seat = Arc::new(crate::seat::open(dir.path().join("seat")).unwrap());
    let home = Owner::new("psyche", "local", "a").unwrap();
    let mut cast = Cast::bare(seat.clone(), &home);
    cast.declared = [("a".to_owned(), person("Keeps the harbor.", "", &[]))].into();
    assert!(cast.declares("a") && !cast.declares("b"));
    let mut seeds = gardener();
    seeds.insert("b".into(), person("Mends nets.", "", &[]));
    let voices = cast.voices(seeds, None);
    let read = voices.read(&scene(&["a", "b", "c"])).await.unwrap();
    let [a, b] = read.try_into().unwrap();
    assert_eq!((&*a.perspective, &*a.tone), ("Keeps the harbor.", "Plain."));
    assert_eq!(a.toward["b"].closeness.as_deref(), Some("Old friends."));
    assert_eq!(b.perspective, "Mends nets.");

    // Without Lachesis everyone stays where they start, and nothing is recorded.
    cast.parts = Parts::default();
    let voices = cast.voices(gardener(), None);
    let scene = scene(&["a", "b"]);
    let ended = Ended {
        scene: scene.clone(),
        record: SourceRef {
            id: "record:1".into(),
            revision: 1,
        },
        what: None,
        spoke: vec![Spoke {
            from: "a".into(),
            toward: "b".into(),
            how: "Nicknames.".into(),
        }],
    };
    voices.ended(&ended).await.unwrap();
    assert_eq!(of_a(&voices).await.toward["b"].spoke, None);
    let relation = Owner::new("psyche", "local", "@relation:1:a:b").unwrap();
    assert!(
        seat.read("pieria", &relation, 0, 9)
            .await
            .unwrap()
            .is_empty()
    );
}
