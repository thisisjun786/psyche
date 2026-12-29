// SPDX-License-Identifier: AGPL-3.0-only
#![cfg(unix)]

#[path = "support/index.rs"]
mod index;
#[path = "support/seat.rs"]
mod seat;

use index::Example;
use seat::{Fault, Fixture};
use std::path::Path;

fn open(fault: Fault) -> impl Fn(&Path) -> Fixture {
    move |dir| Fixture::open(&dir.join("seat"), fault)
}

#[test]
fn durable_step() {
    seat_kit::commit(open(Fault::Clean));
}

#[test]
fn atomic_batch() {
    seat_kit::batch(open(Fault::Clean));
}

#[test]
#[should_panic(expected = "partial or duplicate batch")]
fn partial_batch() {
    seat_kit::batch(open(Fault::Partial));
}

#[test]
fn dead_fence() {
    seat_kit::fence(open(Fault::Clean));
}

#[test]
fn one_winner() {
    seat_kit::race(open(Fault::Clean));
}

#[test]
fn permanent_withdrawal() {
    seat_kit::withdrawal(open(Fault::Clean));
}

#[test]
fn rebuild() {
    seat_kit::index(open(Fault::Clean), |path| Example::open(path, false));
}

#[test]
#[should_panic(expected = "lost acknowledged step")]
fn lost_receipt() {
    seat_kit::commit(open(Fault::Lost));
}

#[test]
#[should_panic(expected = "missing or duplicate completion")]
fn duplicate_completion() {
    seat_kit::commit(open(Fault::Duplicate));
}

#[test]
#[should_panic(expected = "stale search hit")]
fn missed_tombstone() {
    seat_kit::index(open(Fault::Stale), |path| Example::open(path, false));
}

#[test]
#[should_panic(expected = "accepted stale fence")]
fn stale_fence() {
    seat_kit::fence(open(Fault::Fence));
}

#[test]
#[should_panic(expected = "expected exactly one winner")]
fn double_winner() {
    seat_kit::race(open(Fault::Race));
}

#[test]
#[should_panic(expected = "withdrawn content readable")]
fn ignored_withdrawal() {
    seat_kit::withdrawal(open(Fault::Withdrawal));
}

#[test]
#[should_panic(expected = "index lost a record")]
fn skipped_record() {
    seat_kit::index(open(Fault::Index), |path| Example::open(path, true));
}
