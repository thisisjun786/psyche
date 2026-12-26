# Masking of secrets

The crate `psyche-masking` hides passwords, keys, and card, account and national ID numbers in a text before it is shown, stored or sent to a model. It names no product and uses no other part of this repository.

**Unstable.** Any name here may change.

## Who uses it

The core exposes the crate as `permissions::redact`.

## Test inputs

`inputs.json` holds texts with invented secrets. `tests/inputs.rs` runs them through `captured`.

- A plain string stays.
- `secret` is hidden. It is written in parts, because the push check refuses a finished key.
- `either` may be hidden or stay.

## Verification

- `cargo test --locked -p psyche-masking`
