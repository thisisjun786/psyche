// SPDX-License-Identifier: AGPL-3.0-only
//! Messages and screens, from their store to a memory and back. The model is a script that
//! points at every sentence about the ferry.
use super::*;
use crate::mind::external::{
    arrivals::{Arrival, Arrivals, Shelf},
    trace,
};
use psys_outlets::{
    original::OriginalRef,
    run::{Asked, CallProfile, Private, WorkerError},
};

struct Store(&'static str, Vec<Arrival>);

impl Shelf for Store {
    fn name(&self) -> &'static str {
        self.0
    }
    fn after(&self, number: u64) -> BoxFuture<'_, Result<Vec<Arrival>, WorkerError>> {
        // Pages of two, so that a reader has to turn them.
        let page = self.1.iter().filter(move |one| one.number > number);
        let page = page.take(2).cloned().collect();
        Box::pin(async { Ok(page) })
    }
}

fn mail(number: u64, message: i64, version: u32, text: &str) -> Arrival {
    Arrival {
        number,
        original: OriginalRef::Ingest { message, version },
        title: "Bo in Harbor".into(),
        at: At(DAY + number),
        text: text.into(),
        gone: text.is_empty(),
    }
}

fn screen(number: u64, text: &str) -> Arrival {
    Arrival {
        original: OriginalRef::Capture {
            id: format!("mac/{number}"),
        },
        title: "Browser".into(),
        ..mail(number, 0, 0, text)
    }
}

fn point(run: &Private) -> Json {
    let input: serde_json::Value = serde_json::from_str(&run.input).unwrap();
    let mut facts = vec![];
    for item in input["items"].as_array().unwrap() {
        let known = item["known"].as_array().unwrap();
        let old = item["gone_from_it"].get(0).map(|one| one["number"].clone());
        let text = item["text"].as_str().unwrap();
        let sentences = text.split_inclusive('.').map(str::trim);
        for quote in sentences.filter(|one| one.contains("ferry")) {
            if !known.contains(&quote.into()) {
                facts.push(serde_json::json!({"item":item["number"],"quote":quote,"replaces":old}));
            }
        }
        facts.push(serde_json::json!({
            "item":item["number"],"quote":"Nobody wrote this about a ferry.","replaces":null}));
    }
    facts.push(serde_json::json!({"item":9999,"quote":MONDAY,"replaces":null}));
    Json(serde_json::json!({ "facts": facts }).to_string())
}

impl Fixture {
    /// Does what the driver of the host does, each step as a process of its own. Returns what
    /// the model was sent and when to go on.
    fn arrive(&self, store: &Arc<Store>, per_day: usize, now: At) -> (Vec<String>, Option<At>) {
        let mut sent = vec![];
        loop {
            let originals = Arc::new(Originals::new(self.seat.clone()));
            let profile = CallProfile::new("m", "low");
            let arrivals = Arrivals::new(originals, store.clone(), "harbor".into(), profile)
                .with_per_day(per_day);
            block(arrivals.settle(&owner(), now)).unwrap();
            let Some(todo) = block(arrivals.next(&owner(), now)).unwrap() else {
                return (sent, arrivals.wake_at());
            };
            let (step, proposals) = match todo {
                Todo::Ready(step, proposals) => (step, proposals),
                Todo::Ask(step, runs) => {
                    let answers: Vec<_> = runs.iter().map(point).collect();
                    let asked = runs.iter().zip(&answers);
                    let asked: Vec<_> = asked.map(|(run, answer)| Asked { run, answer }).collect();
                    sent.extend(runs.iter().map(|run| run.input.clone()));
                    (step, Arrivals::read(&asked).unwrap())
                }
            };
            assert!(Arrivals::owns(&step));
            let Claimed::Yours(claim) = block(self.seat.claim(step, now, 10, 3)).unwrap() else {
                panic!("nobody else reads")
            };
            let done = block(self.seat.commit(claim, proposals)).unwrap();
            assert!(matches!(done, Committed::Written(_)), "{done:?}");
        }
    }

    /// The originals behind each claim with this text.
    fn behind(&self, text: &str) -> Vec<OriginalRef> {
        let claims = self.rows().into_iter().filter(|row| {
            row.proposal.kind == kind::CLAIM
                && serde_json::from_str::<Claim>(&row.proposal.body.0)
                    .unwrap()
                    .text
                    == text
        });
        let found = claims.map(|row| {
            let claim = SourceRef::from(&record(row.seq));
            block(trace(&*self.seat, &owner(), &claim)).unwrap()
        });
        found.flatten().collect()
    }
}

#[test]
fn messages_are_read_together_and_each_memory_leads_back_to_its_own() {
    let f = Fixture::new();
    let store = Arc::new(Store(
        "ingest",
        vec![
            mail(3, 1, 1, MONDAY),
            mail(5, 2, 1, "Ropes are cheap."),
            mail(6, 3, 1, BERTH),
        ],
    ));
    let (sent, wake) = f.arrive(&store, 100, At(9 * DAY));
    assert_eq!((sent.len(), wake), (1, None));
    let of = |message, version| OriginalRef::Ingest { message, version };
    assert_eq!(f.behind(MONDAY), [of(1, 1)]);
    assert_eq!(f.behind(BERTH), [of(3, 1)]);
    let note = f.ask("When does the ferry to Oslo leave?");
    assert!(
        note.contains(MONDAY) && note.contains("ingest:1/1"),
        "{note}"
    );
    // Nothing is read twice.
    assert!(f.arrive(&store, 100, At(10 * DAY)).0.is_empty());
}

#[test]
fn an_edit_takes_the_place_of_what_it_changed_and_a_deletion_ends_it() {
    let f = Fixture::new();
    let mut all = vec![mail(1, 7, 1, MONDAY), mail(2, 8, 1, BERTH)];
    f.arrive(&Arc::new(Store("ingest", all.clone())), 100, At(9 * DAY));
    all.extend([mail(3, 7, 2, TUESDAY), mail(4, 8, 2, "")]);
    let (sent, _) = f.arrive(&Arc::new(Store("ingest", all)), 100, At(10 * DAY));
    assert_eq!(sent.len(), 1);
    let current = f.current();
    assert!(current.contains(&TUESDAY.to_owned()), "{current:?}");
    assert!(!current.contains(&MONDAY.to_owned()), "{current:?}");
    assert!(!current.contains(&BERTH.to_owned()), "{current:?}");
    // What was said before stays history with its own original.
    let of = |message, version| OriginalRef::Ingest { message, version };
    assert_eq!(f.behind(MONDAY), [of(7, 1)]);
    assert_eq!(f.behind(TUESDAY), [of(7, 2)]);
    assert_eq!(f.behind(BERTH), [of(8, 1)]);
}

#[test]
fn the_same_words_of_two_people_are_both_remembered() {
    let f = Fixture::new();
    let mut other = mail(2, 2, 1, MONDAY);
    other.title = "Cy in Market".into();
    let store = Arc::new(Store("ingest", vec![mail(1, 1, 1, MONDAY), other]));
    f.arrive(&store, 100, At(9 * DAY));
    let mut behind = f.behind(MONDAY);
    behind.sort_by_key(ToString::to_string);
    let of = |message| OriginalRef::Ingest {
        message,
        version: 1,
    };
    assert_eq!(behind, [of(1), of(2)]);
}

#[test]
fn a_screen_that_shows_the_same_again_is_remembered_once() {
    let f = Fixture::new();
    let mut all = vec![screen(1, MONDAY), screen(2, MONDAY)];
    f.arrive(&Arc::new(Store("capture", all.clone())), 100, At(9 * DAY));
    all.push(screen(3, &format!("{MONDAY} {BERTH}")));
    f.arrive(&Arc::new(Store("capture", all)), 100, At(10 * DAY));
    let of = |id: &str| OriginalRef::Capture { id: id.into() };
    assert_eq!(f.behind(MONDAY), [of("mac/1")]);
    assert_eq!(f.behind(BERTH), [of("mac/3")]);
}

#[test]
fn a_long_one_is_read_to_its_end_and_the_limits_hold_the_next_one_back() {
    let f = Fixture::new();
    let filler = "Ropes are cheap. ".repeat(2_000);
    let long = format!("{filler}{MONDAY} {filler}{BERTH}");
    let mut all = vec![mail(1, 1, 1, &long)];
    let now = At(9 * DAY);
    let (sent, _) = f.arrive(&Arc::new(Store("ingest", all.clone())), 100, now);
    assert!(sent.len() > 2, "{}", sent.len());
    assert_eq!((f.behind(MONDAY).len(), f.behind(BERTH).len()), (1, 1));
    all.push(mail(2, 2, 1, TUESDAY));
    let store = Arc::new(Store("ingest", all));
    // A few words wait for more, and after the day's limit everything does.
    let soon = At(now.0 + 15 * 60 * 1000);
    assert_eq!(f.arrive(&store, 100, now), (vec![], Some(soon)));
    assert_eq!(f.arrive(&store, 2, soon), (vec![], Some(At(now.0 + DAY))));
    assert_eq!(f.arrive(&store, 100, soon).0.len(), 1);
    assert_eq!(f.behind(TUESDAY).len(), 1);
}

#[test]
fn a_memory_of_several_memories_leads_to_every_original_and_past_none_of_a_document() {
    let f = Fixture::new();
    f.arrive(
        &Arc::new(Store("ingest", vec![mail(1, 1, 1, MONDAY)])),
        100,
        At(9 * DAY),
    );
    f.arrive(
        &Arc::new(Store("capture", vec![screen(1, BERTH)])),
        100,
        At(9 * DAY),
    );
    let claims = f.rows().into_iter();
    let claims = claims.filter(|row| row.proposal.kind == kind::CLAIM);
    let mut basis: Vec<_> = claims
        .map(|row| SourceRef::from(&record(row.seq)))
        .collect();
    let line = OriginalRef::Session {
        line: "{}/4/0".into(),
        revision: 2,
    };
    basis.extend([line.source(), source("git:research/a.md/1@c")]);
    let step = Step {
        engine: NAME.into(),
        owner: owner(),
        key: StepKey("page/1".into()),
        basis: basis.clone(),
        seen: None,
    };
    let Claimed::Yours(claim) = block(f.seat.claim(step, At(1), 10, 3)).unwrap() else {
        panic!("nobody else writes")
    };
    let page = Proposal {
        kind: "page".into(),
        at: At(1),
        made_from: basis,
        body: Json("{}".into()),
    };
    block(f.seat.commit(claim, vec![page])).unwrap();
    let last = f.rows().last().unwrap().seq;
    let found = block(trace(&*f.seat, &owner(), &SourceRef::from(&record(last)))).unwrap();
    let stores: Vec<_> = found.iter().map(OriginalRef::store).collect();
    assert_eq!(stores, ["session", "ingest", "capture"]);
}
