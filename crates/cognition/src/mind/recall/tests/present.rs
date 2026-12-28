// SPDX-License-Identifier: MIT
//! Names that only a match reveals, and versions a present question skips.
use super::*;
use std::collections::BTreeSet;

fn plain(n: u64, text: &str) -> Claim {
    let mut c = claim(n, text);
    c.about.clear();
    c
}

fn store(texts: &[&str]) -> MemoryView {
    let rows: Vec<_> = (1..).zip(texts.iter().copied()).collect();
    load(
        rows.iter().map(|&(n, text)| line(n, text)).collect(),
        rows.iter().map(|&(n, text)| (n, plain(n, text))).collect(),
    )
}

/// Asked after everything stored has been said.
fn ask(view: &MemoryView, question: &str) -> Recall {
    run(recall(
        view,
        &Query::new(&owner("a"), question, Moment(1_000)),
    ))
    .unwrap()
}

fn position(result: &Recall, id: u64) -> Option<usize> {
    result
        .ranking
        .hits
        .iter()
        .position(|hit| hit.item == Item::Claim(id))
}

#[test]
fn a_name_met_in_the_best_match_leads_to_the_next_fact() {
    let view = store(&[
        "The old barge is moored as Petrel.",
        "My tea is cold.",
        "We towed Petrel to Oban.",
        "My shoes are wet.",
        "Oban has a dry dock.",
    ]);
    let result = ask(&view, "Where did my barge go?");
    let sale = position(&result, 3).expect("missed the towing");
    assert!(sale > position(&result, 1).unwrap());
    // Sharing only grammar with the question is not a match.
    assert_eq!(position(&result, 2), None);
    let hit = &result.ranking.hits[sale];
    assert_eq!(hit.ranks.keys().collect::<Vec<_>>(), [&Path::Names]);
    // The harbour named there is one more step away.
    assert!(position(&result, 5).unwrap() > sale);
}

#[test]
fn a_match_does_not_vouch_for_itself_through_its_own_original() {
    let mut drawn = plain(1, "Ada's barge is moored as Petrel.");
    drawn.evidence[0].line = line(1, "").source;
    let view = load(
        vec![line(1, "I moored her as Petrel, by the lock.")],
        vec![(1, drawn)],
    );
    let result = ask(&view, "Where is my barge?");
    assert_eq!(result.ranking.hits.len(), 1, "{:?}", result.ranking);
    assert!(!result.ranking.hits[0].ranks.contains_key(&Path::Names));
}

#[test]
fn a_claim_that_adds_a_line_to_a_match_is_still_reached() {
    let mut sale = plain(2, "Petrel went to Jonas.");
    let mut both = sale.evidence[0].clone();
    both.line = line(1, "").source;
    sale.evidence.push(both);
    let view = load(
        vec![
            line(1, "The barge is called Petrel."),
            line(2, "Sold her to Jonas this morning."),
        ],
        vec![(1, plain(1, "The barge is called Petrel.")), (2, sale)],
    );
    assert!(position(&ask(&view, "Who has my barge?"), 2).is_some());
}

#[test]
fn a_line_and_its_statement_share_what_the_paths_found() {
    // The words find the line first, the meaning finds the statement.
    let view = load(
        vec![line(1, "The regatta ended at noon."), line(2, "red bud")],
        vec![(1, plain(1, "Ada timed it.")), (2, plain(2, "red bud"))],
    );
    let o = owner("a");
    let mut q = Query::new(&o, "When did the regatta end?", Moment(4));
    q.vector = &[1., 0.];
    let result = run(recall(&view, &q)).unwrap();
    let of = |item: Item| {
        let hit = result.ranking.hits.iter().find(|hit| hit.item == item);
        hit.unwrap().ranks[&Path::Words]
    };
    assert_eq!(of(Item::Claim(1)), of(Item::Said(line(1, "").source)));
}

#[test]
fn one_long_line_does_not_crowd_out_another_answer() {
    let things = (3..20).map(|n| (n, plain(1, &format!("Mira put thing{n} in bag {n}."))));
    let answer = plain(2, "The kayak came from Otter Hire.");
    let view = load(
        vec![
            line(1, "Packed everything for the kayak trip today."),
            line(2, "Got it from Otter Hire on the quay."),
        ],
        things.chain([(2, answer)]).collect(),
    );
    let result = ask(&view, "Which shop did the kayak trip gear come from?");
    assert!(position(&result, 2).unwrap() <= 2);
}

#[test]
fn a_date_in_a_line_says_nothing_about_its_other_events() {
    let day = 86_400_000;
    let mut march = plain(1, "Mira saw the dentist.");
    march.held = crate::mind::claim::Span {
        from: Some(Moment(day)),
        to: Some(Moment(day + 1)),
    };
    let mut april = plain(1, "Mira did a long run by the canal.");
    april.held = crate::mind::claim::Span {
        from: Some(Moment(40 * day)),
        to: Some(Moment(40 * day + 1)),
    };
    let both = line(
        1,
        "Saw the dentist on 2 January, then did a long run on 10 February.",
    );
    let view = load(vec![both], vec![(1, march), (2, april)]);
    let result = ask(&view, "How long was my run on 2 January 1970?");
    let time = |id| {
        let hit = &result.ranking.hits[position(&result, id).unwrap()];
        hit.ranks[&Path::Time]
    };
    assert_eq!(time(1), 1);
    assert!(time(2) > 1);
}

#[test]
fn a_name_found_everywhere_singles_nothing_out() {
    let mut texts = vec!["The old barge is moored as Petrel."; 1];
    texts.extend(["Petrel again."; 14]);
    let result = ask(&store(&texts), "Where did my barge go?");
    assert_eq!(result.ranking.hits.len(), 2);
}

#[test]
fn following_names_respects_the_knowledge_cutoff() {
    let view = store(&["The barge is called Petrel.", "We sold Petrel."]);
    let o = owner("a");
    let mut q = Query::new(&o, "the barge", Moment(100));
    q.scope.known_by = Some(Moment(1));
    let early = run(recall(&view, &q)).unwrap();
    assert_eq!(position(&early, 2), None);
    q.scope.known_by = None;
    assert!(position(&run(recall(&view, &q)).unwrap(), 2).is_some());
}

#[test]
fn an_unnamed_thing_leads_to_where_it_went() {
    let view = store(&[
        "The deed is in the blue tea chest.",
        "I drank tea by the blue door.",
        "We carried the tea chest down to the cellar.",
    ]);
    let result = ask(&view, "Where is the deed?");
    assert!(position(&result, 3).is_some());
    // Sharing single words with the match is not the same thing.
    assert_eq!(position(&result, 2), None);
}

#[test]
fn each_part_of_the_question_gets_its_entry_before_more_of_the_same() {
    let view = store(&[
        "Rowing on the canal, 4 kilometres of rowing.",
        "Rowing on the canal again.",
        "Rowing on the canal once more.",
        "The lake took 9.",
    ]);
    let result = ask(&view, "How far were my rowing trips on the canal and lake?");
    let lake = position(&result, 4).unwrap();
    assert!(lake < position(&result, 2).unwrap());
    assert!(result.ranking.hits[lake].ranks.contains_key(&Path::Cover));
}

#[test]
fn a_period_that_spans_everything_does_not_decide_by_storage_order() {
    let view = store(&["The tap drips.", "The bell rang.", "The router broke."]);
    let result = ask(&view, "When in January 1970 did my router break?");
    assert_eq!(position(&result, 3), Some(0));
}

fn moved(why: Why) -> MemoryView {
    let view = store(&["My desk is on floor 3.", "My desk is on floor 8."]);
    decide(&view, 1, 2, Standing::Replaces(why), None);
    view
}

#[test]
fn a_present_question_gets_the_successor_without_the_old_source() {
    for why in [Why::Changed, Why::Corrected] {
        let note = ask(&moved(why), "What floor is my desk on?").note.unwrap();
        let body: Value = serde_json::from_str(&note.text).unwrap();
        let rows = body["memory_data"].as_array().unwrap();
        assert_eq!(rows.len(), 1, "{}", note.text);
        assert_eq!(rows[0]["fact"], "My desk is on floor 8.");
        assert_eq!(rows[0]["change"], json_why(why));
        let from: BTreeSet<_> = note.from.iter().map(|s| s.id.as_str()).collect();
        assert!(!from.contains("line-1") && !from.contains("record:1"));
        // Withdrawing the decision must also withdraw this answer.
        assert!(from.contains("record:103"));
    }
}

fn json_why(why: Why) -> Value {
    serde_json::to_value(why).unwrap()
}

#[test]
fn a_past_question_keeps_what_was_true_but_not_a_mistake() {
    let ask = |why, question| ask(&moved(why), question).note.unwrap().text;
    let past = "Which floor was my desk on?";
    assert!(ask(Why::Changed, past).contains("floor 3"));
    assert!(!ask(Why::Corrected, past).contains("floor 3"));
    for history in [
        "Which floor did I originally say my desk is on?",
        "What is the previous floor of my desk?",
        "desk floor",
    ] {
        for why in [Why::Changed, Why::Corrected] {
            assert!(ask(why, history).contains("floor 3"), "{history}");
        }
    }
}

#[test]
fn an_ending_and_an_open_dispute_keep_both_sides() {
    let question = "What floor is my desk on?";
    let ended = ask(&moved(Why::Ended), question).note.unwrap().text;
    assert!(ended.contains("floor 3") && ended.contains("floor 8"));
    let view = store(&["My desk is on floor 3.", "My desk is on floor 8."]);
    decide(&view, 1, 2, Standing::Undecided, None);
    let open = ask(&view, question).note.unwrap().text;
    assert!(open.contains("floor 3") && open.contains("floor 8"));
}

#[test]
fn a_shared_original_survives_for_the_statement_that_still_holds() {
    let both = "My desk is on floor 3 and Bo is my manager.";
    let mut manager = plain(1, "Bo is the manager.");
    manager.evidence[0].end = both.len().try_into().unwrap();
    let view = load(
        vec![line(1, both), line(2, "My desk is on floor 8.")],
        vec![
            (1, plain(1, "My desk is on floor 3.")),
            (2, plain(2, "My desk is on floor 8.")),
            (3, manager),
        ],
    );
    decide(&view, 1, 2, Standing::Replaces(Why::Changed), None);
    let note = ask(&view, "What floor is my desk on?").note.unwrap();
    assert!(note.text.contains(both), "{}", note.text);
}

#[test]
fn a_question_about_then_is_not_read_as_now() {
    let view = store(&["My home is in Lyon.", "My home is in Porto."]);
    decide(&view, 1, 2, Standing::Replaces(Why::Changed), None);
    for question in [
        "How many homes have I lived in?",
        "Which cities has my home been in?",
        "Do you remember where my home was when I met Ana?",
        "Do you know which home I lived in when I met Ana?",
        "Has my home ever been in Lyon?",
        "What is the home I quit?",
        "Which home is my first?",
        "What are all my home cities so far?",
        "내 home 지금까지 어디였어?",
        "내가 지금 말고 살았던 home?",
        "Wo ist mein home am Montag?",
        "Où s'est trouvé home?",
        "Qual o nome do home?",
        "¿Dónde has tenido home?",
    ] {
        let text = ask(&view, question).note.unwrap().text;
        assert!(text.contains("Lyon"), "{question}");
    }
    for question in [
        "What's my home city?",
        "Which city is my home in?",
        "Where do I have my home?",
        "What is my current registered home?",
        "Where is my home now, first of all?",
        "내 home 지금 어디야?",
    ] {
        let text = ask(&view, question).note.unwrap().text;
        assert!(!text.contains("Lyon"), "{question}");
    }
}

#[test]
fn a_change_to_one_part_keeps_the_rest_of_the_sentence() {
    let view = store(&["Ana lives in Lyon with two cats.", "Ana moved to Porto."]);
    decide(&view, 1, 2, Standing::Replaces(Why::Changed), None);
    let ask = |question| ask(&view, question).note.unwrap().text;
    assert!(ask("How many cats does Ana have?").contains("two cats"));
    assert!(!ask("Which city is Ana in now?").contains("Lyon"));
}

#[test]
fn an_original_that_says_more_than_was_extracted_stays() {
    let both = "My desk is on floor 3, and the desk chair is on loan from Priya.";
    let view = load(
        vec![line(1, both), line(2, "My desk is on floor 8.")],
        vec![
            (1, plain(1, "My desk is on floor 3.")),
            (2, plain(2, "My desk is on floor 8.")),
        ],
    );
    decide(&view, 1, 2, Standing::Replaces(Why::Changed), None);
    let ask = |question| ask(&view, question).note.unwrap().text;
    assert!(ask("Who is my desk chair on loan from?").contains("Priya"));
    assert!(!ask("What floor is my desk on?").contains("Priya"));
}

#[test]
fn a_change_announced_for_later_does_not_hide_today() {
    let view = store(&["My desk is on floor 3.", "My desk moves to floor 8."]);
    let change = Standing::Replaces(Why::Changed);
    decide(&view, 1, 2, change, Some(Moment(1_000_000)));
    let o = owner("a");
    let at = |now| {
        let q = Query::new(&o, "What floor is my desk on?", Moment(now));
        run(recall(&view, &q)).unwrap().note.unwrap().text
    };
    assert!(at(999_999).contains("floor 3"));
    assert!(!at(1_000_000).contains("floor 3"));
}
