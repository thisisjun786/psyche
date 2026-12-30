# Masking of secrets

The crate `psys-masking` holds rules that hide passwords, keys, and card, account and national ID numbers in a text. It names no product and uses no other part of this repository.

**Automatic masking is off.** `model_content`, `stored`, `file_content` and the other functions at the root of the crate return their input unchanged ([0010](../../docs/decisions/0010-protect-the-act-not-the-tool.md)). The detectors have the same names in `psys_masking::rules`. A host that calls one there makes its own choice, for its own product. Psyche's runtime calls none of them.

`exact`, `interrupted`, `Exact` and `card` hide only the values that the caller lists.

**Unstable.** Any name here may change.

## Decimal points and cards

This describes the number rules in `psys_masking::rules`.

An uninterrupted fraction after an integer can pass the Luhn check by chance.
The scanner keeps that decimal intact, including in timestamps and scientific notation.
A bare point, a dotted identifier or a grouped card keeps the usual card check.
Recognized card and account labels take precedence. Without a label, a list index
immediately followed by a point and ungrouped card digits looks identical to a
decimal. A space after the point makes the card a separate number.

## Test inputs

`inputs.json` holds texts with invented secrets. `tests/inputs.rs` runs them through `rules::captured`.

- A plain string stays.
- `secret` is hidden. It is written in parts, because the push check refuses a finished key.
- `either` may be hidden or stay.

## Verification

- `cargo test --locked -p psys-masking`
