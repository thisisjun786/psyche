# psys-mock-gateway

Rhea is the [built-in model gateway](../../model-gateway/README.md).
This local HTTP server lets tests control when a reply arrives, what it
contains and whether the stream finishes.

In a Rust test, pass a list of `Reply` values to `MockGateway::start` and point
the client at `server.base_url()`. After the client runs, inspect
`server.requests()` to check what it sent.

A reply arrives in the format of the endpoint that was asked: Responses
events at `/responses`, Messages events at `/messages` and chat completion
chunks elsewhere. Token counts are renamed to match. `Reply::Raw` is sent as written.

[`lanes`](src/lanes.rs) has answers for the auxiliary lanes: vectors, rankings,
typed decisions, pictures and FLUX jobs. `lanes::stencil` answers like Stencil
Cloud and refuses the requests that it refuses. [The lane tests](../../apps/psyche-core/tests/lanes.rs)
use them with `MockGateway::answering`.

For a process test, [tests/script.rs](tests/script.rs) starts the executable
with [script.example.json](script.example.json). It checks that dropping a
slow reply still consumes that step and the next request gets the scripted
error.

Run the tests from the workspace root.

```sh
cargo test --locked -p psys-mock-gateway
```
