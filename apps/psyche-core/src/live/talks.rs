// SPDX-License-Identifier: AGPL-3.0-only
use super::{JournalTalks, Locked};
use crate::{clotho::Talks, hands, index};
use psys_outlets::commit::RecordReader;
use psys_outlets::{past::Past, store::Arrival};
use psys_session_journal::{Session, Sessions};
use psys_types::*;
use std::sync::Arc;

pub(crate) fn opening(key: &SessionKey) -> Entry {
    Entry::Opened(Box::new(Opening {
        affinity: key.clone(),
        format: Format::Messages,
        model: "test".into(),
        effort: String::new(),
        thinking: None,
        max_output: 100,
        lane: Lane("chat".into()),
        fixed: String::new(),
        tail: String::new(),
        tools: vec![],
        shape: None,
        parent: None,
        grant: ChildGrant {
            tools: vec![],
            folder: ".".into(),
            limits: Limits {
                turns: 2,
                retries: 1,
                deaths: 1,
                all_deaths: 1,
                ms: 1000,
            },
        },
    }))
}

fn words(id: u64) -> Entry {
    Entry::Words(Message {
        id: MessageId(id),
        delivery: Delivery::Immediate,
        text: "Where are the roses?".into(),
        files: vec![],
        speaker: None,
    })
}

fn end(why: &str) -> Entry {
    Entry::Ended {
        why: why.into(),
        answer: (why == "Answer").then(|| "In the garden.".into()),
    }
}

fn note(id: &str) -> Note {
    Note {
        text: "Watered the roses.".into(),
        from: vec![SourceRef {
            id: id.into(),
            revision: 2,
        }],
        seen: Seen::ModelOnly,
    }
}

const RESIDENT: Arrival = Arrival {
    world_required: Some(true),
    world_exchange: true,
};

async fn open(db: &Sessions, key: SessionKey, run: u64) -> (Session<Locked>, JournalTalks) {
    let store = if run == 1 {
        db.create(&key).unwrap()
    } else {
        db.resume(&key).unwrap()
    };
    let store = Locked::new(store, Default::default());
    let talks = JournalTalks {
        db: db.clone(),
        key: key.clone(),
        writer: Arc::downgrade(&store.file),
    };
    let mut session = Session::open(key.clone(), RunId(run), &hands::gate(), store)
        .await
        .unwrap()
        .with_arrival(RESIDENT);
    if run == 1 {
        session.record(opening(&key)).await.unwrap();
    }
    (session, talks)
}

#[tokio::test]
async fn notes_from_a_legacy_child_journal_were_not_told_to_the_person() {
    let dir = tempfile::tempdir().unwrap();
    let db = Sessions::at(dir.path());
    let parent = index::key("garden");
    let (_, talks) = open(&db, parent.clone(), 1).await;
    let key = index::key("task");
    let Entry::Opened(mut settings) = opening(&key) else {
        unreachable!()
    };
    settings.parent = Some(ChildFirst {
        parent,
        call_id: "review".into(),
        grant: settings.grant.clone(),
    });
    let file = db.create(&key).unwrap();
    let mut child = Session::open(key, RunId(1), &hands::gate(), file)
        .await
        .unwrap();
    child
        .record_batch(vec![
            Entry::Opened(settings),
            words(1),
            Entry::Note("cradle.heard".into(), note("record:1")),
            end("done"),
        ])
        .await
        .unwrap();
    assert!(talks.told().unwrap().is_empty());
}

#[tokio::test]
async fn only_an_answer_that_ended_its_turn_was_given() {
    let answer = |text: &str, stop| Entry::Answer {
        request: 1,
        attempt: 1,
        answer: Answer {
            blocks: vec![Block::Text(text.into())],
            end: Some(stop),
            native_stop: None,
        },
    };
    let text = "I'll remind you in 20 minutes.";
    for (stop, why, given) in [
        (Stop::Done, Some("Answer"), true),
        (Stop::CutOff, Some("Answer"), false),
        (Stop::CutOff, Some("ModelFailed"), false),
        (Stop::Done, Some("Stopped"), false),
        (Stop::Done, None, false),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let db = Sessions::at(dir.path());
        let key = index::key("garden");
        let (mut s, _) = open(&db, key.clone(), 1).await;
        let earlier = vec![
            words(1),
            answer("In the garden.", Stop::Done),
            end("Answer"),
        ];
        s.record_batch(earlier).await.unwrap();
        drop(s);
        let (mut s, _) = open(&db, key.clone(), 2).await;
        let mut batch = vec![words(2), answer(text, stop.clone())];
        batch.extend(why.map(end));
        s.record_batch(batch).await.unwrap();
        let talk = crate::pieria::host::Talk {
            db,
            exclusions: psys_kit::exclusions::Exclusions::open(dir.path(), &key.owner, &[])
                .unwrap(),
            key,
        };
        let said = talk.exchange().unwrap().map(|said| said.answer);
        assert_eq!(said, given.then(|| text.into()), "{stop:?} {why:?}");
    }
}

#[tokio::test]
async fn a_summary_takes_the_village_away_until_it_is_told_again() {
    let dir = tempfile::tempdir().unwrap();
    let db = Sessions::at(dir.path());
    let (mut s, talks) = open(&db, index::key("garden"), 1).await;
    assert!(!talks.shown().unwrap());
    let told = Entry::Note("cradle.heard".into(), note("record:1"));
    let batch = vec![words(1), told.clone(), end("Answer")];
    let cut = s.record_batch(batch).await.unwrap().last().unwrap().seq;
    assert!(talks.shown().unwrap());
    let summary = Entry::Shortened(Shortened {
        views: vec![],
        cut,
        summary: "They talked about roses.".into(),
        from: vec![],
        notes: vec![],
        anchors: Anchors::default(),
        reason: "test".into(),
        marked: true,
    });
    s.record_batch(vec![summary]).await.unwrap();
    assert!(!talks.shown().unwrap());
    s.record_batch(vec![words(2), told]).await.unwrap();
    assert!(talks.shown().unwrap());
}

#[tokio::test]
async fn original_exchanges_and_notes_survive_forks_and_damaged_neighbors() {
    let dir = tempfile::tempdir().unwrap();
    let db = Sessions::at(dir.path());
    let key = index::key("garden");
    let (mut s, talks) = open(&db, key.clone(), 1).await;
    let entries = s
        .record_batch_at(
            At(40),
            vec![
                Entry::Note("cradle.today".into(), note("record:1")),
                words(1),
                Entry::Note("moirai.heard".into(), note("memory")),
                end("Answer"),
            ],
        )
        .await
        .unwrap();
    drop(s);
    let fork = db
        .fork(&key, entries.last().unwrap().seq, "later")
        .await
        .unwrap();
    let (mut s, _) = open(&db, fork.clone(), 2).await;
    let last = s
        .record_batch_at(
            At(80),
            vec![
                words(2),
                Entry::Note("cradle.heard".into(), note("record:2")),
                end("Answer"),
            ],
        )
        .await
        .unwrap();
    drop(s);
    db.fork(&fork, last.last().unwrap().seq, "nested")
        .await
        .unwrap();
    let other = SessionKey {
        owner: Owner::new("psyche", "other", "core").unwrap(),
        name: key.name.clone(),
    };
    let (mut s, _) = open(&db, other, 1).await;
    s.record_batch(vec![
        words(1),
        Entry::Note("cradle.today".into(), note("other")),
        end("Answer"),
    ])
    .await
    .unwrap();
    drop(s);
    for owner in std::fs::read_dir(dir.path()).unwrap() {
        std::fs::write(owner.unwrap().path().join("s78.jsonl"), "broken\n").unwrap();
    }
    assert!(db.list(&key.owner).unwrap().iter().any(|s| s.damaged));
    assert_eq!(talks.told().unwrap(), [note("record:1"), note("record:2")]);
    let ended = talks.ended().unwrap();
    assert_eq!(ended.len(), 2);
    assert_eq!((ended[0].1, ended[1].1), (At(40), At(80)));
    assert_ne!(ended[0].0.id, ended[1].0.id);
}

async fn record_talks(home: &std::path::Path, talks: JournalTalks) -> Vec<String> {
    use crate::clotho::{Engine, worker};
    use psys_outlets::{
        commit::{Claimed, Commit, Committed},
        run::{Todo, Worker},
    };
    use psys_runtime::drive::seat::FileSeat;
    let village = serde_json::json!({
        "begin":0,"utc_offset_min":0,
        "cast":[{"id":"core","name":"Ari","character":"Gardener","voice":"plain",
                 "home":"here","wakes":420,"sleeps":1380}],
        "places":[{"id":"here","name":"Garden"}]
    });
    std::fs::write(home.join("cradle.json"), village.to_string()).unwrap();
    let seat = Arc::new(FileSeat::open(home.join("seat")).unwrap());
    seat.start("world").await.unwrap();
    let Some((owner, Engine::Living(world))) = worker(
        home,
        &index::owner(),
        seat.clone(),
        &psys_types::CallProfile::new("model", "low"),
        Some(Arc::new(talks)),
        crate::clotho::Shift::default(),
        &crate::pieria::people::Cast::bare(seat.clone(), &index::owner()),
    )
    .unwrap() else {
        panic!("expected a village");
    };
    // The exchange is quiet and the first wake is still hours away.
    let now = At(31 * 60_000);
    if let Some(todo) = world.next(&owner, now).await.unwrap() {
        let Todo::Ready(step, proposals) = todo else {
            panic!("talks require no model");
        };
        let Claimed::Yours(claim) = seat.claim(step, now, 100, 3).await.unwrap() else {
            panic!("a talk should be selected only once");
        };
        assert!(matches!(
            seat.commit(claim, proposals).await.unwrap(),
            Committed::Written(_)
        ));
    }
    assert!(world.next(&owner, now).await.unwrap().is_none());
    seat.read("world", &owner, 0, 10)
        .await
        .unwrap()
        .into_iter()
        .map(|r| r.proposal.kind)
        .collect()
}

#[tokio::test]
async fn off_exchanges_neither_create_nor_extend_a_village_visit() {
    let dir = tempfile::tempdir().unwrap();
    let db = Sessions::at(dir.path());
    let key = index::key("orchard");
    let (mut session, talks) = open(&db, key.clone(), 1).await;
    session
        .record_batch_at(At(20), vec![words(1), end("Answer")])
        .await
        .unwrap();
    drop(session);
    let original = talks.ended().unwrap();
    assert_eq!(original.len(), 1);
    let mut off = Session::open(
        key.clone(),
        RunId(2),
        &hands::gate(),
        db.resume(&key).unwrap(),
    )
    .await
    .unwrap();
    off.note("requires Moirai").await.unwrap();
    let Entry::Words(mut message) = words(2) else {
        unreachable!()
    };
    message.text = "requires Cradle".into();
    off.record(Entry::Words(message)).await.unwrap();
    let last = off.record_at(At(15 * 60_000), end("Answer")).await.unwrap();
    drop(off);
    db.fork(&key, last.seq, "copy").await.unwrap();
    let db = Sessions::at(dir.path());
    let (_, reopened) = open(&db, key.clone(), 3).await;
    assert_eq!(db.ended_exchanges(&key.owner).unwrap().len(), 2);
    assert_eq!(db.ended(&key.owner).await.unwrap().len(), 2);
    assert_eq!(reopened.ended().unwrap(), original);
    // At minute 31 only the enabled exchange has been quiet for half an hour.
    assert_eq!(record_talks(dir.path(), reopened).await, ["life_talked"]);
}

#[tokio::test]
async fn first_end_is_stable_after_late_result_withdrawal_and_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let db = Sessions::at(dir.path());
    let key = index::key("orchard");
    let (mut s, talks) = open(&db, key.clone(), 1).await;
    let said = s.record(words(1)).await.unwrap();
    let source = s.line_source(&said, 0);
    s.record_batch(vec![
        Entry::Answer {
            request: 1,
            attempt: 1,
            answer: Answer {
                blocks: vec![Block::Call {
                    id: "read".into(),
                    tool: "read".into(),
                    args: Json("{}".into()),
                    item_id: None,
                }],
                end: Some(Stop::Calls),
                native_stop: None,
            },
        },
        Entry::Question {
            why: QuestionWhy::Permission,
            id: QuestionId(1),
            call_id: "read".into(),
            call: Call {
                act: Act {
                    id: 0,
                    rev: 0,
                    kind: Kind::Read,
                },
                tool: "read".into(),
                args: "{}".into(),
            },
        },
        Entry::QuestionClosed {
            id: QuestionId(1),
            yes: true,
        },
        Entry::Pending { id: "read".into() },
    ])
    .await
    .unwrap();
    s.record_at(At(20), end("Answer")).await.unwrap();
    let before = talks.ended().unwrap();
    let past = db.ended(&key.owner).await.unwrap();
    assert_eq!(before.len(), 1);
    assert_eq!(before[0].0.id, past[0].0.id.replacen("run/", "talk/", 1));
    assert_eq!((before[0].0.revision, before[0].1), (1, At(20)));
    assert_eq!(record_talks(dir.path(), talks).await, ["life_talked"]);
    s.record_at(At(10), end("Stopped")).await.unwrap();
    drop(s);
    let (mut s, reopened) = open(&Sessions::at(dir.path()), key.clone(), 2).await;
    s.record(Entry::LateTool {
        id: "read".into(),
        text: "late".into(),
        view: 0..4,
        how: How::Done,
        from: vec![],
        gaps: Vec::new(),
        repeats: Vec::new(),
        files: Vec::new(),
    })
    .await
    .unwrap();
    assert_eq!(reopened.ended().unwrap(), before);
    s.record(Entry::Withdrawn { source }).await.unwrap();
    assert!(db.ended(&key.owner).await.unwrap()[0].0.revision > 1);
    assert_eq!(reopened.ended().unwrap(), before);
    drop(s);
    assert_eq!(record_talks(dir.path(), reopened).await, ["life_talked"]);
}

#[tokio::test]
async fn an_interrupted_worker_marker_cannot_opt_in_the_next_arrival() {
    let dir = tempfile::tempdir().unwrap();
    let db = Sessions::at(dir.path());
    let key = index::key("interrupted");
    // A live request can stop after saving its dependencies but before accepting words.
    let (mut session, talks) = open(&db, key.clone(), 1).await;
    session.note("requires Cradle").await.unwrap();
    drop(session);
    let store = Locked::new(db.resume(&key).unwrap(), Default::default());
    let mut off = Session::open(key, RunId(1), &hands::gate(), store)
        .await
        .unwrap();
    off.record_batch(vec![words(1), end("Answer")])
        .await
        .unwrap();
    assert!(talks.ended().unwrap().is_empty());
}

#[tokio::test]
async fn resuming_off_words_does_not_make_a_resident_busy() {
    let dir = tempfile::tempdir().unwrap();
    let db = Sessions::at(dir.path());
    let key = index::key("offline");
    let mut off = Session::open(
        key.clone(),
        RunId(1),
        &hands::gate(),
        db.create(&key).unwrap(),
    )
    .await
    .unwrap();
    off.record_batch(vec![opening(&key), words(1)])
        .await
        .unwrap();
    drop(off);
    let store = Locked::new(db.resume(&key).unwrap(), Default::default());
    let talks = JournalTalks {
        db: db.clone(),
        key: key.clone(),
        writer: Arc::downgrade(&store.file),
    };
    let mut resumed = Session::open(key.clone(), RunId(1), &hands::gate(), store)
        .await
        .unwrap()
        .with_arrival(RESIDENT);
    assert!(db.unfinished_exchange(&key).unwrap());
    assert!(!talks.talking().unwrap());
    resumed
        .record_batch(vec![words(2), end("Answer")])
        .await
        .unwrap();
    assert_eq!(db.ended_exchanges(&key.owner).unwrap().len(), 1);
    assert!(talks.ended().unwrap().is_empty());
}

#[tokio::test]
async fn talking_requires_a_live_writer_and_unfinished_words() {
    let dir = tempfile::tempdir().unwrap();
    let db = Sessions::at(dir.path());
    for why in ["Answer", "Stopped", "Interrupted", "Failed", "close"] {
        let (mut s, talks) = open(&db, index::key(why), 1).await;
        assert!(!talks.talking().unwrap());
        s.record(words(1)).await.unwrap();
        assert!(talks.talking().unwrap(), "{why}");
        if why != "close" {
            s.record(end(why)).await.unwrap();
            assert!(!talks.talking().unwrap(), "{why}");
        }
        drop(s);
        assert!(!talks.talking().unwrap(), "{why}");
    }
}

#[cfg(not(debug_assertions))]
#[tokio::test]
async fn measure_thousand_sessions() {
    let dir = tempfile::tempdir().unwrap();
    let db = Sessions::at(dir.path());
    for i in 0..1000 {
        let (mut s, _) = open(&db, index::key(&i.to_string()), 1).await;
        s.record_batch(vec![
            words(1),
            Entry::Placed(MessageId(1)),
            Entry::Note("cradle.heard".into(), note(&format!("record:{i}"))),
            end("Answer"),
        ])
        .await
        .unwrap();
    }
    let talks = JournalTalks {
        db,
        key: index::key("0"),
        writer: Default::default(),
    };
    for _ in 0..5 {
        let start = std::time::Instant::now();
        let ended = talks.ended().unwrap();
        let elapsed = start.elapsed();
        let start = std::time::Instant::now();
        let told = talks.told().unwrap();
        let delivery = start.elapsed();
        assert_eq!((ended.len(), told.len()), (1000, 1000));
        println!("1000 sessions: ended {elapsed:?}, told {delivery:?}");
    }
}
