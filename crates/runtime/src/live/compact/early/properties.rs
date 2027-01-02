// SPDX-License-Identifier: AGPL-3.0-only
//! A summary prepared beside the conversation, with messages, notes and
//! withdrawals between any two of its steps. The summary here repeats all that
//! it read, which is the worst that a model could write.
#[path = "../../../../../record/tests/support/cases.rs"]
mod cases;

use super::*;
use crate::live::events::equiv_tests::{MemSeat, MemStore, key, opening};
use cases::check;
use psys_permission::{Gate, Rules};
use psys_session_journal::Session;
use psys_types::*;

struct Deny;
impl Rules for Deny {
    fn may(&self, _: &SessionKey, _: &psys_types::Call, _: bool) -> Option<bool> {
        Some(false)
    }
}

/// A message, or a note that a plug made from one.
struct Line {
    text: String,
    source: SourceRef,
    /// The recorded position of what a request reads.
    seq: u64,
    gone: bool,
}

struct Talk {
    session: Session<MemStore>,
    seat: MemSeat,
    lines: Vec<Line>,
    waiting: Option<(Reduction, String)>,
}

fn read(messages: &[ConversationItem]) -> String {
    let mut all = String::new();
    for block in messages.iter().flat_map(|message| &message.blocks) {
        if let Block::Text(text) = block {
            all.push_str(text);
            all.push('\n');
        }
    }
    all
}

impl Talk {
    async fn new() -> Self {
        let key = key("talk");
        let gate = Gate::new(Box::new(Deny));
        let mut session = Session::open(key.clone(), RunId(1), &gate, MemStore::default())
            .await
            .unwrap();
        let opening = Entry::Opened(Box::new(opening(&key, "/work", vec![])));
        session.record(opening).await.unwrap();
        Self {
            session,
            seat: MemSeat::default(),
            lines: vec![],
            waiting: None,
        }
    }

    async fn say(&mut self) {
        let n = self.lines.len();
        let id = MessageId(n as u64);
        let text = format!("<message {n}>");
        let words = Entry::Words(Message {
            id,
            delivery: Delivery::Immediate,
            text: text.clone(),
            files: vec![],
            speaker: None,
        });
        let answer = Entry::Answer {
            request: 1,
            attempt: 1,
            answer: Answer {
                blocks: vec![Block::Text("Noted.".into())],
                end: Some(Stop::Done),
                native_stop: None,
            },
        };
        let batch = vec![words, Entry::Placed(id), answer];
        let items = self.session.record_batch(batch).await.unwrap();
        self.lines.push(Line {
            text,
            source: self.session.line_source(&items[0], 0),
            seq: items[1].seq,
            gone: false,
        });
    }

    async fn note(&mut self, of: usize) {
        let text = format!("<note {}>", self.lines.len());
        let source = self.lines[of].source.clone();
        let note = Note {
            text: text.clone(),
            from: vec![source.clone()],
            seen: Seen::ModelOnly,
        };
        let item = Entry::Note("recall".into(), note);
        let seq = self.session.record(item).await.unwrap().seq;
        self.lines.push(Line {
            text,
            source,
            seq,
            gone: false,
        });
    }

    /// `told` is false if the process ended before the journal heard of it.
    async fn forget(&mut self, of: usize, told: bool) {
        let source = self.lines[of].source.clone();
        crate::live::SessionSeat::withdraw_source(&self.seat, &source.id)
            .await
            .unwrap();
        for line in self.lines.iter_mut().filter(|line| line.source == source) {
            line.gone = true;
        }
        if told {
            let gone = Entry::Withdrawn { source };
            self.session.record(gone).await.unwrap();
        }
    }

    /// The next request, checked against everything that was said.
    async fn send(&mut self) -> Request {
        let seat: &dyn Commit = &self.seat;
        let rebuild = |rest: Vec<ConversationItem>| std::future::ready(Ok(read(&rest)));
        let prepared = history::prepare(&mut self.session, Some(seat), rebuild).await;
        let (_, request, _) = prepared.unwrap();
        let text = read(&request.messages);
        let items = self.session.items().unwrap();
        let cut = items.iter().rev().find_map(|item| match &item.event {
            Entry::Shortened(s) => Some(s.cut),
            _ => None,
        });
        let mut last = 0;
        for line in &self.lines {
            let count = text.matches(&line.text).count();
            if line.gone {
                assert_eq!(count, 0, "{} came back in\n{text}", line.text);
            } else {
                assert_eq!(count, 1, "{} in\n{text}", line.text);
            }
            // The part after the cut keeps the order of the conversation.
            if !line.gone && cut.is_none_or(|cut| line.seq > cut) {
                let at = text.find(&line.text).unwrap();
                assert!(last <= at, "{} is out of order in\n{text}", line.text);
                last = at;
            }
        }
        request
    }

    fn launch(&mut self, request: &Request, recent: u64) {
        let budget = Budget {
            window: 100,
            reserve: 10,
            recent,
        };
        let items = self.session.items().unwrap();
        let due = Trigger::Automatic { used: u64::MAX };
        if let Ok(Some(reduction)) = plan(items, (budget, due), |_| 5) {
            // Only what the cut replaces, as the prompt of the driver has it.
            let mut front = items.to_vec();
            history::Withdrawals::project(&self.session, &mut front);
            front.retain(|item| {
                let earlier = item.seq <= reduction.cut();
                earlier || matches!(item.event, Entry::Withdrawn { .. } | Entry::Shortened(_))
            });
            let (_, front, _) = replay(self.session.key(), &front).unwrap();
            assert!(reduction.request(request).is_some());
            self.waiting = Some((reduction, format!("Handoff\n{}", read(&front.messages))));
        }
    }

    async fn apply(&mut self) -> bool {
        let Some((mut reduction, text)) = self.waiting.take() else {
            return false;
        };
        let items = self.session.items().unwrap();
        if overtaken(items, reduction.through) {
            return false;
        }
        reduction.renew(items, false).unwrap();
        let cut = reduction.finish(Some(text), vec![]).unwrap();
        self.session.record(Entry::Shortened(cut)).await.unwrap();
        true
    }
}

#[test]
fn no_order_of_steps_revives_a_withdrawn_line_or_loses_a_later_one() {
    let run = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let applied = std::cell::Cell::new(0);
    let discarded = std::cell::Cell::new(0);
    check(3_000, |from| {
        run.block_on(async {
            let mut talk = Talk::new().await;
            talk.say().await;
            for _ in 0..from.pick(24) {
                let of = from.pick(talk.lines.len());
                match from.pick(10) {
                    0..=3 => talk.say().await,
                    4 if !talk.lines[of].gone => talk.note(of).await,
                    5 => talk.forget(of, from.pick(2) == 0).await,
                    6 | 7 if talk.waiting.is_none() => {
                        let request = talk.send().await;
                        talk.launch(&request, 5 + from.pick(20) as u64);
                    }
                    8 | 9 if talk.waiting.is_some() => {
                        talk.send().await;
                        let count = if talk.apply().await {
                            &applied
                        } else {
                            &discarded
                        };
                        count.set(count.get() + 1);
                        talk.send().await;
                    }
                    _ => {}
                }
            }
            talk.send().await;
        });
    });
    // Both ends of a prepared summary were really among them.
    assert!(applied.get() > 500, "{}", applied.get());
    assert!(discarded.get() > 100, "{}", discarded.get());
}
