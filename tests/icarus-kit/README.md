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
