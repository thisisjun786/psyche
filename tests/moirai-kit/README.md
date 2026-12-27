# Run Moirai inside Icarus

From the repository root, run `cargo test --locked --manifest-path tests/moirai-kit/Cargo.toml`.
The test starts a loopback model server. It sets the gateway environment
only in the child processes. No provider credentials or database are needed.

The first process records a conversation through `Live::say` and completes
one `Driver` step. The parent kills it after the commit, checks `FileSeat`
and starts a second process with a fresh `MemoryView`. That process must
finish the pending check and reach `Quiet` without repeating extraction.

The parent inspects the five HTTP requests. The later conversation must
include the checked claim, whose wording differs from the original line.
After `Live::forget`, a new conversation must omit both wordings and still
recall the independently supported claim. The test checks logical withdrawal
through the seat and the outgoing request.
