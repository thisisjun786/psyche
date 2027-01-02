# Memory evaluation

`psys-evaluation` holds `memory-eval`, which compares memory methods on
synthetic histories and can put the same questions to Psyche Core. It is a
workspace member of its own, is never published and is part of no installation.

```sh
cargo run --locked -p psys-evaluation
cargo nextest run --locked -p psys-evaluation
```

[Paired memory evaluation](../README.md#paired-memory-evaluation) describes the
commands, the suites and how a run is judged. The tests in `tests/` need
`psyche-worker` from `cargo build --locked -p psys-tools --bin psyche-worker`.
