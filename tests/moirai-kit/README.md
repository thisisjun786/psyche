# Run Atropos inside Icarus

From the repository root, run `cargo test --locked --manifest-path tests/moirai-kit/Cargo.toml`.
The test starts a loopback model server. It sets the gateway environment
only in the child processes. No provider credentials or database are needed.

The first process records a conversation through `Live::say` and completes
one `Driver` step. The parent kills it after the commit, checks `FileSeat`
and starts a second process with a fresh `MemoryView`. That process must
reach `Quiet` without another extraction or verification request.

The parent inspects the four HTTP requests. The later conversation must
include the paraphrased claim, whose wording differs from the original line.
Recall shows one copy of what was said, so the original is long enough for the
claim to stand in its place.
After `Live::forget`, a new conversation must omit both wordings and still
recall the independently supported claim. The test checks logical withdrawal
through the seat and the outgoing request.
