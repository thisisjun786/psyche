// SPDX-License-Identifier: AGPL-3.0-only
use super::*;

struct Dice(u64);

impl Dice {
    fn roll(&mut self, below: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % below as u64) as usize
    }
}

fn members(n: usize) -> Vec<AgentId> {
    ["ada", "ben", "cleo", "dan", "eve"][..n]
        .iter()
        .map(|id| (*id).to_owned())
        .collect()
}

fn people(members: &[AgentId]) -> Vec<Called<'_>> {
    members
        .iter()
        .map(|id| (id.as_str(), id.as_str()))
        .collect()
}

/// Whatever people say and however the product judges, nobody answers themselves, nobody who
/// still takes part waits for ever, and a talk without anything new ends.
#[test]
fn any_talk_stays_fair_and_ends_when_nothing_new_is_said() {
    let mut dice = Dice(0x5eed_1234_9abc_def1);
    let (mut named, mut ended) = (0, 0);
    for case in 0..2000 {
        let members = members(3 + case % 3);
        let people = people(&members);
        let chatty = dice.roll(4);
        let mut said: Vec<(String, String, bool)> = vec![];
        for _ in 0..40 {
            let turns: Vec<_> = said
                .iter()
                .map(|(by, say, done)| Took {
                    by,
                    say,
                    done: *done,
                })
                .collect();
            let order = Order::new(&members, &turns);
            let eligible = order.eligible();
            let last = turns.iter().rev().find(|turn| !turn.done);
            assert!(last.is_none_or(|turn| !eligible.contains(&turn.by)));
            if eligible.is_empty() {
                // Everyone but the last to add something had nothing more.
                let quiet = turns.iter().rev().take_while(|turn| turn.done).count();
                assert!(quiet + 1 >= members.len());
                ended += 1;
                break;
            }
            let reaction = |dice: &mut Dice| match dice.roll(3) {
                0 => None,
                n => Some(Reaction {
                    relevance: if dice.roll(2) == 0 { 1.0 } else { 0.5 },
                    warranted: n == 1,
                }),
            };
            let judged: Vec<_> = eligible
                .iter()
                .map(|id| (*id, reaction(&mut dice)))
                .collect();
            let called = order.named("What now?", &people);
            named += usize::from(called.is_some());
            let Some(next) = order.overdue().or(called).or_else(|| order.pick(&judged)) else {
                // Only after everyone was heard.
                assert!(members.iter().all(|id| turns.iter().any(|t| t.by == id)));
                ended += 1;
                break;
            };
            assert!(eligible.contains(&next));
            let (by, done) = (next.to_owned(), dice.roll(4) < chatty);
            // Two of them keep calling only each other.
            let to = ["ada", "ben"][dice.roll(2)];
            said.push((
                by,
                if done {
                    String::new()
                } else {
                    format!("{to}, go on.")
                },
                done,
            ));
        }
        // Who did not pass spoke again within two rounds.
        for id in &members {
            let spoke: Vec<_> = (0..said.len()).filter(|&at| said[at].0 == *id).collect();
            let ends = [said.len()];
            let mut from = 0;
            for at in spoke.iter().chain(&ends) {
                let passed = from > 0 && said[from - 1].2;
                assert!(
                    passed || at - from <= 2 * members.len(),
                    "{id} waited from {from} to {at}: {said:?}"
                );
                from = at + 1;
            }
        }
    }
    assert!(named > 1000 && ended > 500, "{named} {ended}");
}

#[test]
fn a_name_goes_before_a_judgment_and_a_long_wait_before_a_name() {
    let members = members(3);
    let people = people(&members);
    let took = |by, say| Took {
        by,
        say,
        done: false,
    };
    let turns = [took("ada", "Ben? Or Cleo, what do you think?")];
    let order = Order::new(&members, &turns);
    assert_eq!(order.named("", &people), Some("ben"));
    // Without a name the product chooses, and without the product it goes in turn.
    let want = |relevance, warranted| {
        Some(Reaction {
            relevance,
            warranted,
        })
    };
    assert_eq!(
        order.pick(&[("ben", want(0.5, true)), ("cleo", want(1.0, true))]),
        Some("cleo")
    );
    assert_eq!(order.pick(&[("ben", None), ("cleo", None)]), Some("ben"));
    // Someone who was not heard yet still gets a first word.
    let silent = [("ben", want(1.0, false)), ("cleo", want(1.0, false))];
    assert_eq!(order.pick(&silent), Some("ben"));

    let pair = [
        took("ada", "Ben?"),
        took("ben", "Ada?"),
        took("ada", "Ben?"),
        took("ben", "Ada?"),
    ];
    let order = Order::new(&members, &pair);
    assert_eq!(
        (order.named("", &people), order.overdue()),
        (Some("ada"), Some("cleo"))
    );
}

#[test]
fn a_question_calls_by_name_before_anyone_spoke() {
    let members = members(3);
    let order = Order::new(&members, &[]);
    let people = [("ada", "Ada"), ("ben", "민수"), ("cleo", "Cleo")];
    assert_eq!(order.named("민수야, 어떻게 생각해?", &people), Some("ben"));
    assert_eq!(order.named("Who knows?", &people), None);
}
