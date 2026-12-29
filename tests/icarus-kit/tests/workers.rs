// SPDX-License-Identifier: AGPL-3.0-only
use psyche_cognition::moirai::Moirai;
use psyche_outlets::{
    At, BoxFuture, Owner, commit::Unsure, outlets::SourceRef, past::*, run::Worker,
};
use psyche_runtime::drive::{seat::FileSeat, worker_test::broken};
use psyche_world::{Activity, Day, Meeting, Participant, Schedule, World};
use std::sync::Arc;

const HOUR: u64 = 3_600_000;
const DAY: u64 = 24 * HOUR;
const MIDNIGHT: u64 = 20_800 * DAY;

struct Talk;

fn conversation(k: u64) -> Stretch {
    let source = |id| SourceRef { id, revision: 1 };
    let line = |i: u64, by, text: &str| Line {
        utc_offset_min: None,
        source: source(format!("line-{k}-{i}")),
        of: None,
        at: At(MIDNIGHT + k * HOUR + i),
        what: What::Said {
            by,
            text: text.into(),
        },
    };
    Stretch {
        source: source(format!("run/{k}")),
        session: format!("session-{k}"),
        lines: vec![
            line(1, By::Person, "Remember that the report is due Friday."),
            line(2, By::Agent, "Understood."),
            line(3, By::Person, "Actually, Thursday."),
        ],
    }
}

impl Past for Talk {
    fn ended<'a>(&'a self, _: &'a Owner) -> BoxFuture<'a, Result<Vec<(SourceRef, At)>, Unsure>> {
        Box::pin(async {
            Ok((1..=3)
                .map(|k| (conversation(k).source, At(MIDNIGHT + k * HOUR + 3)))
                .collect())
        })
    }

    fn stretch<'a>(
        &'a self,
        _: &'a Owner,
        source: &'a SourceRef,
    ) -> BoxFuture<'a, Result<Option<Stretch>, Unsure>> {
        Box::pin(async move { Ok((1..=3).map(conversation).find(|x| &x.source == source)) })
    }
}

#[tokio::test]
async fn moirai() {
    let dir = tempfile::tempdir().unwrap();
    let owner = Owner::new("trial", "person", "agent").unwrap();
    let make = |seat: Arc<FileSeat>| -> Box<dyn Worker> {
        Box::new(Moirai::new(seat, "test".into(), "low".into()).with_past(Arc::new(Talk)))
    };
    let (bad, asked) = broken(dir.path(), &make, &owner, At(MIDNIGHT + 2 * DAY), 60).await;
    assert!(bad.is_empty(), "{bad:?}");
    assert_eq!(asked, 9);
}

fn world_owner() -> Owner {
    Owner::new("trial", "person", "world").unwrap()
}

fn world(seat: Arc<FileSeat>) -> Box<dyn Worker> {
    let who = |id: &str| Participant {
        agent_id: id.into(),
        character: "Records tides.".into(),
        place: "pier".into(),
        free: true,
        stance: "curious".into(),
    };
    let plan = vec![
        Activity::Meet(Meeting {
            at: At(MIDNIGHT + 14 * HOUR),
            place: "pier".into(),
            topic: "Walk.".into(),
            participants: [who("reed"), who("kite")],
            basis: vec![],
        }),
        Activity::Journal(Day {
            name: "watch".into(),
            agent: who("reed"),
            slots: vec![At(MIDNIGHT + 10 * HOUR), At(MIDNIGHT + 18 * HOUR)],
            close: At(MIDNIGHT + 21 * HOUR),
            observations: vec![],
            basis: vec![],
        }),
    ];
    Box::new(World::new(
        Schedule::new(world_owner(), plan).unwrap(),
        seat,
        "test".into(),
    ))
}

#[tokio::test]
async fn cradle() {
    let dir = tempfile::tempdir().unwrap();
    let (bad, asked) = broken(
        dir.path(),
        &world,
        &world_owner(),
        At(MIDNIGHT + 21 * HOUR),
        60,
    )
    .await;
    assert!(bad.is_empty(), "{bad:?}");
    assert_eq!(asked, 3);
}
