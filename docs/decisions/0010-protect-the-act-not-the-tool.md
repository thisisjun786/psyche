# 0010. Protect the one harmful act, and leave the tool and ordinary work alone

**Accepted, partly built** · 2026-12-30, extended 2027-01-01 and 2027-01-02 · [Decision index](README.md) · Extends [0002](0002-approve-the-exact-act.md), [0004](0004-check-before-retry.md) and [0006](0006-lina-is-built-on-psyche.md)

## The choice

A developer asks for a fix, a test run and a push. The code contains `max_token: 4096`, the build writes to `/tmp`, and the agent reads a pull request with `gh pr view`. How much of this may a safety rule stop?

None of it. **Safety and ordinary use carry equal weight.** A false block, a changed value or a needless prompt is a defect, as a missed stop is. Protection covers the one path, call or value that does harm. The tool, the folder and the session stay available.

**The floor is a closed list of three.**

1. Stop works at once, and an external act with an unknown outcome, such as a payment or a sent message, is not repeated by itself. Running a local test or build again in the workspace is not an external act.
2. Destroying a whole system, such as wiping `/` or `~`, is confirmed first. So is an outward act that the product has named for approval, such as a companion's messages or payments.
3. One person's data stays apart from another's.

Only an explicit decision by the owner extends this list. That includes bringing back any automatic masking. **Outside the list, nobody adds an approval or a block,** neither to what Psyche does inside nor to a new feature.

**Automatic runtime masking is off by default.** Text, code and tool arguments pass through unchanged, and no call is refused because of what a masking rule found in it. This holds until the owner names the exact narrow rules to bring back. Two ordinary habits stay: a child shell does not inherit Psyche's internal environment variables, and secrets are not committed to git.

**Every preset is open first.** Coding, companion, product, external MCP and T3 sessions all start without an approval gate. Starting one is the owner's standing decision for its work. Edits, `/tmp`, web and command-line lookups, subagents, `git push` and deploys run without a prompt. Beyond the floor, only a gate that the product has switched on asks.

### No built-in limits on spending, options or time

Psyche's defaults refuse, delay or stop nothing because of:

- **money or volume:** a spending cap, a daily limit on tokens or calls, or a share of a budget kept for one kind of work
- **a subscription:** a cutoff at 98% of an allowance, or a refusal of paid extra usage, metered billing, `[1m]` models or fast mode
- **a model option:** an effort or setting that a capability table calls unsupported or untested. The choice is sent unchanged, and the provider answers for itself
- **an arbitrary rule:** a fixed lifetime, a count of calls or skills, a block on local web addresses, or a word list that keeps a sentence out of daily life

Two things stay, and neither is a gate. **Receipts** (`model_calls`) record what every call used, including failed and cancelled ones. **A guard in memory** ends an endless loop of consecutive failures. It counts failures in a row, never money or use.

A real limit is still respected. When a provider refuses a call, Psyche says so or moves to the next account that the owner set up. A product such as LINA chooses in its own settings which of these limits it wants.

**A restore keeps approvals as they were.** The ledger of deliveries, which a restore never winds back, already prevents a second send ([0013](0013-twelve-modules-three-axes-four-layers.md#a-restore-never-sends-twice)). So a restore neither withdraws an approval nor holds work until somebody confirms it again. An attempt that the ledger lists as uncertain is still checked first ([0004](0004-check-before-retry.md)).

### Psyche is open, and a product sets what it needs

Psyche is an engine. It brings **an open default preset**, which is the three items above and nothing more, and **a thin layer of settings** that makes the preset concrete: which outward acts ask first, which spending or time limits apply, which folders or sites are left out, which masking rule is on.

A product changes only the settings it needs, and they hold for that product. They never tighten Psyche's default. LINA may ask before every message it sends, and a coding agent on the same engines is not asked.

### No constraint that nobody asked for

An agent that writes a specification, code or a review adds no condition of its own about security, privacy, ethics, terms of use, expiry, cascading deletion or "non-sensitive data only". It does not make a feature smaller for such a reason either. This holds in every document, card, pull request and review of this repository.

- **A new constraint starts with the owner.** It is added when the owner raises it, and not because an agent or a reviewer thought of it.
- **A constraint outside the three items is rejected** in a pull request or a review, unless the owner has approved it explicitly.
- **A reviewer's over-cautious finding is declined** with `Declined: <reason>`.
- **A truly large risk is still said.** One line at the end of the report names it. It does not hold up the work, and no code is added for it.

Ordinary bugs are not part of this. A crash, lost data or a wrong result is fixed as always.

## What does not change

The safety rules in [0006](0006-lina-is-built-on-psyche.md) are how the core keeps the three items, and no product can remove them. An act that needs a decision and has none is still refused. The product's preset says which acts need one. Where approval is configured, it still covers [one exact act](0002-approve-the-exact-act.md).

## Alternatives

**Ask before anything outside the folder.** One prompt looks cheap. Coding crosses that line many times an hour, and people learn to approve without reading.

**Block whatever a parser cannot prove safe.** Each new shell syntax then breaks ordinary commands. A parser still cannot contain hostile code. That is the work of a sandbox, which a person can choose.

**Keep masking on and make it more precise.** Precise rules were tried one false positive at a time, and ordinary code still lost values or calls. The owner will set the boundary first.

**Let each agent add the care it thinks is right.** Every single addition sounds reasonable. Together they turned a memory into a store that forgets and a tool into a form to fill in, and no one had decided that.

**Keep generous default limits on spending.** A high cap looks harmless until it stops a night of work that the owner wanted and had paid for. Only the product knows what its work is worth.

**Ship with no floor.** An erased home folder or a second payment cannot be taken back.

## Consequences

Some harmful commands outside the floor will run. Command readers prevent accidents and are not a boundary against an attacker.

With masking off, a secret that enters a conversation, a file the agent reads or a tool result reaches the model provider and the session journal as written. The person decides what to show the agent until a rule returns.

With no built-in spending limit, paid usage can grow until the provider or the product stops it. The receipts show it, and a product that wants a cap switches one on.

A gate that the owner asks for comes with a test for the harm and a test for the ordinary work it must not touch.

A review finding is declined unless a realistic input breaks one of the three items or the change has an ordinary bug. The reply reads `Declined: <reason>` and names the ordinary use a fix would harm. The [coding ergonomics samples](../../contracts/ergonomics/README.md) hold this in CI: a change that blocks or alters ordinary work fails there.

Parts of today's code are stricter than this record. The design map lists what has to be relaxed.

A later change must not add to the floor without the owner, must not move one product's stricter rule or limit into a shared default, and must not bring back a constraint that the owner has removed.
