// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use psys_types::{Answer, At, Delivery, Message, MessageId, RunId};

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
        let found = turns(&items, through, &source);
        let score = |turn: Turn| (turn, dice.roll(1001) as f32 / 1000.0);
        let scored = Scored(found.into_iter().map(score).collect());
        let chars = dice.roll(5000);
        let notes = Scored(scored.0.clone()).notes(&items, through, chars, &source);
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
        let notes = scored.notes(&items, through, 20_000, &source);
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
    let found = turns(&items, 9, &source);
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
        role: Role::User,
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
            }),
            Entry::Placed(id),
        ]
    });
    let items = journal(events.collect());
    let kept = |scores: [f32; 3]| {
        let mut all = turns(&items, 9, &source);
        assert_eq!(all[1].seq, turn(3).seq);
        let size = quotation(&all[0]).text.chars().count();
        let scored = Scored(all.drain(..).zip(scores).collect());
        let notes = scored.notes(&items, 9, size, &source);
        notes[0].from[0].id.clone()
    };
    assert_eq!(kept([0.9, 0.1, 0.1]), "line/1/0");
    assert_eq!(kept([0.5, 0.5, 0.5]), "line/5/0");
    // 0.18 of age is worth about 0.22 of meaning.
    assert_eq!(kept([0.6, 0.1, 0.4]), "line/5/0");
    assert_eq!(kept([0.7, 0.1, 0.4]), "line/1/0");
}
