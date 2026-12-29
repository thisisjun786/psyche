<!-- SPDX-License-Identifier: AGPL-3.0-only -->
# Crash checks for a commit seat

Run on Unix from the repository root.

```sh
cargo test --manifest-path tests/seat-kit/Cargo.toml --locked -- --nocapture
SEAT_KIT_SEED=42 SEAT_KIT_LONG=1 cargo test --manifest-path tests/seat-kit/Cargo.toml --locked -- --nocapture
```

Use `seat-kit` as a path dev-dependency. Implement `psyche_outlets::seat_test::Bench`
and pass a factory from a directory to a bench. A directory identifies one fresh
seat. Every open in either process must reach the same durable data, including
when the factory maps the directory to a database address. Override `Bench::block`
for a seat with its own executor. `withdraw` must return only on success.

Call **one probe per ordinary synchronous Rust test**, directly on the test
thread. The probe re-executes that test by name with `--exact --nocapture`.
See [the tests](tests/crash.rs) and [the adapter](tests/support/seat.rs).

* `commit` compares the receipt, whole records and completion keys across
  recovery, retry and another open. `batch` repeats the sweep with three
  distinct proposals and checks consecutive numbers, order and a single
  completion at the last record.
  After an uncertain write the next claim settles the outcome. A server
  may finish the original request until that claim grants a new fence.
  The retry uses a distinct event time to expose a late overwrite.
* `fence` kills a holder, advances logical time past expiry and submits its
  saved claim after takeover. `race` releases two ready contenders and
  checks their receipts against the surviving record.
* `withdrawal` withdraws an outside source with three generations of records.
  It repeats unreported withdrawals before checking visibility. A successful
  return must already be visible on the first read after reopening.
  A later unrelated write must preserve both the tombstones and the live row.
* `index` also takes a factory from an index file path to an `Index`.
  The [example](tests/support/index.rs) checkpoints a map and cursor together.
  The kit supplies records after the saved cursor and compares resumed searches
  with a fresh projection and the original rows. `visible` checks `fallen`
  on candidate record references even when the projection is stale.

Each sweep kills at `before`, `returned` (receipt withheld) and `reported`.
It also samples eight intervals across the first reported call's duration,
or eighty with `SEAT_KIT_LONG` set. If a timed call reports a shorter
duration before the kill, the remaining intervals use that shorter scale.
The seed repeats the fraction chosen within each interval.
All planned samples run even if an early kill lands `during`. If none do,
the parent tries up to eight fresh calls with no delay after the entry
marker, stopping at the first `during` kill. Every result is checked once.
Failed checks stop the sweep. Scheduling and storage latency vary.
`during` means the worker emitted its entry marker and no completion marker
reached the pipe before SIGKILL. This measures the public call window.
It cannot identify a private storage instruction or simulate a power failure.
The parent checks signal 9, drains late receipts and fails an empty phase.
Expected panics in the faulty adapters are part of the negative controls.
