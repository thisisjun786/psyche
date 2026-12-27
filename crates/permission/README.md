# psyche-permission

The host creates one `Gate` with its `Rules`. Only trusted code should
construct or restore an `Answer`. The gate checks the owner, session name,
run ID, act number, revision and SHA-256 digest before passing a positive
answer to the policy. The digest covers the little-endian u64 run ID,
one kind byte (outward 0, read 1, child 2),
the little-endian u64 byte length of the tool name, the name and the exact
arguments in UTF-8. The policy can still deny the request. Supplying
a mismatched answer requires a new decision even under a standing grant.

Use `Rules::in_persons_name` to identify personal deliveries from the
trusted tool contract. Each needs an answer to its own final draft, even
when the same draft was approved earlier. Include the recipient, body,
immutable attachment versions and amount in the arguments. The pending
worker must expose that frozen call at release. A standing grant, a child
or a restart cannot supply this confirmation.

Keep `Rules::may` repeatable. The writer checks the same call before
preparing a worker and again after saving its receipt, immediately before
release. A changed decision keeps the worker's gate closed.

A child needs its own permission and its parent's current permission for
the same action. It cannot borrow a one-time answer or ask a person.
When a parent would ask, only an explicit `Rules::standing_grant` for
this invocation can supply consent. A previously approved outward action
also needs the child's current `may_resume` grant through release. The policy
can still refuse.

`Allowed` owns the approved call. Callers cannot mint, duplicate or edit it.

```compile_fail,E0451
use psyche_permission::Allowed;
fn forge(token: Allowed) -> Allowed {
    Allowed { gate: 1, ..token }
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
