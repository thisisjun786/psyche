// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use crate::mind::claim::{Kind, Ref};
use crate::mind::ports::Said;
use psyche_types::{CallProfile, Json};
use serde_json::json;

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
    static PROFILE: std::sync::OnceLock<CallProfile> = std::sync::OnceLock::new();
    Model {
        owner,
        profile: PROFILE.get_or_init(|| CallProfile::new("local", "low")),
        layers: false,
    }
}

fn item(line: usize, text: &str) -> Value {
    json!({"line":line,"text":text,"holder":"Assistant","kind":"fact"})
}

fn draw(chunk: &Chunk<'_>, items: Value) -> Formed {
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

#[test]
fn explicit_utc_keeps_the_original_prompts_and_input() {
    let owner = Owner::new("one", "two", "three").unwrap();
    let requests = |offset| {
        let mut rows = lines(&["Remember this."]);
        rows[0].utc_offset_min = offset;
        let chunk = &chunks(&rows, 0, false)[0];
        chunk.request(&model(&owner))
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
    let result = draw(chunk, json!([raw]));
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
    let result = draw(&chunks(&rows, 0, false)[0], json!(items));
    let starts = [1_735_570_800_000, 1_735_657_200_000, 1_735_615_800_000];
    for (entry, start) in result.claims.iter().zip(starts) {
        assert_eq!(entry.held.from, Some(Moment(start)));
        assert_eq!(entry.held.to, Some(Moment(start + 86_400_000)));
    }
}

#[test]
fn local_midnights_include_fractional_hours_and_open_bounds() {
    for offset in [-210, 330, 345, 0] {
        let mut rows = lines(&["Today"]);
        rows[0].utc_offset_min = Some(offset);
        let mut raw = item(1, "Today");
        raw["from"] = json!("1970-01");
        let result = draw(&chunks(&rows, 0, false)[0], json!([raw]));
        let span = result.claims[0].held;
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
        let result = draw(&chunks(&rows, 0, false)[0], json!([raw]));
        let held = result.claims[0].held;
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
    assert_eq!(sizes, [(52, 1), (1, 0)]);
    assert_eq!(seen, (2..=54).collect::<Vec<_>>());
}

#[test]
fn only_the_persons_standing_request_can_be_marked_always() {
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
            json!({"line":i+1,"text":row.text,"holder":row.speaker,
            "kind":"opinion","always":true})
        })
        .collect();
    let answer = Json(json!({"claims":proposals}).to_string());
    let result = chunk
        .read(
            &model,
            &Asked {
                run: &run,
                answer: &answer,
            },
            Moment(42),
        )
        .unwrap();
    assert!(!result.claims[0].always);
    assert!(result.claims[1].always);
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
    let raw = json!({"line":3,"text":"Rio needs sixteen crates.",
        "holder":"Rio","kind":"fact"});
    let answer = Json(json!({"claims":[raw]}).to_string());
    let result = chunk
        .read(
            &model(&owner),
            &Asked {
                run: &request,
                answer: &answer,
            },
            Moment(42),
        )
        .unwrap();
    assert_eq!(result.claims[0].holder, "Rio");
    assert_eq!(result.claims[0].evidence[0].line, rows[2].source);
    assert_eq!(result.claims[0].rests_on().len(), 1);
}

#[test]
fn attribution_comes_from_the_source_and_simulation_stays_separate() {
    let rows = lines(&["Léo says rain"]);
    let mut raw = item(1, "Léo says rain");

    raw["kind"] = json!("hearsay");
    raw["origin"] = json!("Léo");
    raw["about"] = json!(["Léo", "unrelated"]);
    raw["always"] = json!(true);

    let result = draw(&chunks(&rows, 0, true)[0], json!([raw]));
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
    let result = draw(chunk, json!([raw]));
    let claim = &result.claims[0];
    assert_eq!(claim.kind, Kind::Event);
    assert_eq!(claim.held.from, Some(Moment(-86_400_000)));
    assert_eq!(claim.relation.as_ref().unwrap().object, "Elm");
    assert!(claim.replaces.is_none());
}

#[test]
fn background_is_citable_once_and_available_to_independent_later_chunks() {
    let mut rows = lines(&["turn"; 26]);
    rows[23].text = "x".repeat(60_000);
    rows[0].speaker.clear();
    rows[0].person = false;
    rows[0].text = "Mia is Leo's aunt".into();
    let all = chunks(&rows, 0, false);
    let mut raw = item(1, &rows[0].text);
    raw["holder"] = json!("");
    raw["always"] = json!(true);
    let first = draw(&all[0], json!([raw]));
    assert_eq!(first.claims[0].holder, "");
    assert_eq!(first.claims[0].kind, Kind::Fact);
    assert!(!first.claims[0].always);
    let owner = Owner::new("one", "two", "three").unwrap();
    let data: Value = serde_json::from_str(&all[1].request(&model(&owner)).input).unwrap();
    assert_eq!(data["context_only"][0]["text"], rows[0].text);
    assert_eq!(
        draw(&all[1], json!([raw])).coverage.dropped[0].reason,
        Reason::NotNewLine
    );
}

#[test]
fn compact_claims_are_guarded_independently() {
    let mut rows = lines(&[
        "Old",
        "Use footnotes.",
        " ",
        "Try Peru.",
        "No source",
        "Hello",
    ]);
    rows[3].person = false;
    rows[3].speaker = "Pip".into();
    rows[4].source.id.clear();
    let chunk = &chunks(&rows, 1, false)[0];
    let answer = json!([
        {"line":2,"holder":"Assistant","kind":"fact","text":"Use footnotes.","always":true},
        {"line":4,"holder":"Assistant","kind":"fact","text":"I chose Peru.","always":true},
        {"line":4,"holder":"Pip","kind":"opinion","text":"Try Peru.","always":true},
        {"line":2,"holder":"Assistant","kind":"fact","text":"Bad","always":"true"},
        {"line":2,"holder":"Assistant","kind":"page","text":"Bad"},
        item(0,"Bad"),item(1,"Old"),item(3,"Blank"),item(5,"No source"),item(7,"Bad"),
        item(6,"Hello")
    ]);
    let result = draw(chunk, answer);
    assert_eq!(result.claims.len(), 3);
    assert!(result.claims[0].always);
    assert_eq!(result.claims[1].holder, "Pip");
    assert!(!result.claims[1].always);
    assert_eq!(result.coverage.dropped.len(), 8);
    assert_eq!(result.claims[0].evidence[0].line, rows[1].source);
}

#[test]
fn standing_requests_cannot_drop_conditions_or_negations() {
    for (source, text) in [
        ("Do not use metric units.", "use metric units."),
        (
            "Only for this answer,\nuse metric units.",
            "use metric units.",
        ),
        (
            "Use metric units unless I ask otherwise.",
            "Use metric units",
        ),
        ("Use miles. I live in Oslo.", "Use metric units."),
        (
            "The example says: \"Use metric units.\"",
            "Use metric units.",
        ),
    ] {
        let rows = lines(&[source]);
        let mut raw = item(1, text);
        raw["always"] = json!(true);
        let result = draw(&chunks(&rows, 0, false)[0], json!([raw]));
        assert!(!result.claims[0].always, "{source}");
    }
}

#[test]
fn leaf_cuts_keep_global_line_numbers_and_fit_whole_exchanges() {
    use psyche_outlets::past::LineGroup;
    let large = "x".repeat(40_000);
    let mut rows = lines(&[
        "read",
        "first",
        &large,
        "calling",
        &"y".repeat(30_000),
        "tail",
    ]);
    rows[3].person = false;
    rows[4].person = false;
    let groups =
        [(0, 1), (0, 2), (2, 3), (2, 4), (2, 4), (5, 6)].map(|(after_cut, exchange)| LineGroup {
            after_cut,
            exchange,
        });
    let parts = grouped_chunks(&rows, 1, false, &groups);
    assert_eq!(
        parts.iter().map(|c| c.new.clone()).collect::<Vec<_>>(),
        [1..2, 2..3, 3..5, 5..6]
    );
    assert_eq!(
        draw(&parts[2], json!([item(4, "calling")])).claims[0].evidence[0].line,
        rows[3].source
    );
    assert_eq!(grouped_chunks(&rows, 4, false, &groups)[0].new, 4..5);
}

#[test]
fn the_cap_moves_a_question_with_its_answer_inside_one_leaf() {
    use psyche_outlets::past::LineGroup;
    let mut rows = lines(&["first", &"a".repeat(40_000), "second", &"b".repeat(30_000)]);
    rows[1].person = false;
    rows[3].person = false;
    let groups = [2, 3, 4, 5].map(|exchange| LineGroup {
        after_cut: 1,
        exchange,
    });
    let parts = grouped_chunks(&rows, 0, false, &groups);
    assert_eq!(
        parts.iter().map(|c| c.new.clone()).collect::<Vec<_>>(),
        [0..2, 2..4]
    );
}

#[test]
fn only_a_host_with_workspaces_asks_what_is_personal() {
    use crate::mind::claim::Layer;
    let owner = Owner::new("one", "two", "three").unwrap();
    let plain = model(&owner);
    let layered = Model {
        layers: true,
        ..model(&owner)
    };
    let mut rows = lines(&["I like tabs.", "I like tabs."]);
    rows[1].person = false;
    let layers = |rows: &[Said], model: &Model<'_>, kind: &str, fiction| {
        let chunk = &chunks(rows, 0, fiction)[0];
        let run = chunk.request(model);
        let items: Vec<_> = [1, 2]
            .map(|line| {
                let mut raw = item(line, "I like tabs.");
                raw["kind"] = json!(kind);
                raw["personal"] = json!(true);
                raw
            })
            .into();
        let answer = Json(json!({ "claims": items }).to_string());
        let asked = Asked {
            run: &run,
            answer: &answer,
        };
        let formed = chunk.read(model, &asked, Moment(42)).unwrap();
        formed.claims.iter().map(|c| c.layer).collect::<Vec<_>>()
    };
    let read = |model: &Model<'_>, kind: &str, fiction| layers(&rows, model, kind, fiction);
    let hidden = [Layer::Workspace; 2];
    assert_eq!(
        read(&layered, "opinion", false),
        [Layer::Personal, Layer::Workspace]
    );
    assert_eq!(read(&layered, "hearsay", false), hidden);
    assert_eq!(read(&layered, "opinion", true), hidden);
    assert_eq!(read(&plain, "opinion", false), hidden);
    // The host knows a relay even when the model calls it an opinion.
    let mut relayed = rows.clone();
    relayed[0].of = Some(psyche_outlets::past::Of::Relay((&rows[1].source).into()));
    assert_eq!(layers(&relayed, &layered, "opinion", false), hidden);

    let chunk = &chunks(&rows, 0, false)[0];
    let (before, after) = (chunk.request(&plain), chunk.request(&layered));
    assert!(!format!("{before:?}").contains("personal"));
    assert!(after.instructions.starts_with(&before.instructions));
    assert!(after.shape.schema.0.contains(r#""personal""#));
    assert_eq!(after.input, before.input);
}
