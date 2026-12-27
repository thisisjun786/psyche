# Check an outside plug

The [tide-note crate](tide-note/src/lib.rs) depends only on `psyche-outlets`.
Pick an outlet and implement `Plug<O>` with a stable name and an `at` method
that returns the outlet's answer in a `BoxFuture`. Keep the call short and
respect cancellation and the deadline if it waits. Return `PlugError` on
failure. `Tide` adds a model-only note when words arrive. `Harbor` requests
confirmation for an outward action. A plug cannot grant permission.

In a separate test crate, add the plug, `psyche-runtime` and Tokio.
Use `host::dispatch::plug_test::check` with a fresh plug, an input and the
exact expected output, including visibility and source revisions. See
[the plug tests](tests/plugs.rs) for both examples and registration order.

For a worker, supply a factory and finite synthetic material to
`drive::worker_test::broken`. Check the returned rules and the number of
questions as in [the worker tests](tests/workers.rs). The kit reopens a
temporary seat and exercises rejected answers and give-ups without a model.

Run from the repository root with
`cargo test --manifest-path tests/icarus-kit/Cargo.toml --locked --workspace`.

## Compare behavior across instruction sets

The kit runs the [offline controls](behavior/test_behavior.py) with Python 3.10+
during the Rust tests. The [separate engine comparison](../../crates/runtime/README.md)
checks Icarus and pi against the same files, tool grant, budget and model.

For a billable run, install PyYAML and configure Experiential in
`~/.omp/agent/models.yml`. From the repository root run

```sh
cargo run --locked --manifest-path tests/icarus-kit/Cargo.toml --example openings |
  python3 tests/icarus-kit/behavior/live.py > /tmp/behavior.json
```

The Rust example builds Pieria openings using Larnax registration. A removes
only the common rules, B keeps them, C adds the code kit when declared and
available, and D includes all four kits everywhere. The same host enforces
permissions, a fresh directory, eight actions, 120 seconds and 1,024 output
tokens per request. The shell action only checks the syntax tree of the fee
function. It never runs model code.

Each arm sees five trials per task in alternating order, with one identical
first request discarded as warm-up per session. The host records questions,
corrections, actions, receipts and the final files. The grader checks these
English fixtures with explicit action schemas and phrases. It is not a general
language judge. A failed action stays visible even after a successful retry.

In the JSON report, each pair gives right minus left for every task and overall.
The source indices for an edit identify the two arms, task, trial and event
(starting at zero). A fresh pair compares C with C plus the proposed edit (E)
on reworded tasks. No contrast leaves the recheck null. These small trials
are regression checks and do not establish a general ranking.

KV uses summed provider cache tokens over summed input tokens. TTFT is the
median request-to-first-token time in milliseconds, including reasoning tokens.
Total tokens count input plus output, including cached input. Warm-ups are
recorded separately. Missing measurements are null. A prefix change counts
between adjacent serialized system openings in one session. The report stores
their SHA-256 digests. The model ID is checked on each response and a supplied
revision must stay fixed. The provider may omit its underlying revision.
Adoption needs a strict gain, complete measurements, unchanged prefixes and
no regression on any task or aggregate metric.
