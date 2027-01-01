// SPDX-License-Identifier: AGPL-3.0-only
//! Words that are said, withdrawn, refused and said again, in any order, with
//! the real sweep of the files.
use super::*;
use cases::check;
use psys_session_journal::WITHDRAWN;

const SAID: [&str; 3] = [
    "the vault opens with heliotrope",
    "\u{b0b4} \u{c5f4}\u{c1e0}\u{b294} \u{d654}\u{bd84} \u{c544}\u{b798}",
    "beat beat beat",
];

fn echo(text: &str) -> Entry {
    Entry::Answer {
        request: 9,
        attempt: 1,
        answer: Answer {
            blocks: vec![Block::Text(text.into())],
            end: Some(Stop::Done),
            native_stop: None,
        },
    }
}

#[test]
fn only_an_accepted_message_lets_withdrawn_words_be_used_again() {
    let run = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    check(150, |from| {
        let dir = Folder::new("restate");
        run.block_on(async {
            let db = Sessions::at(&dir.0);
            let mut s = start(&db).await;
            // Each message with its phrase, its source and whether it stands.
            let mut said: Vec<(usize, SourceRef, bool)> = vec![];
            let mut masked = [false; SAID.len()];
            for _ in 0..1 + from.pick(7) {
                let at = from.pick(SAID.len());
                let id = 100 + said.len() as u64;
                match from.pick(4) {
                    0 | 1 => {
                        let seq = say(&mut s, id, SAID[at]).await - 1;
                        let line = s.line_source(&s.items().unwrap()[seq as usize - 1], 0);
                        said.push((at, line, true));
                        masked[at] = false;
                    }
                    2 => {
                        let Some(id) = id.checked_sub(1).filter(|id| *id >= 100) else {
                            continue;
                        };
                        let copy = Entry::Words(Message {
                            id: MessageId(id),
                            delivery: Delivery::Immediate,
                            text: SAID[at].into(),
                            files: vec![],
                            speaker: None,
                        });
                        assert!(s.record(copy).await.is_err());
                    }
                    _ => {
                        let standing = said.iter().filter(|(.., stands)| *stands).count();
                        if standing == 0 {
                            continue;
                        }
                        let gone = from.pick(standing);
                        let gone = said.iter_mut().filter(|(.., stands)| *stands).nth(gone);
                        let (at, line, stands) = gone.unwrap();
                        (*stands, masked[*at]) = (false, true);
                        let source = line.clone();
                        s.record(Entry::Withdrawn {
                            source: source.clone(),
                        })
                        .await
                        .unwrap();
                        s.purge_withdrawals(&[source]).await.unwrap();
                    }
                }
                let live = s.record(echo(&SAID.join(" | "))).await.unwrap().event;
                let expected: Vec<_> = SAID
                    .iter()
                    .zip(masked)
                    .map(|(said, masked)| if masked { WITHDRAWN } else { said })
                    .collect();
                assert_eq!(live, echo(&expected.join(" | ")));
            }
            // A new process reads the same withdrawals from the file.
            let mut before = SAID.join(" | ");
            let mut after = before.clone();
            s.redact_copies(&mut before);
            drop(s);
            resume(&db, &key()).await.redact_copies(&mut after);
            assert_eq!(before, after);
        });
    });
}
