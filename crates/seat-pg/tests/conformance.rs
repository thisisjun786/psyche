// SPDX-License-Identifier: AGPL-3.0-only
#[path = "conformance/backend.rs"]
mod backend;
mod common;
#[path = "conformance/deliveries.rs"]
mod deliveries;
#[path = "conformance/hardening.rs"]
mod hardening;
#[path = "conformance/records.rs"]
mod records;
use common::{client, config, name};
use psys_ledger_pg::PostgresSeat;
use psys_outlets::{BoxFuture, commit::Commit, seat_test};
use psys_outlets::{driver_seat_test as driver, seat::DriverSeat};
use psys_types::SourceRef;
use tokio::runtime::Runtime;

struct Bench<'a> {
    seat: PostgresSeat,
    name: String,
    runtime: &'a Runtime,
}

impl<'a> Bench<'a> {
    fn fresh(runtime: &'a Runtime) -> Self {
        let name = name("bench");
        let seat = runtime
            .block_on(PostgresSeat::open(config(), &name))
            .unwrap();
        Self {
            seat,
            name,
            runtime,
        }
    }
    fn reopen_seat(&mut self) {
        self.seat = self
            .runtime
            .block_on(PostgresSeat::open(config(), &self.name))
            .unwrap();
    }
    fn remove_source(&self, id: &str) {
        self.runtime.block_on(self.seat.withdraw(id)).unwrap();
    }
}

impl seat_test::Bench for Bench<'_> {
    fn seat(&self) -> &dyn Commit {
        &self.seat
    }
    fn reopen(&mut self) {
        self.reopen_seat();
    }
    fn withdraw(&self, id: &str) {
        self.remove_source(id);
    }
    fn put(&self, source: &SourceRef) {
        self.runtime
            .block_on(self.seat.register_source(source))
            .unwrap();
    }
    fn block<T>(&self, f: BoxFuture<'_, T>) -> T {
        self.runtime.block_on(f)
    }
}

impl driver::Bench for Bench<'_> {
    fn seat(&self) -> &dyn DriverSeat {
        &self.seat
    }
    fn reopen(&mut self) {
        self.reopen_seat();
    }
    fn withdraw(&self, id: &str) {
        self.remove_source(id);
    }
}

#[test]
#[ignore = "requires an isolated PostgreSQL test database"]
fn public_kit() {
    let rt = Runtime::new().unwrap();
    rt.block_on(client());
    assert_eq!(seat_test::broken(|| Bench::fresh(&rt)), Vec::<&str>::new());
}

#[test]
#[ignore = "requires an isolated PostgreSQL test database"]
fn driver_kit() {
    let rt = Runtime::new().unwrap();
    rt.block_on(client());
    // The kit calls synchronous reopen/withdraw inside its async check.
    // Enter the timer context without nesting a running block_on. Runtime
    // workers drive database I/O while the kit polls on this thread.
    let _context = rt.enter();
    seat_test::block(driver::check(Bench::fresh(&rt)));
}
