// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use proptest::{collection::vec, prelude::*};
use psys_types::{Answer, At, Delivery, Message, MessageId, RunId};
use serde_json::json;

struct Dice(u64);
impl Dice {
    fn roll(&mut self, sides: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % sides as u64) as usize
    }

    fn words(&mut self) -> String {
        const PIECES: [&str; 7] = [
            "plain words ",
            "가나다",
            "\n",
            "👩‍👩‍👧‍👦",
            "e\u{301}",
            "\n\n",
            "x",
        ];
        let count = [3, 40, 600][self.roll(3)];
        (0..count).map(|_| PIECES[self.roll(7)]).collect()
    }
}

fn source(item: &Item, part: usize) -> SourceRef {
    SourceRef {
        id: format!("line/{}/{part}", item.seq),
        revision: item.revision,
    }
}

fn journal(events: Vec<Entry>) -> Vec<Item> {
    (1..)
        .zip(events)
        .map(|(seq, event)| Item {
            seq,
            revision: 1,
            at: At(0),
            run: RunId(1),
            event,
        })
        .collect()
}

/// A talk in which every turn has words, sometimes a recalled note, and an
/// answer in up to two parts.
fn talk(dice: &mut Dice) -> Vec<Item> {
    let mut events = Vec::new();
    for turn in 0..1 + dice.roll(12) {
        let id = MessageId(events.len() as u64 + 1);
        events.push(Entry::Words(Message {
            id,
            text: dice.words(),
            delivery: Delivery::Immediate,
            files: vec![],
            speaker: None,
        }));
        events.push(Entry::Placed(id));
        if dice.roll(3) == 0 {
            let note = Note {
                text: "A memory.".into(),
                from: vec![SourceRef {
                    id: format!("memory/{turn}"),
                    revision: 1,
                }],
                seen: Seen::ModelOnly,
            };
            events.push(Entry::Note("mind".into(), note));
        }
        events.push(Entry::Answer {
            request: turn as u64 + 1,
            attempt: 1,
            answer: Answer {
                blocks: (0..=dice.roll(2))
                    .map(|_| Block::Text(dice.words()))
                    .collect(),
                end: Some(Stop::Done),
                native_stop: None,
            },
        });
    }
    journal(events)
}

fn cut(through: u64) -> Shortened {
    Shortened {
        cut: through,
        summary: "Summary.".into(),
        from: vec![],
        notes: vec![],
        anchors: Default::default(),
        reason: String::new(),
        views: Default::default(),
        marked: true,
    }
}

#[test]
fn quotations_are_exact_fit_their_room_and_fall_with_any_of_their_sources() {
    let mut dice = Dice(0x2c1b_3c6d_a5a5_0f0f);
    let (mut quoted, mut fallen) = (0, 0);
    for _ in 0..300 {
        let mut items = talk(&mut dice);
        let through = 1 + dice.roll(items.len()) as u64;
        let found = turns(&items, through, &source, None);
        let score = |turn: Turn| (turn, dice.roll(1001) as f32 / 1000.0);
        let scored = Scored(found.into_iter().map(score).collect());
        let chars = dice.roll(5000);
        let notes = Scored(scored.0.clone()).notes(&items, through, chars, &source, None);
        let texts = items.iter().flat_map(|item| match &item.event {
            Entry::Words(message) => vec![message.text.clone()],
            Entry::Answer { answer, .. } => (answer.blocks.iter())
                .filter_map(|block| match block {
                    Block::Text(text) => Some(text.clone()),
                    _ => None,
                })
                .collect(),
            _ => vec![],
        });
        let texts: Vec<_> = texts.collect();
        let size: usize = notes.iter().map(|note| note.text.chars().count()).sum();
        assert!(size <= chars);
        for note in &notes {
            let (_, exact) = note.text.split_once('\n').unwrap();
            assert!(texts.iter().any(|text| text.contains(exact)));
            assert!(!note.from.is_empty());
        }
        // All of them pass the last gate as well.
        let mut summary = cut(through);
        crate::compact::keep_excerpts(&mut summary, notes.clone(), &items, chars);
        assert!(summary.notes.len() <= notes.len());
        quoted += notes.len();

        // Withdraw one source while the scores were on their way.
        let sources: Vec<_> = notes.iter().flat_map(|note| &note.from).collect();
        if sources.is_empty() {
            continue;
        }
        let gone = sources[dice.roll(sources.len())].clone();
        fallen += notes
            .iter()
            .filter(|note| note.from.contains(&gone))
            .count();
        let seq = items.len() as u64 + 1;
        items.push(Item {
            seq,
            event: Entry::Withdrawn {
                source: gone.clone(),
            },
            ..items[0].clone()
        });
        let notes = scored.notes(&items, through, 20_000, &source, None);
        assert!(notes.iter().all(|note| !note.from.contains(&gone)));
        // Even notes chosen before it cannot be recorded any more.
        crate::compact::keep_excerpts(&mut summary, notes, &items, 20_000);
        let mut late = cut(through);
        crate::compact::keep_excerpts(&mut late, summary.notes, &items, 20_000);
        assert!(late.notes.iter().all(|note| !note.from.contains(&gone)));
    }
    assert!(quoted > 300 && fallen > 100, "{quoted} {fallen}");
}

#[test]
fn an_answer_names_everything_its_turn_has_read() {
    let words = "Remember that the gate opens at nine.";
    let said = |text: &str| Entry::Answer {
        request: 1,
        attempt: 1,
        answer: Answer {
            blocks: vec![Block::Text(text.into())],
            end: Some(Stop::Done),
            native_stop: None,
        },
    };
    let message = |id| {
        Entry::Words(Message {
            id: MessageId(id),
            text: words.into(),
            delivery: Delivery::Immediate,
            files: vec![],
            speaker: None,
        })
    };
    let items = journal(vec![
        message(1),
        Entry::Placed(MessageId(1)),
        said("The gate opens at nine, I will remember."),
        message(4),
        Entry::Placed(MessageId(4)),
        said("Yes, still at nine, as you said before."),
        // Never placed, so the model has not seen it.
        message(7),
    ]);
    let ids = |turn: &Turn| turn.from.iter().map(|s| s.id.clone()).collect::<Vec<_>>();
    let found = turns(&items, 9, &source, None);
    let found: Vec<_> = found.iter().map(ids).collect();
    let expect = [
        &["line/1/0"][..],
        &["line/3/0", "line/1/0"],
        &["line/4/0"],
        &["line/6/0", "line/4/0"],
    ];
    assert_eq!(found, expect);
}

#[test]
fn meaning_counts_more_than_age() {
    let turn = |seq| Turn {
        seq,
        block: 0,
        range: 0..30,
        speaker: Speaker::Person,
        text: "w".repeat(30),
        from: vec![],
    };
    let events = (1..=3).flat_map(|id| {
        let id = MessageId(id * 2 - 1);
        let text = "w".repeat(30);
        let delivery = Delivery::Immediate;
        [
            Entry::Words(Message {
                id,
                text,
                delivery,
                files: vec![],
                speaker: None,
            }),
            Entry::Placed(id),
        ]
    });
    let items = journal(events.collect());
    let kept = |scores: [f32; 3]| {
        let mut all = turns(&items, 9, &source, None);
        assert_eq!(all[1].seq, turn(3).seq);
        let size = quotation(&all[0]).text.chars().count();
        let scored = Scored(all.drain(..).zip(scores).collect());
        let notes = scored.notes(&items, 9, size, &source, None);
        notes[0].from[0].id.clone()
    };
    assert_eq!(kept([0.9, 0.1, 0.1]), "line/1/0");
    assert_eq!(kept([0.5, 0.5, 0.5]), "line/5/0");
    // 0.18 of age is worth about 0.22 of meaning.
    assert_eq!(kept([0.6, 0.1, 0.4]), "line/5/0");
    assert_eq!(kept([0.7, 0.1, 0.4]), "line/1/0");
}

const RULE: &str = "The release always waits for the harbour master.";
const PLAN: &str = "The next step is to paint the old boat house.";
const LAST: &str = "Nobody has ordered the blue paint so far.";

/// An answer as a provider sends it: hidden thinking before, between and after
/// the words, and one message with two parts.
fn reasoned() -> Answer {
    let opaque = |raw: serde_json::Value| Block::Opaque {
        provider: psys_types::Format::Responses.name().into(),
        model: "m".into(),
        raw: psys_types::Json(raw.to_string()),
    };
    let hidden = || opaque(serde_json::json!({"type":"reasoning","summary":[]}));
    Answer {
        blocks: vec![
            hidden(),
            Block::Text(RULE.into()),
            hidden(),
            opaque(
                serde_json::json!({"type":"message","role":"assistant","content":[
                    {"type":"output_text","text":PLAN},
                    {"type":"output_text","text":LAST},
                ]}),
            ),
        ],
        end: Some(Stop::Done),
        native_stop: None,
    }
}

#[test]
fn a_quotation_counts_only_what_its_reader_could_see() {
    let items = journal(vec![Entry::Answer {
        request: 1,
        attempt: 1,
        answer: reasoned(),
    }]);
    let found: Vec<_> = turns(&items, 1, &source, None)
        .into_iter()
        .map(|turn| (turn.text, turn.from[0].id.clone()))
        .collect();
    let expect = [(RULE, "line/1/0"), (PLAN, "line/1/1"), (LAST, "line/1/2")];
    assert_eq!(found, expect.map(|(text, id)| (text.into(), id.to_owned())));
}

/// Withdraw `lost`, one of the `lines` of this answer, after a summary quoted
/// them all.
async fn withdraw_quoted(reply: Answer, lines: &[String], lost: &str) {
    use crate::live::events::equiv_tests::{key, opening};
    use psys_outlets::past::{Past, What};
    struct Deny;
    impl psys_permission::Rules for Deny {
        fn may(&self, _: &psys_types::SessionKey, _: &psys_types::Call, _: bool) -> Option<bool> {
            Some(false)
        }
    }
    let root = tempfile::tempdir().unwrap();
    let db = psys_session_journal::Sessions::at(root.path());
    let key = key("talk");
    let gate = psys_permission::Gate::new(Box::new(Deny));
    let store = db.create(&key).unwrap();
    let mut session = psys_session_journal::Session::open(key.clone(), RunId(1), &gate, store)
        .await
        .unwrap();
    let id = MessageId(1);
    let words = "Please write down what you know.".to_owned();
    for entry in [
        Entry::Opened(Box::new(opening(&key, "/work", vec![]))),
        Entry::Words(Message {
            id,
            text: words.clone(),
            delivery: Delivery::Immediate,
            files: vec![],
            speaker: None,
        }),
        Entry::Placed(id),
        Entry::Answer {
            request: 1,
            attempt: 1,
            answer: reply,
        },
        Entry::Ended {
            why: "done".into(),
            answer: None,
        },
    ] {
        session.record(entry).await.unwrap();
    }

    let (run, _) = db.ended(&key.owner).await.unwrap().remove(0);
    let stretch = db.stretch(&key.owner, &run).await.unwrap().unwrap();
    let line = |line: &psys_outlets::past::Line| match &line.what {
        What::Said { text, .. } if text == lost => Some(line.source.clone()),
        _ => None,
    };
    let gone = stretch.lines.iter().find_map(line).unwrap();

    let items = session.items().unwrap().to_vec();
    let through = items.last().unwrap().seq;
    let of = |item: &Item, part| session.line_source(item, part);
    let scored = Scored(
        turns(&items, through, &of, None)
            .into_iter()
            .map(|turn| (turn, 0.5))
            .collect(),
    );
    let mut summary = cut(through);
    summary.reason = "context full".into();
    summary.notes = scored.notes(&items, through, ROOM, &of, None);
    assert_eq!(summary.notes.len(), 1 + lines.len());
    session.record(Entry::Shortened(summary)).await.unwrap();

    let withdrawn = Entry::Withdrawn {
        source: gone.clone(),
    };
    session.record(withdrawn).await.unwrap();
    session.purge_withdrawals(&[gone]).await.unwrap();
    let notes = session
        .items()
        .unwrap()
        .iter()
        .find_map(|item| match &item.event {
            Entry::Shortened(summary) => Some(&summary.notes),
            _ => None,
        });
    let notes: String = notes.unwrap().iter().map(|note| &*note.text).collect();
    for text in lines {
        assert_eq!(notes.contains(text), text != lost, "{lost}: {notes}");
    }
    assert!(notes.contains(&words), "{notes}");
}

/// What a provider can put into an answer. `true` is a refusal, which a person
/// reads like any other words.
#[derive(Clone, Debug)]
enum Piece {
    Hidden,
    Words,
    Message(Vec<bool>),
}

fn pieces() -> impl Strategy<Value = Vec<Piece>> {
    let piece = prop_oneof![
        Just(Piece::Hidden),
        Just(Piece::Words),
        vec(any::<bool>(), 0..4).prop_map(Piece::Message),
    ];
    vec(piece, 1..7)
}

/// The answer, and its lines as a person reads them.
fn reply(pieces: &[Piece]) -> (Answer, Vec<String>) {
    let mut lines = Vec::new();
    let mut line = || {
        lines.push(format!(
            "Boat {:02} leaves before the tide turns.",
            lines.len()
        ));
        lines.last().unwrap().clone()
    };
    let opaque = |raw: serde_json::Value| Block::Opaque {
        provider: psys_types::Format::Responses.name().into(),
        model: "m".into(),
        raw: psys_types::Json(raw.to_string()),
    };
    let blocks = pieces.iter().map(|piece| match piece {
        Piece::Hidden => opaque(json!({"type":"reasoning","summary":[]})),
        Piece::Words => Block::Text(line()),
        Piece::Message(parts) => {
            let content: Vec<_> = parts
                .iter()
                .map(|refused| match refused {
                    true => json!({"type":"refusal","refusal":line()}),
                    false => json!({"type":"output_text","text":line()}),
                })
                .collect();
            opaque(json!({"type":"message","role":"assistant","content":content}))
        }
    });
    let answer = Answer {
        blocks: blocks.collect(),
        end: Some(Stop::Done),
        native_stop: None,
    };
    (answer, lines)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(128))]

    /// The sources come from the past that a memory reads, and the withdrawal
    /// goes through the journal, so both have to count the same way.
    #[test]
    fn withdrawing_a_line_takes_only_its_quotation_out_of_the_summary(
        pieces in pieces(), lost: prop::sample::Index,
    ) {
        let (answer, lines) = reply(&pieces);
        prop_assume!(!lines.is_empty());
        let run = tokio::runtime::Builder::new_current_thread().build().unwrap();
        run.block_on(withdraw_quoted(answer, &lines, &lines[lost.index(lines.len())]));
    }
}

#[test]
fn a_quotation_from_a_shared_chat_names_who_wrote_it() {
    let wrote = |id: u64, name: &str| {
        Entry::Words(Message {
            id: MessageId(id),
            text: "Never touch the release branch without asking me first. ".repeat(4),
            delivery: Delivery::Immediate,
            files: vec![],
            speaker: Some(psys_types::Speaker {
                name: name.into(),
                id: id.to_string(),
                owner: false,
            }),
        })
    };
    let items = journal(vec![
        wrote(1, "Mina"),
        Entry::Placed(MessageId(1)),
        wrote(3, "Jo"),
        Entry::Placed(MessageId(3)),
    ]);
    let found: Vec<_> = (turns(&items, 4, &source, None).iter())
        .map(|turn| quotation(turn).text.lines().next().unwrap().to_owned())
        .collect();
    assert_eq!(
        found,
        [
            "Mina (1) wrote earlier, word for word:",
            "Jo (3) wrote earlier, word for word:"
        ]
    );
}

/// Quotes what a tool says about a failure, as the host's own outline does.
struct Failures;
impl Outline for Failures {
    fn outline(&self, _: crate::Printed, _: Cancel) -> psys_outlets::BoxFuture<'_, crate::Shown> {
        panic!("nobody asks")
    }
    fn evidence(&self, (tool, _): (&str, &str), _: bool, text: &str) -> Vec<Range<usize>> {
        let lines = text.match_indices("error").filter(|_| tool == "shell");
        lines
            .map(|(at, _)| at..text[at..].find('\n').map_or(text.len(), |end| at + end))
            .collect()
    }
}

fn step(id: &str, tool: &str, how: How, text: &str) -> [Entry; 2] {
    let call = Block::Call {
        item_id: None,
        id: id.into(),
        tool: tool.into(),
        args: psys_types::Json("{}".into()),
    };
    [
        Entry::Answer {
            request: 1,
            attempt: 1,
            answer: Answer {
                blocks: vec![call],
                end: Some(Stop::Calls),
                native_stop: None,
            },
        },
        Entry::ToolResult {
            id: id.into(),
            view: 0..usize::MAX,
            text: text.into(),
            how,
            from: vec![],
            gaps: vec![],
            repeats: vec![],
            files: vec![],
        },
    ]
}

fn heard(id: u64, text: &str) -> [Entry; 2] {
    let id = MessageId(id);
    let words = Message {
        id,
        text: text.into(),
        delivery: Delivery::Immediate,
        files: vec![],
        speaker: None,
    };
    [Entry::Words(words), Entry::Placed(id)]
}

const ASKED: &str = "Please find out why the harbour build is red.";
const CAUSE: &str = "error[E0308]: the tide table expects a number here";

#[test]
fn failures_of_tools_and_reports_of_children_are_quoted_with_their_sources() {
    let report = "The leak is in pump.rs: the valve never closes after a retry.";
    let log = format!("building the harbour\n{CAUSE}\nall other parts are fine\n");
    let mut events = Vec::from(heard(1, ASKED));
    events.extend(step("first", "shell", How::Failed, &log));
    // The same failure again, a file, and an output nobody could confirm.
    events.extend(step("second", "shell", How::Done, &log));
    events.extend(step("file", "read", How::Done, &log));
    events.extend(step("lost", "shell", How::Unknown, &log));
    events.push(Entry::ChildSettled(psys_types::ChildSettled {
        call_id: "child".into(),
        how: ChildHow::Done,
        result: report.into(),
    }));
    let items = journal(events);
    let found = turns(&items, 99, &source, Some(&Failures));
    let found: Vec<_> = found
        .iter()
        .map(|turn| (turn.seq, turn.speaker.clone(), turn.text.as_str()))
        .collect();
    assert_eq!(
        found,
        [
            (1, Speaker::Person, ASKED),
            (6, Speaker::Tool("shell".into()), CAUSE),
            (11, Speaker::Child, report),
        ]
    );
    let all = turns(&items, 99, &source, Some(&Failures));
    let notes: Vec<_> = all.iter().map(quotation).collect();
    assert_eq!(
        notes[1].text,
        format!("The shell tool printed earlier, word for word:\n{CAUSE}")
    );
    assert!(
        notes[2]
            .text
            .starts_with("A child session reported earlier")
    );
    // A result names itself and what its turn had read.
    assert_eq!(notes[1].from[0].id, "line/6/0");
    assert!(notes[1].from.iter().any(|from| from.id == "line/1/0"));

    // All of them fall with the message that led to them.
    let mut gone = items.clone();
    gone.push(Item {
        seq: 12,
        event: Entry::Withdrawn {
            source: source(&items[0], 0),
        },
        ..items[0].clone()
    });
    let scored = Scored(all.into_iter().map(|turn| (turn, 1.0)).collect());
    let kept = Scored(scored.0.clone()).notes(&items, 99, 5000, &source, Some(&Failures));
    assert_eq!(kept.len(), 3);
    assert!(
        scored
            .notes(&gone, 99, 5000, &source, Some(&Failures))
            .is_empty()
    );
}

#[test]
fn results_never_take_the_room_of_what_was_said() {
    let mut events = Vec::from(heard(1, ASKED));
    for n in 0..200 {
        let log = format!("error {n}: {}\n", "the pump is wet ".repeat(40));
        events.extend(step(&format!("call {n}"), "shell", How::Failed, &log));
    }
    let items = journal(events);
    let mut all = turns(&items, 9999, &source, Some(&Failures));
    assert_eq!(all.len(), 201);
    newest(&mut all);
    // The request is the oldest and stays, as do the newest failures.
    assert_eq!(all[0].text, ASKED);
    assert!(all.last().unwrap().text.starts_with("error 199:"));
    let size = |turns: &[Turn]| turns.iter().map(|turn| turn.text.len()).sum::<usize>();
    assert!(all.len() < 201 && size(&all[1..]) <= MOST / RESULTS);

    // Even if each of them scores higher.
    let score = |turn: Turn| {
        let score = if turn.speaker.reports() { 1.0 } else { 0.1 };
        (turn, score)
    };
    let scored = Scored(all.into_iter().map(score).collect());
    let notes = scored.notes(&items, 9999, ROOM, &source, Some(&Failures));
    assert!(notes[0].text.ends_with(ASKED) && notes.len() > 1);
    let reported: usize = notes[1..].iter().map(|n| n.text.chars().count()).sum();
    assert!(reported <= ROOM / RESULTS, "{reported}");
}
