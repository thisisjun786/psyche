# Versioning

[Development](README.md) · Why it is this way: [decision 0007](../decisions/0007-release-number-names-the-contract.md)

Psyche has no official release yet, and no release is made automatically. A test keeps the [contract file of the outlets](../../contracts/outlets.json) equal to the code. `Cargo.toml` carries the version of the next upload, now `0.0.1-alpha.1`.

## Version numbers

A release has three parts, and its tag is `v1.4.27`. What happened to the contract since the last release decides which part rises.

| The contract | Rises | After `1.4.27` comes |
| --- | --- | --- |
| Is the same | The third part | `1.4.28` |
| Got something new | The second part | `1.5.0` |
| Lost something, or something changed its meaning | The first part | `2.0.0` |

- The first release is `0.0.1`. It comes when every issue of the milestone [First release](https://github.com/thisisjun786/psyche/milestones) is done. Until then there are only the pre-releases below. A product that tries Psyche fixes a commit or one exact pre-release.
- `0.x` means that no contract is published. The second part rises with every change to the contract, and such a change may break a product.
- `2.x` also speaks contract 1 for a time.
- There is no other way to number a release from `0.0.1` on: no alpha and no candidate.
- The date of a release stands on its release page.
- A tag holds only the number, such as `v0.0.1` or `v1.0.0`. The [code name](#code-names) stands on the milestone and the release page.
- A tag is never moved or deleted. A release that turns out wrong is followed by the next one.

## Code names

Each generation, which is the first part of the number, has the name of a real island or place in Greece. The names travel north across the Aegean, from 35°N to Pieria at 40.7°N.

| Generation | Code name | Latitude |
| --- | --- | --- |
| `v0.x.x` | **Creta** | 35.3°N |
| Each next one | Chosen when that generation begins, and further north than the last | Up to 40.7°N · Pieria |

- **Milestone.** `v0.0.1 · Creta`, then `v0.1.0 · Creta`. The first line of its description is:

  `35.3°N Creta` — *Where the wings are built before the first flight.*
- **Release title.** `Psyche v0.0.1 — Creta`.
- **The story is told once.** Later releases of a generation carry the name in the title and nothing more. Only the first release of a new generation opens with one line that gives the move from the old latitude to the new one.
- The name says nothing about the contract. Only the number does.

The milestones on GitHub are still called First release and Next. They become `v0.0.1 · Creta` and `v0.1.0 · Creta`.

## Before the first release

`0.0.1-alpha.1`, `0.0.1-alpha.2` and so on come before `0.0.1`. They put the working packages on
[crates.io](https://crates.io/) so that people can try them, and they hold real code, never a placeholder.

- Only the last number rises, by one with each upload. It says nothing about the contract, which may change in any of them.
- Every package carries the same number and asks for the others by that exact version. A product does the same, as in `psys-types = "=0.0.1-alpha.1"`.
- `made_for` in a product folder accepts later alphas too, so check the product again when you move to one.
- `0.0.1` stays reserved for the first release. Alphas end there.

## Does it keep the contract?

| Change | Rises |
| --- | --- |
| A repair, or faster work with the same result | Third |
| A change to an outlet that is marked as on trial | Third |
| A new outlet, or a new optional field | Second |
| An outlet on trial becomes part of the contract | Second |
| An outlet or a field is removed or renamed | First |
| A field becomes required, or a default changes what a product gets | First |
| The same call now means something else | First |

When you are not sure, raise the first part.

For the outlets, compare with the contract file of the last release:

```sh
git show v1.4.27:contracts/outlets.json > last.json
cargo run -p psys-outlets --example contract -- last.json
```

It prints each change and the part that rises. It does not see that the same field now means something else, and it knows nothing about the other contracts.

## Making a release

1. The commit is on `main` and its CI is green. There is no release branch.
2. The number follows from the last tag and from the comparison of the contract files. Before the upload, a pull request writes it in the root `Cargo.toml`, once for the workspace and once for each package that others ask for.
3. The release page says what changed. When the first part rises, it also says what a product has to change.

An alpha skips the comparison and takes the next number. In a clean checkout of that commit, build and check
every archive, then print the order in which to upload them:

```sh
cargo package --locked --workspace --exclude psys-second-core --exclude psys-mock-gateway --exclude psys-evaluation
python3 scripts/ci/check_packages.py --order
```

crates.io accepts five new package names at once and then [one every ten minutes](https://github.com/rust-lang/crates.io/blob/main/src/rate_limiter.rs),
so the first upload takes about three hours. Later versions of known packages have a far higher limit.

An uploaded version can be yanked but never replaced or deleted. A mistake is followed by the next number.

## The upgrade promise

A product fixes one exact release and moves to another in a pull request of its own. While the first part stays the same it needs no change to its code. It makes a backup first, because an earlier release may not open data that a later one has written.
