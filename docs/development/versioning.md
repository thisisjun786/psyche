# Versioning

[Development](README.md) · Why it is this way: [decision 0037](../decisions/0037-release-number-names-the-contract.md)

Psyche has no release yet, and no release is made automatically. A test keeps the [contract file of the outlets](../../contracts/outlets.json) equal to the code. `Cargo.toml` still carries the version that came from LINA, and `agent-runtime/` the one of the project it was taken from. The first release replaces both.

## Version numbers

A release has three parts, and its tag is `v1.4.27`. What happened to the contract since the last release decides which part rises.

| The contract | Rises | After `1.4.27` comes |
| --- | --- | --- |
| Is the same | The third part | `1.4.28` |
| Got something new | The second part | `1.5.0` |
| Lost something, or something changed its meaning | The first part | `2.0.0` |

- The first release is `0.0.1`. It comes when every issue of the milestone [First release](https://github.com/thisisjun786/psyche/milestones) is done. Until then there is no release, and a product that tries Psyche fixes a commit.
- `0.x` means that no contract is published. The second part rises with every change to the contract, and such a change may break a product.
- `2.x` also speaks contract 1 for a time.
- There is no other way to number a release: no alpha and no candidate.
- The date of a release stands on its release page.
- A tag is never moved or deleted. A release that turns out wrong is followed by the next one.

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
cargo run -p psyche-outlets --example contract -- last.json
```

It prints each change and the part that rises. It does not see that the same field now means something else, and it knows nothing about the other contracts.

## Making a release

1. The commit is on `main` and its CI is green. There is no release branch.
2. The number follows from the last tag and from the comparison of the contract files. Nobody commits a number.
3. The release page says what changed. When the first part rises, it also says what a product has to change.

## The upgrade promise

A product fixes one exact release and moves to another in a pull request of its own. While the first part stays the same it needs no change to its code. It makes a backup first, because an earlier release may not open data that a later one has written.
