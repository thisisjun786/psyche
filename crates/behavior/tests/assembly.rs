// SPDX-License-Identifier: AGPL-3.0-only
use psyche_behavior::{Assembler, Evidence, Priority};
use psyche_outlets::{
    Json, Owner,
    model::{Affinity, Block, Instructions, Message, Request, Role, Tool},
    outlets::{HeardIn, NeedsCompaction, Note, Seen, SelectNotes, SourceRef},
    run::Lane,
    store::SessionKey,
};

fn input() -> HeardIn {
    HeardIn {
        owner: Owner::new("garden", "reader", "guide").unwrap(),
        session: "spring".into(),
        words: "What changed?".into(),
    }
}

fn request() -> Request {
    let turn = input();
    Request {
        model: "test".into(),
        thinking: None,
        effort: String::new(),
        lane: Lane("chat".into()),
        affinity: Affinity::Session(SessionKey {
            owner: turn.owner,
            name: turn.session,
        }),
        max_output: 500,
        instructions: Instructions {
            fixed: "rules and role".into(),
            session: "room".into(),
        },
        tools: vec![Tool {
            name: "lookup".into(),
            about: "weather".into(),
            schema: Json("{}".into()),
        }],
        shape: None,
        messages: vec![
            Message {
                role: Role::Assistant,
                blocks: vec![Block::Text("long history ".repeat(4000))],
            },
            Message {
                role: Role::User,
                blocks: vec![Block::Text(turn.words)],
            },
        ],
    }
}

// An exact toy tokenizer. Every text block costs two framing tokens.
fn tokens(request: &Request) -> u64 {
    (request.instructions.fixed.len()
        + request.instructions.session.len()
        + request
            .tools
            .iter()
            .map(|t| t.name.len() + t.about.len() + t.schema.0.len())
            .sum::<usize>()
        + request
            .messages
            .iter()
            .flat_map(|m| &m.blocks)
            .map(|block| match block {
                Block::Text(text) => 2 + text.len(),
                _ => panic!(),
            })
            .sum::<usize>()) as u64
}

fn source(id: &str) -> SourceRef {
    SourceRef {
        id: id.into(),
        revision: 1,
    }
}

fn offer(plug: &str, text: &str, ids: &[&str]) -> (String, Note) {
    (
        plug.into(),
        Note {
            text: text.into(),
            from: ids.iter().map(|id| source(id)).collect(),
            seen: Seen::ModelOnly,
        },
    )
}

fn classify(turn: &HeardIn, plug: &str, note: &Note) -> Option<Evidence> {
    assert_eq!(turn.words, "What changed?");
    let priority = match note.text.as_str() {
        "20" | "25" => Priority::Correction {
            subject: "amount".into(),
            version: if note.text == "25" { 2 } else { 1 },
        },
        "report" => Priority::Obligation,
        "finished" => return None,
        text => Priority::Optional {
            relevance: u32::from(text != "weather"),
            source_priority: u32::from(plug == "memory"),
        },
    };
    Some(Evidence {
        priority,
        ranges: vec![],
        collected: false,
    })
}

fn assembler(extra: u64) -> Assembler<'static> {
    Assembler {
        window: tokens(&request()) + 500 + extra,
        input_tokens: &tokens,
        allows: &|_, _| true,
        classify: &classify,
    }
}

#[test]
fn current_corrections_and_accepted_obligations_are_reserved_at_the_question() {
    let mut notes = vec![
        offer("world", "weather", &["forecast"]),
        offer("memory", "20", &["old"]),
        offer("method", "guide", &["method"]),
        offer("memory", "report", &["duty"]),
        offer("memory", "25", &["new"]),
        offer("memory", "finished", &["closed"]),
    ];
    for _ in 0..notes.len() {
        let chosen = assembler(12)
            .select(&input(), request(), &[], &notes)
            .unwrap();
        assert_eq!(
            chosen
                .iter()
                .map(|&i| notes[i].1.text.as_str())
                .collect::<Vec<_>>(),
            ["25", "report"]
        );
        assert_eq!(
            assembler(11).select(&input(), request(), &[], &notes),
            Err(NeedsCompaction)
        );
        notes.rotate_left(1);
    }
}

#[test]
fn meter_includes_history_tools_new_input_reply_reserve_and_block_framing() {
    let notes = [offer("world", "day", &[])];
    let budget = assembler(5);
    assert_eq!(budget.select(&input(), request(), &[], &notes), Ok(vec![0]));
    for part in 0..6 {
        let mut r = request();
        match part {
            0 => r.instructions.fixed.push('!'),
            1 => r.instructions.session.push('!'),
            2 => r.tools[0].schema.0.push(' '),
            3 | 4 => r.messages[part - 3].blocks.push(Block::Text("!".into())),
            _ => r.max_output += 1,
        }
        assert_eq!(budget.select(&input(), r, &[], &notes), Ok(vec![]));
    }
    let huge = Assembler {
        window: u64::MAX,
        input_tokens: &|_| u64::MAX,
        ..budget
    };
    assert_eq!(
        huge.select(&input(), request(), &[], &[]),
        Err(NeedsCompaction)
    );
    assert_eq!(
        Assembler {
            window: 1,
            ..budget
        }
        .select(&input(), request(), &[], &notes),
        Err(NeedsCompaction)
    );
}

#[test]
fn provenance_is_canonical_and_a_short_low_ranked_item_cannot_jump_the_queue() {
    let notes = [
        offer("world", "weather", &["w"]),
        offer("method", "x", &["a", "b"]),
        offer("memory", "guide", &["b", "a"]),
        offer("method", "y", &["c"]),
        offer("method", "finished", &["d"]),
    ];
    assert_eq!(
        assembler(6).select(&input(), request(), &[], &notes),
        Ok(vec![])
    );
    assert_eq!(
        assembler(100).select(&input(), request(), &[], &notes),
        Ok(vec![2, 3, 0])
    );
}

#[test]
fn distinct_ranges_survive_but_duplicate_or_unbound_citations_do_not() {
    let notes = ["A", "B", "A again", "bad"].map(|text| offer("memory", text, &["page"]));
    let policy = Assembler {
        classify: &|turn, plug, note| {
            let mut evidence = classify(turn, plug, note)?;
            evidence.ranges.push(match note.text.as_str() {
                "B" => (0, 4, 8),
                "bad" => (1, 8, 9),
                _ => (0, 0, 4),
            });
            Some(evidence)
        },
        ..assembler(100)
    };
    assert_eq!(
        policy.select(&input(), request(), &[], &notes),
        Ok(vec![0, 1])
    );
}

#[test]
fn a_collector_that_compared_its_notes_may_cite_one_source_twice() {
    let retained = [offer("memory", "A", &["page"])];
    let notes = ["B", "C", "A"].map(|text| offer("memory", text, &["page"]));
    for (collected, chosen) in [(false, vec![]), (true, vec![0, 1])] {
        let policy = Assembler {
            classify: &|turn, plug, note| {
                Some(Evidence {
                    collected,
                    ..classify(turn, plug, note)?
                })
            },
            ..assembler(100)
        };
        assert_eq!(
            policy.select(&input(), request(), &retained, &notes),
            Ok(chosen)
        );
    }
}

#[test]
fn reselect_checks_the_entire_lineage_for_the_current_recipient() {
    let notes = [
        offer("memory", "25", &["page"]),
        offer("method", "quote", &["public", "page"]),
        offer("world", "weather", &["public"]),
    ];
    let policy = Assembler {
        allows: &|turn, src| turn.owner.person() == "reader" || src.id == "public",
        ..assembler(100)
    };
    assert_eq!(
        policy.select(&input(), request(), &[], &notes),
        Ok(vec![0, 1, 2])
    );
    let mut visitor = input();
    visitor.owner = Owner::new("garden", "guest", "guide").unwrap();
    assert_eq!(policy.select(&visitor, request(), &[], &notes), Ok(vec![2]));
}

#[test]
fn a_newer_retained_correction_blocks_an_older_offer_but_not_a_later_update() {
    let old = [offer("memory", "20", &["old"])];
    let new = [offer("memory", "25", &["new"])];
    let policy = assembler(100);
    assert_eq!(policy.select(&input(), request(), &new, &old), Ok(vec![]));
    assert_eq!(policy.select(&input(), request(), &old, &new), Ok(vec![0]));
    let summary = [offer("", "25", &["new"])];
    assert_eq!(
        policy.select(&input(), request(), &summary, &old),
        Ok(vec![])
    );
}

#[test]
fn an_existing_quote_leaves_the_last_slot_for_a_new_range() {
    let policy = Assembler {
        classify: &|turn, plug, note| {
            let mut evidence = classify(turn, plug, note)?;
            let start = if note.text == "new" { 5 } else { 0 };
            evidence.ranges.push((0, start, start + 5));
            Some(evidence)
        },
        ..assembler(5)
    };
    for (plug, repeated) in [("memory", "alt"), ("", "old")] {
        let retained = [offer(plug, "old", &["page"])];
        let candidates = [
            offer("memory", repeated, &["page"]),
            offer("world", "new", &["page"]),
        ];
        assert_eq!(
            policy.select(&input(), request(), &retained, &candidates),
            Ok(vec![1])
        );
    }
}

#[test]
fn a_private_delivery_does_not_suppress_a_public_note_from_the_same_source() {
    for text in ["report", "quote", "25"] {
        let private = offer("memory", text, &["page"]);
        let mut public = private.clone();
        public.1.seen = Seen::Everyone;
        let offers = [private.clone(), public.clone(), public.clone()];
        assert_eq!(
            assembler(100).select(&input(), request(), &[private], &offers),
            Ok(vec![1]),
            "{text}"
        );
        assert_eq!(
            assembler(100).select(&input(), request(), &[], &offers),
            Ok(vec![0, 1]),
            "{text}"
        );
        assert_eq!(
            assembler(100).select(&input(), request(), &[public], &offers[1..]),
            Ok(vec![]),
            "{text}"
        );
    }
}

#[test]
fn a_public_duty_requires_space_but_an_older_public_correction_stays_obsolete() {
    let private = [
        offer("desk", "report", &["duty"]),
        offer("memory", "25", &["new"]),
    ];
    let mut public = [private[0].clone(), offer("memory", "20", &["old"])];
    for (_, note) in &mut public {
        note.seen = Seen::Everyone;
    }
    assert_eq!(
        assembler(7).select(&input(), request(), &private, &public),
        Err(NeedsCompaction)
    );
    assert_eq!(
        assembler(8).select(&input(), request(), &private, &public),
        Ok(vec![0])
    );
}

#[test]
fn a_retained_sourceless_obligation_leaves_room_for_omitted_evidence() {
    let report = offer("desk", "report", &[]);
    let notes = [report.clone(), offer("desk", "day", &[])];
    let retained = [report, offer("weather", "rain", &[])];
    assert_eq!(
        assembler(5).select(&input(), request(), &retained, &notes),
        Ok(vec![1])
    );
    assert_eq!(
        assembler(100).select(&input(), request(), &notes, &notes),
        Ok(vec![])
    );
}

#[test]
fn a_sourceless_snapshot_can_change_back_after_an_intervening_update() {
    let calm = offer("mood", "calm", &[]);
    let retained = [calm.clone(), offer("mood", "excited", &[])];
    for expired in [false, true] {
        let policy = Assembler {
            classify: &|turn, plug, note| {
                if expired && note.text == "excited" {
                    None
                } else {
                    classify(turn, plug, note)
                }
            },
            ..assembler(6)
        };
        assert_eq!(
            policy.select(&input(), request(), &retained, std::slice::from_ref(&calm)),
            Ok(vec![0]),
            "expired={expired}"
        );
    }
}

#[test]
fn interleaved_snapshots_match_only_the_same_plug_text_and_visibility() {
    let day = offer("desk", "day", &[]);
    let calm = offer("desk", "calm", &[]);
    let retained = [day.clone(), offer("room", "rain", &[]), calm.clone()];
    let mut public = day.clone();
    public.1.seen = Seen::Everyone;
    let offers = [day, calm, public, offer("room", "day", &[])];
    assert_eq!(
        assembler(100).select(&input(), request(), &retained, &offers),
        Ok(vec![2, 3])
    );
}
