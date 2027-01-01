// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use crate::life::ledger::Character;
use crate::life::support::setting;

fn speaker(agent: &str, probability: f64) -> Speaker<'_> {
    Speaker {
        agent,
        active: true,
        probability,
    }
}

fn free(text: &str) -> Order<'_> {
    Order::Free {
        text,
        previous: None,
    }
}

#[test]
fn whole_names_win_in_mention_order_once_even_with_a_shared_prefix() {
    let mut s = setting();
    s.cast[0].name = "Mina Kim".into();
    s.cast[1].name = "Mina Lee".into();
    let mut group = [
        speaker("fern", 0.1),
        speaker("kite", 0.1),
        speaker("moss", 1.0),
    ];
    for _ in 0..2 {
        for (text, expected) in [
            ("Mina Mina, Mina!", &["moss"][..]),
            ("Mina Lee, MINA LEE! Mina Lee", &["kite", "moss"]),
            ("mina lee\nMina Kim, Mina Lee!", &["kite", "fern", "moss"]),
            ("Xmina Lee, Mina Kimberly, Mina, Lee", &["moss"]),
        ] {
            let turns = s.group_turns(&group, free(text), || u32::MAX);
            let mut called = vec![];
            let result = turns.run(|id| {
                called.push(id);
                Ok::<_, ()>(())
            });
            assert_eq!(result.unwrap(), Outcome::Complete);
            assert_eq!(called, expected, "{text}");
        }
        group.reverse();
    }
}

#[test]
fn a_longer_or_ambiguous_name_never_redirects_to_another_speaker() {
    let mut s = setting();
    s.cast[0].name = "Mina".into();
    s.cast[1].name = "Mina Lee".into();
    s.cast[2].name = "MINA".into();
    let mut group = [
        speaker("fern", 0.1),
        speaker("kite", 0.1),
        speaker("moss", 0.1),
        speaker("reed", 1.0),
    ];
    let turns = s.group_turns(&group, free("Mina! Mina Lee!"), || u32::MAX);
    assert_eq!(turns.speakers(), ["kite", "reed"]);
    group[1].active = false;
    group[2] = speaker("reed", 1.0);
    let turns = s.group_turns(&group[..3], free("Mina Lee"), || u32::MAX);
    assert_eq!(turns.speakers(), ["reed"]);
}

#[test]
fn a_partial_word_cannot_consume_the_start_of_the_next_name() {
    let mut s = setting();
    s.cast[0].name = "Will Jo".into();
    s.cast[1].name = "John Smith".into();
    s.cast[2].name = "Smith".into();
    let group = [
        speaker("fern", 0.1),
        speaker("kite", 0.1),
        speaker("moss", 0.1),
        speaker("reed", 1.0),
    ];
    let turns = s.group_turns(&group, free("Will John Smith speak?"), || u32::MAX);
    assert_eq!(turns.speakers(), ["kite", "reed"]);
}

#[test]
fn an_attached_suffix_cannot_redirect_to_a_first_or_middle_name() {
    let mut s = setting();
    s.cast[0].name = "Mina".into();
    s.cast[1].name = "Mina Jo Lee".into();
    s.cast[2].name = "Jo".into();
    let group = [
        speaker("fern", 0.1),
        speaker("kite", 0.1),
        speaker("moss", 0.1),
        speaker("reed", 1.0),
    ];
    for text in ["Mina Jo Lee7", "Mina Jo Lee가", "Mina Jo Leeds"] {
        let turns = s.group_turns(&group, free(text), || u32::MAX);
        assert_eq!(turns.speakers(), ["reed"], "{text}");
    }
}

#[test]
fn a_leading_symbol_can_be_part_of_the_name() {
    let mut s = setting();
    s.cast[0].name = "Mina".into();
    s.cast[1].name = "★Mina".into();
    let mut group = [
        speaker("fern", 0.1),
        speaker("kite", 0.1),
        speaker("reed", 1.0),
    ];
    let order = free("★Mina, ★Mina!");
    let turns = s.group_turns(&group, order, || u32::MAX);
    assert_eq!(turns.speakers(), ["kite", "reed"]);
    group[1].active = false;
    let turns = s.group_turns(&group, order, || u32::MAX);
    assert_eq!(turns.speakers(), ["reed"]);
}

#[test]
fn a_particle_on_a_long_name_does_not_address_the_shorter_name() {
    for (short, long) in [
        ("Mina", "Mina Lee"),
        ("Anne", "Anne-Marie"),
        ("민", "민 수진"),
    ] {
        let mut s = setting();
        s.cast[0].name = short.into();
        s.cast[1].name = long.into();
        let mut group = [
            speaker("fern", 0.1),
            speaker("kite", 0.1),
            speaker("reed", 1.0),
        ];
        let text = format!("{long}가 남긴 글. {long}에게");
        for previous in [None, Some("kite")] {
            for active in [true, false] {
                group[1].active = active;
                for _ in 0..2 {
                    let order = Order::Free {
                        text: &text,
                        previous,
                    };
                    let turns = s.group_turns(&group, order, || u32::MAX);
                    assert_eq!(turns.speakers(), ["reed"], "{text}");
                    group.reverse();
                }
            }
        }
    }
}

#[test]
fn korean_address_is_distinct_from_a_name_inside_a_word() {
    let mut s = setting();
    s.cast[0].name = "민아".into();
    s.cast[1].name = "수진".into();
    let group = [
        speaker("fern", 0.1),
        speaker("kite", 0.1),
        speaker("reed", 1.0),
    ];
    for text in [
        "민아, 수진이 남긴 말 좀 봐",
        "민아야! 수진에게",
        "민아? 김수진",
    ] {
        let turns = s.group_turns(&group, free(text), || u32::MAX);
        assert_eq!(turns.speakers(), ["fern", "reed"], "{text}");
    }
    let turns = s.group_turns(&group, free("수진아, 민아가 왔어"), || u32::MAX);
    assert_eq!(turns.speakers(), ["kite", "reed"]);
}

#[test]
fn previous_speaker_returns_only_when_alone_even_if_others_lose_the_draw() {
    let s = setting();
    let order = Order::Free {
        text: "fern",
        previous: Some("fern"),
    };
    let group = [
        speaker("fern", 1.0),
        speaker("kite", 0.1),
        speaker("moss", 0.1),
    ];
    let turns = s.group_turns(&group, order, || u32::MAX);
    assert!(matches!(turns.speakers(), ["kite"] | ["moss"]));
    let turns = s.group_turns(&group[..1], order, || u32::MAX);
    assert_eq!(turns.speakers(), ["fern"]);
}

#[test]
fn empty_or_ineligible_is_explicit_and_never_draws_or_calls() {
    let s = setting();
    let inactive = ["fern", "kite", "moss"].map(|agent| Speaker {
        active: false,
        ..speaker(agent, 1.0)
    });
    let invalid = [
        speaker("kite", 0.0),
        speaker("moss", -1.0),
        speaker("reed", f64::NAN),
        speaker("fern", f64::INFINITY),
    ];
    for group in [
        &[][..],
        &inactive,
        &invalid,
        &[speaker("absent", 1.0), speaker("fern", 1.1)],
    ] {
        for order in [Order::Fixed, free("fern kite moss reed absent")] {
            let turns = s.group_turns(group, order, || panic!("no candidate to draw"));
            let outcome = turns.run::<()>(|_| panic!("no speaker to call")).unwrap();
            assert_eq!(outcome, Outcome::NoSpeakers);
        }
    }
}

#[test]
fn free_order_draws_only_unmentioned_speakers_and_preserves_probability_edges() {
    let s = setting();
    let group = [
        speaker("fern", 0.0),
        speaker("kite", 0.5),
        speaker("moss", 1.0),
        speaker("reed", 0.1),
    ];
    let order = free("fern reed reed");
    let high = s.group_turns(&group, order, || u32::MAX);
    assert_eq!(high.speakers(), ["reed", "moss"]);
    let low = s.group_turns(&group, order, || 0);
    assert_eq!(low.speakers(), ["reed", "moss", "kite"]);
    let half = s.group_turns(&group, order, || 1 << 31);
    assert_eq!(half.speakers(), ["reed", "moss"]);
}

#[test]
fn fixed_order_stops_at_first_failure_with_the_completed_prefix_intact() {
    let s = setting();
    let group = [
        speaker("kite", 0.1),
        speaker("fern", 1.0),
        speaker("kite", 0.5),
        speaker("moss", 0.0),
        speaker("reed", 0.1),
    ];
    let turns = s.group_turns(&group, Order::Fixed, || panic!("fixed order never draws"));
    let mut called = vec![];
    let failure = turns
        .run(|agent| {
            called.push(agent);
            if agent == "fern" {
                Err("interrupted")
            } else {
                Ok(())
            }
        })
        .unwrap_err();
    assert_eq!(called, ["kite", "fern"]);
    assert_eq!(failure.completed, ["kite"]);
    assert_eq!(failure.failed, "fern");
    assert_eq!(failure.remaining, ["reed"]);
    assert_eq!(failure.error, "interrupted");
    let mut success = vec![];
    let outcome = turns
        .run(|agent| {
            success.push(agent);
            Ok::<_, ()>(())
        })
        .unwrap();
    assert_eq!(outcome, Outcome::Complete);
    assert_eq!(success, ["kite", "fern", "reed"]);
}

#[test]
fn every_roster_and_previous_speaker_respects_eligibility_and_bounded_draws() {
    let s = setting();
    let ids = ["fern", "kite", "moss"];
    // For each seat: inactive, muted, unlikely, or certain.
    for roster in 0usize..64 {
        let group = std::array::from_fn::<_, 3, _>(|i| {
            let state = (roster >> (2 * i)) & 3;
            Speaker {
                agent: ids[i],
                active: state != 0,
                probability: [1.0, 0.0, f64::MIN_POSITIVE, 1.0][state],
            }
        });
        let eligible: Vec<_> = group
            .iter()
            .filter(|p| p.active && p.probability > 0.0)
            .map(|p| p.agent)
            .collect();
        for previous in [None, Some("fern"), Some("kite"), Some("moss")] {
            for sample in [0, u32::MAX] {
                let mut budget = 2 * ids.len();
                let turns = s.group_turns(&group, Order::Free { text: "", previous }, || {
                    budget = budget.checked_sub(1).expect("unbounded retry");
                    sample
                });
                let picked = turns.speakers();
                assert_eq!(picked.is_empty(), eligible.is_empty());
                for (i, id) in picked.iter().enumerate() {
                    assert!(eligible.contains(id) && !picked[..i].contains(id));
                    assert!(eligible.len() == 1 || Some(*id) != previous);
                }
                for p in group {
                    if eligible.contains(&p.agent)
                        && Some(p.agent) != previous
                        && (sample == 0 || p.probability == 1.0)
                    {
                        assert!(picked.contains(&p.agent));
                    }
                }
            }
        }
    }
}

#[test]
fn all_misses_fall_back_to_one_of_the_shuffled_candidates() {
    let s = setting();
    let group = ["fern", "kite", "moss"].map(|agent| speaker(agent, 0.1));
    let mut winners = std::collections::BTreeSet::new();
    for roll in [u32::MAX / 4, u32::MAX / 2, u32::MAX] {
        let turns = s.group_turns(&group, free(""), || roll);
        assert_eq!(turns.speakers().len(), 1);
        winners.insert(turns.speakers()[0]);
    }
    assert!(winners.len() > 1);
}

#[test]
fn explicit_addresses_bypass_advice_and_only_remaining_eligible_seats_are_scored() {
    let s = setting();
    let group = [
        speaker("fern", 0.1),
        speaker("kite", 0.1),
        speaker("moss", 1.0),
        speaker("reed", 1.0),
        speaker("unknown", 1.0),
        speaker("moss", 0.5),
    ];
    let mut seen = vec![];
    let turns = s.advise_turns(&group, "Kite, Fern, Reed!", Some("reed"), |turn| {
        assert_eq!(turn.text, "Kite, Fern, Reed!");
        assert_eq!(turn.previous, Some("reed"));
        seen.push(turn.agent);
        Some(Reaction {
            relevance: 1.0,
            warranted: true,
        })
    });
    assert_eq!(seen, ["moss"]);
    assert_eq!(turns.speakers(), ["kite", "fern", "moss"]);
    let one = &group[..1];
    assert!(
        s.advise_turns(one, "", None, |_| None)
            .speakers()
            .is_empty()
    );
    assert_eq!(
        s.advise_turns(one, "Fern!", None, |_| panic!()).speakers(),
        ["fern"]
    );
}

#[test]
fn free_advice_can_rank_or_stay_silent_without_a_random_fallback() {
    let s = setting();
    let group = ["fern", "kite", "moss", "reed"].map(|id| speaker(id, 1.0));
    for invalid in [f64::NAN, f64::INFINITY, -0.1, 1.1, 0.0] {
        let turns = s.advise_turns(&group, "Which tide?", None, |turn| {
            Some(Reaction {
                warranted: turn.agent != "kite",
                relevance: match turn.agent {
                    "reed" => 1.0,
                    "moss" => invalid,
                    _ => 0.2,
                },
            })
        });
        assert_eq!(turns.speakers(), ["reed", "fern"]);
    }
}

#[test]
fn whoever_is_named_in_full_is_called_and_nobody_else() {
    // Names inside names, with symbols, and Hangul with and without a final consonant.
    let names = [
        "Mina",
        "Mina Jo",
        "Jo Lee",
        "Jo",
        "Mina Jo Lee",
        "@neo",
        "neo",
        "R2-D2",
        "D2",
        "O'Neil",
        "Neil",
        "민준",
        "수아",
        "수아 민준",
        "(quiet)",
        "Lee",
    ];
    let mut callings = 0;
    for case in 0..3000 {
        let mut dice = crate::support::Dice::new(case);
        let mut people: Vec<Character> = vec![];
        for n in 0..2 + dice.below(6) {
            let mut person = setting().cast[0].clone();
            person.id = format!("p{n}");
            person.name = (*dice.pick(&names)).into();
            people.push(person);
        }
        let mut text = String::new();
        let mut expected: Vec<&str> = vec![];
        for _ in 0..dice.below(6) {
            // No name begins or goes on across this.
            text.push_str(dice.pick(&["", "well ... ", "hey / "]));
            let person = dice.pick(&people);
            let name = person.name.as_str();
            let written: String = match dice.below(3) {
                0 => name.to_uppercase(),
                1 => name.replace(' ', "  \n"),
                _ => name.into(),
            };
            let vocative = match name.chars().last() {
                Some('준') => "아",
                Some('아') => "야",
                _ => "",
            };
            let (ending, address) = *dice.pick(&[
                ("", true),
                ("!", true),
                (",", true),
                (vocative, true),
                ("는", false),
                ("x", false),
                ("에게", false),
            ]);
            text.push_str(&written);
            text.push_str(ending);
            text.push_str(" / ");
            let alone = people.iter().filter(|p| p.name == name).count() == 1;
            if address && alone && !expected.contains(&person.id.as_str()) {
                expected.push(&person.id);
            }
        }
        let cast: Vec<_> = people
            .iter()
            .map(|p| (p.id.as_str(), p.name.as_str()))
            .collect();
        let called = mentions::resolve(&text, &cast);
        let who: Vec<_> = people.iter().map(|p| (&p.id, &p.name)).collect();
        assert_eq!(called, expected, "case {case}: {text:?} {who:?}");
        callings += called.len();
    }
    assert!(callings > 1000, "{callings}");
}
