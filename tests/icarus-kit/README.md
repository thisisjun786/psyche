# Check an outside plug

The [tide-note crate](tide-note/src/lib.rs) depends only on `psys-outlets`.
Pick an outlet and implement `Plug<O>` with a stable name and an `at` method
that returns the outlet's answer in a `BoxFuture`. Keep the call short and
respect cancellation and the deadline if it waits. Return `PlugError` on
failure. `Tide` adds a model-only note when words arrive. `Harbor` requests
confirmation for an outward action. A plug cannot grant permission.

In a separate test crate, add the plug, `psys-runtime` and Tokio.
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

The Rust example builds Lachesis openings using Themis registration. A removes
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

## Compare Lachesis with Icarus alone

[The comparison](behavior/fair/mod.rs) runs each case twice, with the real Lachesis
engine and without it. Both arms open the same Icarus session with the same
instructions, model, effort and output limit. These are read back from the bytes
of each request, and a pair with unequal settings is refused. The arms take turns
going first. One role is on at a time.

| Role | Cases | Mistakes |
| --- | --- | --- |
| Speaking first | A due promise, a deadline at risk, a clear mistake, and three where silence is right | `missed_help`, `unwanted_intervention` |
| Habits | A lasting request and a one-time request from an earlier conversation | `missed_help`, `unwanted_intervention` |
| Coding | Two small fixes beside a rule, a promise and a low mood that have nothing to do with them | `broken_code` |

A role wins if it makes fewer mistakes than Icarus alone and no more of either
kind. A tie is no win. Icarus never wakes by itself, so the harness wakes it at
the right time with the right message and the same evidence.

[Mood pairs](behavior/fair/mood.rs) give one task to a glad and to a low agent. A pair
is refused if its requests differ in more than the name of the mood. Decision,
deadline and findings are graded against fixed answers. One more request then
compares the messages without hearing about moods: which one sounds more
cheerful, and whether they contradict each other. `glad_right` and `low_right`
count right answers by mood. Use several trials to tell the effect of a mood from
chance.

`cargo test` runs all of this with a scripted model, which checks the harness and
says nothing about a real one. For the same run as a report, use

```sh
cargo run --locked --manifest-path tests/icarus-kit/Cargo.toml --example lachesis
```

Add `--live` for billable requests through Rhea to `deepseek-flash-latest` at high
effort. The key comes from `EXPERIENTIAL_API_KEY` or the Experiential provider in
`~/.omp/agent/models.yml`. A live run covers the eight pilot cases and stops at 24
requests, retries included. Change that with `--calls`, repeat with `--trials` and
choose cases or mood tasks with `--only id,id`. The report goes to standard output
and lists tokens and cost for each request. The exit code is 1 unless both roles
win, no code broke and every mood pair held.
