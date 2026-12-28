# Masking of secrets

The crate `psyche-masking` hides passwords, keys, and card, account and national ID numbers in a text before it is shown, stored or sent to a model. It names no product and uses no other part of this repository.

**Unstable.** Any name here may change.

## Who uses it

The core exposes the crate as `permissions::redact`.

## Decimal points and cards

An uninterrupted fraction after an integer can pass the Luhn check by chance.
The scanner keeps that decimal intact, including in timestamps and scientific notation.
A bare point, a dotted identifier or a grouped card keeps the usual card check.
Recognized card and account labels take precedence. Without a label, a list index
immediately followed by a point and ungrouped card digits looks identical to a
decimal. A space after the point makes the card a separate number.

## Test inputs

`inputs.json` holds texts with invented secrets. `tests/inputs.rs` runs them through `captured`.

- A plain string stays.
- `secret` is hidden. It is written in parts, because the push check refuses a finished key.
- `either` may be hidden or stay.

## Verification

- `cargo test --locked -p psyche-masking`
