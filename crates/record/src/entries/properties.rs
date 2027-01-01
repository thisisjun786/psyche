// SPDX-License-Identifier: AGPL-3.0-only
//! A write that the journal refuses must leave the withdrawals as they were.
use super::*;
use crate::cases::check;
use psys_outlets::{
    BoxFuture,
    store::{Opened, Writer},
};
use psys_permission::{Gate, Rules};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

struct Deny;
impl Rules for Deny {
    fn may(&self, _: &SessionKey, _: &Call, _: bool) -> Option<bool> {
        Some(false)
    }
}

/// Keeps nothing, and can lose its disk.
#[derive(Default)]
struct Memory(AtomicBool);
impl Store for Memory {
    fn open<'a>(&'a self, key: SessionKey) -> BoxFuture<'a, Result<Opened, StoreError>> {
        Box::pin(async {
            Ok(Opened {
                writer: Writer::issue(key, 1),
                lines: vec![],
                torn: false,
            })
        })
    }
    fn append<'a>(
        &'a self,
        _: &'a mut Writer,
        after: u64,
        lines: &'a [Json],
    ) -> BoxFuture<'a, Result<u64, StoreError>> {
        Box::pin(async move {
            match self.0.load(Relaxed) {
                true => Err(StoreError::Unsure("no disk".into())),
                false => Ok(after + lines.len() as u64),
            }
        })
    }
}

fn key() -> SessionKey {
    SessionKey {
        owner: Owner::new("desk", "user", "agent").unwrap(),
        name: "talk".into(),
    }
}

fn opening() -> Entry {
    Entry::Opened(Box::new(Opening {
        affinity: key(),
        format: Format::Messages,
        model: "model".into(),
        effort: "low".into(),
        thinking: None,
        max_output: 10,
        lane: Lane("chat".into()),
        fixed: String::new(),
        tail: String::new(),
        tools: vec![],
        shape: None,
        grant: ChildGrant {
            folder: ".".into(),
            tools: vec![],
            limits: Limits {
                turns: 1,
                retries: 1,
                deaths: 1,
                all_deaths: 1,
                ms: 1,
            },
        },
        parent: None,
    }))
}

fn words(id: u64, text: &str) -> Entry {
    Entry::Words(Message {
        id: MessageId(id),
        delivery: Delivery::Immediate,
        text: text.into(),
        files: vec![],
        speaker: None,
    })
}

fn says(text: &str) -> Entry {
    Entry::Answer {
        request: 1,
        attempt: 1,
        answer: Answer {
            blocks: vec![Block::Text(text.into())],
            end: Some(Stop::Done),
            native_stop: None,
        },
    }
}

const SAID: [&str; 4] = [
    "the vault opens at dusk",
    "My PIN is 4821",
    "Use 1234-1234 today",
    "\u{b0b4} \u{c5f4}\u{c1e0}\u{b294} \u{d654}\u{bd84} \u{c544}\u{b798}",
];

/// What a reply may still repeat of each withdrawn message.
const QUOTED: [&str; 4] = [SAID[0], "4821", "1234-1234", SAID[3]];

#[test]
fn a_refused_write_never_lifts_a_withdrawal() {
    let run = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    check(3_000, |from| {
        run.block_on(async {
            let gate = Gate::new(Box::new(Deny));
            let store = Memory::default();
            let mut s = Session::open(key(), RunId(1), &gate, store).await.unwrap();
            s.record(opening()).await.unwrap();
            // As after a sweep of all four.
            let mut copies = Copies::default();
            SAID.iter().for_each(|said| copies.remember_message(said));
            s.erased.restate(copies);
            let mut masked = [true; 4];
            let mut next = 1;
            s.record(words(0, "hello")).await.unwrap();
            for _ in 0..1 + from.pick(8) {
                let at = from.pick(4);
                let said = words(next, SAID[at]);
                let copy = words(from.pick(next as usize) as u64, SAID[at]);
                let quote = says(QUOTED[at]);
                let nothing = Entry::Placed(MessageId(u64::MAX));
                let (batch, accepted) = match from.pick(7) {
                    0 => (vec![said], true),
                    // The reply in the same batch may use the words again.
                    1 => (vec![said, quote], true),
                    2 => (vec![copy], false),
                    3 => (vec![said, copy], false),
                    4 => (vec![said, quote, nothing], false),
                    5 => (vec![copy, quote], false),
                    _ => (vec![said, words(next, "again")], false),
                };
                let before = s.erased.copies().clone();
                let count = s.items.len();
                let written = s.record_batch(batch).await;
                assert_eq!(written.is_ok(), accepted, "{written:?}");
                if accepted {
                    masked[at] = false;
                    next += 1;
                    if let Some(Item { event, .. }) = written.unwrap().get(1) {
                        assert_eq!(*event, says(QUOTED[at]));
                    }
                } else {
                    assert_eq!(s.items.len(), count);
                    assert!(*s.erased.copies() == before, "a refusal changed the filter");
                }
                // Whoever repeats one now loses it, unless it was said again.
                for (quoted, masked) in QUOTED.iter().zip(masked) {
                    let mut reply = format!("It was {quoted}.");
                    s.redact_copies(&mut reply);
                    assert_eq!(!reply.contains(quoted), masked, "{reply}");
                }
            }
            // The disk fails, so nobody knows whether the message was saved.
            let before = s.erased.copies().clone();
            s.store.0.store(true, Relaxed);
            let lost = s.record(words(next, SAID[from.pick(4)])).await;
            assert!(lost.is_err() && *s.erased.copies() == before);
        });
    });
}
