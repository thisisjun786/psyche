// SPDX-License-Identifier: AGPL-3.0-only
#![cfg(unix)]

#[path = "support/index.rs"]
mod index;

use psyche_outlets::{BoxFuture, commit::Commit, outlets::SourceRef, seat_test::Bench};
use psyche_seat_pg::PostgresSeat;
use std::{env, path::Path};
use tokio::runtime::{Builder, Runtime};
use tokio_postgres::Config;

fn required(key: &str) -> String {
    env::var(key)
        .ok()
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| panic!("{key} is required for PostgreSQL tests"))
}

fn config() -> Config {
    let mut config = Config::new();
    let host = required("PGHOST");
    if Path::new(&host).is_absolute() {
        config.host_path(&host);
    } else {
        config.host(&host);
    }
    config
        .user(required("PGUSER"))
        .dbname(required("PGDATABASE"));
    if let Ok(port) = env::var("PGPORT") {
        config.port(port.parse().expect("invalid PGPORT"));
    }
    if let Ok(password) = env::var("PGPASSWORD") {
        config.password(password);
    }
    config
}

struct PgBench {
    seat: PostgresSeat,
    runtime: Runtime,
    name: String,
}

fn open(dir: &Path) -> PgBench {
    let name = dir.to_str().expect("seat path must be UTF-8").to_owned();
    let runtime = Builder::new_current_thread().enable_all().build().unwrap();
    let seat = runtime
        .block_on(PostgresSeat::open(config(), &name))
        .expect("open PostgreSQL seat");
    PgBench {
        seat,
        runtime,
        name,
    }
}

impl Bench for PgBench {
    fn seat(&self) -> &dyn Commit {
        &self.seat
    }

    fn reopen(&mut self) {
        *self = open(Path::new(&self.name));
    }

    fn put(&self, source: &SourceRef) {
        self.runtime
            .block_on(self.seat.register_source(source))
            .unwrap();
    }

    fn withdraw(&self, id: &str) {
        self.runtime.block_on(self.seat.withdraw(id)).unwrap();
    }

    fn block<T>(&self, future: BoxFuture<'_, T>) -> T {
        self.runtime.block_on(future)
    }
}

// Workers re-execute the calling test by name with --exact, without --ignored.
#[test]
fn durable_step() {
    seat_kit::commit(open);
}

#[test]
fn atomic_batch() {
    seat_kit::batch(open);
}

#[test]
fn dead_fence() {
    seat_kit::fence(open);
}

#[test]
fn one_winner() {
    seat_kit::race(open);
}

#[test]
fn permanent_withdrawal() {
    seat_kit::withdrawal(open);
}

#[test]
fn rebuild() {
    seat_kit::index(open, |path| index::Example::open(path, false));
}
