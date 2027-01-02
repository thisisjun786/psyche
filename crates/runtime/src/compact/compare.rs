// SPDX-License-Identifier: AGPL-3.0-only
//! What the summaries of one conversation cost and what they kept.
//!
//! Play the same conversation under two arrangements, such as another summary
//! model or summaries prepared early, and compare the records. Everything here
//! comes from the journal: counts are the provider's own, never a guess from
//! equal bytes, and a wrong answer after a cut stands beside its lower price.
use super::PREPARED;
use psys_outlets::usage;
use psys_types::{Entry, Item, Receipt, Stop};
use serde_json::{Value, json};

/// Sums over several calls.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Tokens {
    pub calls: u64,
    /// Input that no cache served or stored.
    pub plain: u64,
    pub read: u64,
    pub written: u64,
    pub output: u64,
    /// Calls with a count missing. The sums above lack it.
    pub unreported: u64,
}

impl Tokens {
    fn add(&mut self, receipt: &Receipt) {
        // The provider did not charge for it.
        if receipt.rejected {
            return;
        }
        self.calls += 1;
        if usage::total(receipt).is_none() || receipt.output.is_none() {
            self.unreported += 1;
        }
        self.plain += receipt.plain.unwrap_or_default();
        self.read += receipt.read.unwrap_or_default();
        self.written += receipt.written.unwrap_or_default();
        self.output += receipt.output.unwrap_or_default();
    }

    fn json(&self) -> Value {
        json!({
            "calls": self.calls, "plain": self.plain, "read": self.read,
            "written": self.written, "output": self.output, "unreported": self.unreported,
        })
    }
}

/// A message sent after the last cut, and what a right answer contains.
#[derive(Clone, Copy, Debug)]
pub struct Probe<'a> {
    pub ask: &'a str,
    pub expect: &'a str,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Record {
    /// Cuts that put a new summary in place, and how many of those summaries
    /// were prepared while the conversation went on.
    pub cuts: u64,
    pub prepared: u64,
    pub chat: Tokens,
    /// Calls whose summary a cut used.
    pub summaries: Tokens,
    /// Calls that led to neither an answer nor a cut.
    pub discarded: Tokens,
    /// Time in which a request was ready and something else, such as a
    /// summary, had to end before it was sent.
    pub stall_ms: u64,
    /// Answered requests missing from `stall_ms`, because the conversation was
    /// recorded by a host's clock and the call was timed by the real one.
    pub unmeasured: u64,
    /// Cache read of the first answered request after each cut. None if the
    /// provider did not say.
    pub read_after: Vec<Option<u64>>,
    /// Probes answered right after the last cut, of those that were asked.
    pub right: u64,
    pub asked: u64,
}

impl Record {
    /// One line for a results file.
    pub fn json(&self) -> Value {
        json!({
            "cuts": self.cuts, "prepared": self.prepared, "chat": self.chat.json(),
            "summaries": self.summaries.json(), "discarded": self.discarded.json(),
            "stall_ms": self.stall_ms, "unmeasured": self.unmeasured, "read_after": self.read_after,
            "right": self.right, "asked": self.asked,
        })
    }
}

/// Read one finished conversation, such as `Sessions::entries` returns it.
pub fn record(items: &[Item], probes: &[Probe<'_>]) -> Record {
    let mut record = Record::default();
    // A summary call beside the conversation, until a cut uses it.
    let mut beside: Option<&Receipt> = None;
    let mut ready = None;
    let mut fresh = false;
    let mut last_cut = None;
    for (index, item) in items.iter().enumerate() {
        match &item.event {
            Entry::Used(receipt)
                if receipt.beside() && receipt.reset == Some(psys_types::Reset::Withdrawn) =>
            {
                if matches!(
                    items.get(index + 1).map(|item| &item.event),
                    Some(Entry::RebuildProgress { .. })
                ) {
                    record.summaries.add(receipt);
                } else {
                    record.discarded.add(receipt);
                }
            }
            Entry::Used(receipt) if receipt.beside() => {
                if let Some(unused) = beside.replace(receipt) {
                    record.discarded.add(unused);
                }
            }
            Entry::Used(receipt) => {
                // The receipt shares its write with what the call led to.
                let next = items[index + 1..]
                    .iter()
                    .map(|item| &item.event)
                    .find(|event| !matches!(event, Entry::PlugFailed { .. }));
                match next {
                    Some(Entry::Answer { answer, .. })
                        if matches!(answer.end, Some(Stop::Done | Stop::Calls)) =>
                    {
                        record.chat.add(receipt);
                        if let Some(at) = ready.take() {
                            // On one clock the call lies between the two lines.
                            if at <= receipt.sent_ms && receipt.ended_ms <= item.at.0 {
                                record.stall_ms += receipt.sent_ms - at;
                            } else {
                                record.unmeasured += 1;
                            }
                        }
                        if std::mem::take(&mut fresh) {
                            record.read_after.push(receipt.read);
                        }
                    }
                    Some(Entry::Shortened(_)) => record.summaries.add(receipt),
                    _ => record.discarded.add(receipt),
                }
            }
            // One rebuilt after a withdrawal has the same cut.
            Entry::Shortened(cut) if last_cut != Some(cut.cut) => {
                record.cuts += 1;
                fresh = true;
                last_cut = Some(cut.cut);
                if cut.reason == PREPARED
                    && let Some(used) = beside.take()
                {
                    record.prepared += 1;
                    record.summaries.add(used);
                }
            }
            Entry::Loop(psys_types::events::Event::Ready { .. }) => ready = Some(item.at.0),
            // The time in between was no wait for a summary.
            Entry::Loop(psys_types::events::Event::PowerOn) | Entry::Ended { .. } => ready = None,
            _ => {}
        }
    }
    if let Some(unused) = beside {
        record.discarded.add(unused);
    }
    let after = items
        .iter()
        .rposition(|item| matches!(item.event, Entry::Shortened(_)));
    let after = after.map_or(&[][..], |at| &items[at..]);
    for probe in probes {
        let arrival = after.iter().find_map(|item| match &item.event {
            Entry::Words(words) if words.text == probe.ask => Some(words.id),
            _ => None,
        });
        // An answer under way when it arrived is not an answer to it.
        let Some(asked) = arrival.and_then(|id| {
            let placed = |item: &Item| item.event == Entry::Placed(id);
            after.iter().position(placed)
        }) else {
            continue;
        };
        record.asked += 1;
        let answer = after[asked..].iter().find_map(|item| match &item.event {
            Entry::Answer { answer, .. } if answer.end == Some(Stop::Done) => {
                Some(crate::live::said(&answer.blocks).concat())
            }
            _ => None,
        });
        record.right += u64::from(answer.is_some_and(|text| text.contains(probe.expect)));
    }
    record
}

#[test]
fn a_call_that_led_nowhere_is_not_counted_as_a_summary_or_an_answer() {
    use psys_types::{Answer, Block, Format, RunId, Shortened};
    let used = |request, output| {
        Entry::Used(Box::new(Receipt {
            rejected: false,
            request,
            attempt: 1,
            model: "m".into(),
            format: Format::Messages,
            sent_ms: 0,
            first_piece_ms: None,
            ended_ms: 0,
            plain: Some(1),
            read: Some(2),
            written: Some(3),
            output,
            actual_model: None,
            account: None,
            front_len: 0,
            front: [0; 32],
            reset: None,
            miss_reason: None,
            cost_usd: None,
            http_status: None,
            retry_after_ms: None,
            route: None,
        }))
    };
    let answer = |end| Entry::Answer {
        request: 1,
        attempt: 1,
        answer: Answer {
            blocks: vec![Block::Text("yes".into())],
            end,
            native_stop: None,
        },
    };
    let cut = |cut, reason: &str| {
        Entry::Shortened(Shortened {
            views: vec![],
            cut,
            summary: "s".into(),
            from: vec![],
            notes: vec![],
            anchors: Default::default(),
            reason: reason.into(),
            marked: true,
        })
    };
    let events = [
        used(1, Some(10)),
        answer(Some(Stop::Done)),
        used(2, Some(20)), // an attempt that failed
        answer(None),
        used(0, Some(40)), // prepared, then replaced by another
        used(0, Some(80)),
        cut(2, PREPARED),
        cut(2, "withdrawal"), // the same cut without one source
        used(3, Some(160)),   // a summary that the conversation waited for
        cut(6, "context limit"),
        used(0, None), // prepared, and never used
    ];
    let items: Vec<_> = (1..)
        .zip(events)
        .map(|(seq, event)| Item {
            seq,
            revision: 1,
            at: psys_types::At(0),
            run: RunId(1),
            event,
        })
        .collect();
    let record = record(&items, &[]);
    assert_eq!((record.cuts, record.prepared), (2, 1));
    assert_eq!((record.chat.calls, record.chat.output), (1, 10));
    assert_eq!((record.summaries.calls, record.summaries.output), (2, 240));
    let lost = record.discarded;
    assert_eq!((lost.calls, lost.output, lost.unreported), (3, 60, 1));
    assert_eq!((lost.plain, lost.read, lost.written), (3, 6, 9));
    // No request was answered after either cut.
    assert_eq!(record.read_after, []);
    assert_eq!(record.json()["discarded"]["output"], 60);
}

#[test]
fn a_probe_is_answered_only_after_it_was_placed() {
    use psys_types::{Answer, Block, Delivery, Message, MessageId, RunId, Shortened};
    let said = |id, text: &str| {
        Entry::Words(Message {
            id: MessageId(id),
            text: text.into(),
            delivery: Delivery::Immediate,
            files: vec![],
            speaker: None,
        })
    };
    let answer = |text: &str| Entry::Answer {
        request: 1,
        attempt: 1,
        answer: Answer {
            blocks: vec![Block::Text(text.into())],
            end: Some(Stop::Done),
            native_stop: None,
        },
    };
    let cut = Entry::Shortened(Shortened {
        views: vec![],
        cut: 1,
        summary: "s".into(),
        from: vec![],
        notes: vec![],
        anchors: Default::default(),
        reason: "context limit".into(),
        marked: true,
    });
    let events = [
        cut,
        said(2, "Go on."),
        Entry::Placed(MessageId(2)),
        said(4, "Which code?"),
        answer("The code heron-41 is in the file."),
        Entry::Placed(MessageId(4)),
        answer("I do not know."),
    ];
    let items: Vec<_> = (1..)
        .zip(events)
        .map(|(seq, event)| Item {
            seq,
            revision: 1,
            at: psys_types::At(0),
            run: RunId(1),
            event,
        })
        .collect();
    let probe = Probe {
        ask: "Which code?",
        expect: "heron-41",
    };
    let found = record(&items, &[probe]);
    assert_eq!((found.asked, found.right), (1, 0));
}
