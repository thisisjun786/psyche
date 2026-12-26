# psyche-permission

The host creates one `Gate` with its `Rules`. Only trusted code should
construct or restore an `Answer`. The gate checks the owner, session name,
act number, revision and SHA-256 digest before passing a positive answer to
the policy. The digest covers one kind byte (outward 0, read 1, child 2),
the little-endian u64 byte length of the tool name, the name and the exact
arguments in UTF-8. The policy can still deny the request.

`Allowed` owns the approved call. Callers cannot mint, duplicate or edit it.

```compile_fail,E0451
use psyche_permission::Allowed;
use psyche_types::{SessionKey, Call};
fn forge(session: SessionKey, call: Call) -> Allowed {
    Allowed { gate: 1, session, call }
}
```

```compile_fail,E0599
fn duplicate(token: psyche_permission::Allowed) {
    let _ = token.clone();
}
```

```compile_fail,E0616
fn change(mut token: psyche_permission::Allowed) {
    token.call.args = "different".into();
}
```
