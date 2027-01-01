// SPDX-License-Identifier: AGPL-3.0-only
//! Journals and ledgers as they are, turned into steps.
use psys_corpus::{
    journal::{Session, episode_id, original, session_of},
    seat::Stream,
};
use psys_outlets::corpus::{Step, *};
use psys_types::*;

fn key(name: &str) -> SessionKey {
    SessionKey {
        owner: Owner::new("desk", "person", "agent").unwrap(),
        name: name.into(),
    }
}

fn line(item: &Item, part: usize) -> SourceRef {
    let session = r#"{"agent":"agent","name":"talk","person":"person","product":"desk"}"#;
    SourceRef {
        id: format!("line/{session}/{}/{part}", item.seq),
        revision: item.revision,
    }
}

fn items(events: Vec<Entry>) -> Vec<Item> {
    let numbered = (1..).zip(events);
    numbered
        .map(|(seq, event)| Item {
            seq,
            revision: 1,
            at: At(seq * 10),
            run: RunId(1),
            event,
        })
        .collect()
}

fn receipt(route: Option<&str>) -> Receipt {
    Receipt {
        rejected: false,
        request: 1,
        attempt: 1,
        model: "asked".into(),
        format: Format::Responses,
        sent_ms: 5,
        first_piece_ms: Some(6),
        ended_ms: 7,
        plain: Some(10),
        read: None,
        written: None,
        output: Some(3),
        actual_model: Some("answered".into()),
        account: None,
        front_len: 0,
        front: [0; 32],
        reset: None,
        miss_reason: None,
        cost_usd: None,
        http_status: None,
        retry_after_ms: None,
        route: route.map(str::to_owned),
    }
}

fn conversation() -> Vec<Item> {
    let act = Act {
        id: 1,
        rev: 1,
        kind: Kind::Outward,
    };
    items(vec![
        Entry::Words(Message {
            id: MessageId(1),
            delivery: Delivery::Immediate,
            text: "a secret plan".into(),
            files: Vec::new(),
            speaker: None,
        }),
        Entry::Used(Box::new(receipt(Some("codex")))),
        Entry::Answer {
            request: 1,
            attempt: 1,
            answer: Answer {
                blocks: vec![Block::Call {
                    item_id: None,
                    id: "c1".into(),
                    tool: "shell".into(),
                    args: Json("{}".into()),
                }],
                end: Some(Stop::Calls),
                native_stop: None,
            },
        },
        Entry::Question {
            why: QuestionWhy::Permission,
            id: QuestionId(1),
            call_id: "c1".into(),
            call: Call {
                act,
                tool: "shell".into(),
                args: "{}".into(),
            },
        },
        Entry::QuestionClosed {
            id: QuestionId(1),
            yes: true,
        },
        Entry::ToolResult {
            id: "c1".into(),
            text: "the secret output".into(),
            how: How::Failed,
            view: 0..0,
            from: Vec::new(),
            gaps: Vec::new(),
            repeats: Vec::new(),
            files: Vec::new(),
        },
        Entry::Retrying {
            after_ms: 100,
            reason: "busy".into(),
        },
        Entry::Used(Box::new(receipt(None))),
    ])
}

fn session<'a>(key: &'a SessionKey, items: &'a [Item]) -> Session<'a> {
    Session {
        seat: "journal",
        key,
        items,
        inherited: 0,
        parent: None,
        source: &line,
    }
}

#[test]
fn a_journal_becomes_steps_with_addresses_and_without_words() {
    let (key, items) = (key("talk"), conversation());
    let batch = session(&key, &items).pages(None, 100).next().unwrap();
    let steps = &batch.observations[0].steps;
    let kinds: Vec<_> = steps.iter().map(|step| step.kind).collect();
    use StepKind::*;
    assert_eq!(
        kinds,
        [Words, Model, Answer, Stage, Stage, Tool, Retry, Model]
    );
    assert!(!format!("{batch:?}").contains("secret"));
    let call = steps[1].call.as_ref().unwrap();
    assert_eq!((call.route(), call.model()), ("codex", "answered"));
    // A receipt from before the route was recorded says so.
    let old = steps[7].call.as_ref().unwrap();
    assert_eq!(old.route(), Called::UNRECORDED);
    assert_eq!(steps[5].outcome, Outcome::Failed);
    assert!(steps[5].body.0.contains(r#""tool":"shell""#));
    let Target::Original(Original::Session, source) = &steps[0].refs[0].target else {
        panic!("words without an address");
    };
    assert_eq!(
        session_of("journal", source.id.strip_prefix("journal/").unwrap()),
        Some(episode_id("journal", &key))
    );
    // The yes of the person is about the question before it.
    let yes = &batch.signals[0];
    assert_eq!(yes.reaction, Reaction::Accepted);
    assert_eq!(yes.step.as_ref(), Some(&steps[3].address));
}

#[test]
fn reading_goes_on_after_the_last_line_and_ends_up_the_same() {
    let (key, items) = (key("talk"), conversation());
    let talk = session(&key, &items);
    let whole = talk
        .pages(None, 100)
        .next()
        .unwrap()
        .observations
        .remove(0)
        .steps;
    let steps =
        |batch: psys_corpus::Batch| batch.observations.into_iter().flat_map(|seen| seen.steps);
    let pages: Vec<Vec<Step>> = talk.pages(None, 3).map(|b| steps(b).collect()).collect();
    assert!(pages.iter().all(|page| page.len() <= 3));
    assert_eq!(pages.concat(), whole);
    // So does one that starts again after each page.
    let mut parts: Vec<Step> = Vec::new();
    while let Some(next) = talk
        .pages(parts.last().map(|step| step.address.position), 3)
        .next()
    {
        parts.extend(steps(next));
    }
    assert_eq!(parts, whole);
}

#[test]
fn a_journal_tells_when_words_were_read_and_what_a_summary_left() {
    let mut events: Vec<_> = conversation().into_iter().map(|item| item.event).collect();
    events.truncate(3);
    events.insert(1, Entry::Placed(MessageId(1)));
    events.insert(2, Entry::Loop(events::Event::Ready { attempt: 1 }));
    events.push(Entry::Pending { id: "c1".into() });
    let note = Note {
        text: "a secret note".into(),
        from: Vec::new(),
        seen: Seen::Everyone,
    };
    events.push(Entry::Note("plug".into(), note.clone()));
    events.push(Entry::Shortened(Shortened {
        cut: 7,
        summary: "a secret summary".into(),
        views: Vec::new(),
        from: Vec::new(),
        reason: String::new(),
        marked: true,
        anchors: Anchors {
            open_calls: vec!["c1".into()],
            ..Anchors::default()
        },
        notes: vec![note],
    }));
    let (key, items) = (key("talk"), items(events));
    let batch = session(&key, &items).pages(None, 100).next().unwrap();
    let steps = &batch.observations[0].steps;
    let facts = |position: u64| -> serde_json::Value {
        let mut steps = steps.iter();
        let step = steps.find(|step| step.address.position == position);
        serde_json::from_str(&step.unwrap().body.0).unwrap()
    };
    assert_eq!(facts(1)["message"], 1);
    assert_eq!(
        facts(2),
        serde_json::json!({"stage": "placed", "message": 1})
    );
    assert_eq!(facts(6)["stage"], "pending");
    assert_eq!(facts(8)["kept"], serde_json::json!([5, 6]));
    let refs = steps.last().unwrap().refs.iter();
    let roles: Vec<_> = refs.map(|reference| &*reference.role).collect();
    assert_eq!(roles, ["summary", "note"]);
}

#[test]
fn lines_of_a_fork_stay_steps_of_the_first_conversation() {
    let (key, items) = (key("fork"), conversation());
    let fork = Session {
        inherited: 6,
        ..session(&key, &items)
    };
    let steps = fork
        .pages(None, 100)
        .next()
        .unwrap()
        .observations
        .remove(0)
        .steps;
    let positions: Vec<_> = steps.iter().map(|step| step.address.position).collect();
    assert_eq!(positions, [7, 8]);
    // Its answers say that something stands before them.
    let fork = Session {
        inherited: 1,
        ..session(&key, &items)
    };
    let batch = fork.pages(None, 100).next().unwrap();
    let steps = &batch.observations[0].steps;
    let answer = steps.iter().find(|step| step.kind == StepKind::Answer);
    assert!(answer.unwrap().body.0.contains(r#""inherited":1"#));
}

#[test]
fn a_delegated_task_has_the_root_of_its_conversation() {
    let (key, items) = (key("child"), conversation());
    let parent = Lineage::top("session/talk", Origin::Person);
    let child = Session {
        parent: Some(&parent),
        ..session(&key, &items)
    };
    let lineage = child.episode().unwrap().lineage;
    assert_eq!(
        (lineage.origin, &*lineage.root),
        (Origin::Agent, "session/talk")
    );
}

fn record(seq: u64, key: &str, kind: &str, made_from: Vec<SourceRef>) -> Record {
    Record {
        seq,
        engine: "moirai".into(),
        owner: self::key("talk").owner,
        key: StepKey(key.into()),
        proposal: Proposal {
            kind: kind.into(),
            at: At(1),
            body: Json(r#"{"text":"a secret memory"}"#.into()),
            made_from,
        },
    }
}

#[test]
fn silence_doubt_and_dropped_candidates_are_steps_too() {
    let owner = key("talk").owner;
    let stream = Stream {
        seat: "journal",
        engine: "moirai",
        owner: &owner,
    };
    let done = [(2, "a"), (3, "b"), (4, "c")].map(|(seq, key)| (seq, StepKey(key.into())));
    let records = [
        record(1, "a", "mind_claim", Vec::new()),
        record(2, "a", "mind_left_out", Vec::new()),
        record(4, "c", "mind_doubt", Vec::new()),
    ];
    let batch = stream.finished(&done, &records, At(9));
    let steps: Vec<_> = batch
        .observations
        .iter()
        .flat_map(|seen| &seen.steps)
        .collect();
    let seen: Vec<_> = steps
        .iter()
        .map(|step| (step.address.position, step.outcome))
        .collect();
    use Outcome::*;
    assert_eq!(seen, [(1, Done), (2, Dismissed), (3, Silent), (4, Unsure)]);
    // The next reading goes on after the end of a step, also where the last
    // record was withdrawn.
    let batch = stream.finished(&done[..1], &records[..1], At(9));
    let steps = &batch.observations[0].steps;
    let ends: Vec<_> = steps.iter().map(|s| (s.address.position, s.kind)).collect();
    assert_eq!(ends, [(1, StepKind::Decision), (2, StepKind::Stage)]);
    assert!(steps.iter().all(|step| step.module == Module::Atropos));
    assert!(!format!("{batch:?}").contains("secret"));
}

#[test]
fn a_correction_and_a_proof_are_signals() {
    let owner = key("talk").owner;
    let said = line(&conversation()[0], 0);
    let finished = |engine, kind, made_from| {
        let stream = Stream {
            seat: "journal",
            engine,
            owner: &owner,
        };
        let done = [(1, StepKey("goal/completed/1".into()))];
        let records = [record(1, "goal/completed/1", kind, made_from)];
        stream.finished(&done, &records, At(9))
    };
    let corrected = finished("pieria", "pieria_correction", vec![said]);
    assert_eq!(corrected.signals[0].reaction, Reaction::Corrected);
    assert_eq!(
        corrected.signals[0].episode,
        episode_id("journal", &key("talk"))
    );
    let proved = finished("completion", "completed", Vec::new());
    assert_eq!(proved.signals[0].reaction, Reaction::Verified);
    let episode = &proved.observations[0].episode;
    assert_eq!(episode.module, Module::Daedalus);
    assert_eq!(episode.lineage.job.as_deref(), Some("goal"));
}

#[test]
fn a_call_of_an_engine_belongs_to_the_step_it_was_made_for() {
    let owner = key("talk").owner;
    let stream = Stream {
        seat: "journal",
        engine: "space/garden",
        owner: &owner,
    };
    let asked = stream.asked("visit", 7, &receipt(Some("stencil")));
    let done = stream.finished(&[(1, StepKey("visit".into()))], &[], At(9));
    assert_eq!(asked.episode.id, done.observations[0].episode.id);
    assert_eq!(asked.steps[0].module, Module::Clotho);
    assert_eq!(asked.steps[0].call.as_ref().unwrap().route(), "stencil");
}

proptest::proptest! {
    #![proptest_config(proptest::prelude::ProptestConfig::with_cases(512))]

    /// A reading goes on after the highest number it has stored. So each step has
    /// to end there, whichever of its records were withdrawn, and a stop after any
    /// of them changes nothing.
    #[test]
    fn a_reading_that_stops_anywhere_finds_every_step_once(
        steps in proptest::collection::vec(
            (proptest::collection::vec(proptest::prelude::any::<bool>(), 1..5), 0u64..3), 1..8),
        cut in proptest::prelude::any::<proptest::sample::Index>(),
    ) {
        let owner = key("talk").owner;
        let stream = Stream { seat: "journal", engine: "moirai", owner: &owner };
        let (mut seq, mut done, mut records) = (0, Vec::new(), Vec::new());
        for (at, (stand, gap)) in steps.iter().enumerate() {
            seq += gap;
            let name = at.to_string();
            for stands in stand {
                seq += 1;
                if *stands {
                    records.push(record(seq, &name, "mind_claim", Vec::new()));
                }
            }
            done.push((seq, StepKey(name)));
        }
        let read = |after: u64, upto: usize| -> Vec<(String, Vec<Step>)> {
            let done: Vec<_> = done[..upto].iter().filter(|(last, _)| *last > after).cloned().collect();
            let last = done.last().map_or(0, |(last, _)| *last);
            let between = |r: &&Record| r.seq > after && r.seq <= last;
            let records: Vec<_> = records.iter().filter(between).cloned().collect();
            let batch = stream.finished(&done, &records, At(9));
            batch.observations.into_iter().map(|seen| (seen.episode.id, seen.steps)).collect()
        };
        let whole = read(0, done.len());
        for ((_, steps), (last, _)) in whole.iter().zip(&done) {
            proptest::prop_assert_eq!(steps.iter().map(|s| s.address.position).max(), Some(*last));
        }
        let mut parts = read(0, cut.index(done.len() + 1));
        let stored = parts.iter().flat_map(|(_, steps)| steps).map(|s| s.address.position).max();
        parts.extend(read(stored.unwrap_or(0), done.len()));
        proptest::prop_assert_eq!(parts, whole);
    }
}

#[test]
fn an_original_is_named_after_the_store_it_stands_in() {
    let sources = [
        ("line/{}/1/0", Original::Session),
        ("record:1", Original::Record),
        ("capture:1", Original::Capture),
        ("git:notes/tides.md/7@0a1b", Original::Git),
        ("slack:C1/2", Original::Ingest),
    ];
    for (id, store) in sources {
        let source = SourceRef {
            id: id.into(),
            revision: 3,
        };
        let here = SourceRef {
            id: format!("seat/{id}"),
            revision: 3,
        };
        assert_eq!(original(&source, "seat"), Target::Original(store, here));
        assert_eq!(Original::parse(store.name()), Some(store));
    }
    // What an engine made from a document in Git says so.
    let owner = Owner::new("desk", "person", "agent").unwrap();
    let stream = Stream {
        seat: "seat",
        engine: "moirai",
        owner: &owner,
    };
    let document = SourceRef {
        id: "git:notes/tides.md/7@0a1b".into(),
        revision: 1,
    };
    let records = [record(1, "learn/1", "mind_claim", vec![document])];
    let batch = stream.finished(&[(1, StepKey("learn/1".into()))], &records, At(5));
    let made_from = &batch.observations[0].steps[0].refs[1];
    assert!(matches!(
        &made_from.target,
        Target::Original(Original::Git, _)
    ));
}
