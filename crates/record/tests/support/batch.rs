// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Compare the batch validator with single-entry replay on 21,000 batches.
use super::*;

struct Dice(u64);
impl Dice {
    fn roll(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % n
    }
    fn entry(&mut self) -> Entry {
        let call = ["c1", "c2", "c3"][self.roll(3) as usize];
        let n = 1 + self.roll(3);
        match self.roll(13) {
            0 => words(n),
            1 | 2 => Entry::Placed(MessageId(n)),
            3 => calls(&[call]),
            4 => calls(&["c1", "c2"]),
            5 => result(call, "out"),
            6 => Entry::Question {
                why: QuestionWhy::Permission,
                id: QuestionId(n),
                call_id: call.into(),
                call: Call {
                    act: Act {
                        id: 0,
                        rev: 0,
                        kind: Kind::Outward,
                    },
                    tool: "t".into(),
                    args: "{}".into(),
                },
            },
            7 => Entry::QuestionClosed {
                id: QuestionId(n),
                yes: self.roll(2) == 0,
            },
            8 => started(call),
            9 => settled(call),
            10 => Entry::Pending { id: call.into() },
            11 => done(),
            _ => Entry::Withdrawn {
                source: SourceRef {
                    id: "s".into(),
                    revision: n,
                },
            },
        }
    }
}

async fn rebuilt(accepted: &[Entry]) -> Session<Memory> {
    let mut s = session().await;
    for entry in accepted {
        s.record(entry.clone()).await.unwrap();
    }
    s
}
fn events(s: &Session<Memory>) -> Vec<Entry> {
    s.items().unwrap().into_iter().map(|i| i.event).collect()
}

#[tokio::test]
async fn a_refused_batch_leaves_nothing_behind() {
    let (mut taken, mut refused) = (0, 0);
    for seed in 1..=1500u64 {
        let mut dice = Dice(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
        let mut s = session().await;
        let mut accepted = Vec::new();
        for _ in 0..14 {
            let batch: Vec<_> = (0..1 + dice.roll(4)).map(|_| dice.entry()).collect();
            let mut one = rebuilt(&accepted).await;
            let mut fits = true;
            for entry in &batch {
                if one.record(entry.clone()).await.is_err() {
                    fits = false;
                    break;
                }
            }
            let before = s.items().unwrap();
            let got = s.record_batch(batch.clone()).await;
            assert_eq!(
                got.is_ok(),
                fits,
                "seed {seed}, accepted {accepted:#?}, batch {batch:#?}, {got:?}"
            );
            if fits {
                assert_eq!(events(&s), events(&one));
                accepted.extend(batch);
                taken += 1;
            } else {
                assert_eq!(s.items().unwrap(), before);
                refused += 1;
            }
        }
        assert_eq!(events(&s), events(&rebuilt(&accepted).await));
    }
    println!("{taken} taken, {refused} refused");
    assert!(taken > 1000 && refused > 1000);
}

#[tokio::test]
async fn a_plug_that_fails_without_a_reason_is_recorded() {
    let mut s = session().await;
    for why in ["", "\n", " \r\n "] {
        for (plug, outlet) in [("mood", "words.heard"), ("", "\n")] {
            let entry = s
                .record(Entry::PlugFailed {
                    plug: plug.into(),
                    outlet: outlet.into(),
                    why: why.into(),
                })
                .await
                .unwrap();
            let Entry::PlugFailed {
                plug: name,
                outlet: slot,
                why,
            } = entry.event
            else {
                panic!()
            };
            assert_eq!(why, "no reason given");
            assert_eq!(name, if plug.is_empty() { "unnamed" } else { plug });
            assert_eq!(
                slot,
                if outlet.trim().is_empty() {
                    "unnamed"
                } else {
                    outlet
                }
            );
        }
    }
}
