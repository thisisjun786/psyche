// SPDX-License-Identifier: AGPL-3.0-only
//! What a note shows once the ranking is settled: order, shares and context.
use super::*;

fn turn(session: &str, n: u64, text: &str) -> Said {
    let mut said = line(n, text);
    said.session = session.into();
    said
}

fn entries(note: &Note) -> Vec<Value> {
    let body: Value = serde_json::from_str(&note.text).unwrap();
    body["memory_data"].as_array().unwrap().clone()
}

fn note(view: &MemoryView, q: &Query<'_>) -> Note {
    run(recall(view, q)).unwrap().note.unwrap()
}

fn essay(n: u64) -> String {
    let padding = format!("General advice number {n} continues here. ").repeat(80);
    format!("Guide {n} to the harbor. {padding}")
}

#[test]
fn entries_are_chosen_by_rank_and_shown_in_the_order_they_were_said() {
    let view = load(
        vec![
            turn("c", 30, "harbor harbor harbor"),
            turn("a", 10, "harbor crane"),
            turn("b", 20, "harbor lamp"),
        ],
        vec![(1, claim(25, "harbor fee"))],
    );
    let o = owner("a");
    let mut q = Query::new(&o, "harbor", Moment(40));
    let said: Vec<_> = entries(&note(&view, &q))
        .iter()
        .map(|entry| entry["said"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        said,
        ["010", "020", "025", "030"].map(|ms| format!("1970-01-01T00:00:00.{ms}Z"))
    );
    // Less space drops the weakest match, not the oldest or newest entry.
    let judge = Score(vec![0.1, 0.9, 0.2, 0.3]);
    q.judge = Some(&judge);
    q.chars = 110;
    let answer = run(recall(&view, &q)).unwrap();
    let best = answer.ranking.hits[0].item.clone();
    let from = answer.note.unwrap().from;
    let best = match best {
        Item::Said(line) => line,
        Item::Claim(seq) => record(seq),
    };
    assert!(from.contains(&SourceRef::from(&best)));
}

#[test]
fn long_answers_cannot_starve_short_statements() {
    let mut lines: Vec<_> = (1..=12)
        .map(|n| turn(&format!("s{n}"), n, &essay(n)))
        .collect();
    let fact = "My harbor berth is 41.";
    lines.push(turn("fact", 50, fact));
    let view = load(lines.clone(), vec![]);
    let o = owner("a");
    let mut q = Query::new(&o, "harbor", Moment(60));
    // The statement ranks last.
    let judge = Score((0..13).map(|n| 1. - n as f32 / 20.).collect());
    let order = run(recall(&view, &q)).unwrap().ranking.hits;
    let last = Item::Said(line(50, "").source);
    let scores = order
        .iter()
        .zip(judge.0)
        .map(|(hit, score)| if hit.item == last { 0. } else { score })
        .collect();
    let judge = Score(scores);
    q.judge = Some(&judge);
    q.chars = 18_000;
    let answer = run(recall(&view, &q)).unwrap();
    assert_eq!(answer.ranking.hits.last().unwrap().item, last);
    let shown = answer.note.unwrap();
    assert!(shown.text.chars().count() <= q.chars);
    let rows = entries(&shown);
    assert_eq!(rows.len(), 13);
    assert!(rows.iter().any(|row| row["original"] == fact));
    let sizes: Vec<_> = answer
        .ranking
        .hits
        .iter()
        .take(12)
        .map(|hit| {
            let Item::Said(id) = &hit.item else { panic!() };
            let source = lines.iter().find(|l| &l.source == id).unwrap();
            let opening = &source.text[..source.text.find('.').unwrap()];
            let row = rows
                .iter()
                .find(|row| row["original"].as_str().unwrap().starts_with(opening))
                .unwrap();
            let text = row["original"].as_str().unwrap();
            assert_eq!(row["shortened"], true);
            assert!(text.ends_with("[…]"), "{text}");
            text.chars().count()
        })
        .collect();
    assert!(
        sizes[..3].iter().all(|&n| (2_500..=3_000).contains(&n)),
        "{sizes:?}"
    );
    assert!(
        sizes[6..].iter().all(|&n| (500..=600).contains(&n)),
        "{sizes:?}"
    );
}

#[test]
fn a_shortened_original_delivers_only_what_it_shows() {
    let text = format!(
        "안녕하세요. {}The harbor code is 4471. {}",
        "물결이 잔잔합니다. ".repeat(200),
        "🔹 끝. ".repeat(300)
    );
    let view = load(vec![line(1, &text)], vec![]);
    let o = owner("a");
    let mut q = Query::new(&o, "harbor code", Moment(9));
    q.limits.full_items = 0;
    q.limits.full_chars = 600;
    let answer = run(recall(&view, &q)).unwrap();
    let rows = entries(answer.note.as_ref().unwrap());
    let shown = rows[0]["original"].as_str().unwrap();
    assert!(shown.contains("4471") && shown.chars().count() <= 600);
    let parts: Vec<_> = answer
        .delivered
        .iter()
        .map(|q| &text[q.start as usize..q.end as usize])
        .collect();
    assert!(parts.iter().all(|part| shown.contains(part)));
    let visible: usize = parts.iter().map(|part| part.chars().count()).sum();
    assert!(visible >= 500, "{visible}");
    // The rest can still be recalled while the first part is visible.
    q.given = &answer.delivered;
    let rest = run(recall(&view, &q)).unwrap();
    assert!(!rest.note.unwrap().text.contains("4471"));
    assert!(rest.delivered.iter().all(|q| {
        answer
            .delivered
            .iter()
            .all(|p| q.end <= p.start || p.end <= q.start)
    }));
}

#[test]
fn unused_space_goes_back_to_what_was_shortened() {
    let long: Vec<_> = (1..=6).map(|n| essay(n)[..2_000].to_owned()).collect();
    let lines = (1..).zip(&long);
    let view = load(
        lines
            .map(|(n, text)| turn(&format!("s{n}"), n, text))
            .collect(),
        vec![],
    );
    let o = owner("a");
    let mut q = Query::new(&o, "harbor", Moment(9));
    let rows = entries(&note(&view, &q));
    assert!(rows.iter().all(|row| row.get("shortened").is_none()));
    assert_eq!(rows.len(), 6);
    q.chars = 11_000;
    let rows = entries(&note(&view, &q));
    assert_eq!(rows.len(), 6);
    assert!(rows.iter().any(|row| row["shortened"] == true));
}

fn talk() -> (Vec<Said>, Vec<(u64, Claim)>) {
    let texts = [
        "Good morning.",
        "Any news from the yard?",
        "They quoted two prices.",
        "I went with the cheaper one.",
        "That includes the varnish.",
        "It is ready on Friday.",
        "See you later.",
    ];
    let lines = (1..).zip(texts).map(|(n, text)| line(n, text)).collect();
    let mut chosen = claim(4, "Mira accepted the lower offer for the boat repair.");
    chosen.evidence[0].end = texts[3].len().try_into().unwrap();
    (lines, vec![(1, chosen)])
}

#[test]
fn a_match_brings_two_turns_on_each_side_of_its_original() {
    let (lines, claims) = talk();
    let view = load(lines, claims);
    let o = owner("a");
    let mut q = Query::new(&o, "boat repair offer", Moment(9));
    let originals = |q: &Query<'_>| -> Vec<String> {
        entries(&note(&view, q))
            .iter()
            .filter_map(|row| Some(row["original"].as_str()?.to_owned()))
            .collect()
    };
    let wide = [
        "Any news from the yard?",
        "They quoted two prices.",
        "I went with the cheaper one.",
        "That includes the varnish.",
        "It is ready on Friday.",
    ];
    assert_eq!(originals(&q), wide);
    // The statement stands right after the words it came from.
    let rows = entries(&note(&view, &q));
    let at = rows.iter().position(|row| row["fact"].is_string()).unwrap();
    assert_eq!(rows[at - 1]["original"], wide[2]);
    for off in [
        Limits {
            zoom_sessions: 0,
            ..Limits::default()
        },
        Limits {
            zoom_around: 0,
            ..Limits::default()
        },
        Limits {
            zoom_chars: 0,
            ..Limits::default()
        },
    ] {
        q.limits = off;
        assert_eq!(originals(&q), wide[1..4]);
    }
}

#[test]
fn turns_never_stand_in_for_a_match_that_did_not_fit() {
    let long = "harbor ".repeat(40);
    let view = load(
        vec![
            line(1, "Hi."),
            line(2, "Yes."),
            line(3, &long),
            line(4, "Ok."),
        ],
        vec![],
    );
    let o = owner("a");
    let mut q = Query::new(&o, "harbor", Moment(9));
    q.chars = 320;
    assert!(run(recall(&view, &q)).unwrap().note.is_none());
}

#[test]
fn a_forgotten_turn_never_returns_beside_a_match() {
    let (lines, claims) = talk();
    let o = owner("a");
    for n in [2, 3, 5, 6] {
        let gone = lines[n - 1].source.clone();
        let secret = &lines[n - 1].text;
        // The view already knows.
        let view = load(lines.clone(), claims.clone());
        run(view.apply(
            &o,
            &Batch {
                fallen: vec![gone.clone()],
                upto: Mark {
                    record: 100,
                    withdrawal: 1,
                },
                ..Batch::default()
            },
        ))
        .unwrap();
        let q = Query::new(&o, "boat repair offer", Moment(9));
        let current = note(&view, &q);
        assert!(!current.text.contains(secret), "{}", current.text);
        assert!(!current.from.contains(&SourceRef::from(&gone)));
        assert!(current.text.contains("cheaper one"));
        // Only the seat knows. The view still returns the turn.
        let stale = load(lines.clone(), claims.clone());
        let seat = Withdrawn(gone.clone());
        let mut q = Query::new(&o, "boat repair offer", Moment(9));
        assert!(note(&stale, &q).text.contains(secret));
        q.seat = Some(&seat);
        let guarded = run(recall(&stale, &q));
        if [3, 5].contains(&n) {
            // A direct neighbour belongs to the evidence, so nothing is delivered.
            assert!(guarded.is_err());
        } else {
            let guarded = guarded.unwrap().note.unwrap();
            assert!(!guarded.text.contains(secret), "{}", guarded.text);
            assert!(!guarded.from.contains(&SourceRef::from(&gone)));
            assert!(guarded.text.contains("cheaper one"));
        }
    }
    // Forgetting the match itself takes the statement and its context along.
    let stale = load(lines.clone(), claims);
    let seat = Withdrawn(lines[3].source.clone());
    let mut q = Query::new(&o, "boat repair offer", Moment(9));
    q.seat = Some(&seat);
    assert!(run(recall(&stale, &q)).is_err());
}

#[test]
fn context_respects_the_cutoff_visible_words_and_restricted_statements() {
    let (lines, claims) = talk();
    let view = load(lines.clone(), claims.clone());
    let o = owner("a");
    let mut q = Query::new(&o, "boat repair offer", Moment(9));
    q.scope.known_by = Some(Moment(5));
    let text = note(&view, &q).text;
    assert!(text.contains("varnish") && !text.contains("Friday"));
    q.scope.known_by = None;
    let given = [Quote {
        line: line(2, "").source,
        start: 0,
        end: 8,
    }];
    q.given = &given;
    let text = note(&view, &q).text;
    assert!(!text.contains("Any news") && text.contains("from the yard?"));

    let mut private = claim(6, &lines[5].text);
    private.visibility = crate::mind::claim::Visibility::Private;
    let mut claims = claims;
    claims.push((2, private));
    let view = load(lines, claims);
    q.given = &[];
    assert!(!note(&view, &q).text.contains("Friday"));
}

#[test]
fn context_cannot_bring_back_a_superseded_original() {
    let view = load(
        vec![
            line(1, "My desk is on floor 3."),
            line(2, "The lift is slow."),
            line(3, "My desk is on floor 8."),
        ],
        vec![
            (1, claim(1, "My desk is on floor 3.")),
            (2, claim(3, "My desk is on floor 8.")),
        ],
    );
    decide(&view, 1, 2, Standing::Replaces(Why::Changed), None);
    let o = owner("a");
    let q = Query::new(&o, "What floor is my desk on?", Moment(1_000));
    let text = note(&view, &q).text;
    assert!(
        text.contains("floor 8") && !text.contains("floor 3"),
        "{text}"
    );
}

#[test]
fn context_stays_within_its_share_and_number_of_conversations() {
    let mut lines = Vec::new();
    for talk in 0..8 {
        for n in 0..5 {
            let text = if n == 2 {
                format!("harbor visit {talk}")
            } else {
                format!("aside {talk}/{n} {}", "word ".repeat(100))
            };
            lines.push(turn(&format!("t{talk}"), talk * 10 + n + 1, &text));
        }
    }
    let view = load(lines, vec![]);
    let o = owner("a");
    let mut q = Query::new(&o, "harbor", Moment(900));
    let far = |note: &Note| {
        let outer = |talk: &u64| {
            note.text.contains(&format!("aside {talk}/0"))
                || note.text.contains(&format!("aside {talk}/4"))
        };
        (0..8).filter(outer).count()
    };
    assert_eq!(far(&note(&view, &q)), 5);
    q.limits.zoom_sessions = 2;
    assert_eq!(far(&note(&view, &q)), 2);
    q.limits = Limits {
        zoom_chars: 700,
        ..Limits::default()
    };
    assert_eq!(far(&note(&view, &q)), 0);
}

#[test]
fn unused_space_does_not_let_context_outgrow_its_share() {
    let view = load(
        vec![
            line(1, "Which mooring did we choose?"),
            line(2, &"Prices vary by season. ".repeat(150)),
            line(3, "The harbor mooring by the crane."),
        ],
        vec![],
    );
    let o = owner("a");
    let mut q = Query::new(&o, "harbor mooring crane", Moment(1_000));
    let context = |q: &Query<'_>| -> usize {
        entries(&note(&view, q))
            .iter()
            .filter(|e| e.to_string().contains("shortened"))
            .map(|e| e.to_string().chars().count())
            .sum()
    };
    q.limits.zoom_chars = 1_000;
    let small = context(&q);
    assert!((1..=1_000).contains(&small), "{small}");
    q.limits.zoom_chars = 12_000;
    let large = context(&q);
    assert!(large > 1_000, "{large}");
}

#[test]
fn a_long_change_is_shown_whole_when_it_fits() {
    let old = format!("The harbor plan is A. {}", "It has a detail. ".repeat(200));
    let view = load(
        vec![line(1, &old), line(2, "The harbor plan is B.")],
        vec![(1, claim(1, &old)), (2, claim(2, "The harbor plan is B."))],
    );
    decide(&view, 1, 2, Standing::Replaces(Why::Changed), None);
    let o = owner("a");
    let mut q = Query::new(&o, "harbor plan", Moment(1_000));
    assert!(old.chars().count() > q.limits.full_chars);
    let whole = note(&view, &q);
    assert!(whole.text.contains(old.trim_end()), "{}", whole.text);
    assert!(whole.text.contains("plan is B"));

    // Neither side may speak alone when both do not fit.
    q.chars = 3_000;
    let cut = run(recall(&view, &q)).unwrap().note;
    assert!(cut.is_none_or(|note| !note.text.contains("plan is A")));
}

#[test]
fn a_long_current_state_is_shortened_once_the_earlier_one_is_settled() {
    let new = format!("The harbor plan is B. {}", "It has a detail. ".repeat(600));
    let lines = vec![
        line(1, "The harbor plan is A."),
        line(2, &new),
        line(3, "The harbor crane is red."),
    ];
    let claims = lines
        .iter()
        .enumerate()
        .map(|(i, l)| (i as u64 + 1, claim(i as u64 + 1, &l.text)))
        .collect();
    let view = load(lines, claims);
    decide(&view, 1, 2, Standing::Replaces(Why::Changed), None);
    let o = owner("a");
    let mut q = Query::new(&o, "What is the harbor plan now?", Moment(1_000));
    q.chars = 12_000;
    let note = note(&view, &q);
    assert!(note.text.contains("plan is B") && note.text.contains("shortened"));
    assert!(!note.text.contains("plan is A"), "{}", note.text);
    assert!(note.text.contains("crane is red"));
    assert!(note.text.chars().count() < 6_000);
}

/// Conversations in which the person briefly names a museum and the
/// assistant answers at length about museums.
fn museums() -> Vec<Said> {
    let mut lines = Vec::new();
    for talk in 0..16 {
        let mut asked = turn(
            &format!("t{talk}"),
            talk * 10 + 1,
            &format!("Today I visited museum number {talk}. It was quiet."),
        );
        asked.person = true;
        lines.push(asked);
        for n in 2..=4 {
            let advice = "A museum you visited rewards a second visit. ".repeat(60);
            let mut reply = turn(
                &format!("t{talk}"),
                talk * 10 + n,
                &format!("Reply {talk}/{n} on the museum. {advice}Bring sketchbook {talk}-{n}."),
            );
            reply.speaker = "a".into();
            lines.push(reply);
        }
    }
    lines
}

/// Rank every reply before anything the person said.
struct RepliesFirst;
impl Judge for RepliesFirst {
    fn score<'a>(
        &'a self,
        _: &'a str,
        texts: &'a [String],
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Vec<f32>, PortError>> {
        let score = |text: &String| f32::from(u8::from(text.contains("Reply")));
        Box::pin(async move { Ok(texts.iter().map(score).collect()) })
    }
}

fn visits(note: &Note) -> usize {
    (0..16)
        .filter(|talk| {
            note.text
                .contains(&format!("Today I visited museum number {talk}."))
        })
        .count()
}

#[test]
fn long_replies_leave_room_for_what_the_person_said_in_every_conversation() {
    let view = load(museums(), vec![]);
    let o = owner("a");
    for question in [
        "In what order did I visit each museum?",
        "Which museums have I visited?",
        "How many museums have I visited?",
        "List the museums I visited from earliest to latest.",
    ] {
        let mut q = Query::new(&o, question, Moment(900));
        q.judge = Some(&RepliesFirst);
        q.chars = 24_000;
        let shown = note(&view, &q);
        assert_eq!(visits(&shown), 16, "{question}");
        // What they leave still goes to the best replies.
        let longest = entries(&shown)
            .iter()
            .filter(|row| row["who"] == "a")
            .map(|row| row["original"].as_str().unwrap().chars().count())
            .max();
        assert!(longest > Some(q.limits.preview_chars), "{longest:?}");
        assert!(shown.text.chars().count() <= q.chars);
    }
}

#[test]
fn a_question_about_a_reply_still_shows_it_at_length() {
    let mut lines = museums();
    let steps = "Then walk on to the next room. ".repeat(80);
    lines[1].text = format!("For the museum I recommend the east gate. {steps}Leave by noon.");
    let view = load(lines.clone(), vec![]);
    let o = owner("a");
    for question in [
        "What did you recommend for the museum with the east gate?",
        "How many rooms did you recommend at the museum with the east gate?",
    ] {
        let q = Query::new(&o, question, Moment(900));
        let shown = note(&view, &q);
        assert!(shown.text.contains(&lines[1].text), "{question}");
    }
    // With space to spare, no question costs a reply its words.
    let view = load(lines[..2].to_vec(), vec![]);
    let q = Query::new(&o, "How many museums have I visited?", Moment(900));
    assert!(note(&view, &q).text.contains(&lines[1].text));
}

/// Score a text by the first of these words that it contains.
struct Words(&'static [(&'static str, f32)]);
impl Judge for Words {
    fn score<'a>(
        &'a self,
        _: &'a str,
        texts: &'a [String],
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Vec<f32>, PortError>> {
        let score = |text: &String| {
            let found = self.0.iter().find(|(word, _)| text.contains(word));
            found.map_or(0.1, |(_, score)| *score)
        };
        Box::pin(async move { Ok(texts.iter().map(score).collect()) })
    }
}

/// Every note by the person first, then the planting list, then the rest.
const REPLY_FIFTH: Words = Words(&[("My garden notes", 0.9), ("planting list", 0.5)]);

/// Four long notes by the person, then a long reply whose last item is what a
/// question can be about, and other long replies.
fn garden() -> (Vec<Said>, String) {
    let mut lines = Vec::new();
    for n in 0..4 {
        let filler = "The garden soil was dry again this morning. ".repeat(60);
        let mut said = turn(
            &format!("n{n}"),
            n + 1,
            &format!("My garden notes {n}. {filler}"),
        );
        said.person = true;
        lines.push(said);
    }
    let items = "Water the garden bed and wait for a dry day. ".repeat(60);
    let list = format!("Here is a planting list. {items}Item 27: sow the blue flax by the gate.");
    assert!((2_600..=2_950).contains(&list.chars().count()));
    for n in 0..4 {
        let other = "The garden can rest over the winter. ".repeat(70);
        let text = if n == 0 {
            list.clone()
        } else {
            format!("Garden reply {n}. {other}")
        };
        let mut reply = turn(&format!("r{n}"), n + 10, &text);
        reply.speaker = "a".into();
        lines.push(reply);
    }
    (lines, list)
}

const ABOUT_THE_REPLY: &str = "What did you recommend for my garden?";

#[test]
fn the_reply_in_question_keeps_its_end_behind_better_matches() {
    let (lines, list) = garden();
    let view = load(lines, vec![]);
    let o = owner("a");
    let mut q = Query::new(&o, ABOUT_THE_REPLY, Moment(900));
    q.judge = Some(&REPLY_FIFTH);
    q.chars = 14_000;
    let shown = note(&view, &q);
    assert!(shown.text.contains(&list), "{}", shown.text);
    assert!(shown.text.chars().count() <= q.chars);
    // The matches above it keep a place, and the other replies stay short.
    for n in 0..4 {
        assert!(shown.text.contains(&format!("My garden notes {n}.")), "{n}");
    }
    let whole = |row: &&Value| row["who"] == "a" && row["shortened"].is_null();
    assert_eq!(entries(&shown).iter().filter(whole).count(), 1);
}

#[test]
fn other_questions_do_not_favor_a_reply() {
    let (lines, list) = garden();
    let view = load(lines, vec![]);
    let o = owner("a");
    for question in [
        "What is new in my garden?",
        "How many garden notes did I write?",
        "In what order did I write the garden notes?",
    ] {
        let mut q = Query::new(&o, question, Moment(900));
        q.judge = Some(&REPLY_FIFTH);
        q.chars = 14_000;
        let shown = note(&view, &q);
        assert!(!shown.text.contains(&list), "{question}");
        // The person's own long notes come first, as they rank.
        let whole = |row: &&Value| row["who"] != "a" && row["shortened"].is_null();
        assert!(
            entries(&shown).iter().filter(whole).count() >= 3,
            "{question}"
        );
    }
}

#[test]
fn the_reply_in_question_never_exceeds_the_note_or_its_own_allowance() {
    let (mut lines, _) = garden();
    let view = load(lines.clone(), vec![]);
    let o = owner("a");
    let mut q = Query::new(&o, ABOUT_THE_REPLY, Moment(900));
    q.judge = Some(&REPLY_FIFTH);
    for chars in (200..16_000).step_by(300) {
        q.chars = chars;
        if let Some(note) = run(recall(&view, &q)).unwrap().note {
            assert!(note.text.chars().count() <= chars, "{chars}");
        }
    }
    // A tight note still leads with the best match.
    q.chars = 3_500;
    assert!(note(&view, &q).text.contains("My garden notes 0."));
    // A longer reply is shortened to the allowance, not shown whole.
    lines[4].text = format!("{} {}", lines[4].text, "Rake the garden path. ".repeat(100));
    let view = load(lines, vec![]);
    q.chars = Query::new(&o, ABOUT_THE_REPLY, Moment(900)).chars;
    let shown = entries(&note(&view, &q));
    let row = shown
        .iter()
        .find(|row| row["original"].as_str().unwrap().contains("planting list"))
        .unwrap();
    let size = row["original"].as_str().unwrap().chars().count();
    assert_eq!(row["shortened"], true);
    assert!(
        (q.limits.person_chars..=q.limits.full_chars).contains(&size),
        "{size}"
    );
}

/// A statement about the garden that cites these lines.
fn citing(n: u64, text: &str, lines: &[&Said]) -> (u64, Claim) {
    let mut found = claim(n, text);
    found.evidence = lines
        .iter()
        .map(|line| Quote {
            line: line.source.clone(),
            start: 0,
            end: line.text.len().try_into().unwrap(),
        })
        .collect();
    (n, found)
}

#[test]
fn the_better_of_two_cited_replies_is_favored() {
    let (lines, list) = garden();
    let cites = citing(30, "Garden advice was given.", &[&lines[5], &lines[4]]);
    let view = load(lines, vec![cites]);
    let o = owner("a");
    let mut q = Query::new(&o, ABOUT_THE_REPLY, Moment(900));
    let judge = Words(&[
        ("Garden advice", 0.95),
        ("My garden notes", 0.9),
        ("planting list", 0.5),
    ]);
    q.judge = Some(&judge);
    q.chars = 14_000;
    assert!(note(&view, &q).text.contains(&list));
}

#[test]
fn a_reply_that_a_statement_repeats_leaves_the_favor_to_the_next() {
    let (mut lines, list) = garden();
    lines[5].text = "Garden reply: mulch it.".into();
    let mut same = citing(30, &lines[5].text, &[&lines[5]]);
    same.1.holder = "a".into();
    let view = load(lines, vec![same]);
    let o = owner("a");
    let mut q = Query::new(&o, ABOUT_THE_REPLY, Moment(900));
    let judge = Words(&[
        ("mulch", 0.95),
        ("My garden notes", 0.9),
        ("planting list", 0.5),
    ]);
    q.judge = Some(&judge);
    for chars in (7_000..=14_000).step_by(500) {
        q.chars = chars;
        let shown = note(&view, &q);
        assert!(shown.text.contains("mulch it."), "{chars}");
        assert!(shown.text.contains(&list), "{chars}");
    }
}

#[test]
fn the_reply_in_question_counts_once_as_a_long_original() {
    let (lines, list) = garden();
    // Two reports too long to show, so their originals stand in for them.
    let report = |n: u64| format!("Garden report {n}. {}", "It was a dry day. ".repeat(200));
    let cited = [&lines[4]];
    let claims = vec![
        citing(30, &report(1), &cited),
        citing(31, &report(2), &cited),
    ];
    let whole = [list, lines[0].text.clone(), lines[1].text.clone()];
    let view = load(lines, claims);
    decide(&view, 30, 31, Standing::Repeats, None);
    let o = owner("a");
    let mut q = Query::new(&o, ABOUT_THE_REPLY, Moment(900));
    let judge = Words(&[
        ("Garden report", 0.95),
        ("planting list", 0.93),
        ("My garden notes 0", 0.92),
        ("My garden notes 1", 0.91),
        ("My garden notes", 0.9),
    ]);
    q.judge = Some(&judge);
    q.chars = 12_000;
    // Context would otherwise show the last one first, at its own share.
    q.limits.zoom_around = 0;
    let shown = note(&view, &q);
    for text in &whole {
        assert!(shown.text.contains(text), "{}", &text[..30]);
    }
}

#[test]
fn a_favored_reply_leaves_every_better_match_a_preview() {
    let (lines, list) = garden();
    let view = load(lines, vec![]);
    let o = owner("a");
    let mut q = Query::new(&o, ABOUT_THE_REPLY, Moment(900));
    q.judge = Some(&REPLY_FIFTH);
    for chars in (6_500..=14_000).step_by(250) {
        q.chars = chars;
        let shown = note(&view, &q);
        assert!(shown.text.contains(&list), "{chars}");
        for n in 0..4 {
            let better = format!("My garden notes {n}.");
            assert!(shown.text.contains(&better), "{chars}: {n}");
        }
    }
}

#[test]
fn a_favored_reply_counts_when_only_a_statement_from_it_has_a_turn() {
    let (mut lines, list) = garden();
    // More notes than fit at any length, so nothing is left to extend one.
    for n in 4..16 {
        let mut more = turn(&format!("n{n}"), n + 40, &lines[0].text);
        more.text = more.text.replace("notes 0", &format!("notes {n}"));
        more.person = true;
        lines.push(more);
    }
    let cites = citing(30, "Garden advice was given.", &[&lines[4]]);
    let view = load(lines, vec![cites]);
    let o = owner("a");
    let mut q = Query::new(&o, ABOUT_THE_REPLY, Moment(900));
    let judge = Words(&[
        ("Garden advice", 0.95),
        ("My garden notes", 0.9),
        ("planting list", 0.5),
    ]);
    q.judge = Some(&judge);
    q.limits.full_items = 1;
    q.limits.zoom_around = 0;
    for chars in (12_000..=16_000).step_by(500) {
        q.chars = chars;
        let shown = note(&view, &q);
        assert!(shown.text.contains(&list), "{chars}");
        let whole = |row: &&Value| row["original"].is_string() && row["shortened"].is_null();
        assert_eq!(entries(&shown).iter().filter(whole).count(), 1, "{chars}");
    }
}

/// A short request that matches best, an unrelated long reply and three notes
/// behind it, and the long reply right after the request in sixth place.
fn answered() -> (Vec<Said>, String) {
    let (garden, list) = garden();
    let mut request = turn("talk", 50, "Please plan my garden beds.");
    request.person = true;
    let mut answer = turn("talk", 51, &list);
    answer.speaker = "a".into();
    let mut lines = vec![request, answer, garden[5].clone()];
    lines.extend_from_slice(&garden[..3]);
    (lines, list)
}

const ANSWER_SIXTH: Words = Words(&[
    ("Please plan", 0.95),
    ("Garden reply", 0.9),
    ("My garden notes", 0.8),
    ("planting list", 0.5),
]);

/// Whether a note this tight shows all of `text`.
fn whole(lines: Vec<Said>, claims: Vec<(u64, Claim)>, question: &str, text: &str) -> bool {
    let view = load(lines, claims);
    let o = owner("a");
    let mut q = Query::new(&o, question, Moment(900));
    q.judge = Some(&ANSWER_SIXTH);
    q.chars = 8_000;
    let shown = note(&view, &q).text;
    assert!(shown.chars().count() <= q.chars);
    shown.contains(text)
}

#[test]
fn the_reply_right_after_a_better_request_is_favored() {
    let (lines, list) = answered();
    assert!(whole(lines.clone(), vec![], ABOUT_THE_REPLY, &list));
    // Nothing changes when the question is not about a reply.
    let question = "What is new in my garden?";
    assert!(!whole(lines, vec![], question, &list));
}

#[test]
fn only_the_agents_reply_in_the_next_place_ranks_with_the_request() {
    let (lines, list) = answered();
    let other = lines[2].text.clone();
    let favors_other = |lines: &[Said], case: &str| {
        let lines = lines.to_vec();
        assert!(
            whole(lines.clone(), vec![], ABOUT_THE_REPLY, &other),
            "{case}"
        );
        assert!(!whole(lines, vec![], ABOUT_THE_REPLY, &list), "{case}");
    };
    let mut changed = lines.clone();
    changed[1].place += 1;
    favors_other(&changed, "a turn between them is missing");
    let mut changed = lines.clone();
    changed[1].session = "elsewhere".into();
    favors_other(&changed, "another conversation");
    let mut changed = lines.clone();
    changed[1].speaker = "Mira".into();
    favors_other(&changed, "someone else");
    let mut changed = lines.clone();
    changed[0].person = false;
    favors_other(&changed, "not a request by the person");
    let mut changed = lines.clone();
    changed[0].place = u64::MAX;
    changed[1].place = 0;
    favors_other(&changed, "the last possible place");
}

#[test]
fn a_statement_does_not_lend_its_rank_to_the_reply_after_a_cited_request() {
    let (lines, list) = answered();
    let other = lines[2].text.clone();
    let cites = citing(60, "Please plan: beds were asked for.", &[&lines[0]]);
    let view = load(lines, vec![cites]);
    let o = owner("a");
    let mut q = Query::new(&o, ABOUT_THE_REPLY, Moment(900));
    q.chars = 8_000;
    // Only the request's own place counts, behind and then ahead of the other.
    const BEHIND: Words = Words(&[
        ("Please plan:", 0.95),
        ("Garden reply", 0.9),
        ("Please plan my", 0.85),
        ("My garden notes", 0.8),
        ("planting list", 0.5),
    ]);
    q.judge = Some(&BEHIND);
    let shown = note(&view, &q).text;
    assert!(shown.contains(&other) && !shown.contains(&list));
    q.judge = Some(&ANSWER_SIXTH);
    assert!(note(&view, &q).text.contains(&list));
}

#[test]
fn a_request_keeps_its_own_place_ahead_of_its_reply() {
    let (mut lines, list) = answered();
    lines[0].text = format!(
        "Please plan my garden beds. {}",
        "They were dry. ".repeat(150)
    );
    let request = lines[0].text.clone();
    let cites = citing(60, "Please plan: beds were asked for.", &[&lines[0]]);
    let o = owner("a");
    let mut q = Query::new(&o, ABOUT_THE_REPLY, Moment(900));
    q.judge = Some(&ANSWER_SIXTH);
    q.limits.full_items = 1;
    q.limits.zoom_around = 0;
    // A statement that cites the request changes nothing about its place.
    for claims in [vec![], vec![cites]] {
        let view = load(lines.clone(), claims);
        for chars in (1_000..=9_000).step_by(200) {
            q.chars = chars;
            let shown = note(&view, &q).text;
            assert!(shown.chars().count() <= chars, "{chars}");
            // The reply never pushes out the request that it was favored for.
            assert!(shown.contains("Please plan my garden beds."), "{chars}");
            if chars >= 7_000 {
                assert!(shown.contains(&request), "{chars}");
                assert!(shown.contains(&list), "{chars}");
            }
        }
    }
}

#[test]
fn a_reply_to_one_side_of_a_dispute_is_not_favored() {
    let (lines, list) = answered();
    let claims = vec![
        citing(60, "Please plan: the beds are dry.", &[&lines[0]]),
        citing(61, "Please plan: the beds are wet.", &[&lines[3]]),
    ];
    let view = load(lines, claims);
    decide(&view, 60, 61, Standing::Undecided, None);
    let o = owner("a");
    let mut q = Query::new(&o, ABOUT_THE_REPLY, Moment(900));
    q.judge = Some(&ANSWER_SIXTH);
    q.chars = 8_000;
    assert!(!note(&view, &q).text.contains(&list));
}

#[test]
fn a_short_reply_after_a_request_leaves_the_favor_to_a_long_one() {
    let (mut lines, _) = answered();
    lines[1].text = "Here is a planting list: flax.".into();
    let other = lines[2].text.clone();
    let view = load(lines, vec![]);
    let o = owner("a");
    let mut q = Query::new(&o, ABOUT_THE_REPLY, Moment(900));
    q.judge = Some(&Words(&[
        ("Please plan", 0.95),
        ("My garden notes", 0.9),
        ("Garden reply", 0.5),
    ]));
    q.chars = 8_000;
    let shown = note(&view, &q).text;
    assert!(shown.contains("planting list: flax."));
    assert!(shown.contains(&other));
}
