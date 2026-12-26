# psyche-record

Give each session a dedicated file. `FileStore::open` opens the handle and
`Session::open` takes an exclusive, nonblocking OS lock through `Store::open`.
Keep the same file in place while it is open. The lock lasts until drop.
Only trusted host code should select the store, policy and session identity.

Each physical line is a v1 JSON object with `v`, `session`, the first
logical sequence number `seq` (starting at 1), and `lines`, an array of
JSON texts preserved byte for byte. A newline completes the whole batch.
Opening removes an unterminated suffix and reports `torn`. Damage to a
complete line stops recovery. A newer version is left untouched.
`append` checks the current writer and sequence, then syncs before success.
This file adapter does synchronous file I/O when polled. After `Unsure`,
reopen and read the journal before reconciling any uncertain action.

`Session::read` returns the JSON payloads in order. `Session::note` masks
recognized secrets and exact values configured with `with_hidden`.
An `allowed` array records one batch with each act's run ID, id, revision,
kind, tool, exact arguments and SHA-256 digest. Restrict access to the file
because these arguments can contain sensitive data.

Choose a fresh `RunId` for each new run and reuse it on resume. A launch
receipt belongs to that same run. The journal rejects repeated starts for a
given run, act number and revision, including after a restart. Old approval
records missing the run ID cannot safely be resumed.

The host passes each `Begun` by value to the tool runner.

```no_run
use psyche_permission::{Decision, Gate};
use psyche_record::{Begun, FileStore, Session};
use psyche_types::{Call, RunId, SessionKey};
fn run(action: Begun) { let _ = action.call(); }
async fn dispatch(key: SessionKey, id: RunId, gate: &Gate, store: FileStore, call: Call) {
    let mut s = Session::open(key, id, gate, store).await.unwrap();
    if let Decision::Allowed(token) = gate.decide(s.key(), id, call, None) {
        let mut batch = s.begin(vec![token]).await.unwrap();
        run(batch.remove(0));
    }
}
```

Neither a raw call nor a permission can enter the runner directly.

```compile_fail,E0308
fn run(_: psyche_record::Begun) {}
fn bypass(call: psyche_types::Call) { run(call); }
```

```compile_fail,E0308
fn run(_: psyche_record::Begun) {}
fn bypass(token: psyche_permission::Allowed) { run(token); }
```

Only the journal issues `Begun`.

```compile_fail,E0451
use psyche_record::Begun;
fn forge(allowed: psyche_permission::Allowed) -> Begun { Begun { allowed } }
```

A permission can be spent once, and the journal supplies the record.

```compile_fail,E0382
use psyche_record::{Session, Store};
async fn reuse(s: &mut Session<impl Store>, token: psyche_permission::Allowed) {
    let _ = s.begin(vec![token]).await;
    let _ = s.begin(vec![token]).await;
}
```

```compile_fail,E0061
use psyche_record::{Session, Store};
async fn substitute(s: &mut Session<impl Store>, token: psyche_permission::Allowed) {
    let _ = s.begin(vec![token], "read a file").await;
}
```

Every session requires an identity.

```compile_fail,E0308
use psyche_record::{Session, Store};
async fn anonymous(gate: &psyche_permission::Gate, store: impl Store) {
    let _ = Session::open(None, psyche_types::RunId(1), gate, store).await;
}
```
