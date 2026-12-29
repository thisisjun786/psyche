// SPDX-License-Identifier: AGPL-3.0-only
//! Facts that only another fact leads to, the latest of several values, and
//! long originals, all read from the note that a host would send by default.
use super::*;

/// What the model reads for a question at the default limits.
fn note(view: &MemoryView, question: &str) -> String {
    let o = owner("a");
    let q = Query::new(&o, question, Moment(1_000_000));
    assert_eq!(
        (q.per_path, q.chars, q.limits.preview_chars),
        (100, Heard::MAX_CHARS, 600)
    );
    let note = run(recall(view, &q)).unwrap().note.unwrap().text;
    assert!(note.chars().count() <= Heard::MAX_CHARS);
    note
}

/// The same with the 24,000 characters that hosts commonly allow.
fn at_24k(view: &MemoryView, question: &str) -> String {
    let o = owner("a");
    let mut q = Query::new(&o, question, Moment(1_000_000));
    q.chars = 24_000;
    let note = run(recall(view, &q)).unwrap().note.unwrap().text;
    assert!(note.chars().count() <= q.chars);
    note
}

fn plain(n: u64, text: &str) -> Claim {
    let mut c = claim(n, text);
    c.about.clear();
    c
}

const LANDS: [&str; 6] = ["Norway", "Peru", "Kenya", "Japan", "Chile", "Ghana"];

/// Hundreds of facts that share the relations and some of the names. `stated`
/// comes in order, spread among them, and the flag adds an extracted claim.
fn world(stated: &[(&str, bool)]) -> MemoryView {
    let mut texts = Vec::new();
    for i in 0..90 {
        let land = LANDS[i % 6];
        texts.push((
            format!("Person{i} Vale is a citizen of {land}."),
            i % 2 == 0,
        ));
        texts.push((
            format!("Person{i} Vale is married to Guest{i} Hill."),
            false,
        ));
        texts.push((format!("Person{i} Vale wrote Volume{i} Dawn."), i % 3 == 0));
        texts.push((
            format!("Person{i} Vale is associated with the sport of basketball."),
            i % 2 == 1,
        ));
        texts.push((
            format!("Craft{i} was created in the country of {land}."),
            true,
        ));
        texts.push((format!("Town{i} is the capital of Province{i}."), true));
        // The names in the middle of a chain are common as well.
        for name in ["Charles Darwin", "Italy", "the Soviet Union", "Amala Paul"] {
            if i % 4 == 0 {
                texts.push((
                    format!("Report {i} mentions {name} in passing."),
                    i % 8 == 0,
                ));
            }
        }
    }
    let gap = texts.len() / (stated.len() + 1);
    for (i, (text, drawn)) in stated.iter().enumerate() {
        texts.insert((i + 1) * gap + i, ((*text).to_owned(), *drawn));
    }
    let rows: Vec<_> = (1..).zip(texts).collect();
    load(
        rows.iter().map(|(n, (text, _))| line(*n, text)).collect(),
        rows.iter()
            .filter(|(_, (_, drawn))| *drawn)
            .map(|(n, (text, _))| (*n, plain(*n, text)))
            .collect(),
    )
}

fn shows(note: &str, facts: &[&str]) {
    for fact in facts {
        assert!(note.contains(fact), "missing {fact}: {note}");
    }
}

fn find(view: &MemoryView, text: &str) -> Ref {
    let hits = run(view.by_words(&owner("a"), text, Scope::default(), 20)).unwrap();
    let ids: Vec<_> = hits
        .into_iter()
        .filter_map(|hit| match hit.item {
            Item::Said(line) => Some(line),
            Item::Claim(_) => None,
        })
        .collect();
    let lines = run(view.lines(&owner("a"), &ids, 0)).unwrap();
    lines.into_iter().find(|l| l.text == text).unwrap().source
}

fn forget(view: &MemoryView, source: Ref) {
    run(view.apply(
        &owner("a"),
        &Batch {
            fallen: vec![source],
            upto: Mark {
                record: 100,
                withdrawal: 1,
            },
            ..Batch::default()
        },
    ))
    .unwrap();
}

const SPOUSE: &str =
    "What is the country of citizenship of the spouse of the author of Our Mutual Friend?";
const SPOUSE_FACTS: [(&str, bool); 5] = [
    ("Charles Dickens wrote Our Mutual Friend.", true),
    ("Charles Dickens is married to Ellen Ternan.", true),
    ("Charles Darwin wrote Our Mutual Friend.", true),
    ("Charles Darwin is married to Amala Paul.", false),
    ("Amala Paul is a citizen of Belgium.", false),
];

const CUP: &str =
    "From which capital city did the Surrey Senior Cup, a sports competition, originate?";
const CUP_FACTS: [(&str, bool); 4] = [
    (
        "Surrey Senior Cup is associated with the sport of basketball.",
        false,
    ),
    (
        "basketball was created in the country of Soviet Union.",
        false,
    ),
    ("Moscow is the capital of Soviet Union.", true),
    ("Russellville is the capital of Soviet Union.", true),
];

#[test]
fn a_chain_reaches_facts_that_exist_only_as_original_lines() {
    let view = world(&SPOUSE_FACTS);
    for note in [note(&view, SPOUSE), at_24k(&view, SPOUSE)] {
        shows(
            &note,
            &[SPOUSE_FACTS[2].0, SPOUSE_FACTS[3].0, SPOUSE_FACTS[4].0],
        );
    }
}

#[test]
fn a_chain_crosses_a_thing_without_a_capital_letter() {
    let view = world(&CUP_FACTS);
    for note in [note(&view, CUP), at_24k(&view, CUP)] {
        shows(&note, &[CUP_FACTS[0].0, CUP_FACTS[1].0, CUP_FACTS[3].0]);
    }
}

#[test]
fn a_chain_ends_at_the_latest_value_that_nothing_marked_as_a_change() {
    for (question, subject, sport, land, old, new) in [
        (
            "What is the capital of the country of origin for the sport of Tunisia national football team?",
            "Tunisia national football team",
            "association football",
            "Soviet Union",
            "Moscow",
            "Russellville",
        ),
        (
            "What is the capital city of the country of origin of the sport that John Harkes is associated with?",
            "John Harkes",
            "association football",
            "Italy",
            "Rome",
            "Duluth",
        ),
    ] {
        let first = format!("{subject} is associated with the sport of {sport}.");
        let second = format!("{sport} was created in the country of {land}.");
        let before = format!("{old} is the capital of {land}.");
        let after = format!("{new} is the capital of {land}.");
        let view = world(&[
            (&first, true),
            (&second, false),
            (&before, true),
            (&after, true),
        ]);
        for note in [note(&view, question), at_24k(&view, question)] {
            shows(&note, &[&first, &second, &after]);
            if let Some(at) = note.find(&before) {
                assert!(at < note.find(&after).unwrap(), "{note}");
            }
        }
    }
}

#[test]
fn the_latest_of_many_values_is_shown_even_when_it_ranks_last() {
    let mut lines: Vec<_> = (1..=120)
        .map(|n| line(n, &format!("City{n} is the capital of Italy.")))
        .collect();
    // Another conversation, so it does not stand beside an earlier value.
    lines.push(line(999, "Duluth is the capital of Italy."));
    lines[120].session = "later".into();
    let view = load(lines, vec![]);
    let note = note(&view, "What is the capital of Italy?");
    shows(&note, &["Duluth is the capital"]);
}

#[test]
fn a_question_about_the_past_keeps_the_earlier_values() {
    let view = world(&CUP_FACTS);
    let note = note(&view, "What was the previous capital of Soviet Union?");
    shows(&note, &[CUP_FACTS[2].0, CUP_FACTS[3].0]);
    assert!(note.find("Moscow") < note.find("Russellville"));
}

#[test]
fn a_question_about_then_follows_each_state_but_no_mistake() {
    let facts = [
        ("Ben Stone is married to Amy Reed.", true),
        ("Amy Reed is a citizen of Iceland.", false),
        ("Ben Stone is married to Cora Lane.", true),
        ("Cora Lane is a citizen of Portugal.", false),
    ];
    let past = "What was the citizenship of the spouse of Ben Stone?";
    let present = "What is the citizenship of the spouse of Ben Stone?";
    let o = owner("a");
    let links = |view: &MemoryView, question| -> Vec<_> {
        let q = Query::new(&o, question, Moment(1_000_000));
        let links = run(super::super::chain::walk(view, &q)).unwrap();
        links.steps.into_iter().map(|l| l.text).collect()
    };
    let all = [facts[2].0, facts[3].0, facts[0].0, facts[1].0];
    let view = world(&facts);
    assert_eq!(links(&view, past), all);
    assert_eq!(links(&view, present), all[..2]);
    shows(&at_24k(&view, past), &all);
    for (why, kept) in [(Why::Changed, 4), (Why::Corrected, 2)] {
        let view = world(&facts);
        let id = |text| find(&view, text).id["line-".len()..].parse().unwrap();
        let standing = Standing::Replaces(why);
        decide(&view, id(facts[0].0), id(facts[2].0), standing, None);
        assert_eq!(links(&view, past), all[..kept]);
        assert_eq!(links(&view, present), all[..2]);
    }
}

#[test]
fn the_latest_line_of_facts_comes_first_when_every_step_has_two_values() {
    let view = world(&[
        ("Mia Fox wrote Low Tide.", false),
        ("Ada Bell wrote Low Tide.", false),
        ("Ada Bell is married to Ian Cole.", false),
        ("Ada Bell is married to Tom Reed.", true),
        ("Mia Fox is married to Lee Shaw.", false),
        ("Tom Reed is a citizen of Iceland.", false),
        ("Tom Reed is a citizen of Portugal.", false),
        ("Ian Cole is a citizen of Austria.", false),
        ("Lee Shaw is a citizen of Canada.", false),
    ]);
    // Read as past because of its verb, so earlier values are followed too.
    let question = "Who published what is the citizenship of the spouse of the author of Low Tide?";
    let o = owner("a");
    let q = Query::new(&o, question, Moment(1_000_000));
    let links = run(super::super::chain::walk(&view, &q)).unwrap();
    let texts: Vec<_> = links.steps.iter().map(|l| l.text.as_str()).collect();
    assert_eq!(
        texts[..3],
        [
            "Ada Bell wrote Low Tide.",
            "Ada Bell is married to Tom Reed.",
            "Tom Reed is a citizen of Portugal."
        ]
    );
}

#[test]
fn a_change_announced_for_later_leaves_todays_chain_in_place() {
    let texts = [
        "Ben Stone is married to Amy Reed.",
        "Amy Reed is a citizen of Iceland.",
        "Ben Stone is married to Cora Lane.",
        "Cora Lane is a citizen of Portugal.",
    ];
    let lines = || (1..).zip(texts).map(|(n, text)| line(n, text)).collect();
    let o = owner("a");
    let links = |view: &MemoryView, now| -> Vec<_> {
        let question = "What is the citizenship of the spouse of Ben Stone?";
        let q = Query::new(&o, question, Moment(now));
        let links = run(super::super::chain::walk(view, &q)).unwrap();
        links.steps.into_iter().map(|l| l.text).collect()
    };
    // The date is in the decision, or only in the new statement.
    for decided in [true, false] {
        let mut later = plain(3, texts[2]);
        if !decided {
            later.held.from = Some(Moment(5_000));
        }
        let view = load(lines(), vec![(1, plain(1, texts[0])), (3, later)]);
        let boundary = decided.then_some(Moment(5_000));
        decide(&view, 1, 3, Standing::Replaces(Why::Changed), boundary);
        assert_eq!(links(&view, 4_999), texts[..2]);
        assert_eq!(links(&view, 5_000), texts[2..]);
    }
}

#[test]
fn a_denial_is_not_a_value_and_a_title_still_states_one() {
    let o = owner("a");
    let q = Query::new(&o, "What is the capital of Italy?", Moment(1_000));
    let links = |later: &str| -> Vec<_> {
        let texts = [
            "Turin is the capital of Italy.",
            "The Capital of Italy is Rome.",
            later,
        ];
        let lines = (1..).zip(texts).map(|(n, text)| line(n, text)).collect();
        let found = run(super::super::chain::walk(&load(lines, vec![]), &q)).unwrap();
        found.steps.into_iter().map(|l| l.text).collect()
    };
    for denial in [
        "Milan isn't the capital of Italy.",
        "Milan wasn\u{2019}t the capital of Italy.",
        "Milan cannot be the capital of Italy.",
        "Milan is not the capital of Italy.",
    ] {
        assert_eq!(links(denial), ["The Capital of Italy is Rome."], "{denial}");
    }
    let plain = "Duluth is the capital of Italy.";
    assert_eq!(links(plain), [plain]);
}

#[test]
fn several_values_that_can_hold_together_all_stay() {
    let view = world(&[
        ("Low Tide was written by Ada Bell.", false),
        ("Ada Bell wrote Low Tide.", false),
        ("Ada Bell wrote High Water.", false),
        ("Low Tide features a lighthouse.", false),
        ("High Water features a windmill.", false),
    ]);
    let note = note(
        &view,
        "Which building features in the books Ada Bell wrote?",
    );
    shows(&note, &["a lighthouse", "a windmill"]);
}

#[test]
fn nothing_forgotten_returns_at_any_step_of_a_chain() {
    for (question, facts, chain) in [
        (SPOUSE, &SPOUSE_FACTS[..], &[2, 3, 4][..]),
        (CUP, &CUP_FACTS[..], &[0, 1, 3][..]),
    ] {
        for &gone in chain {
            let secret = facts[gone].0;
            // The view knows. Neither the line nor a claim from it is shown.
            let view = world(facts);
            let source = find(&view, secret);
            forget(&view, source.clone());
            let o = owner("a");
            let q = Query::new(&o, question, Moment(1_000_000));
            let found = run(recall(&view, &q)).unwrap();
            let note = found.note.unwrap();
            assert!(!note.text.contains(secret), "{}", note.text);
            assert!(!note.from.contains(&SourceRef::from(&source)));
            assert!(found.delivered.iter().all(|quote| quote.line != source));
            // Only the seat knows. A chain through the fact is not delivered.
            let stale = world(facts);
            let seat = Withdrawn(source);
            let mut q = Query::new(&o, question, Moment(1_000_000));
            q.seat = Some(&seat);
            assert!(run(recall(&stale, &q)).is_err(), "{secret}");
        }
    }
}

#[test]
fn forgetting_the_latest_value_leaves_the_one_before_it() {
    let view = world(&CUP_FACTS);
    forget(&view, find(&view, CUP_FACTS[3].0));
    let note = note(&view, CUP);
    shows(&note, &[CUP_FACTS[2].0]);
    assert!(!note.contains("Russellville"), "{note}");
}

#[test]
fn a_chain_ignores_invented_facts_and_later_knowledge() {
    let lines: Vec<_> = (1..)
        .zip([
            "Duluth is the capital of Italy.",
            "Rome is the capital of Italy.",
            "Atlantis is the capital of Italy.",
            "Duluth trades with Oban.",
            "Rome trades with Paris.",
            "Atlantis trades with Mu.",
        ])
        .map(|(n, text)| line(n, text))
        .collect();
    let mut story = plain(3, &lines[2].text);
    story.fiction = true;
    let view = load(lines, vec![(3, story)]);
    let o = owner("a");
    let question = "Which city does the capital of Italy trade with?";
    let links = |known_by| {
        let mut q = Query::new(&o, question, Moment(1_000));
        q.scope.known_by = known_by;
        let links = run(super::super::chain::walk(&view, &q)).unwrap();
        links.steps.into_iter().map(|l| l.text).collect::<Vec<_>>()
    };
    assert_eq!(
        links(None),
        ["Rome is the capital of Italy.", "Rome trades with Paris."]
    );
    assert!(links(Some(Moment(1))).is_empty());
}

#[test]
fn a_small_note_still_begins_with_the_best_match() {
    let view = world(&SPOUSE_FACTS);
    let o = owner("a");
    let mut q = Query::new(&o, SPOUSE, Moment(1_000_000));
    q.chars = 200;
    let found = run(recall(&view, &q)).unwrap();
    let text = found.note.unwrap().text;
    assert!(text.chars().count() <= 200);
    assert!(text.contains("Our Mutual Friend"), "{text}");
}

/// One long turn of a story. Everything in it was said by the person.
fn chapter(n: u64, opening: &str, middle: &str) -> Said {
    let filler = |from: usize| -> String {
        (from..from + 28)
            .map(|i| format!("Snow lay {i} feet deep along fence {n} and Pa kept walking. "))
            .collect()
    };
    let text = format!("{opening} {}{middle} {}", filler(0), filler(40));
    let mut said = line(n, &text);
    said.person = true;
    said
}

/// Rank these entries from best to worst, then all others, then `last`.
struct Order {
    best: Vec<String>,
    last: &'static str,
}
impl Judge for Order {
    fn score<'a>(
        &'a self,
        _: &'a str,
        texts: &'a [String],
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Vec<f32>, PortError>> {
        Box::pin(async move {
            let place = |text: &String| {
                if text.contains(self.last) {
                    return self.best.len() + 1;
                }
                let at = self.best.iter().position(|o| text.contains(o.as_str()));
                at.unwrap_or(self.best.len())
            };
            Ok(texts.iter().map(|text| -(place(text) as f32)).collect())
        })
    }
}

#[test]
fn the_ninth_long_turn_shows_the_sentence_that_answers() {
    let mut lines: Vec<_> = (1..=100)
        .map(|n| chapter(n, &format!("Chapter {n} opens."), "Pa mended a trap."))
        .collect();
    let answer = "Ma was out in the stable.";
    lines[44] = chapter(45, "Chapter 45 opens.", answer);
    let view = load(lines, vec![]);
    let o = owner("a");
    let mut q = Query::new(&o, "Where was Ma when Pa came home?", Moment(1_000_000));
    // Far apart, so none is shown for standing beside a better match.
    let order = Order {
        best: (1..=20)
            .map(|n| format!("Chapter {} opens.", n * 5))
            .collect(),
        last: "nothing",
    };
    q.judge = Some(&order);
    for chars in [24_000, Heard::MAX_CHARS] {
        q.chars = chars;
        let found = run(recall(&view, &q)).unwrap();
        assert_eq!(found.ranking.hits[8].item, Item::Said(line(45, "").source));
        let text = found.note.unwrap().text;
        assert!(text.chars().count() <= chars);
        shows(&text, &[answer]);
    }
}

#[test]
fn the_turn_beside_a_leading_match_is_shown_though_it_ranks_last() {
    let mut lines: Vec<_> = (1..=120)
        .map(|n| chapter(n, &format!("Chapter {n} opens."), "They danced at a ball."))
        .collect();
    let answer = "There is to be an engagement announced tomorrow night.";
    lines[13] = chapter(14, "She lowered her voice.", answer);
    let view = load(lines, vec![]);
    let o = owner("a");
    let question = "What did they hear would be announced after the ball?";
    let mut q = Query::new(&o, question, Moment(1_000_000));
    // The match beside it ranks fourth.
    let best = [40, 60, 80, 13, 100, 110];
    let order = Order {
        best: best.map(|n| format!("Chapter {n} opens.")).into(),
        last: answer,
    };
    q.judge = Some(&order);
    for chars in [24_000, Heard::MAX_CHARS] {
        q.chars = chars;
        let found = run(recall(&view, &q)).unwrap();
        assert_eq!(found.ranking.hits[3].item, Item::Said(line(13, "").source));
        let place = |hit: &Ranked| hit.item == Item::Said(line(14, "").source);
        assert!(found.ranking.hits.iter().position(place) >= Some(99));
        shows(&found.note.unwrap().text, &[answer]);
    }
    forget(&view, line(14, "").source);
    let text = run(recall(&view, &q)).unwrap().note.unwrap().text;
    assert!(!text.contains("engagement"), "{text}");
}

#[test]
fn a_reply_two_turns_after_the_leading_match_is_not_crowded_out() {
    // The first remark is only a hint. The reply explains it.
    let hint = "He asked twice whose handwriting it was.";
    let reply = "I must confess the letter was mine all along.";
    let mut lines: Vec<_> = (1..=150)
        .map(|n| chapter(n, &format!("Chapter {n} opens."), "They danced at a ball."))
        .collect();
    lines[40] = chapter(41, hint, "Nobody spoke for a while.");
    lines[41] = chapter(42, reply, "She sat down.");
    let view = load(lines, vec![]);
    let o = owner("a");
    let mut q = Query::new(&o, "Who sent the note read at the ball?", Moment(1_000_000));
    // Twenty other matches stand in the same story, each with its own turns.
    let order = Order {
        best: std::iter::once(40)
            .chain((1..=20).map(|n| 45 + n * 5))
            .map(|n| format!("Chapter {n} opens."))
            .collect(),
        last: "confess",
    };
    q.judge = Some(&order);
    for chars in [24_000, Heard::MAX_CHARS] {
        q.chars = chars;
        let found = run(recall(&view, &q)).unwrap();
        assert_eq!(found.ranking.hits[0].item, Item::Said(line(40, "").source));
        let text = found.note.unwrap().text;
        assert!(text.chars().count() <= chars);
        shows(&text, &[hint, reply]);
    }
    forget(&view, line(42, "").source);
    let text = run(recall(&view, &q)).unwrap().note.unwrap().text;
    assert!(!text.contains("confess"), "{text}");
    shows(&text, &[hint]);
}

#[test]
fn a_question_about_what_came_next_reads_on_from_the_last_event() {
    let mut lines: Vec<_> = (1..=200)
        .map(|n| {
            // Every turn shares words with the possible answers.
            let text = format!("Chapter {n} opens. Clara visits the doctor and a letter arrives.");
            chapter(n, &text, "Clara visits the doctor again.")
        })
        .collect();
    lines[59] = chapter(60, "Edmund sold the grey mare at the fair.", "It rained.");
    lines[60] = chapter(61, "The barn burned that same night.", "It rained.");
    let view = load(lines, vec![]);
    let question = "These events have happened:\n1. Clara visits the doctor.\n\
        2. Edmund sells his grey mare at a fair.\n\n\
        Which event happens next?\n- Clara visits the doctor\n- A letter arrives\n- A fire breaks out";
    for note in [note(&view, question), at_24k(&view, question)] {
        shows(&note, &["Edmund sold the grey mare", "The barn burned"]);
    }
    forget(&view, line(61, "").source);
    let after = at_24k(&view, question);
    assert!(!after.contains("The barn burned"), "{after}");
}

fn entries(note: &str) -> Vec<Value> {
    let body: Value = serde_json::from_str(note).unwrap();
    body["memory_data"].as_array().unwrap().clone()
}

/// The entries that name this sentence, without the summary of connections.
fn stating<'a>(entries: &'a [Value], fact: &str) -> Vec<&'a Value> {
    entries
        .iter()
        .filter(|e| e.get("connected_facts").is_none() && e.to_string().contains(fact))
        .collect()
}

fn connections(entries: &[Value]) -> Vec<Vec<&str>> {
    entries
        .iter()
        .filter_map(|e| e.get("connected_facts")?.as_array())
        .map(|facts| facts.iter().map(|f| f["fact"].as_str().unwrap()).collect())
        .collect()
}

#[test]
fn the_latest_line_of_facts_stands_together_and_a_replaced_value_is_named() {
    let football = "Surrey Senior Cup is associated with the sport of association football.";
    let mut facts = vec![(football, true)];
    facts.extend(CUP_FACTS);
    let view = world(&facts);
    for note in [note(&view, CUP), at_24k(&view, CUP)] {
        let entries = entries(&note);
        assert_eq!(
            connections(&entries),
            [[CUP_FACTS[0].0, CUP_FACTS[1].0, CUP_FACTS[3].0]]
        );
        let old = stating(&entries, CUP_FACTS[2].0);
        assert!(!old.is_empty(), "{note}");
        for entry in old {
            assert_eq!(entry["status"], "earlier value", "{entry}");
        }
        // A cup can belong to several sports, so nothing says this one ended.
        for fact in [football, CUP_FACTS[3].0] {
            let shown = stating(&entries, fact);
            assert!(!shown.is_empty(), "{note}");
            assert!(shown.iter().all(|e| e.get("status").is_none()), "{note}");
        }
    }
    // Without the latest value the one before it holds again.
    forget(&view, find(&view, CUP_FACTS[3].0));
    let note = note(&view, CUP);
    let entries = entries(&note);
    assert_eq!(connections(&entries)[0][2], CUP_FACTS[2].0);
    assert!(!note.contains("earlier value") && !note.contains("Russellville"));
}

#[test]
fn only_one_value_of_the_same_scope_from_the_same_speaker_replaces_another() {
    let o = owner("a");
    let question = "What is the capital of Italy?";
    let named = |texts: [&str; 2], change: &dyn Fn(&mut Vec<Said>)| {
        let mut lines: Vec<_> = (1..).zip(texts).map(|(n, text)| line(n, text)).collect();
        change(&mut lines);
        let view = load(lines, vec![]);
        let q = Query::new(&o, question, Moment(1_000));
        let text = run(recall(&view, &q)).unwrap().note.unwrap().text;
        shows(&text, &texts);
        text.contains("earlier value")
    };
    let both = [
        "Turin is the capital of Italy.",
        "Rome is the capital of Italy.",
    ];
    assert!(named(both, &|_| {}));
    assert!(!named(both, &|lines| lines[1].speaker = "Ben".into()));
    // The same moment in two conversations has no order.
    assert!(!named(both, &|lines| {
        lines[1].session = "other".into();
        lines[1].at = lines[0].at;
    }));
    for texts in [
        [
            "Turin is the capital of Italy.",
            "Milan is the fashion capital of Italy.",
        ],
        [
            "Turin is the capital of Italy.",
            "Rome was the capital of Italy.",
        ],
    ] {
        assert!(!named(texts, &|_| {}), "{texts:?}");
    }
    // A long original names the sentence, not itself.
    let long = ["Turin is the capital of Italy. I like pears.", both[1]];
    let view = load((1..).zip(long).map(|(n, t)| line(n, t)).collect(), vec![]);
    let text = ask(&view, question).note.unwrap().text;
    let entries = entries(&text);
    let old = stating(&entries, "I like pears");
    assert_eq!(old[0]["earlier_values"][0], both[0]);
    assert!(old[0].get("status").is_none());
}

#[test]
fn several_values_and_questions_about_the_past_are_left_as_they_were() {
    let view = world(&CUP_FACTS);
    let past = note(&view, "What was the previous capital of Soviet Union?");
    assert!(!past.contains("earlier value") && !past.contains("connected_facts"));
    let books = [
        ("Ada Bell wrote Low Tide.", false),
        ("Ada Bell wrote High Water.", false),
        ("Low Tide features a lighthouse.", false),
        ("High Water features a windmill.", false),
    ];
    let text = note(
        &world(&books),
        "Which building features in the books Ada Bell wrote?",
    );
    shows(&text, &["a lighthouse", "a windmill"]);
    assert!(!text.contains("earlier value"), "{text}");
    // Two authors or two citizenships can hold at once.
    for (question, texts) in [
        (
            "Who is the author of Low Tide?",
            ["Ada Bell wrote Low Tide.", "Mia Fox wrote Low Tide."],
        ),
        (
            "What is the citizenship of Ada Bell?",
            [
                "Ada Bell is a citizen of Peru.",
                "Ada Bell is a citizen of Spain.",
            ],
        ),
    ] {
        let view = load((1..).zip(texts).map(|(n, t)| line(n, t)).collect(), vec![]);
        let text = ask(&view, question).note.unwrap().text;
        shows(&text, &texts);
        assert!(!text.contains("earlier value"), "{text}");
    }
    // Both lines of facts are connected. Neither hides the other.
    assert_eq!(connections(&entries(&text)).len(), 2, "{text}");
}

#[test]
fn a_verdict_that_both_values_hold_is_never_overruled() {
    let texts = [
        "Turin is the capital of Italy.",
        "Rome is the capital of Italy.",
    ];
    let lines = (1..).zip(texts).map(|(n, t)| line(n, t)).collect();
    let claims = (1..).zip(texts).map(|(n, t)| (n, plain(n, t))).collect();
    let view = load(lines, claims);
    decide(&view, 1, 2, Standing::Together, None);
    let text = ask(&view, "What is the capital of Italy?")
        .note
        .unwrap()
        .text;
    shows(&text, &texts);
    assert!(!text.contains("earlier value"), "{text}");
}

#[test]
fn a_connection_never_repeats_a_sentence_that_is_already_visible() {
    let texts = [
        "Ben Stone is married to Cora Lane. They keep bees.",
        "Cora Lane is a citizen of Portugal.",
    ];
    let view = load((1..).zip(texts).map(|(n, t)| line(n, t)).collect(), vec![]);
    let o = owner("a");
    let question = "What is the citizenship of the spouse of Ben Stone?";
    let mut q = Query::new(&o, question, Moment(1_000));
    let all = run(recall(&view, &q)).unwrap().note.unwrap().text;
    assert_eq!(connections(&entries(&all)).len(), 1, "{all}");
    let visible = "Ben Stone is married to Cora Lane.";
    let given = [Quote {
        line: line(1, "").source,
        start: 0,
        end: visible.len().try_into().unwrap(),
    }];
    q.given = &given;
    let text = run(recall(&view, &q)).unwrap().note.unwrap().text;
    shows(&text, &["They keep bees.", texts[1]]);
    assert!(!text.contains(visible), "{text}");
    assert!(connections(&entries(&text)).is_empty(), "{text}");
}

#[test]
fn a_connection_is_shown_even_if_one_fact_got_its_space_late() {
    let filler = "The bees were calm and the hives were full. ".repeat(10);
    let facts = [
        "Ben Stone is married to Cora Lane.",
        "Cora Lane is a citizen of Portugal.",
    ];
    let lines = (1..)
        .zip(facts)
        .map(|(n, fact)| line(n * 10, &format!("{fact} {filler}")))
        .collect();
    let view = load(lines, vec![]);
    let o = owner("a");
    let question = "What is the citizenship of the spouse of Ben Stone?";
    let mut q = Query::new(&o, question, Moment(1_000));
    // A third of this note holds only one of them.
    q.chars = 1_500;
    let text = run(recall(&view, &q)).unwrap().note.unwrap().text;
    assert!(text.chars().count() <= q.chars);
    assert_eq!(connections(&entries(&text)), [facts], "{text}");
}
