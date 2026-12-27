// SPDX-License-Identifier: MIT
use super::*;
use crate::mind::claim::{Kind, Ref, Span};
use psyche_types::Json;

fn lines(texts: &[&str]) -> Vec<Said> {
    texts
        .iter()
        .enumerate()
        .map(|(i, text)| Said {
            of: None,
            utc_offset_min: None,
            source: Ref {
                id: format!("secret-{i}"),
                revision: 7,
            },
            session: "one".into(),
            place: i.try_into().unwrap(),
            speaker: "Assistant".into(),
            person: true,
            at: Moment(-1),
            text: (*text).into(),
        })
        .collect()
}

fn model(owner: &Owner) -> Model<'_> {
    Model {
        owner,
        model: "local",
        effort: "low",
    }
}

fn item(line: usize, text: &str) -> Value {
    json!({"line":line,"text":text,"quote":text,"holder":"Assistant","kind":"fact"})
}

fn draw(chunk: &Chunk<'_>, items: Value) -> Draft {
    let owner = Owner::new("one", "two", "three").unwrap();
    let model = model(&owner);
    let run = chunk.request(&model);
    let answer = Json(json!({"claims":items}).to_string());
    chunk
        .read(
            &model,
            &Asked {
                run: &run,
                answer: &answer,
            },
            Moment(42),
        )
        .unwrap()
}

fn finish(draft: &Draft, verdicts: Value) -> Formed {
    let [run] = draft.checks() else {
        panic!("expected one batch of doubtful claims")
    };
    let answer = Json(json!({"verdicts":verdicts}).to_string());
    draft
        .finish(&[Asked {
            run,
            answer: &answer,
        }])
        .unwrap()
}

#[test]
fn explicit_utc_keeps_the_original_prompts_and_input() {
    let owner = Owner::new("one", "two", "three").unwrap();
    let requests = |offset| {
        let mut rows = lines(&["Remember this."]);
        rows[0].utc_offset_min = offset;
        let chunk = &chunks(&rows, 0, false)[0];
        let mut raw = item(1, &rows[0].text);
        raw["always"] = json!(true);
        let draft = draw(chunk, json!([raw]));
        (chunk.request(&model(&owner)), draft.checks()[0].clone())
    };
    assert_eq!(requests(None), requests(Some(0)));
}

#[test]
fn local_yesterday_at_five_in_the_morning_is_leap_day() {
    let mut rows = lines(&["I arrived yesterday."]);
    rows[0].at = Moment(1_709_236_800_000);
    rows[0].utc_offset_min = Some(540);
    let chunk = &chunks(&rows, 0, false)[0];
    let owner = Owner::new("one", "two", "three").unwrap();
    let request = chunk.request(&model(&owner));
    let input: Value = serde_json::from_str(&request.input).unwrap();
    assert_eq!(input["new"][0]["date"], "2024-03-01");
    assert!(request.instructions.contains("local date"));
    let mut raw = item(1, &rows[0].text);
    raw["text"] = json!("I arrived on 2024-02-29.");
    raw["from"] = json!("2024-02-29");
    raw["through"] = json!("2024-02-29");
    raw["always"] = json!(true);
    let draft = draw(chunk, json!([raw]));
    let check = &draft.checks()[0];
    let input: Value = serde_json::from_str(&check.input).unwrap();
    assert_eq!(input["date"], "2024-03-01");
    assert!(check.instructions.contains("local date"));
    let result = finish(&draft, json!([{"number":1,"verdict":"supported"}]));
    let claim = &result.claims[0];
    assert_eq!(claim.said_at, Some(rows[0].at));
    assert_eq!(claim.utc_offset_min, Some(540));
    assert_eq!(claim.held.from, Some(Moment(1_709_132_400_000)));
    assert_eq!(claim.held.to, Some(Moment(1_709_218_800_000)));
}

#[test]
fn local_today_changes_at_year_end_between_eleven_and_one() {
    let mut rows = lines(&["Today", "Today", "Today"]);
    for (row, (ms, offset)) in rows.iter_mut().zip([
        (1_735_653_600_000, 540),
        (1_735_660_800_000, 540),
        (1_735_660_800_000, -210),
    ]) {
        row.at = Moment(ms);
        row.utc_offset_min = Some(offset);
    }
    let items: Vec<_> = ["2024-12-31", "2025-01-01", "2024-12-31"]
        .into_iter()
        .enumerate()
        .map(|(i, day)| {
            let mut raw = item(i + 1, "Today");
            raw["always"] = json!(true);
            raw["from"] = json!(day);
            raw["through"] = json!(day);
            raw
        })
        .collect();
    let draft = draw(&chunks(&rows, 0, false)[0], json!(items));
    let input: Value = serde_json::from_str(&draft.checks()[0].input).unwrap();
    assert_eq!(input["lines"][1][3], "2025-01-01");
    assert_eq!(input["lines"][2].as_array().unwrap().len(), 3);
    let starts = [1_735_570_800_000, 1_735_657_200_000, 1_735_615_800_000];
    for (entry, start) in draft.entries.iter().zip(starts) {
        assert_eq!(entry.claim.held.from, Some(Moment(start)));
        assert_eq!(entry.claim.held.to, Some(Moment(start + 86_400_000)));
    }
}

#[test]
fn local_midnights_include_fractional_hours_and_open_bounds() {
    for offset in [-210, 330, 345, 0] {
        let mut rows = lines(&["Today"]);
        rows[0].utc_offset_min = Some(offset);
        let mut raw = item(1, "Today");
        raw["from"] = json!("1970-01");
        let draft = draw(&chunks(&rows, 0, false)[0], json!([raw]));
        let span = draft.entries[0].claim.held;
        assert_eq!(span.from, Some(Moment(-i64::from(offset) * 60_000)));
        assert_eq!(span.to, None);
    }
}

#[test]
fn a_state_known_up_to_the_day_it_was_said_has_no_end() {
    // 2024-03-01 local, still 2024-02-29 in UTC.
    let text = "I have never been to Oslo.";
    let mut rows = lines(&[text]);
    rows[0].at = Moment(1_709_236_800_000);
    rows[0].utc_offset_min = Some(540);
    for (kind, from, through, ends) in [
        ("fact", None, "2024-03-01", false),
        ("opinion", None, "2024-03-01", false),
        // A known start, another day or an occurrence keeps its end.
        ("fact", Some("2024-03-01"), "2024-03-01", true),
        ("fact", None, "2024-02-29", true),
        ("fact", None, "2024-03", true),
        ("event", None, "2024-03-01", true),
    ] {
        let mut raw = item(1, text);
        raw["kind"] = json!(kind);
        raw["from"] = json!(from);
        raw["through"] = json!(through);
        let draft = draw(&chunks(&rows, 0, false)[0], json!([raw]));
        let held = draft.entries[0].claim.held;
        assert_eq!(held.to.is_some(), ends, "{kind} {from:?} {through}");
        assert_eq!(held.from.is_some(), from.is_some());
    }
}

#[test]
fn each_turn_once_as_new_with_bounded_context_and_stable_prefix() {
    let mut rows = lines(&["turn"; 54]);
    rows[25].text = "界".repeat(3000);
    rows[53].session = "other".into();
    let owner = Owner::new("one", "two", "three").unwrap();
    let requests: Vec<_> = chunks(&rows, 1, false)
        .iter()
        .map(|c| c.request(&model(&owner)))
        .collect();
    let mut seen = vec![];
    let mut sizes = vec![];
    for run in &requests {
        assert_eq!(requests[0].instructions, run.instructions);
        assert_eq!(requests[0].shape, run.shape);
        assert_eq!(requests[0].lane, run.lane);
        assert!(!run.input.contains("secret-"));
        let data: Value = serde_json::from_str(&run.input).unwrap();
        let new = data["new"].as_array().unwrap();
        sizes.push((new.len(), data["context_only"].as_array().unwrap().len()));
        for row in new {
            assert_eq!(row["date"], "1969-12-31");
            let n = usize::try_from(row["line"].as_u64().unwrap()).unwrap();
            assert_eq!(row["text"], rows[n - 1].text);
            seen.push(n);
        }
    }
    assert_eq!(sizes, [(24, 1), (1, 2), (24, 0), (3, 2), (1, 0)]);
    assert_eq!(seen, (2..=54).collect::<Vec<_>>());
}

#[test]
fn damaged_items_and_context_citations_do_not_hide_valid_neighbors() {
    let rows = lines(&["old", "🧭  CAFÉ\t  東京。", "next", "empty"]);
    let chunk = &chunks(&rows, 1, false)[0];
    let draft = draw(
        chunk,
        json!([item(2,"café 東京。"),null,item(1,"old"),item(4,"next"),
        {"line":4,"quote":"empty","text":[]},item(3,"next"),item(0,"")]),
    );
    assert!(draft.checks().is_empty());
    let result = draft.finish(&[]).unwrap();
    assert!(result.coverage.unreviewed.is_empty());
    assert_eq!(result.claims.len(), 2);
    let first = &result.claims[0];
    let q = &first.evidence[0];
    assert_eq!(
        &rows[1].text[usize::try_from(q.start).unwrap()..usize::try_from(q.end).unwrap()],
        "CAFÉ\t  東京。"
    );
    assert_eq!(q.line, rows[1].source);
    assert_eq!(first.holder, "Assistant");
    assert_eq!(
        (first.said_at, first.learned_at),
        (Some(Moment(-1)), Moment(42))
    );
    assert!(!first.fiction);
    assert!(first.derived_from.is_empty());
    assert_eq!(result.coverage.undrawn, [4]);
    assert_eq!(result.coverage.dropped.len(), 5);
    assert_eq!(result.coverage.dropped[2].reason, Reason::QuoteNotFound);
    assert_eq!(result.coverage.dropped[3].reason, Reason::MissingText);
}

#[test]
fn invalid_dates_or_labels_weaken_without_vetoing_words() {
    let rows = lines(&["Mia moved", "I sent it"]);
    let chunk = &chunks(&rows, 0, false)[0];
    let mut raw = item(1, "Mia moved");
    raw["from"] = json!("2023-02-29");
    raw["always"] = json!(true);
    raw["relation"] = json!(["Mia", "did", "moved"]);
    let mut other = item(2, "I sent it");
    other["kind"] = json!("page");
    other["relation"] = json!(["invented", "sent", "it"]);
    let result = draw(chunk, json!([raw, other])).finish(&[]).unwrap();
    assert_eq!(result.claims.len(), 2);
    for claim in result.claims {
        assert_eq!(claim.kind, Kind::Opinion);
        assert!(!claim.always);
        assert_eq!(claim.relation, None);
        assert_eq!(claim.held, Span::default());
    }
}

#[test]
fn only_the_persons_standing_request_can_survive_review_as_always() {
    let mut rows = lines(&[
        "I use footnotes.",
        "Please use footnotes in future replies.",
    ]);
    rows[0].speaker = "Pip".into();
    rows[0].person = false;
    rows[1].speaker = "Rio".into();
    let owner = Owner::new("studio", "Rio", "Pip").unwrap();
    let model = model(&owner);
    let chunk = &chunks(&rows, 0, false)[0];
    let run = chunk.request(&model);
    let data: Value = serde_json::from_str(&run.input).unwrap();
    assert_eq!(data["new"][0]["role"], "assistant");
    assert_eq!(data["new"][1]["role"], "person");
    let proposals: Vec<_> = rows
        .iter()
        .enumerate()
        .map(|(i, row)| {
            json!({"line":i+1,"quote":row.text,"text":row.text,"holder":row.speaker,
            "kind":"opinion","always":true})
        })
        .collect();
    let answer = Json(json!({"claims":proposals}).to_string());
    let draft = chunk
        .read(
            &model,
            &Asked {
                run: &run,
                answer: &answer,
            },
            Moment(42),
        )
        .unwrap();
    let check: Value = serde_json::from_str(&draft.checks()[0].input).unwrap();
    assert_eq!(check["claims"].as_array().unwrap().len(), 1);
    assert_eq!(check["claims"][0]["line"], 2);
    let kept = finish(&draft, json!([{"number":1,"verdict":"supported"}]));
    assert!(!kept.claims[0].always);
    assert!(kept.claims[1].always);
    let lowered = finish(&draft, json!([{"number":1,"verdict":"lower-label"}]));
    assert!(!lowered.claims[1].always);
    assert_eq!(lowered.claims[1].text, rows[1].text);
}

#[test]
fn earlier_context_can_resolve_a_value_without_becoming_its_source() {
    let mut rows = lines(&["We need a dozen crates.", "How many?", "Actually, sixteen."]);
    rows[0].speaker = "Rio".into();
    rows[1].speaker = "Pip".into();
    rows[1].person = false;
    rows[2].speaker = "Rio".into();
    let owner = Owner::new("studio", "Rio", "Pip").unwrap();
    let chunk = &chunks(&rows, 2, false)[0];
    let request = chunk.request(&model(&owner));
    let data: Value = serde_json::from_str(&request.input).unwrap();
    assert_eq!(data["context_only"][0]["role"], "person");
    assert_eq!(data["context_only"][1]["role"], "assistant");
    let raw = json!({"line":3,"text":"Rio needs sixteen crates.","quote":"Actually, sixteen.",
        "holder":"Rio","kind":"fact"});
    let answer = Json(json!({"claims":[raw]}).to_string());
    let draft = chunk
        .read(
            &model(&owner),
            &Asked {
                run: &request,
                answer: &answer,
            },
            Moment(42),
        )
        .unwrap();
    let result = finish(&draft, json!([{"number":1,"verdict":"supported"}]));
    assert_eq!(result.claims[0].holder, "Rio");
    assert_eq!(result.claims[0].evidence[0].line, rows[2].source);
    assert_eq!(result.claims[0].rests_on().len(), 1);
}

#[test]
fn only_a_doubtful_chunk_end_adds_one_following_line_in_the_same_session() {
    for (line, same_session, count) in [(24, true, 25), (23, true, 24), (24, false, 24)] {
        let mut rows = lines(&["turn"; 26]);
        rows[24].text = "clarification".into();
        rows[24].at = Moment(0);
        if !same_session {
            rows[24].session = "other".into();
        }
        let mut raw = item(line, "turn");
        raw["text"] = json!("turn 99");
        let draft = draw(&chunks(&rows, 0, false)[0], json!([raw]));
        let data: Value = serde_json::from_str(&draft.checks()[0].input).unwrap();
        let context = data["lines"].as_array().unwrap();
        assert_eq!(context.len(), count);
        if count == 25 {
            assert_eq!(
                context[24],
                json!([25, "Assistant", "clarification", "1970-01-01"])
            );
        }
    }
}

fn adjacent_claims() -> Draft {
    let mut rows = lines(&[
        "Mia's order?",
        "One moment",
        "Ready",
        "Go ahead",
        "2 pens",
        "3 pads",
    ]);
    rows[0].speaker = "User".into();
    let mut pens = item(5, "2 pens");
    pens["text"] = json!("Mia ordered 2 pens");
    pens["always"] = json!(true);
    let mut pads = item(6, "3 pads");
    pads["text"] = json!("Mia also ordered 3 pads");
    draw(
        &chunks(&rows, 2, false)[0],
        json!([null, item(3, "Ready"), pens, item(4, "Go ahead"), pads]),
    )
}

#[test]
fn adjacent_claims_share_ordered_context_and_only_doubtful_claims_get_numbers() {
    let draft = adjacent_claims();
    let [run] = draft.checks() else {
        panic!("expected one shared review")
    };
    let data: Value = serde_json::from_str(&run.input).unwrap();
    assert_eq!(
        data,
        json!({
            "fiction":false,
            "date":"1969-12-31",
            "lines":[
                [1,"User","Mia's order?"],
                [2,"Assistant","One moment"],
                [3,"Assistant","Ready"],
                [4,"Assistant","Go ahead"],
                [5,"Assistant","2 pens"],
                [6,"Assistant","3 pads"]
            ],
            "claims":[
                {"number":1,"line":5,"text":"Mia ordered 2 pens","kind":"fact","always":true},
                {"number":2,"line":6,"text":"Mia also ordered 3 pads","kind":"fact"}
            ]
        })
    );
}

#[test]
fn reversed_verdicts_apply_by_number_without_reordering_claims() {
    let result = finish(
        &adjacent_claims(),
        json!([{"number":2,"verdict":"unsupported"},{"number":1,"verdict":"supported"}]),
    );
    let texts: Vec<_> = result.claims.iter().map(|c| c.text.as_str()).collect();
    assert_eq!(texts, ["Ready", "Mia ordered 2 pens", "Go ahead"]);
    assert!(result.claims[1].always);
    assert!(result.coverage.unreviewed.is_empty());
    assert_eq!(result.coverage.undrawn, [6]);
    assert_eq!(result.coverage.dropped[1].item, 4);
    assert_eq!(result.coverage.dropped[1].reason, Reason::Unsupported);
}

#[test]
fn missing_or_conflicting_verdicts_lower_only_the_affected_original_item() {
    let draft = adjacent_claims();
    let second = json!({"number":2,"verdict":"supported"});
    for verdicts in [
        json!([second]),
        json!([{"number":1,"verdict":"unsupported"},second,{"number":1,"verdict":"supported"}]),
        json!([{"number":1,"verdict":"supported","rewrite":"yes"},second]),
        json!([{"number":1,"verdict":"maybe"},second]),
        json!([{"number":1,"verdict":null},second]),
        json!([{"number":1,"verdict":42},second]),
        json!([{"number":1},second]),
        json!([null, second]),
    ] {
        let result = finish(&draft, verdicts);
        let [ready, pens, go, pads] = result.claims.as_slice() else {
            panic!("an unusable verdict must not discard a claim")
        };
        assert_eq!(
            (ready.kind, go.kind, pads.kind),
            (Kind::Fact, Kind::Fact, Kind::Fact)
        );
        assert_eq!(pens.text, "Mia ordered 2 pens");
        assert_eq!(pens.kind, Kind::Opinion);
        assert!(!pens.always);
        assert!(result.coverage.undrawn.is_empty());
        let [note] = result.coverage.unreviewed.as_slice() else {
            panic!("only the first proposal lacks a usable verdict")
        };
        assert_eq!((note.item, note.line), (2, 5));
    }
}

#[test]
fn empty_verdicts_lower_all_proposals_and_report_original_positions() {
    let result = finish(&adjacent_claims(), json!([]));
    let kinds: Vec<_> = result.claims.iter().map(|c| c.kind).collect();
    assert_eq!(
        kinds,
        [Kind::Fact, Kind::Opinion, Kind::Fact, Kind::Opinion]
    );
    let positions: Vec<_> = result
        .coverage
        .unreviewed
        .iter()
        .map(|n| (n.item, n.line))
        .collect();
    assert_eq!(positions, [(2, 5), (4, 6)]);
}

#[test]
fn review_has_three_distinct_outcomes_and_no_authority_to_rewrite() {
    let rows = lines(&["outside", "before", "I bought 2 pens", "after", "remote"]);
    let chunk = &chunks(&rows, 0, false)[0];
    let mut raw = item(3, "I bought 2 pens");
    raw["text"] = json!("Assistant bought 9 pens");
    raw["from"] = json!("1969");
    let draft = draw(chunk, json!([item(2, "before"), raw]));
    let req = &draft.checks()[0];
    let review = |verdict: &str| finish(&draft, json!([{"number":1,"verdict":verdict}]));
    let supported = review("supported");
    assert_eq!(supported.claims[1].kind, Kind::Fact);
    assert_ne!(supported.claims[1].held, Span::default());
    let lowered = review("lower-label");
    assert!(lowered.coverage.unreviewed.is_empty());
    assert_eq!(lowered.claims[1].text, "Assistant bought 9 pens");
    assert_eq!(lowered.claims[1].kind, Kind::Opinion);
    assert_eq!(lowered.claims[1].held, Span::default());
    let rejected = review("unsupported");
    assert!(rejected.coverage.unreviewed.is_empty());
    assert_eq!(rejected.claims.len(), 1);
    assert_eq!(rejected.coverage.undrawn, [1, 3, 4, 5]);
    assert_eq!(rejected.coverage.dropped[0].reason, Reason::Unsupported);
    assert_eq!(draft.finish(&[]).unwrap_err(), Error::MissingOrExtraChecks);
    for body in [
        r#"{"verdict":"unsupported","rewrite":"yes"}"#,
        r#"{"verdicts":null}"#,
        r#"{"verdicts":{}}"#,
        r#"{"verdicts":[],"rewrite":"yes"}"#,
        "[]",
        "{",
    ] {
        let answer = Json(body.into());
        assert_eq!(
            draft
                .finish(&[Asked {
                    run: req,
                    answer: &answer
                }])
                .unwrap_err(),
            Error::Unreadable,
            "{body}"
        );
    }
    let answer = Json(r#"{"verdicts":[]}"#.into());
    let mut wrong = req.clone();
    wrong.input.clear();
    assert_eq!(
        draft
            .finish(&[Asked {
                run: &wrong,
                answer: &answer
            }])
            .unwrap_err(),
        Error::WrongRequest
    );
}

#[test]
fn attribution_comes_from_the_source_and_simulation_stays_separate() {
    let rows = lines(&["Léo says rain"]);
    let mut raw = item(1, "Léo says rain");
    raw["holder"] = json!("Léo");
    raw["kind"] = json!("hearsay");
    raw["origin"] = json!("Léo");
    raw["about"] = json!(["Léo", "unrelated", 42]);
    raw["always"] = json!(true);
    raw["fiction"] = json!(false);
    let draft = draw(&chunks(&rows, 0, true)[0], json!([raw]));
    let result = finish(&draft, json!([{"number":1,"verdict":"supported"}]));
    let claim = &result.claims[0];
    assert_eq!(claim.holder, "Assistant");
    assert_eq!(claim.origin.as_deref(), Some("Léo"));
    assert_eq!(claim.about, ["Léo"]);
    assert_eq!(claim.kind, Kind::Hearsay);
    assert!(claim.fiction && !claim.always);
}

#[test]
fn changes_are_events_and_never_directly_replace_an_old_claim() {
    let rows = lines(&["I left Elm"]);
    let mut raw = item(1, "I left Elm");
    raw["kind"] = json!("event");
    raw["from"] = json!("1969-12-31");
    raw["relation"] = json!(["I", "left", "Elm"]);
    let chunk = &chunks(&rows, 0, false)[0];
    for link in [
        json!([1, "reread"]),
        json!([2, "ended"]),
        json!([0, "changed"]),
        json!([1, "corrected"]),
    ] {
        raw["replaces"] = link;
        let result = draw(chunk, json!([raw])).finish(&[]).unwrap();
        let claim = &result.claims[0];
        assert_eq!(claim.kind, Kind::Event);
        assert_eq!(claim.held.from, Some(Moment(-86_400_000)));
        assert_eq!(claim.relation.as_ref().unwrap().object, "Elm");
        assert!(claim.replaces.is_none());
    }
}

#[test]
fn background_is_citable_once_and_available_to_independent_later_chunks() {
    let mut rows = lines(&["turn"; 26]);
    rows[0].speaker.clear();
    rows[0].person = false;
    rows[0].text = "Mia is Leo's aunt".into();
    let all = chunks(&rows, 0, false);
    let mut raw = item(1, &rows[0].text);
    raw["holder"] = json!("");
    raw["always"] = json!(true);
    let first = draw(&all[0], json!([raw])).finish(&[]).unwrap();
    assert_eq!(first.claims[0].holder, "");
    assert_eq!(first.claims[0].kind, Kind::Fact);
    assert!(!first.claims[0].always);
    let owner = Owner::new("one", "two", "three").unwrap();
    let data: Value = serde_json::from_str(&all[1].request(&model(&owner)).input).unwrap();
    assert_eq!(data["context_only"][0]["text"], rows[0].text);
    assert_eq!(
        draw(&all[1], json!([raw]))
            .finish(&[])
            .unwrap()
            .coverage
            .dropped[0]
            .reason,
        Reason::NotNewLine
    );
}

#[test]
fn review_sees_the_whole_line_even_when_the_quote_is_clipped() {
    let text = "I speak French.";
    for line in [
        "It is not true that I speak French.",
        "Bob thinks that I speak French.",
        "Imagine I speak French.",
        "I speak French only if asked.",
        "I speak French?",
    ] {
        let rows = lines(&[line]);
        for quote in [line, text.trim_end_matches('.')] {
            let mut raw = item(1, text);
            raw["quote"] = json!(quote);
            let draft = draw(&chunks(&rows, 0, false)[0], json!([raw]));
            assert_eq!(draft.checks().len(), 1, "{line} / {quote}");
            let input: Value = serde_json::from_str(&draft.checks()[0].input).unwrap();
            assert_eq!(input["lines"][0][2], line);
            assert_eq!(input["claims"][0]["text"], text);
            let kept = finish(&draft, json!([{"number":1,"verdict":"supported"}]));
            assert_eq!(kept.claims[0].kind, Kind::Fact);
        }
    }
}

#[test]
fn exact_clipped_quote_cannot_bypass_review() {
    let rows = lines(&["It is not true that I speak French."]);
    let draft = draw(
        &chunks(&rows, 0, false)[0],
        json!([item(1, "I speak French.")]),
    );
    let input: Value = serde_json::from_str(&draft.checks()[0].input).unwrap();
    assert_eq!(input["lines"][0][2], rows[0].text);
    assert_eq!(finish(&draft, json!([])).claims.len(), 1);
}

#[test]
fn paraphrase_of_a_clipped_quote_needs_review() {
    for (line, quote, text) in [
        (
            "It is not true that I speak French.",
            "I speak French",
            "Assistant speaks French.",
        ),
        (
            "I never said that I moved to Oslo.",
            "I moved to Oslo",
            "Assistant moved to Oslo.",
        ),
        (
            "I doubt that my sister lives in Oslo.",
            "my sister lives in Oslo",
            "Assistant's sister lives in Oslo.",
        ),
        (
            "I will move to Oslo if I get the job.",
            "I will move to Oslo",
            "Assistant will move to Oslo.",
        ),
    ] {
        let mut raw = item(1, text);
        raw["quote"] = json!(quote);
        let rows = lines(&[line]);
        let draft = draw(&chunks(&rows, 0, false)[0], json!([raw]));
        assert_eq!(draft.checks().len(), 1, "{line}");
        let input: Value = serde_json::from_str(&draft.checks()[0].input).unwrap();
        assert_eq!(input["lines"][0][2], line);
    }
    for (line, quote) in [
        ("Hello! I speak French. Welcome.", "I speak French."),
        ("Hello! I speak French. Welcome.", "I speak French"),
        ("I speak French", "I speak French"),
    ] {
        let mut raw = item(1, "Assistant speaks French.");
        raw["quote"] = json!(quote);
        let rows = lines(&[line]);
        let draft = draw(&chunks(&rows, 0, false)[0], json!([raw]));
        assert!(draft.checks().is_empty(), "{line} / {quote}");
    }
}

#[test]
fn wrapped_prose_is_one_sentence_but_list_items_are_not() {
    for (line, reviews) in [
        ("It is not true that\nI speak French.", 1),
        ("- It is not true that\n  I speak French.", 1),
        ("I speak French\nif asked.", 1),
        ("- One thing\n- I speak French\n- Another", 0),
        ("Notes\n\nI speak French\n\nMore", 0),
        ("Notes:\n\n- I speak French\n\nMore", 0),
    ] {
        let mut raw = item(1, "Assistant speaks French.");
        raw["quote"] = json!("I speak French");
        let rows = lines(&[line]);
        let draft = draw(&chunks(&rows, 0, false)[0], json!([raw]));
        assert_eq!(draft.checks().len(), reviews, "{line}");
    }
}

#[test]
fn complete_sentence_inside_a_line_needs_no_extra_check() {
    let rows = lines(&["Hello! I speak French. Welcome."]);
    for quote in [&rows[0].text[..], "I speak French."] {
        let mut raw = item(1, "I speak French.");
        raw["quote"] = json!(quote);
        let draft = draw(&chunks(&rows, 0, false)[0], json!([raw]));
        assert_eq!(draft.finish(&[]).unwrap().claims.len(), 1);
    }
}

#[test]
fn dropping_a_qualifier_needs_review_even_with_high_overlap() {
    let rows = lines(&["I do not speak French."]);
    let mut raw = item(1, &rows[0].text);
    raw["text"] = json!("I do speak French.");
    let draft = draw(&chunks(&rows, 0, false)[0], json!([raw]));
    let result = finish(&draft, json!([{"number":1,"verdict":"unsupported"}]));
    assert!(result.claims.is_empty());
}

#[test]
fn length_limits_preserve_bounded_evidence_and_report_missing_support() {
    let rows = lines(&[
        "A",
        "B",
        &"界".repeat(1025),
        &format!("{} Yes.", "界".repeat(1025)),
    ]);
    let mut raw = item(1, "A");
    raw["text"] = json!("界".repeat(513));
    raw["about"] = json!(vec!["A"; 17]);
    let mut long = item(4, &rows[3].text);
    long["text"] = json!("Yes.");
    let draft = draw(
        &chunks(&rows, 0, false)[0],
        json!([raw, item(2, "B"), item(3, &rows[2].text), long]),
    );
    let check: Value = serde_json::from_str(&draft.checks()[0].input).unwrap();
    assert_eq!(check["claims"].as_array().unwrap().len(), 1);
    assert_eq!(check["claims"][0]["line"], 4);
    assert_eq!(check["lines"][3][2], rows[3].text);
    let result = finish(&draft, json!([{"number":1,"verdict":"supported"}]));
    assert_eq!(result.claims.len(), 3);
    assert_eq!(result.claims[2].evidence[0].start, 3076);
    assert_eq!(result.claims[0].text, "A");
    assert_eq!(result.claims[0].about.len(), 16);
    assert_eq!(result.coverage.undrawn, [3]);
    assert_eq!(result.coverage.dropped[0].reason, Reason::NoBoundedEvidence);
}
