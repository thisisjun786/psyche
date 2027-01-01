# Second core

`psys-second-core` is a harbour log. It answers a keeper, remembers what they
say about themselves and follows a harbour that changes whether or not anyone
is talking. It exists to prove that a product can replace
[Psyche Core](../../apps/psyche-core/README.md) and keep its safeguards.

It uses the [assembly kit](../kit/README.md), the runtime and the contracts. Its
tests add the [shared backend parts](../backend/README.md) and the [step machine](../harness/README.md). Its
memory ([`notebook`](src/notebook.rs)) and its world ([`tide`](src/tide.rs)) are its
own engines, both required. It links none of the engines or the model
gateway in this repository. The caller supplies a `Model`.

| Part | Where |
| --- | --- |
| Assembly, one turn, withdrawal, closing | [`Core`](src/lib.rs) |
| Rights of each engine | `engines` in [`lib.rs`](src/lib.rs) |
| An engine with a worker and a Plug | [`notebook.rs`](src/notebook.rs) |
| Programs over the keeper's files, run in [its own worker](src/bin/harbour-worker.rs) | `Desk` in [`lib.rs`](src/lib.rs) |
| Its own [manual](../kit/src/guide.rs), which the model looks things up in | [`MANUAL.md`](MANUAL.md) |
| An engine that follows a schedule | [`tide.rs`](src/tide.rs) |
| Work of several steps on the [shared step machine](../harness/README.md) | [`tests/voyage.rs`](tests/voyage.rs) |
| Boats that work as [workers](../fleet/README.md) on other computers | [`tests/outpost.rs`](tests/outpost.rs) |
| A morning report through the [shared clock and messenger channels](../backend/README.md) | [`routine.rs`](tests/signals/routine.rs), beside the core in its tests |

## What the tests hold

- Several turns and sessions use the external memory and world.
- An excluded detail reaches one answer. The journal, the memory, the world and
  later requests never hold it, also after a restart.
- Withdrawing a message removes the memory made from it.
- The model reads back what a handoff replaced, until that is withdrawn. A saved
  conversation keeps the tools it opened with.
- The model looks up how the harbour log works in the manual of this product.
- A required engine that fails stops the turn under its own name.
- An external tool server from the kit is searched and used, but only after the
  keeper said yes to the call. The fixed part of each request stays the same.
- A model's program filters the files with the kit alone and cannot write unasked.
- A boat joins with a token, finishes a job and is called back, with the shared parts alone.
- A report that a crash interrupted arrives once, and a second product runs its
  own routine and messenger on the same parts.
- A question about one act reaches two screens, and ordinary file work asks none.
- Work of several steps goes on after its process is killed. Finished steps do not run
  again, and a warning that may have gone out is looked up first.
- Three computers share its jobs. A job goes to the one with the right card, a
  busy one takes no more, and a moved job goes on with its code, files and session until
  it is merged ([test](tests/workers.rs)). These tests also use storage.
- A product gets the methods of the [packs](../packs/psys-pack-general/README.md) it names and none without
  one ([test](tests/methods.rs)).
- A weekly [scenario](../method/README.md#scenario-studio) sends what was agreed, asks about the rest and
  stops at the next slot once it is off ([test](tests/studio.rs)). Only these two tests use Themis.
- Without the feature `tools` no optional part of Psyche is linked. The core still starts, talks,
  remembers, closes and goes on, and its model gets only the tools that look back.
- The source stays within 1,000 lines and names no part of Psyche Core.

The tests script the model provider and read the exact bytes it would receive.
They call no live model.

```sh
cargo test --locked -p psys-second-core
cargo test --locked -p psys-second-core --no-default-features
python3 scripts/ci/check_ported_notices.py --test-second-core
```

The second command copies the crates to a temporary folder without Psyche Core and runs
the same tests there. CI runs it whenever Rust code changes.
