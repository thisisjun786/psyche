<!-- SPDX-License-Identifier: AGPL-3.0-only -->
# Host pipe v1 (unstable)

Use one local process per authenticated session. Before opening it, have
the core read the [product folder](../../crates/contract/README.md) against
its running release. A bad field or an incompatible `made_for` ends startup
before `ready`. The host identifies the product, person and agent. The core
defines the agents, provides resources, decides permission, commits checked
results and stops work. A frame cannot grant authority.

Write one UTF-8 JSON object per line, flush after LF and keep reading while
work runs. Limit each request to 1 MiB including LF. Wait for `ready` and
compare its version with [the table](../../crates/outlets/src/host/v1.json). On mismatch, report both
versions and disconnect before sending a prompt.

The table gives the exact fields in addition to `type`. Lists of choices
are closed. An `id` is a positive safe integer and a `uint` also accepts
zero. Send integers as decimal digits. A `token` contains at least one
character and has no whitespace or controls. A `nonblank` string must have
some non-whitespace. A `string` or list of `strings` can be empty. A trailing
`?` permits explicit null. Each field must occur exactly once. Reject unknown requests
and a request with any other field. An event can carry more fields, as the
[`status` of Psyche Core](../../apps/psyche-core/PROTOCOL.md) does with the model and its
tally. Ignore the ones you do not know.
Route extension events separately and never infer completion from them.

| Meaning | How to use it |
| --- | --- |
| start | Send a prompt while idle. Use a new request ID on every line. |
| running | Use the run token from the acceptance or status on this connection. |
| interrupt / follow | Send words only to that run, immediately or after its current work. Never retry them as a new prompt. |
| cancel / stopping | Stop sending words. After `still_running`, another stop with a fresh ID for the same run can confirm exit. Keep reading until a terminal event. |
| inspect / idle | Read a snapshot. A null run means idle. Status ID zero announces resumed work. |
| preview | Display the text without committing an answer. |
| completed / stopped / failed | End only the named run. Discard late input and results. |
| rejected | An error with a null run rejects the request and leaves other work alone. |

In TypeScript, make one `Connection` per process. Pass each common event to
`observe` in order and write the line returned by `request`. This closes the
input window as soon as you send stop, even before confirmation arrives.
A client writing raw lines must enforce that same rule. In Rust, pass each
complete line to `Slot::request` so duplicate fields are detected before a
JSON parser collapses them.

Both [Rust](../../crates/outlets/src/host/wire.rs) and [TypeScript](host.ts)
read the table and run the [same cases](cases.json). The [pipe probe](probe.ts)
uses the run tokens a core returns. Try it with the [Harbor example](../../crates/outlets/examples/harbor.rs)
from the repository root using Node 24.

```sh
cargo test --locked -p psys-outlets --features host --lib host::
node --test contracts/host/host.test.ts contracts/host/roundtrip.test.ts
```

CI runs these and the following test on every change to the workspace.

To exercise the same probe with Psyche Core and both product selections,
build the two programs together. The test holds a local model request open
until stop and needs no gateway account.

```sh
cargo build --locked -p psys -p psys-tools --bins
PSYCHE_BIN=target/debug/psyche node --test contracts/host/core.test.ts
```
