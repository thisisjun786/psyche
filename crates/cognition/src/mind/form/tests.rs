// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use crate::mind::claim::{Kind, Ref};
use crate::mind::ports::Said;
use psys_types::{CallProfile, Json};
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
            other: false,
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
    let answer = Json(json!({"claims":items}).to_string());
    chunk.read(&answer, false, Moment(42)).unwrap()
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
fn a_request_about_conduct_is_an_ordinary_fact_of_its_speaker() {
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
    assert!(
        run.instructions
            .contains("a plain fact about what the person asked")
    );
    assert!(!format!("{run:?}").contains("always"));
    let proposals: Vec<_> = rows
        .iter()
        .enumerate()
        .map(|(i, row)| {
            json!({"line":i+1,"text":format!("{} asked for footnotes.", row.speaker),
            "holder":row.speaker,"kind":"fact"})
        })
        .collect();
    let answer = Json(json!({"claims":proposals}).to_string());
    let result = chunk.read(&answer, false, Moment(42)).unwrap();
    let [reply, asked] = result.claims.as_slice() else {
        panic!("{:?}", result.coverage)
    };
    assert_eq!((&*reply.holder, &*asked.holder), ("Pip", "Rio"));
    assert_eq!(
        (asked.kind, &*asked.text),
        (Kind::Fact, "Rio asked for footnotes.")
    );
    // An answer that still marks one is not in the requested shape.
    let marked = json!([{"line":2,"text":"Use footnotes.","holder":"Rio","kind":"fact",
        "always":true}]);
    assert!(draw(chunk, marked).claims.is_empty());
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
    let result = chunk.read(&answer, false, Moment(42)).unwrap();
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

    let result = draw(&chunks(&rows, 0, true)[0], json!([raw]));
    let claim = &result.claims[0];
    assert_eq!(claim.holder, "Assistant");
    assert_eq!(claim.origin.as_deref(), Some("Léo"));
    assert_eq!(claim.about, ["Léo"]);
    assert_eq!(claim.kind, Kind::Hearsay);
    assert!(claim.fiction);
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
    rows[23].text = "x".repeat(58_000);
    rows[0].speaker.clear();
    rows[0].person = false;
    rows[0].text = "Mia is Leo's aunt".into();
    let all = chunks(&rows, 0, false);
    let mut raw = item(1, &rows[0].text);
    raw["holder"] = json!("");
    let first = draw(&all[0], json!([raw]));
    assert_eq!(first.claims[0].holder, "");
    assert_eq!(first.claims[0].kind, Kind::Fact);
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
        {"line":2,"holder":"Assistant","kind":"fact","text":"Use footnotes."},
        {"line":4,"holder":"Assistant","kind":"fact","text":"I chose Peru."},
        {"line":4,"holder":"Pip","kind":"opinion","text":"Try Peru."},
        {"line":2,"holder":"Assistant","kind":"fact","text":"Bad","personal":"true"},
        {"line":2,"holder":"Assistant","kind":"page","text":"Bad"},
        item(0,"Bad"),item(1,"Old"),item(3,"Blank"),item(5,"No source"),item(7,"Bad"),
        item(6,"Hello")
    ]);
    let result = draw(chunk, answer);
    assert_eq!(result.claims.len(), 3);
    assert_eq!(result.claims[1].holder, "Pip");
    assert_eq!(result.coverage.dropped.len(), 8);
    assert_eq!(result.claims[0].evidence[0].line, rows[1].source);
}

#[test]
fn leaf_cuts_keep_global_line_numbers_and_fit_whole_exchanges() {
    use psys_outlets::past::LineGroup;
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
    let parts = grouped_chunks(&rows, 1, false, &groups, &Lens::default());
    assert_eq!(
        parts.iter().map(|c| c.new.clone()).collect::<Vec<_>>(),
        [1..2, 2..3, 3..5, 5..6]
    );
    assert_eq!(
        draw(&parts[2], json!([item(4, "calling")])).claims[0].evidence[0].line,
        rows[3].source
    );
    assert_eq!(
        grouped_chunks(&rows, 4, false, &groups, &Lens::default())[0].new,
        4..5
    );
}

#[test]
fn the_cap_moves_a_question_with_its_answer_inside_one_leaf() {
    use psys_outlets::past::LineGroup;
    let mut rows = lines(&["first", &"a".repeat(40_000), "second", &"b".repeat(30_000)]);
    rows[1].person = false;
    rows[3].person = false;
    let groups = [2, 3, 4, 5].map(|exchange| LineGroup {
        after_cut: 1,
        exchange,
    });
    let parts = grouped_chunks(&rows, 0, false, &groups, &Lens::default());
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
        let items: Vec<_> = [1, 2]
            .map(|line| {
                let mut raw = item(line, "I like tabs.");
                raw["kind"] = json!(kind);
                raw["personal"] = json!(true);
                raw
            })
            .into();
        let answer = Json(json!({ "claims": items }).to_string());
        let formed = chunk.read(&answer, model.layers, Moment(42)).unwrap();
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
    relayed[0].of = Some(psys_outlets::past::Of::Relay((&rows[1].source).into()));
    assert_eq!(layers(&relayed, &layered, "opinion", false), hidden);

    let chunk = &chunks(&rows, 0, false)[0];
    let (before, after) = (chunk.request(&plain), chunk.request(&layered));
    assert!(!format!("{before:?}").contains("personal"));
    assert!(after.instructions.starts_with(&before.instructions));
    assert!(after.shape.schema.0.contains(r#""personal""#));
    assert_eq!(after.input, before.input);
}

fn dialogue() -> Vec<Said> {
    let reply = format!(
        "Oslo is lovely in May. {} Shall I book the Tuesday train?",
        "There is a lot to see. ".repeat(60)
    );
    let mut rows = lines(&[
        "Where should I go? I dislike crowds.",
        &reply,
        "Yes, do that.",
        "Ticket 77 booked.",
        "Done.",
        "I will join you.",
    ]);
    for (row, speaker) in
        rows.iter_mut()
            .zip(["Rio", "Pip", "Rio", "tool:book:Done", "Pip", "Mina"])
    {
        row.speaker = speaker.into();
        row.person = speaker == "Rio";
    }
    rows
}

#[test]
fn each_source_filter_shows_only_its_lines_and_keeps_their_numbers() {
    let owner = Owner::new("studio", "Rio", "Pip").unwrap();
    let rows = dialogue();
    let request = |filter| {
        let lens = Lens::new(filter, owner.agent());
        let chunk = grouped_chunks(&rows, 0, false, &[], &lens).remove(0);
        assert_eq!(chunk.new_lines().len(), rows.len());
        chunk.request(&model(&owner))
    };
    let shown = |filter| {
        let data: Value = serde_json::from_str(&request(filter).input).unwrap();
        let new = data["new"].as_array().unwrap();
        new.iter()
            .map(|row| {
                let line = usize::try_from(row["line"].as_u64().unwrap()).unwrap();
                (line, row["text"].as_str().unwrap().to_owned())
            })
            .collect::<Vec<_>>()
    };
    let full = |i: usize| (i, rows[i - 1].text.clone());

    let all = request(ExtractSourceFilter::All);
    assert_eq!(all, chunks(&rows, 0, false)[0].request(&model(&owner)));
    assert_eq!(
        shown(ExtractSourceFilter::All),
        (1..=6).map(full).collect::<Vec<_>>()
    );

    let some = shown(ExtractSourceFilter::PersonAndActions);
    for i in [1, 3, 4, 5, 6] {
        assert_eq!(some[i - 1], full(i));
    }
    let reply = &some[1].1;
    assert!(reply.starts_with("Oslo is lovely in May."), "{reply}");
    assert!(
        reply.ends_with("Shall I book the Tuesday train?"),
        "{reply}"
    );
    assert!(reply.contains(" […] ") && source::size(reply) <= source::REPLY);
    let short = request(ExtractSourceFilter::PersonAndActions);
    assert!(short.instructions.starts_with(&all.instructions));
    assert_eq!(short.shape, all.shape);

    assert_eq!(shown(ExtractSourceFilter::PersonOnly), [full(1), full(3)]);
    assert_eq!(shown(ExtractSourceFilter::None), []);
}

#[test]
fn lookups_and_listed_build_output_cost_an_extraction_nothing() {
    let failure = "error: failed to run custom build command for `ring`\n\
        /w/target/debug/build/ring-1a/build-script-build exited with 1\n";
    let listed = "/w/target/debug/build/ring-1a/out.o\n\
        target/debug/build/ring-1a/out.rs:12:use std::fs;\n./node_modules/a/index.js\n";
    let mut rows = lines(&[
        "Use tokio, never async-std.",
        &"src/a.rs:1:use tokio;\n".repeat(5_000),
        listed,
        &format!("{listed}{failure}"),
        "Switched to tokio.",
    ]);
    for (row, speaker) in rows.iter_mut().skip(1).zip([
        "tool:grep:Done",
        "tool:shell:Done",
        "tool:shell:Failed",
        "Pip",
    ]) {
        row.speaker = speaker.into();
        row.person = false;
    }
    let owner = Owner::new("studio", "Rio", "Pip").unwrap();
    let lens = Lens::new(ExtractSourceFilter::default(), owner.agent());
    let chunks = grouped_chunks(&rows, 0, false, &[], &lens);
    assert_eq!(chunks.len(), 1);
    // Every line is settled, so nothing is read again.
    assert_eq!(chunks[0].new_lines().len(), rows.len());
    let data: Value = serde_json::from_str(&chunks[0].request(&model(&owner)).input).unwrap();
    let new = data["new"].as_array().unwrap();
    let shown: Vec<_> = new
        .iter()
        .map(|row| (row["line"].as_u64().unwrap(), row["text"].as_str().unwrap()))
        .collect();
    assert_eq!(
        shown,
        [
            (1, rows[0].text.as_str()),
            (4, failure.trim().replace('\n', " ").as_str()),
            (5, rows[4].text.as_str())
        ]
    );
}

#[test]
fn a_shortened_reply_is_bounded_in_any_script_and_a_short_one_is_untouched() {
    let mut row = dialogue().remove(1);
    let lens = Lens::new(ExtractSourceFilter::PersonAndActions, "Pip");
    for (text, cut) in [
        (" Fine.\n".to_owned(), false),
        ("a".repeat(source::REPLY), false),
        ("a".repeat(source::REPLY + 1), true),
        ("네, 화요일 기차를 예약할게요. ".repeat(30), true),
        ("明日の予定を確認しました。".repeat(30), true),
        ("\"\\\n\t\u{1}".repeat(90), true),
        ("👩‍👩‍👧 ".repeat(90), true),
    ] {
        let shown = lens.text(&row, &text);
        assert!(source::size(&shown) <= source::REPLY, "{shown}");
        assert_eq!(shown.contains('…'), cut, "{shown}");
        if cut {
            let (head, tail) = shown.split_once(" […] ").unwrap();
            assert!(!head.is_empty() && !tail.is_empty());
            assert!(text.trim().starts_with(head) && text.trim().ends_with(tail));
        } else {
            assert_eq!(shown, text);
        }
    }
    // The person can share the agent's label and is never shortened.
    let long = "a ".repeat(400);
    row.person = true;
    assert_eq!(lens.text(&row, &long), long);
}

#[test]
fn claims_keep_exact_support_and_cannot_cite_a_line_that_was_left_out() {
    let rows = dialogue();
    let read = |filter, layers| {
        let lens = Lens::new(filter, "Pip");
        let chunk = grouped_chunks(&rows, 0, false, &[], &lens).remove(0);
        let item = |line: usize, text: &str, personal: bool| {
            let mut raw = item(line, text);
            raw["holder"] = json!(rows[line - 1].speaker);
            if personal {
                raw["personal"] = json!(true);
            }
            raw
        };
        let answer = json!({"claims":[
            item(1, "I dislike crowds.", true),
            item(2, "Shall I book the Tuesday train?", true),
            item(4, "Ticket 77 booked.", false),
        ]});
        let answer = Json(answer.to_string());
        // The reply arrives after the request, against the same selection.
        chunk.replay()(&rows)
            .read(&answer, layers, Moment(42))
            .unwrap()
    };
    use crate::mind::claim::Layer;
    let formed = read(ExtractSourceFilter::PersonAndActions, true);
    assert_eq!(formed.claims.len(), 3);
    for (claim, line) in formed.claims.iter().zip([0, 1, 3]) {
        let quote = &claim.evidence[0];
        assert_eq!(rows[line].passage(quote), Some(claim.text.as_str()));
        assert_eq!(claim.holder, rows[line].speaker);
    }
    let layers: Vec<_> = formed.claims.iter().map(|c| c.layer).collect();
    assert_eq!(
        layers,
        [Layer::Personal, Layer::Workspace, Layer::Workspace]
    );

    let formed = read(ExtractSourceFilter::PersonOnly, true);
    assert_eq!(formed.claims.len(), 1);
    let dropped = &formed.coverage.dropped;
    assert_eq!(dropped.len(), 2);
    assert!(dropped.iter().all(|d| d.reason == Reason::NotNewLine));
}

#[test]
fn shortened_replies_leave_room_for_more_of_the_person_in_each_request() {
    let mut rows = lines(&["question"; 12]);
    for row in rows.iter_mut().skip(1).step_by(2) {
        row.speaker = "Pip".into();
        row.person = false;
        row.text = "x".repeat(90_000);
    }
    let count = |filter| {
        let lens = Lens::new(filter, "Pip");
        let parts = grouped_chunks(&rows, 0, false, &[], &lens);
        assert_eq!(parts.last().unwrap().new.end, rows.len());
        parts.len()
    };
    assert!(count(ExtractSourceFilter::All) > 12);
    assert_eq!(count(ExtractSourceFilter::PersonAndActions), 1);
    assert_eq!(count(ExtractSourceFilter::PersonOnly), 1);

    // Context reaches past a line that is left out.
    let lens = Lens::new(ExtractSourceFilter::PersonOnly, "Pip");
    let chunk = grouped_chunks(&rows, 6, false, &[], &lens).remove(0);
    let context: Vec<_> = chunk.context_lines().map(|l| l.place).collect();
    assert_eq!(context, [2, 4]);
}

#[test]
fn source_filters_are_read_by_their_stable_names() {
    for filter in ExtractSourceFilter::EVERY {
        assert_eq!(filter.name().parse(), Ok(filter));
    }
    let default = ExtractSourceFilter::default();
    assert_eq!(default, ExtractSourceFilter::WithoutLookups);
    for name in ["", "ALL", "person", "off"] {
        assert!(name.parse::<ExtractSourceFilter>().is_err(), "{name}");
    }
}

#[test]
fn the_instructions_are_the_same_bytes_for_every_chunk_and_place() {
    let owner = Owner::new("studio", "Rio", "Pip").unwrap();
    let request = |count: usize, offset| {
        let mut rows = lines(&vec!["Row"; count]);
        for row in &mut rows {
            row.utc_offset_min = offset;
        }
        chunks(&rows, 0, false)[0].request(&model(&owner))
    };
    let (short, long) = (request(1, None), request(200, Some(540)));
    assert_eq!(short.instructions, long.instructions);
    assert_eq!(short.shape.schema, long.shape.schema);
    let limit = |run: &psys_types::Private| {
        let input: Value = serde_json::from_str(&run.input).unwrap();
        input["limit"].as_u64().unwrap()
    };
    assert_eq!((limit(&short), limit(&long)), (64, 200));
    // One-off formatting and volatile output are named as nothing to keep.
    for part in ["한 줄로 답해", "line numbers", "standing wish"] {
        assert!(short.instructions.contains(part), "{part}");
    }
}

#[test]
fn a_tool_result_is_one_line_about_what_was_done_and_what_came_of_it() {
    let passing = (0..4_000).map(|n| format!("test case_{n} ... ok\n"));
    let passing: String = passing.collect();
    let results = [
        (
            "cargo test\n  -p api",
            "Done",
            format!("{passing}test result: ok. 4000 passed\n\n[exit status: 0]"),
            "cargo test -p api → test result: ok. 4000 passed",
        ),
        (
            "cargo test",
            "Done",
            format!("{passing}error: test run failed\n{passing}[exit status: 101]"),
            "cargo test → error: test run failed (failed, exit status 101)",
        ),
        (
            "web_fetch",
            "Failed",
            format!("{passing}error: no answer\n{passing}"),
            "web_fetch → error: no answer",
        ),
        (
            "git commit",
            "Done",
            "[main 1a2b] Move the port\n".into(),
            "git commit → [main 1a2b] Move the port",
        ),
        ("", "Done", "Ticket 77 booked.".into(), "Ticket 77 booked."),
    ];
    let mut rows = lines(&results.each_ref().map(|r| r.2.as_str()));
    let mut acts = source::Acts::new();
    for (row, (asked, how, ..)) in rows.iter_mut().zip(&results) {
        row.speaker = format!("tool:shell:{how}");
        row.person = false;
        acts.insert(row.source.clone(), (*asked).into());
    }
    let owner = Owner::new("studio", "Rio", "Pip").unwrap();
    for filter in [
        ExtractSourceFilter::default(),
        ExtractSourceFilter::PersonAndActions,
    ] {
        let lens = Lens::new(filter, owner.agent()).with(acts.clone());
        // However long the results are, one request holds them all.
        let chunks = grouped_chunks(&rows, 0, false, &[], &lens);
        assert_eq!(chunks.len(), 1);
        let data: Value = serde_json::from_str(&chunks[0].request(&model(&owner)).input).unwrap();
        let shown = data["new"].as_array().unwrap().iter();
        let shown: Vec<_> = shown.map(|row| row["text"].as_str().unwrap()).collect();
        assert_eq!(shown, results.each_ref().map(|r| r.3));
    }
    let long = "x".repeat(9_000);
    let lens = Lens::new(ExtractSourceFilter::default(), owner.agent())
        .with([(rows[0].source.clone(), long.clone())].into());
    assert!(lens.text(&rows[0], &long).len() < 500);
    let all = Lens::new(ExtractSourceFilter::All, owner.agent());
    assert_eq!(all.text(&rows[0], &long), long);
}

/// A conversation with the agent "core", as the engine reads it.
fn told(turns: &[(&str, &str)]) -> Vec<Said> {
    let mut rows = lines(&turns.iter().map(|(_, text)| *text).collect::<Vec<_>>());
    for (row, (speaker, _)) in rows.iter_mut().zip(turns) {
        row.speaker = (*speaker).into();
        row.person = *speaker == "local";
    }
    rows
}

fn kept(rows: &[Said], line: usize, kind: &str, text: &str) -> Result<(), Reason> {
    let lens = Lens::new(ExtractSourceFilter::default(), "core");
    let chunks = grouped_chunks(rows, 0, false, &[], &lens);
    let raw = json!({"line":line,"text":text,"holder":rows[line - 1].speaker,"kind":kind});
    let mut formed = draw(&chunks[0], json!([raw]));
    if let Some(dropped) = formed.coverage.dropped.pop() {
        return Err(dropped.reason);
    }
    assert_eq!(formed.claims.len(), 1);
    Ok(())
}

#[test]
fn what_the_agent_said_is_never_laid_in_the_persons_mouth() {
    let rows = told(&[
        ("local", "아트로포스 이상한 점 없냐"),
        ("core", "지금은 UI나 CLI로 볼 수 있는 화면이 없습니다."),
        ("local", "네"),
    ]);
    for text in [
        "사용자는 UI나 CLI 화면이 없다고 설명했다.",
        "사용자가 화면이 없다고 말했다.",
        "The user explained that there is no screen.",
        "The person said that there is no CLI.",
        "local said that there is no CLI.",
    ] {
        for kind in ["fact", "hearsay", "event", "opinion"] {
            let found = kept(&rows, 2, kind, text);
            assert_eq!(found, Err(Reason::PersonFromReply), "{kind} {text}");
        }
    }
    // The person's own line supports the same kind of sentence.
    assert_eq!(
        kept(&rows, 1, "fact", "사용자는 아트로포스의 이상을 물었다."),
        Ok(())
    );
}

#[test]
fn a_general_explanation_or_status_report_of_the_agent_is_no_memory() {
    let rows = told(&[
        ("local", "라케시스 규칙이 뭐야"),
        ("tool:engine_status:Done", "recall ok"),
        (
            "core",
            "회상은 정상입니다. 라케시스는 행동 규칙을 맡습니다.",
        ),
        ("local", "그럼 아트로포스는?"),
    ]);
    for text in [
        "라케시스는 행동 규칙을 맡는다.",
        "회상이 정상으로 동작하고 있다.",
        "어시스턴트는 회상 상태를 보고했다.",
        "There is no UI for recall.",
        "The assistant explained how Lachesis works.",
    ] {
        for kind in ["fact", "hearsay", "event"] {
            assert_eq!(
                kept(&rows, 3, kind, text),
                Err(Reason::GeneralReply),
                "{kind} {text}"
            );
        }
    }
}

#[test]
fn a_finding_from_files_stays_and_an_explanation_after_reading_them_does_not() {
    let found = [
        "The assistant confirmed that the deployment failure was caused by an expired certificate.",
        "The deployment failed because the certificate had expired.",
        "어시스턴트는 인증서 만료를 확인했다.",
        "배포 실패의 원인은 만료된 인증서였다.",
    ];
    let general = [
        "라케시스는 행동 규칙을 맡는다.",
        "The assistant explained how Lachesis works.",
    ];
    for (tool, inquiry) in [
        ("tool:read:Done", true),
        ("tool:grep:Done", true),
        ("tool:shell lookup:Done", true),
        ("tool:ls:Done", false),
        ("tool:engine_status:Done", false),
    ] {
        let rows = told(&[
            ("local", "배포가 왜 실패했어?"),
            (tool, "notAfter=Dec 31"),
            ("core", "인증서가 만료돼서 실패했습니다."),
        ]);
        let expected = || inquiry.then_some(()).ok_or(Reason::GeneralReply);
        for text in found {
            assert_eq!(kept(&rows, 3, "fact", text), expected(), "{tool} {text}");
        }
        for text in general {
            let dropped = kept(&rows, 3, "fact", text);
            assert_eq!(dropped, Err(Reason::GeneralReply), "{tool} {text}");
        }
    }
}

#[test]
fn work_promises_and_accepted_proposals_of_the_agent_stay() {
    let worked = told(&[
        ("local", "배포가 왜 실패했어?"),
        ("tool:shell:Done", "cargo test → 1 failed"),
        ("core", "인증서가 만료돼서 실패했습니다."),
    ]);
    assert_eq!(
        kept(&worked, 3, "fact", "배포 실패의 원인은 만료된 인증서였다."),
        Ok(())
    );
    for text in [
        "The assistant added a retry handler.",
        "어시스턴트가 재시도 처리를 추가했다.",
        "어시스턴트는 인증서 만료를 확인했다.",
    ] {
        for kind in ["fact", "event"] {
            assert_eq!(kept(&worked, 3, kind, text), Ok(()), "{kind} {text}");
        }
    }
    let alone = told(&[
        ("local", "고쳐 줘"),
        ("core", "고쳤고 내일 다시 확인하겠습니다."),
    ]);
    for text in [
        "어시스턴트가 로그인 오류를 고쳤다.",
        "어시스턴트는 내일 다시 확인하겠다고 했다.",
        "사용자가 요청한 수정을 완료했다.",
        "The assistant fixed the login error.",
    ] {
        assert_eq!(kept(&alone, 2, "fact", text), Ok(()), "{text}");
    }
    let plan = "배포는 금요일에 나눠서 한다.";
    for (answer, expected) in [
        ("응 그렇게 하자", Ok(())),
        ("왜?", Err(Reason::GeneralReply)),
    ] {
        let rows = told(&[("core", "배포는 금요일에 나눠서 하죠."), ("local", answer)]);
        assert_eq!(kept(&rows, 1, "fact", plan), expected, "{answer}");
    }
}

/// Another participant can have the agent's name. Their words are theirs.
#[test]
fn somebody_with_the_name_of_the_agent_is_not_the_agent() {
    let owner = Owner::new("studio", "준", "리나").unwrap();
    let mut rows = lines(&[
        "다들 어때?",
        "준은 매운 음식을 좋아해.",
        "준은 매운 음식을 좋아해.",
    ]);
    for (row, (speaker, person, other)) in rows.iter_mut().zip([
        ("준", true, false),
        ("리나", false, true),
        ("리나", false, false),
    ]) {
        row.speaker = speaker.into();
        (row.person, row.other) = (person, other);
    }
    let lens = Lens::new(ExtractSourceFilter::PersonAndActions, owner.agent());
    let chunk = grouped_chunks(&rows, 0, false, &[], &lens).remove(0);
    let data: Value = serde_json::from_str(&chunk.request(&model(&owner)).input).unwrap();
    let roles: Vec<_> = (0..3).map(|i| &data["new"][i]["role"]).collect();
    assert_eq!(roles, ["person", "other", "assistant"]);

    let told = |line: usize| json!({"line":line,"text":rows[line - 1].text,"holder":"리나","kind":"opinion"});
    let formed = draw(&chunk, json!([told(2), told(3)]));
    let [claim] = formed.claims.as_slice() else {
        panic!("only the participant may say this: {formed:?}");
    };
    assert_eq!(claim.evidence[0].line, rows[1].source);
    assert_eq!((claim.holder.as_str(), claim.other), ("리나", true));
    assert_eq!(formed.coverage.dropped[0].line, Some(3));
    assert_eq!(formed.coverage.dropped[0].reason, Reason::PersonFromReply);

    // A long message of theirs is no reply to shorten.
    rows[1].text = "준은 매운 음식을 좋아해. ".repeat(60);
    assert_eq!(lens.text(&rows[1], &rows[1].text), rows[1].text);
    rows[1].other = false;
    assert_ne!(lens.text(&rows[1], &rows[1].text), rows[1].text);

    // Recall offers the one and leaves the other out, also after a restart.
    let saved = serde_json::to_string(claim).unwrap();
    let mut row = crate::mind::ports::Kept {
        seq: 1,
        claim: serde_json::from_str(&saved).unwrap(),
        replaced_by: None,
        undecided: vec![],
        repeats: vec![],
    };
    let names = [owner.agent(), owner.person(), "준"];
    assert!(!row.misattributed(&owner, names));
    row.claim.other = false;
    assert!(row.misattributed(&owner, names));
}

#[test]
fn a_full_batch_keeps_the_limit_in_dense_text_too() {
    // Tokens of a model that splits a syllable in two and a number into pairs.
    let dense = |text: &str| -> usize {
        let quarters = |c: char| match c {
            c if c.is_ascii_alphabetic() || c == ' ' => 1,
            c if c.is_ascii() => 2,
            _ => 8,
        };
        text.chars().map(quarters).sum::<usize>() / 4
    };
    let owner = Owner::new("one", "two", "three").unwrap();
    for text in [
        "내일 오전에 회의실을 예약하기로 했다. ".repeat(20),
        "明日の予定を確認しました。".repeat(20),
        "a1b2-c3d4 9,812.55 word; ".repeat(20),
        "{\"key\": [1, 2, 3]}\n".repeat(20),
        "Plain words of an ordinary report. ".repeat(20),
    ] {
        let rows = lines(&vec![text.as_str(); 200]);
        let all = chunks(&rows, 0, false);
        let read: usize = all.iter().map(|chunk| chunk.new.len()).sum();
        assert_eq!(read, rows.len());
        for chunk in &all {
            let run = chunk.request(&model(&owner));
            let fixed = (run.instructions.len() + run.shape.schema.0.len()) / 4;
            let sent = fixed + dense(&run.input);
            assert!(sent <= batch::TOKENS, "{sent}: {}", &text[..30]);
        }
        // And it is no smaller than it has to be.
        let run = all[0].request(&model(&owner));
        assert!(dense(&run.input) > batch::TOKENS / 2, "{}", &text[..30]);
    }
    // One long line is read in parts of the same size.
    let long = lines(&[&"가".repeat(40_000)]);
    let parts = chunks(&long, 0, false);
    assert!(parts.len() > 4);
    assert_eq!(
        parts.last().unwrap().fragment.as_ref().unwrap().end,
        120_000
    );
}

#[test]
fn only_a_long_paste_of_nothing_but_logs_and_numbers_is_left_out() {
    let log = "2027-01-02T10:00:01Z INFO server: request 812 done\n".repeat(40);
    let hex = "00000010: 7f45 4c46 0201 0100 0000 | 0.12, 99\n".repeat(40);
    let diary = "2027-01-02 10:00 점심은 민지와 함께 먹었다\n".repeat(40);
    let journal = format!("2027年1月2日，{}", "我和敏智一起吃了午饭。".repeat(60));
    let report = "Order 812 gave an ERROR when Minji paid for the cake.\n\
        ERROR 500 came back after I saved the recipe.\n"
        .repeat(20);
    let leveled = "[INFO] 2027-01-02 10:00:01,123 - shop - order 812 done\n".repeat(40);
    let table = format!("month,rent\n{}", "2027-01,812000\n".repeat(100));
    let code = "    let total = add(first, 2);\n    }\n".repeat(40);
    let lens = Lens::new(ExtractSourceFilter::default(), "Pip");
    let shown = |text: &str| lens.shows(&lines(&[text])[0]);
    assert!(!shown(&log) && !shown(&leveled) && !shown(&hex) && !shown(&format!("{log}\n{hex}")));
    for text in [
        "8123",
        "192.168.0.7",
        &log[..200],
        &format!("The server stopped here:\n{log}"),
        &diary,
        &journal,
        &report,
        &table,
        &code,
    ] {
        assert!(shown(text), "{}", &text[..text.len().min(40)]);
    }
    // Such a batch is settled without a request, and nothing else changes.
    let rows = lines(&[&log, &hex]);
    let chunks = grouped_chunks(&rows, 0, false, &[], &lens);
    assert!(chunks.iter().all(|chunk| !chunk.has_shown()));
    assert!(Lens::new(ExtractSourceFilter::All, "Pip").shows(&rows[0]));
}
