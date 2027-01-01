// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use crate::mind::ports::{Item, Scope};
use psys_outlets::commit::RecordReader;
use psys_outlets::past::{GroupedStretch, LineGroup};

pub(super) fn talk(n: u64, lines: Vec<(By, String)>) -> Stretch {
    let source = |id| SourceRef { id, revision: 1 };
    Stretch {
        source: source(format!("talk-{n}")),
        session: format!("session-{n}"),
        lines: lines
            .into_iter()
            .enumerate()
            .map(|(i, (by, text))| Line {
                source: source(format!("line-{n}-{i}")),
                what: What::Said { by, text },
                at: At(n),
                of: None,
                utc_offset_min: None,
            })
            .collect(),
    }
}

fn worker(seat: &Arc<Seat>, talks: &[Stretch]) -> Engine {
    Engine::new(
        seat.clone(),
        Arc::new(Talks(talks.to_vec())),
        Arc::new(MemoryView::default()),
        "offline".into(),
    )
}

pub(super) fn publish(engine: &Engine, seat: &Seat, step: Step, run: &Private, items: Value) {
    let answer = Json(json!({"claims":items}).to_string());
    let proposals = engine
        .read(
            &step,
            &[Asked {
                run,
                answer: &answer,
            }],
        )
        .unwrap();
    assert!(proposals.iter().all(|p| p.kind != kind::DOUBT));
    write(seat, lease(seat, step, NOW), proposals);
}

#[test]
fn fifty_sessions_make_fifty_calls_and_no_checks() {
    let dir = Scratch::new();
    let seat = Arc::new(Seat::open(&dir.0));
    block(seat.start(NAME)).unwrap();
    let mut assistants = 0;
    let mut old_draws: usize = 0;
    let talks: Vec<_> = (0..50)
        .map(|n| {
            let mut bytes = 0;
            let rows = (0..10)
                .map(|i| {
                    let who = if i == 0 || (i == 1 && n < 15) {
                        By::Person
                    } else {
                        assistants += 1;
                        By::Agent
                    };
                    let text = format!(
                        "Meeting {n} is on Friday. {}",
                        "Detail. ".repeat(if n < 37 { 115 } else { 85 })
                    );
                    if i == 0 || bytes + text.len() > 8192 {
                        old_draws += 1;
                        bytes = 0;
                    }
                    bytes += text.len();
                    (who, text)
                })
                .collect();
            talk(n, rows)
        })
        .collect();
    assert_eq!(assistants, 435);
    // Apply the recorded 92.2% review rate to this fixture's old 8 KiB
    // chunks. Only the new worker calls are measured here.
    assert_eq!(old_draws, 87);
    assert_eq!(old_draws + (old_draws * 922 + 500) / 1000, 167);
    let engine = worker(&seat, &talks);
    let mut calls = 0;
    let mut bytes = (0, 0);
    for todo in block(engine.ready(&owner(), 100)).unwrap() {
        let Todo::Ask(step, runs) = todo else {
            panic!("expected extraction")
        };
        calls += runs.iter().count();
        let run = &runs.first;
        assert_eq!(run.label, "form_draw");
        assert_eq!(run.effort, "none");
        let input: Value = serde_json::from_str(&run.input).unwrap();
        assert_eq!(input["new"].as_array().unwrap().len(), 10);
        let row = &input["new"][0];
        let text = row["text"].as_str().unwrap().split_once('.').unwrap().0;
        let compact = json!([{"line":1,"holder":"Nia","kind":"event","text":text}]);
        let legacy = json!([{"line":1,"holder":"Nia","kind":"event","text":text,
            "quote":format!("{text}."),"origin":null,"about":[],"relation":null,
            "from":null,"through":null,"always":false}]);
        bytes.0 += json!({"claims":legacy}).to_string().len();
        bytes.1 += json!({"claims":compact}).to_string().len();
        publish(&engine, &seat, step, run, compact);
    }
    assert_eq!(bytes, (10_180, 4_290));
    assert_eq!(calls, 50);
    assert!(forms(&worker(&seat, &talks), 100).is_empty());
    assert_eq!(claims(&seat).len(), 50);
}

#[test]
fn dense_sessions_have_room_for_a_fact_per_line_and_resume_at_the_output_budget() {
    for (count, expected) in [(100, vec![100]), (300, vec![256, 44])] {
        let dir = Scratch::new();
        let seat = Arc::new(Seat::open(&dir.0));
        block(seat.start(NAME)).unwrap();
        let lines = (0..count)
            .map(|n| (By::Person, format!("Box {n} holds {n} marbles.")))
            .collect();
        let talks = [talk(1, lines)];
        for size in expected {
            let engine = worker(&seat, &talks);
            let (step, run) = forms(&engine, 1).pop().unwrap();
            let input: Value = serde_json::from_str(&run.input).unwrap();
            let schema: Value = serde_json::from_str(&run.shape.schema.0).unwrap();
            let rows = input["new"].as_array().unwrap();
            assert_eq!(rows.len(), size);
            let limit = input["limit"].as_u64().unwrap();
            assert!(limit >= rows.len() as u64);
            let most = schema["properties"]["claims"]["maxItems"].as_u64().unwrap();
            assert!(most >= limit);
            let items = rows
                .iter()
                .map(|row| {
                    json!({
                        "line":row["line"],"holder":row["speaker"],"kind":"fact","text":row["text"]
                    })
                })
                .collect();
            publish(&engine, &seat, step, &run, Value::Array(items));
        }
        assert!(forms(&worker(&seat, &talks), 1).is_empty());
        let saved = claims(&seat);
        assert_eq!(saved.len(), count);
        for line in &talks[0].lines {
            assert!(
                saved
                    .iter()
                    .any(|(_, refs)| refs == std::slice::from_ref(&line.source))
            );
        }
    }
}

#[test]
fn tutorial_remains_searchable_beside_attributed_actions_and_acceptance() {
    let dir = Scratch::new();
    let seat = Arc::new(Seat::open(&dir.0));
    block(seat.start(NAME)).unwrap();
    let talks = [talk(
        1,
        vec![
            (By::Person, "How do I plan the trip?".into()),
            (By::Agent, "A tutorial on cartography.".into()),
            (By::Agent, "I suggest Lisbon.".into()),
            (By::Person, "Yes, let's choose Lisbon.".into()),
            (By::Agent, "I booked the hotel.".into()),
            (By::Agent, "I'll send the tickets.".into()),
        ],
    )];
    let engine = worker(&seat, &talks);
    let (step, run) = forms(&engine, 1).pop().unwrap();
    publish(
        &engine,
        &seat,
        step,
        &run,
        json!([
            {"line":1,"holder":"Nia","kind":"event","text":"Nia asked about trip planning."},
            {"line":3,"holder":"Nia","kind":"fact","text":"I chose Lisbon."},
            {"line":4,"holder":"Nia","kind":"event","text":"Nia accepted the Lisbon proposal."},
            {"line":5,"holder":"agent","kind":"event","text":"I booked the hotel."},
            {"line":6,"holder":"agent","kind":"fact","text":"I'll send the tickets."}
        ]),
    );
    assert!(forms(&engine, 1).is_empty());
    let saved = claims(&seat);
    assert_eq!(saved.len(), 4);
    for (claim, sources) in saved {
        let i = [0, 3, 4, 5]
            .into_iter()
            .find(|&i| sources == [talks[0].lines[i].source.clone()])
            .unwrap();
        assert_eq!(claim.holder, if i < 4 { "Nia" } else { "agent" });
    }
    let view = engine.read_view(&owner()).unwrap();
    let hits = block(view.by_words(&owner(), "cartography", Scope::default(), 10)).unwrap();
    assert_eq!(hits.len(), 1);
    let Item::Said(source) = &hits[0].item else {
        panic!("expected raw tutorial")
    };
    let around = block(view.lines(&owner(), std::slice::from_ref(source), 1)).unwrap();
    assert_eq!(around.len(), 3);
    assert_eq!(around[1].text, "A tutorial on cartography.");
}

#[test]
fn one_oversized_utterance_resumes_at_utf8_boundaries_after_a_revision() {
    let dir = Scratch::new();
    let seat = Arc::new(Seat::open(&dir.0));
    block(seat.start(NAME)).unwrap();
    let text = "🧭\n\"".repeat(20_000);
    let mut talks = [talk(1, vec![(By::Person, text.clone())])];
    let mut restored = String::new();
    for n in 0..5 {
        let engine = worker(&seat, &talks);
        let Some((step, run)) = forms(&engine, 1).pop() else {
            break;
        };
        assert!(run.input.len() + run.instructions.len() + run.shape.schema.0.len() <= 16_384 * 4);
        let input: Value = serde_json::from_str(&run.input).unwrap();
        restored.push_str(input["new"][0]["text"].as_str().unwrap());
        publish(
            &engine,
            &seat,
            step,
            &run,
            json!([{"line":1,"holder":"Nia","kind":"fact","text":format!("Compass {n}")}]),
        );
        if n == 0 {
            talks[0].source.revision += 1;
        }
    }
    assert_eq!(restored, text);
    let saved = claims(&seat);
    assert_eq!(saved.len(), 3);
    assert!(
        saved
            .iter()
            .all(|(_, refs)| refs == std::slice::from_ref(&talks[0].lines[0].source))
    );
    seat.withdraw("line-1-0").unwrap();
    assert!(claims(&seat).is_empty());
}

#[test]
fn a_claim_from_a_long_message_cites_only_its_own_sentence() {
    let dir = Scratch::new();
    let seat = Arc::new(Seat::open(&dir.0));
    block(seat.start(NAME)).unwrap();
    let request = "Please use metric units in future replies.";
    let text = format!(
        "{} {request} My train leaves tomorrow.",
        "I live in Oslo. ".repeat(40)
    );
    let talks = [talk(1, vec![(By::Person, text.clone())])];
    let engine = worker(&seat, &talks);
    let (step, run) = forms(&engine, 1).pop().unwrap();
    publish(
        &engine,
        &seat,
        step,
        &run,
        json!([
            {"line":1,"holder":"Nia","kind":"fact","text":request}
        ]),
    );
    let saved = claims(&seat);
    let span = &saved[0].0.evidence[0];
    assert_eq!(&text[span.start as usize..span.end as usize], request);
    seat.withdraw("line-1-0").unwrap();
    assert!(claims(&seat).is_empty());
}

struct Compacted(Stretch, Vec<u64>);
impl Past for Compacted {
    fn ended<'a>(&'a self, _: &'a Owner) -> BoxFuture<'a, Result<Vec<(SourceRef, At)>, Unsure>> {
        Box::pin(async { Ok(vec![(self.0.source.clone(), At(1))]) })
    }
    fn stretch<'a>(
        &'a self,
        _: &'a Owner,
        source: &'a SourceRef,
    ) -> BoxFuture<'a, Result<Option<Stretch>, Unsure>> {
        Box::pin(async move { Ok((self.0.source == *source).then(|| self.0.clone())) })
    }
    fn grouped_stretches<'a>(
        &'a self,
        owner: &'a Owner,
        sources: &'a [SourceRef],
    ) -> BoxFuture<'a, Result<Vec<GroupedStretch>, Unsure>> {
        Box::pin(async move {
            let groups = self
                .1
                .iter()
                .enumerate()
                .map(|(i, &after_cut)| LineGroup {
                    after_cut,
                    exchange: i as u64 + 1,
                })
                .collect();
            let stretch = self.stretches(owner, sources).await?.pop().unwrap();
            Ok(vec![GroupedStretch { stretch, groups }])
        })
    }
}

#[test]
fn a_new_cut_after_restart_repartitions_only_unread_sources() {
    let dir = Scratch::new();
    let seat = Arc::new(Seat::open(&dir.0));
    block(seat.start(NAME)).unwrap();
    let talk = talk(
        1,
        (1..=6).map(|i| (By::Person, format!("Row {i}"))).collect(),
    );
    let open = |cuts| {
        Engine::new(
            seat.clone(),
            Arc::new(Compacted(talk.clone(), cuts)),
            Arc::new(MemoryView::default()),
            "offline".into(),
        )
    };
    let first = open(vec![0, 0, 2, 2, 2, 2]);
    let mut pending = forms(&first, 2);
    assert_eq!(pending.len(), 2);
    let (step, run) = pending.remove(0);
    let texts = |run: &Private| {
        let input: Value = serde_json::from_str(&run.input).unwrap();
        input["new"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v["text"].clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(texts(&run), ["Row 1", "Row 2"]);
    publish(&first, &seat, step, &run, json!([]));
    drop(first);
    let cuts = vec![0, 0, 2, 2, 4, 4];
    for expected in [["Row 3", "Row 4"], ["Row 5", "Row 6"]] {
        let next = open(cuts.clone());
        let (step, run) = forms(&next, 1).pop().unwrap();
        assert_eq!(texts(&run), expected);
        publish(&next, &seat, step, &run, json!([]));
    }
    assert!(forms(&open(cuts), 2).is_empty());
}

#[test]
fn a_flat_partial_receipt_survives_the_first_compaction() {
    let dir = Scratch::new();
    let seat = Arc::new(Seat::open(&dir.0));
    block(seat.start(NAME)).unwrap();
    let large = "🧭".repeat(20_000);
    let session = talk(
        1,
        vec![(By::Person, large.clone()), (By::Person, "tail".into())],
    );
    let mut seen = String::new();
    for n in 0..3 {
        let engine = if n == 0 {
            worker(&seat, std::slice::from_ref(&session))
        } else {
            Engine::new(
                seat.clone(),
                Arc::new(Compacted(session.clone(), vec![0, 1])),
                Arc::new(MemoryView::default()),
                "offline".into(),
            )
        };
        let (step, run) = forms(&engine, 1).pop().unwrap();
        let input: Value = serde_json::from_str(&run.input).unwrap();
        let rows = input["new"].as_array().unwrap();
        assert_eq!(rows.len(), 1);
        seen.push_str(rows[0]["text"].as_str().unwrap());
        publish(&engine, &seat, step, &run, json!([]));
    }
    assert_eq!(seen, format!("{large}tail"));
}

#[test]
fn thought_order_follows_originals_when_a_cut_gains_a_digit() {
    use crate::mind::engine::{ledger::Ledger, order::Numbers};

    for committed in [0, 1] {
        let dir = Scratch::new();
        let seat = Arc::new(Seat::open(&dir.0));
        block(seat.start(NAME)).unwrap();
        // All lines have the same timestamp. Either leaf can finish first.
        let session = talk(
            1,
            (1..=11).map(|n| (By::Person, format!("Row {n}"))).collect(),
        );
        let open = |cut| {
            let mut cuts = vec![0; 11];
            cuts[2..].fill(2);
            cuts[cut..].fill(cut as u64);
            Engine::new(
                seat.clone(),
                Arc::new(Compacted(session.clone(), cuts)),
                Arc::new(MemoryView::default()),
                "offline".into(),
            )
        };
        let engine = open(2);
        let (step, run) = forms(&engine, 2).remove(committed);
        let save = |engine: &Engine, step, run: &Private| {
            let input: Value = serde_json::from_str(&run.input).unwrap();
            let claims = input["new"]
                .as_array()
                .unwrap()
                .iter()
                .rev()
                .map(|row| {
                    json!({
                        "line":row["line"],"holder":"Nia","kind":"fact","text":row["text"]
                    })
                })
                .collect();
            publish(engine, &seat, step, run, Value::Array(claims));
        };
        save(&engine, step, &run);
        drop(engine);
        let resumed = open(10);
        for (step, run) in forms(&resumed, 3).into_iter().rev() {
            save(&resumed, step, &run);
        }
        block(resumed.follow(&owner(), &psys_outlets::Cancel::default())).unwrap();
        let ledger = block(Ledger::load(seat.as_ref(), &owner())).unwrap();
        let ids: Vec<_> = ledger
            .rows
            .iter()
            .filter(|r| r.proposal.kind == kind::CLAIM)
            .map(|r| r.seq)
            .collect();
        let numbers = Numbers::from_ledger(&ledger, u64::MAX).unwrap();
        let mut material = block(resumed.material(&owner(), &ids, &numbers)).unwrap();
        numbers.project(&mut material);
        assert_eq!(
            material
                .fresh
                .iter()
                .map(|r| r.claim.text.as_str())
                .collect::<Vec<_>>(),
            (1..=11).map(|n| format!("Row {n}")).collect::<Vec<_>>()
        );
    }
}

#[test]
fn a_reply_is_matched_to_the_settings_its_request_was_made_with() {
    use psys_outlets::run::{CallKind, CallProfile};
    let dir = Scratch::new();
    let seat = Arc::new(Seat::open(&dir.0));
    block(seat.start(NAME)).unwrap();
    let talks = [talk(
        1,
        vec![(By::Person, "The meeting is on Friday.".into())],
    )];
    let profile = CallProfile {
        thinking: Some(Json(r#"{"type":"enabled","budget_tokens":2048}"#.into())),
        max_output: Some(9000),
        ..CallProfile::new("small", "low")
    };
    let engine = worker(&seat, &talks).with_profile(CallKind::Extract, profile.clone());
    let Some(Todo::Ask(step, runs)) = block(engine.ready(&owner(), 1)).unwrap().pop() else {
        panic!("expected extraction")
    };
    let run = &runs.first;
    assert_eq!(run.call, Some(CallKind::Extract));
    assert_eq!(CallProfile::of(run), profile);
    let answer = Json(r#"{"claims":[]}"#.into());
    let other = |change: fn(&mut Private)| {
        let mut run = run.clone();
        change(&mut run);
        engine.read(
            &step,
            &[Asked {
                run: &run,
                answer: &answer,
            }],
        )
    };
    assert!(other(|run| run.effort = "none".into()).is_err());
    assert!(other(|run| run.thinking = None).is_err());
    assert!(other(|run| run.max_output = None).is_err());
    let claim = json!([{"line":1,"holder":"Nia","kind":"event","text":"Meets on Friday."}]);
    publish(&engine, &seat, step, run, claim);
}

#[test]
fn changing_the_settings_keeps_earlier_extractions_after_a_restart() {
    use psys_outlets::run::{CallKind, CallProfile};
    let dir = Scratch::new();
    let said = |n: u64, text: &str| talk(n, vec![(By::Person, text.into())]);
    let mut talks = vec![said(1, "The meeting is on Friday.")];
    {
        let seat = Arc::new(Seat::open(&dir.0));
        block(seat.start(NAME)).unwrap();
        let engine = worker(&seat, &talks);
        let Some(Todo::Ask(step, runs)) = block(engine.ready(&owner(), 1)).unwrap().pop() else {
            panic!("expected extraction")
        };
        assert_eq!(runs.first.effort, "none");
        let claim = json!([{"line":1,"holder":"Nia","kind":"event","text":"Meets on Friday."}]);
        publish(&engine, &seat, step, &runs.first, claim);
    }
    talks.push(said(2, "The review is on Monday."));
    let seat = Arc::new(Seat::open(&dir.0));
    let engine =
        worker(&seat, &talks).with_profile(CallKind::Extract, CallProfile::new("small", "low"));
    let todos = block(engine.ready(&owner(), 10)).unwrap();
    let [Todo::Ask(step, runs)] = todos.as_slice() else {
        panic!("expected only the new conversation")
    };
    assert_eq!(
        (runs.first.effort.as_str(), runs.first.model.as_str()),
        ("low", "small")
    );
    assert!(runs.first.input.contains("Monday") && !runs.first.input.contains("Friday"));
    let claim = json!([{"line":1,"holder":"Nia","kind":"event","text":"Reviews on Monday."}]);
    publish(&engine, &seat, step.clone(), &runs.first, claim);
    let rows = block(seat.read(NAME, &owner(), 0, 100)).unwrap();
    let kept = rows
        .iter()
        .filter(|r| r.proposal.kind == kind::CLAIM)
        .count();
    assert_eq!(kept, 2);
}

#[test]
fn every_kind_of_request_carries_only_its_own_settings() {
    use crate::mind::thought::Question;
    use psys_outlets::run::{CallKind, CallProfile};
    let dir = Scratch::new();
    let seat = Arc::new(Seat::open(&dir.0));
    let profile = |call: CallKind| CallProfile {
        max_output: Some(1000 + call as u32),
        ..CallProfile::new(call.name(), "medium")
    };
    let engine = CallKind::ALL
        .into_iter()
        .fold(worker(&seat, &[]), |e, call| {
            e.with_profile(call, profile(call))
        });
    let q = Question {
        key: "key".into(),
        instructions: String::new(),
        input: "{}".into(),
        schema: Json("{}".into()),
    };
    for (run, call) in [
        (engine.private(&owner(), "period", &q), CallKind::Organize),
        (engine.dreaming(&owner(), "deduce", &q), CallKind::Dreamer),
    ] {
        assert_eq!(run.call, Some(call));
        assert_eq!(CallProfile::of(&run), profile(call));
    }
}

/// Turns of one conversation, each with the compaction before it.
pub(super) struct Turns(pub Vec<(Stretch, u64)>);

impl Past for Turns {
    fn ended<'a>(&'a self, _: &'a Owner) -> BoxFuture<'a, Result<Vec<(SourceRef, At)>, Unsure>> {
        let turns = self.0.iter().enumerate();
        let ended = turns.map(|(n, (talk, _))| (talk.source.clone(), At(n as u64 + 1)));
        let ended = ended.collect();
        Box::pin(async { Ok(ended) })
    }
    fn stretch<'a>(
        &'a self,
        _: &'a Owner,
        source: &'a SourceRef,
    ) -> BoxFuture<'a, Result<Option<Stretch>, Unsure>> {
        let found = self.0.iter().find(|(talk, _)| talk.source == *source);
        let found = found.map(|(talk, _)| talk.clone());
        Box::pin(async { Ok(found) })
    }
    fn grouped_stretches<'a>(
        &'a self,
        _: &'a Owner,
        sources: &'a [SourceRef],
    ) -> BoxFuture<'a, Result<Vec<GroupedStretch>, Unsure>> {
        let wanted = self.0.iter().filter(|(t, _)| sources.contains(&t.source));
        let found = wanted.map(|(talk, cut)| GroupedStretch {
            stretch: talk.clone(),
            groups: (1..=talk.lines.len() as u64)
                .map(|n| LineGroup {
                    after_cut: *cut,
                    exchange: n,
                })
                .collect(),
        });
        let found = found.collect();
        Box::pin(async { Ok(found) })
    }
}

#[test]
fn a_short_reply_is_read_with_the_lines_just_before_it() {
    const OFFER: &str = "Shall I move the orchid to the hall?";
    let said = |n, session: &str, lines: &[(By, &str)]| {
        let lines = lines.iter().map(|(by, text)| (by.clone(), (*text).into()));
        let mut talk = talk(n, lines.collect());
        talk.session = session.into();
        talk
    };
    let first = said(
        1,
        "s",
        &[
            (By::Person, "The cellar is dark."),
            (By::Person, "My orchid wilts."),
            (By::Agent, OFFER),
        ],
    );
    let elsewhere = said(2, "t", &[(By::Person, "Buy milk.")]);
    let reply = said(3, "s", &[(By::Person, "Yes, do that")]);
    let input = |run: &Private| -> Value { serde_json::from_str(&run.input).unwrap() };
    let context = |run: &Private| -> Vec<String> {
        let input = input(run);
        let rows = input["context_only"].as_array().unwrap().iter();
        rows.map(|row| row["text"].as_str().unwrap().to_owned())
            .collect()
    };
    for (cut, withdrawn, expected) in [
        (0, None, &["My orchid wilts.", OFFER][..]),
        // A compaction put a summary in the place of the earlier turn.
        (2, None, &[]),
        (
            0,
            Some("line-1-2"),
            &["The cellar is dark.", "My orchid wilts."],
        ),
        (0, Some("talk-1"), &[]),
    ] {
        let dir = Scratch::new();
        let seat = Arc::new(Seat::open(&dir.0));
        block(seat.start(NAME)).unwrap();
        let turns = vec![
            (first.clone(), 0),
            (elsewhere.clone(), 0),
            (reply.clone(), cut),
        ];
        let engine = Engine::new(
            seat.clone(),
            Arc::new(Turns(turns)),
            Arc::new(MemoryView::default()),
            "offline".into(),
        );
        if let Some(id) = withdrawn {
            seat.withdraw(id).unwrap();
        }
        let (step, run) = forms(&engine, 3).pop().unwrap();
        assert_eq!(context(&run), expected, "{cut} {withdrawn:?}");
        let new = input(&run)["new"].clone();
        assert_eq!(new.as_array().unwrap().len(), 1);
        assert_eq!(new[0]["text"], "Yes, do that");
        if expected.len() != 2 || withdrawn.is_some() {
            continue;
        }
        // It only explains. A statement must cite the reply itself.
        let text = "Nia agreed to move the orchid to the hall.";
        let item = |line: &Value| json!({"line":line,"holder":"Nia","kind":"event","text":text});
        let answer = json!({"claims":[item(&json!(1)), item(&new[0]["line"])]});
        let rows = engine
            .read(
                &step,
                &[Asked {
                    run: &run,
                    answer: &Json(answer.to_string()),
                }],
            )
            .unwrap();
        let drawn: Vec<_> = rows.iter().filter(|p| p.kind == kind::CLAIM).collect();
        assert_eq!(drawn.len(), 1);
        assert_eq!(drawn[0].made_from[0].id, "line-3-0");
        // Forgetting the earlier turn while the model reads stops the step.
        for id in ["talk-1", "line-1-1", "line-1-2"] {
            assert!(step.basis.iter().any(|source| source.id == id), "{id}");
        }
        let held = lease(&seat, step, NOW);
        seat.withdraw("talk-1").unwrap();
        let refused = block(seat.commit(held, rows)).unwrap();
        assert_eq!(refused, Committed::Refused(Refusal::Withdrawn));
    }
}
