// SPDX-License-Identifier: AGPL-3.0-only
//! A document that changes, from its text to an answer. The model is a script that points at
//! every sentence about the ferry.
use super::*;
use crate::mind::external::documents::{Documents, Edition, Library};
use psys_outlets::run::{Asked, CallProfile, Private, WorkerError};
use std::sync::atomic::{AtomicUsize, Ordering};

#[derive(Default)]
struct Shelf {
    /// A path and its text, or none for a deletion. The place is the number.
    versions: Vec<(String, Option<String>)>,
    opened: AtomicUsize,
}

fn edition(number: u64, path: &str, gone: bool) -> Edition {
    Edition {
        number,
        document: format!("git:research/{path}"),
        source: format!("git:research/{path}/{number}@c{number}"),
        title: path.into(),
        at: At(DAY),
        gone,
    }
}

impl Library for Shelf {
    fn after(&self, number: u64) -> BoxFuture<'_, Result<Vec<Edition>, WorkerError>> {
        let all = (1..).zip(&self.versions).filter(move |(n, _)| *n > number);
        let all = all.map(|(n, (path, text))| edition(n, path, text.is_none()));
        // Pages of two, so that a reader has to turn them.
        let page = all.take(2).collect();
        Box::pin(async { Ok(page) })
    }
    fn open<'a>(
        &'a self,
        edition: &'a Edition,
    ) -> BoxFuture<'a, Result<Option<String>, WorkerError>> {
        self.opened.fetch_add(1, Ordering::Relaxed);
        let at = usize::try_from(edition.number - 1).unwrap();
        Box::pin(async move { Ok(self.versions[at].1.clone()) })
    }
}

/// Points at the sentences that it does not know, each in the place of the first that is gone.
fn point(run: &Private) -> Json {
    let input: serde_json::Value = serde_json::from_str(&run.input).unwrap();
    let known = input["known"].as_array().unwrap();
    let text = input["text"].as_str().unwrap();
    let sentences = text.split_inclusive('.').map(str::trim);
    let new = sentences.filter(|one| one.contains("ferry") && !known.contains(&(*one).into()));
    let gone = input["gone_from_it"].as_array().unwrap();
    let old = gone.first().map(|one| one["number"].clone());
    let mut facts: Vec<_> = new
        .map(|quote| serde_json::json!({"quote":quote,"replaces":old}))
        .collect();
    facts.push(serde_json::json!({"quote":"Nobody wrote this about a ferry.","replaces":null}));
    Json(serde_json::json!({ "facts": facts }).to_string())
}

impl Fixture {
    /// Does what the driver of the host does, each step as a process of its own. Returns what
    /// the model was sent.
    fn learn(&self, shelf: &Arc<Shelf>, per_day: usize) -> Vec<Vec<String>> {
        self.learn_at(shelf, per_day, At(9 * DAY)).0
    }

    /// The same at some time, and when to go on.
    fn learn_at(
        &self,
        shelf: &Arc<Shelf>,
        per_day: usize,
        now: At,
    ) -> (Vec<Vec<String>>, Option<At>) {
        let mut sent = vec![];
        loop {
            let originals = Arc::new(Originals::new(self.seat.clone()));
            let profile = CallProfile::new("m", "low");
            let documents = Documents::new(originals, shelf.clone(), "harbor".into(), profile)
                .with_per_day(per_day);
            block(documents.settle(&owner(), now)).unwrap();
            let Some(todo) = block(documents.next(&owner(), now)).unwrap() else {
                return (sent, documents.wake_at());
            };
            let (step, proposals) = match todo {
                Todo::Ready(step, proposals) => (step, proposals),
                Todo::Ask(step, runs) => {
                    let answers: Vec<_> = runs.iter().map(point).collect();
                    let asked = runs.iter().zip(&answers);
                    let asked: Vec<_> = asked.map(|(run, answer)| Asked { run, answer }).collect();
                    sent.push(runs.iter().map(|run| run.input.clone()).collect());
                    (step, Documents::read(&asked).unwrap())
                }
            };
            assert!(Documents::owns(&step));
            let Claimed::Yours(claim) = block(self.seat.claim(step, now, 10, 3)).unwrap() else {
                panic!("nobody else reads")
            };
            let done = block(self.seat.commit(claim, proposals)).unwrap();
            assert!(matches!(done, Committed::Written(_)), "{done:?}");
        }
    }

    /// Each quote with the source that it names.
    fn learned(&self) -> Vec<(String, String)> {
        let rows = self.rows().into_iter();
        let claims = rows.filter(|row| row.proposal.kind == kind::CLAIM);
        claims
            .map(|row| {
                let claim: Claim = serde_json::from_str(&row.proposal.body.0).unwrap();
                let line = claim.evidence.first().map(|quote| quote.line.id.clone());
                let line = line.unwrap_or_default();
                let made_from = row.proposal.made_from.iter().map(|source| &source.id);
                assert!(line.is_empty() || made_from.into_iter().any(|id| *id == line));
                (claim.text, line)
            })
            .collect()
    }
}

fn shelf(versions: &[(&str, Option<&str>)]) -> Arc<Shelf> {
    let versions = versions.iter();
    let versions = versions.map(|(path, text)| ((*path).into(), text.map(Into::into)));
    Arc::new(Shelf {
        versions: versions.collect(),
        ..Shelf::default()
    })
}

#[test]
fn each_version_is_learned_from_its_own_text_and_the_older_one_stays_history() {
    let f = Fixture::new();
    // A long text breaks its lines anywhere.
    let first = "Ferries.\n\nThe ferry to Oslo\nleaves on Monday. Ropes are cheap.";
    let second = format!("Ferries.\n\n{TUESDAY} Ropes are cheap.");
    let shelf = shelf(&[("a.md", Some(first)), ("a.md", Some(&second))]);
    assert_eq!(f.learn(&shelf, 100).len(), 2);
    let named = |text: &str, number: u64| {
        let source = format!("git:research/a.md/{number}@c{number}");
        (text.to_owned(), source)
    };
    assert_eq!(f.learned(), [named(MONDAY, 1), named(TUESDAY, 2)]);
    assert_eq!(f.current(), [TUESDAY]);
    let note = f.ask("When does the ferry to Oslo leave?");
    assert!(note.contains("git:research/a.md/2@c2"), "{note}");

    // Nothing is read twice, in this process or in another one.
    let opened = shelf.opened.load(Ordering::Relaxed);
    assert!(f.learn(&shelf, 100).is_empty());
    assert_eq!(shelf.opened.load(Ordering::Relaxed), opened);
}

#[test]
fn a_long_text_is_read_to_its_end_and_later_only_where_it_changed() {
    let f = Fixture::new();
    let filler = |n: usize| format!("Paragraph {n} is about rope and nothing else. ").repeat(400);
    let text = |last: &str| format!("{}\n\n{}\n\n{last}", filler(1), filler(2));
    let (first, second) = (text(BERTH), text(&format!("{BERTH} {MONDAY}")));
    let shelf = shelf(&[("a.md", Some(&first)), ("a.md", Some(&second))]);
    let sent = f.learn(&shelf, 100);
    assert_eq!((sent[0].len(), sent[1].len()), (2, 1));
    let texts: Vec<_> = f.learned().into_iter().map(|(text, _)| text).collect();
    assert_eq!(texts, [BERTH, MONDAY]);
}

#[test]
fn a_deleted_document_is_history_without_asking_anybody() {
    let f = Fixture::new();
    let shelf = shelf(&[("a.md", Some(BERTH)), ("a.md", None)]);
    assert_eq!(f.learn(&shelf, 100).len(), 1);
    assert_eq!(f.current(), [format!("a.md no longer says: {BERTH}")]);
}

#[test]
fn what_was_to_be_forgotten_is_not_learned_again_and_does_not_hold_up_the_rest() {
    let f = Fixture::new();
    let old = shelf(&[("a.md", Some(MONDAY)), ("a.md", Some(TUESDAY))]);
    f.learn(&old, 100);
    f.forget("git:research/a.md/1@c1");
    assert_eq!(f.current(), [TUESDAY]);
    f.forget("git:research/a.md");
    assert!(f.rows().is_empty(), "{:?}", f.rows());
    let mut versions = old.versions.clone();
    versions.extend([3, 4, 5].map(|n| ("a.md".into(), Some(format!("The ferry {n}.")))));
    versions.push(("b.md".into(), Some(BERTH.into())));
    let shelf = Arc::new(Shelf {
        versions,
        ..Shelf::default()
    });
    assert_eq!(f.learn(&shelf, 100).len(), 1);
    assert_eq!(f.current(), [BERTH]);
}

#[test]
fn a_day_has_a_limit_and_what_is_left_waits_for_the_next() {
    let f = Fixture::new();
    let shelf = shelf(&[("a.md", Some(MONDAY)), ("b.md", Some(BERTH))]);
    let (sent, next) = f.learn_at(&shelf, 1, At(9 * DAY));
    assert_eq!((sent.len(), next), (1, Some(At(10 * DAY))));
    assert_eq!(f.current(), [MONDAY]);
    let (sent, _) = f.learn_at(&shelf, 1, At(10 * DAY - 1));
    assert!(sent.is_empty());
    let (sent, next) = f.learn_at(&shelf, 1, At(10 * DAY));
    assert_eq!((sent.len(), next), (1, None));
    assert_eq!(f.current().len(), 2);
}

#[test]
fn a_sentence_at_the_end_of_a_part_stays_whole() {
    let f = Fixture::new();
    // One paragraph with a line break after every word, so that a line says nothing.
    let text = format!("{MONDAY} ").repeat(1500).replace(' ', "\n");
    let sent = f.learn(&shelf(&[("a.md", Some(&text))]), 100);
    assert!(sent[0].len() > 1);
    for input in &sent[0] {
        let input: serde_json::Value = serde_json::from_str(input).unwrap();
        let text = input["text"].as_str().unwrap().trim();
        assert!(text.starts_with("The") && text.ends_with("Monday."));
    }
}

#[test]
fn what_lay_past_the_limit_is_read_once_it_moves_up() {
    let f = Fixture::new();
    let filler = "Rope is rope and nothing else here. ".repeat(12_000);
    let first = format!("{filler}\n\n{BERTH}");
    let shelf = shelf(&[("a.md", Some(&first)), ("a.md", Some(BERTH))]);
    f.learn(&shelf, 100);
    assert_eq!(f.current(), [BERTH]);
}
