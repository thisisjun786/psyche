# Versioning

[Development](README.md) · Why it is this way: [decision 0037](../decisions/0037-release-number-names-the-contract.md)

Psyche has no release yet, and nothing below is automated. `Cargo.toml` still carries the version that came from LINA, and `agent-runtime/` the one of the project it was taken from. The first release replaces both.

## Version numbers

A release is `<contract>.<count>`. Where a tool wants three parts, the third is always `0`: `1.128` is `1.128.0` in Rust and npm packages, and its tag is `v1.128.0`.

| Number | Meaning |
| --- | --- |
| `0.<count>` | No contract is published. Any release may break a product |
| `1.<count>` | Keeps contract 1 |
| `2.<count>` | Keeps contract 2. For a time it also speaks contract 1 |

- The count starts at 1 for each contract and rises by one with every release. There is no other way to number a release: no alpha, no candidate, no patch.
- The date of a release stands on its release page.
- A tag is never moved or deleted. A release that turns out wrong is followed by the next one.

## Does it keep the contract?

| Change | Contract |
| --- | --- |
| A repair, or faster work with the same result | Kept |
| A new outlet, or a new optional field | Kept |
| A change to an outlet that is marked as on trial | Kept |
| An outlet or a field is removed or renamed | Broken |
| A field becomes required, or a default changes what a product gets | Broken |
| The same call now means something else | Broken |

When you are not sure, treat it as broken.

## Making a release

1. The commit is on `main` and its CI is green. There is no release branch.
2. The number is the last one plus one. Nobody commits a number: the release takes it from the tags.
3. The release page says what changed. When the contract rises, it also says what a product has to change.

## The upgrade promise

A product fixes one exact release and moves to another in a pull request of its own. Within one contract it needs no change to its code. It makes a backup first, because an earlier release may not open data that a later one has written.
