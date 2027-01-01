# 0007. A release number says which contract it keeps

**Accepted, not built** · [Decision index](README.md) · Extends [0006](0006-lina-is-built-on-psyche.md) · Amended by [0013](0013-twelve-modules-three-axes-four-layers.md) · Rule: [Versioning](../development/versioning.md)

## The choice

A tool call hangs, and the fix is ready the same morning. Five products run on Psyche. Each of them needs one answer before it takes the fix: will anything of ours break? Psyche will be repaired often, sometimes several times a day, so nobody can read every change to find out.

**The number itself answers, because the contract alone decides it.** Nobody weighs whether a change is large or small. One question is asked: what happened to the contract?

| In `1.4.27` | It rises when | What it tells a product |
| --- | --- | --- |
| `1` | Something in the contract was removed or now means something else | Read what changed before you take it |
| `4` | Something was added to the contract | Take it when you like. There is something new to plug into |
| `27` | The contract is the same. Every repair is one of these | Take it when you like |

When a part rises, the parts after it start again at `0`. A product that uses an outlet added in `1.4.0` asks for `1.4.0` or later within contract 1.

The contract is everything a product touches: the [outlets and the rules of a core](0006-lina-is-built-on-psyche.md), the messages between them, and the settings a product gives. It is written down in files, so a comparison of these files with those of the last release shows which part rises. The key `packs:` in a product's settings, which names the [official packs](0013-twelve-modules-three-axes-four-layers.md#package-names) it uses, is an example: adding the optional key raises the second part, and renaming it or changing what it loads raises the first. What a pack contains is versioned with the pack.

1. **Contract 0 promises nothing yet.** Until the first contract is published, the middle part rises with every change to it, and such a change may break a product.
2. **A new contract does not end the old one at once.** For a time Psyche speaks both. A product on contract 1 still gets repairs from release `2.0.5` while it moves over.
3. **A new outlet can be on trial.** It is marked so, a product has to ask for it by name, and it may change without a new contract until the mark is taken off.
4. **Both sides say which contracts they speak when they connect.** Without one in common the connection is refused, and the message names what each side speaks.
5. **A product fixes one exact release** and changes it in a pull request of its own. Psyche never updates a product by itself.

## Alternatives

**Number releases by date.** One sees at once how old a release is. But a date does not say whether a product breaks, so a second number is needed. And in Semantic Versioning, which Rust and npm packages use, `2026.12.26-2` sorts before `2026.12.26`: the repair of the afternoon would count as older than the release of the morning. The date stands on the release page instead.

**Give no numbers and name the commit.** Nothing has to be kept up. But a person cannot tell which of two commits is newer, or whether they fit together.

**Name the contract and count the releases, as in `1.128`.** There is less to read. But a product could not see from the number when an outlet was added, and the tools of Rust and npm want three parts anyway.

**Plan versions such as `0.1.0` and `0.2.0` by their features.** That suits a product people wait for. For Psyche, every repair would wait for a plan or need a decision about its number.

**End the old contract with the release that brings the new one.** Psyche would carry less code. Every product would then have to move on the same day, or go without repairs.

## Consequences

Others have run on such rules for years. [Terraform](https://developer.hashicorp.com/terraform/plugin/terraform-plugin-protocol) numbers the protocol of its plugins apart from its own releases, only adds within one number, and lets [two of them work side by side](https://github.com/hashicorp/terraform/blob/main/docs/plugin-protocol/README.md). [Visual Studio Code](https://code.visualstudio.com/api/advanced-topics/using-proposed-api) keeps new interfaces on trial before it promises them. The [Model Context Protocol](https://modelcontextprotocol.io/specification/versioning) changes its version only for a change that breaks, and a refusal lists what the other side supports. Psyche differs in one thing: it puts the contract into the release number, so that there is one number to read.

Psyche has only alpha releases and no published contract today. [Issue 23](https://github.com/thisisjun786/psyche/issues/23) writes the rules of a core down. The public test of each contract is what shows whether a change keeps it. A file can stay the same while its meaning changes, so the comparison of files is not enough by itself. Until those tests exist, a person decides, and a doubtful change counts as one that breaks.

Going back to an earlier release does not bring back earlier data. Whether an earlier release must be able to open data that a later one has written is not decided. Until it is, a product makes a backup before it takes a release.

Also not decided: how long an old contract is kept after a new one arrives.

A later change must not let a release that breaks a product raise only the second or third part, and must not raise the first part for one that breaks nothing.
