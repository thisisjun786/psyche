// SPDX-License-Identifier: AGPL-3.0-only
use super::*;

pub(super) fn history(subject: &str) -> MemoryView {
    let mut claims = Vec::new();
    let mut lines = Vec::new();
    let mut page = claim(10, "");
    page.kind = Kind::Page;
    page.about = vec![subject.into()];
    page.evidence.clear();
    let mut steps = Vec::new();
    for (n, word) in (1..).zip(["first", "second", "third", "last"]) {
        let text = format!("{subject} {word}");
        let mut c = claim(n, &text);
        c.about.clone_from(&page.about);
        let mut source = line(n, &text);
        source.session = word.into();
        lines.push(source);
        steps.push(format!("History — {text} [@{n}]"));
        claims.push((n, c));
        page.derived_from.push(record(n));
    }
    page.text = steps.join("\n");
    claims.push((10, page));
    load(lines, claims)
}

#[test]
fn linked_page_outside_first_hits_supplies_only_whole_supported_steps() {
    let view = history("silver arch");
    let o = owner("a");
    let mut q = Query::new(&o, "silver arch", Moment(20));
    q.per_path = 2;
    q.chars = 240;
    let answer = run(recall(&view, &q)).unwrap();
    let note = answer.note.unwrap();
    let body: Value = serde_json::from_str(&note.text).unwrap();
    let page = body["memory_data"]
        .as_array()
        .unwrap()
        .iter()
        .find_map(|v| v["page"].as_str())
        .unwrap();
    assert_eq!(
        page,
        "History — silver arch first [@1]\nHistory — silver arch last [@4]"
    );
    assert!(note.text.chars().count() <= q.chars);
    assert_eq!(note.text.matches("silver arch first").count(), 1);
    for n in [1, 4] {
        let original = line(n, "").source;
        assert!(note.from.contains(&SourceRef::from(&original)));
        assert!(note.from.contains(&SourceRef::from(&record(n))));
        assert!(answer.delivered.iter().any(|q| q.line == original));
    }
    assert!(!note.from.contains(&SourceRef::from(&record(3))));
}

#[test]
fn a_page_does_not_consume_the_only_direct_hit() {
    let mut page = claim(1, "old\nnew");
    page.kind = Kind::Page;
    let view = load(
        vec![],
        vec![(1, page), (2, claim(2, "violet")), (3, claim(3, "amber"))],
    );
    let o = owner("a");
    let mut q = Query::new(&o, "hue", Moment(10));
    q.vector = &[1., 0.];
    q.per_path = 1;
    let answer = run(recall(&view, &q)).unwrap();
    assert_eq!(answer.ranking.hits.len(), 1);
    assert_eq!(answer.ranking.hits[0].item, Item::Claim(2));
    assert!(answer.note.unwrap().text.contains("violet"));
}

#[test]
fn a_large_note_leaves_room_for_originals_beyond_the_timeline() {
    let subject = format!("silver arch {}", "a".repeat(700));
    let view = history(&subject);
    let o = owner("a");
    let mut q = Query::new(&o, &subject, Moment(20));
    q.chars = 100_000;
    let note = run(recall(&view, &q)).unwrap().note.unwrap();
    let body: Value = serde_json::from_str(&note.text).unwrap();
    let page = body["memory_data"]
        .as_array()
        .unwrap()
        .iter()
        .find_map(|v| v["page"].as_str())
        .unwrap();
    assert_eq!(page.lines().count(), 2);
    assert!(page.contains("first") && page.contains("last"));
    assert!(note.text.contains("second") && note.text.contains("third"));
}

#[test]
fn incidental_common_word_does_not_promote_a_page() {
    let note = ask(&history("work"), "Will the new brakes work?")
        .note
        .unwrap();
    assert!(!note.from.contains(&SourceRef::from(&record(10))));
    assert!(note.text.contains("work"));
}

#[test]
fn a_named_speaker_can_anchor_a_single_ordinary_subject() {
    let note = ask(&history("orchard"), "What did Mira say about the orchard?")
        .note
        .unwrap();
    assert!(note.from.contains(&SourceRef::from(&record(10))));
    assert!(note.text.contains("orchard first"));
    assert!(note.text.contains("orchard last"));
}

#[test]
fn stale_page_cannot_bypass_withdrawal_of_an_unranked_step() {
    let view = history("silver arch");
    let o = owner("a");
    let mut q = Query::new(&o, "silver arch", Moment(20));
    q.per_path = 2;
    let seat = Withdrawn(line(4, "").source);
    q.seat = Some(&seat);
    let note = run(recall(&view, &q)).unwrap().note.unwrap();
    assert!(!note.text.contains("last"));
    assert!(note.text.contains("first"));
}

#[test]
fn a_long_direct_answer_keeps_its_place_ahead_of_the_timeline() {
    let view = history("silver arch");
    let direct = format!("silver arch lock code {}", "421 ".repeat(48));
    let o = owner("a");
    run(view.apply(
        &o,
        &Batch {
            said: vec![(line(20, &direct), vec![])],
            upto: Mark {
                record: 101,
                withdrawal: 0,
            },
            ..Batch::default()
        },
    ))
    .unwrap();
    let mut q = Query::new(&o, "silver arch lock code", Moment(30));
    for budget in [340, 900] {
        q.chars = budget;
        let note = run(recall(&view, &q)).unwrap().note.unwrap();
        let body: Value = serde_json::from_str(&note.text).unwrap();
        assert_eq!(body["memory_data"][0]["original"], direct);
        assert_eq!(body["memory_data"][1]["page"].is_string(), budget == 900);
    }
}

#[test]
fn a_partial_rerank_keeps_page_support_beyond_the_first_twelve_hits() {
    let view = history("silver arch");
    let o = owner("a");
    let q = Query::new(&o, "silver arch", Moment(20));
    let mut ranking = run(recall(&view, &q)).unwrap().ranking;
    ranking
        .hits
        .retain(|hit| matches!(hit.item, Item::Claim(_)));
    let mut batch = Batch {
        upto: Mark {
            record: 120,
            withdrawal: 0,
        },
        ..Batch::default()
    };
    for n in 101..=112 {
        batch.said.push((line(n, "unrelated"), vec![0., 1.]));
        let mut hit = ranking.hits[0].clone();
        hit.item = Item::Said(line(n, "").source);
        ranking.hits.insert(0, hit);
    }
    run(view.apply(&o, &batch)).unwrap();
    ranking.judge = Some(Status::Complete);
    for hit in &mut ranking.hits[..2] {
        hit.judged = Some(0.9);
    }
    let select = |ranking: &Ranking| {
        let mut evidence = run(Evidence::load(&view, &q, ranking)).unwrap();
        run(super::super::pages::select(
            &view,
            &q,
            ranking,
            &mut evidence,
        ))
    };
    assert!(select(&ranking).is_some());
    for hit in &mut ranking.hits[..12] {
        hit.judged = Some(0.9);
    }
    assert!(select(&ranking).is_none());
}
