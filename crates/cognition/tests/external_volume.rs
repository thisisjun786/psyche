// SPDX-License-Identifier: AGPL-3.0-only
//! No number of documents or arrivals in one day holds back what comes after them.
#[path = "../../world/tests/support/mod.rs"]
mod support;

use psys_cognition::mind::{
    engine::NAME,
    external::{
        Originals,
        arrivals::{Arrival, Arrivals, Shelf},
        documents::{Documents, Edition, Library},
    },
};
use psys_outlets::{
    At, BoxFuture, Json, Owner,
    commit::{Claimed, Commit, Committed, Proposal},
    original::OriginalRef,
    run::{Asked, CallProfile, Todo, WorkerError},
    seat_test::block,
};
use std::sync::Arc;
use support::Seat;

const MANY: u64 = 250;
const NOW: At = At(9 * 24 * 60 * 60 * 1000);

fn owner() -> Owner {
    Owner::new("app", "Ada", "agent").unwrap()
}

fn seat() -> Seat {
    let seat = Seat::default();
    block(seat.start(NAME)).unwrap();
    seat
}

fn profile() -> CallProfile {
    CallProfile::new("m", "low")
}

/// Takes one step with a model that finds nothing. Returns how many requests it was sent.
fn take(seat: &Seat, todo: Todo, read: fn(&[Asked<'_>]) -> Vec<Proposal>) -> usize {
    let (step, proposals, sent) = match todo {
        Todo::Ready(step, proposals) => (step, proposals, 0),
        Todo::Ask(step, runs) => {
            let answer = &Json(r#"{"facts":[]}"#.into());
            let asked: Vec<_> = runs.iter().map(|run| Asked { run, answer }).collect();
            (step, read(&asked), asked.len())
        }
    };
    let Claimed::Yours(claim) = block(seat.claim(step, NOW, 10, 3)).unwrap() else {
        panic!("nobody else reads")
    };
    let done = block(seat.commit(claim, proposals)).unwrap();
    assert!(matches!(done, Committed::Written(_)), "{done:?}");
    sent
}

/// Each number is a document of its own.
struct Folder;

impl Library for Folder {
    fn after(&self, number: u64) -> BoxFuture<'_, Result<Vec<Edition>, WorkerError>> {
        let next = (number < MANY).then(|| {
            let number = number + 1;
            Edition {
                number,
                document: format!("git:research/{number}.md"),
                source: format!("git:research/{number}.md/1@c"),
                title: format!("{number}.md"),
                at: NOW,
                gone: false,
                agent: None,
            }
        });
        Box::pin(async { Ok(next.into_iter().collect()) })
    }
    fn open<'a>(
        &'a self,
        edition: &'a Edition,
    ) -> BoxFuture<'a, Result<Option<String>, WorkerError>> {
        Box::pin(async { Ok(Some(format!("Ferry {} leaves.", edition.number))) })
    }
}

#[test]
fn more_than_a_hundred_documents_are_read_in_one_day() {
    let seat = seat();
    let originals = Arc::new(Originals::new(Arc::new(seat.clone())));
    let documents = Documents::new(originals, Arc::new(Folder), "harbor".into(), profile());
    let mut sent = 0;
    while let Some(todo) = block(documents.next(&owner(), NOW)).unwrap() {
        sent += take(&seat, todo, |asked| Documents::read(asked).unwrap());
    }
    assert_eq!(sent as u64, MANY);
}

/// Each message fills more than half a request, so none waits for company.
struct Mailbox(String);

impl Shelf for Mailbox {
    fn name(&self) -> &'static str {
        "ingest"
    }
    fn after(&self, number: u64) -> BoxFuture<'_, Result<Vec<Arrival>, WorkerError>> {
        let next = (number < MANY).then(|| Arrival {
            number: number + 1,
            original: OriginalRef::Ingest {
                message: number.cast_signed() + 1,
                version: 1,
            },
            title: "Bo in Harbor".into(),
            at: NOW,
            text: self.0.clone(),
            gone: false,
        });
        Box::pin(async { Ok(next.into_iter().collect()) })
    }
}

#[test]
fn more_than_a_hundred_requests_about_arrivals_go_out_in_one_day() {
    let seat = seat();
    let originals = Arc::new(Originals::new(Arc::new(seat.clone())));
    let mailbox = Arc::new(Mailbox("Ropes are cheap. ".repeat(900)));
    let arrivals = Arrivals::new(originals, mailbox, "harbor".into(), profile());
    let mut sent = 0;
    while let Some(todo) = block(arrivals.next(&owner(), NOW)).unwrap() {
        sent += take(&seat, todo, |asked| Arrivals::read(asked).unwrap());
    }
    assert_eq!((sent as u64, arrivals.wake_at()), (MANY, None));
}
