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
