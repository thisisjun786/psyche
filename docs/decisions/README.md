# Design decision records

[Documentation map](../README.md)

This folder holds only constitutional boundary decisions (safety, balance between safety and ordinary use, keeping and deleting records, core/product ownership, contract versioning, licensing). Feature specs and implementation criteria live in `.design-map/map.json`, crate READMEs, and issues. Product-specific LINA records live in LINA's repository.

| Record | Decision | Status |
| --- | --- | --- |
| [0001](0001-forget-originals-keep-later-understanding.md) | Originals are kept, and the model tidies up with plain deletion tools | Accepted, rewritten 2027-01-01. Built for conversations. Engine records are still stricter |
| [0002](0002-approve-the-exact-act.md) | Approval covers one exact act, and preparation needs none | Accepted |
| [0003](0003-core-proves-completion.md) | A result is done when the core has checked its evidence | Accepted |
| [0004](0004-check-before-retry.md) | An unknown outcome is checked before it is repeated | Accepted |
| [0005](0005-psyche-proposes-core-commits.md) | Psyche proposes, the core commits, and foundation engines keep what lasts | Accepted, partly built. Ownership of feelings and World superseded by 0012, the list of engines by 0013 |
| [0006](0006-lina-is-built-on-psyche.md) | Psyche sets the rules of a core and brings one, and LINA is a product built on them | Accepted, partly built. Licence superseded by 0009, several computers by 0011, shared rooms amended by 0012, steps of a goal by 0013 |
| [0007](0007-release-number-names-the-contract.md) | A release number says which contract it keeps, and counts releases | Accepted, not built. `packs:` added as an example by 0013 |
| [0008](0008-licence-boundary.md) | The core slot is MIT and Psyche Core is source-available | Superseded by 0009 |
| [0009](0009-agpl-dual-license-and-cla.md) | All of Psyche is AGPL-3.0-only with a commercial licence, and contributors sign a CLA | Accepted |
| [0010](0010-protect-the-act-not-the-tool.md) | Protect the one harmful act, and leave the tool and ordinary work alone | Accepted, partly built. Extended 2027-01-02: no word lists for meaning, no default cap on reaching out, three zones in the data folder, sign-in changes ask first |
| [0011](0011-one-hub-many-workers.md) | Psyche runs on several servers through one hub and outbound workers | Accepted, partly built. Owners named by 0013 |
| [0012](0012-pieria-moirai-cradle-and-mnemosyne-boundaries.md) | Atropos knows, Lachesis acts, Clotho is the living field, and one ledger keeps all three. Names of Brand v1.1 | Final and locked, partly built. Extended 2027-01-02: each Core declares Clotho's spaces, suppositions are a third reality, and the engine keeps nothing out of daily life by itself. Axes and module names superseded by 0013 |
| [0013](0013-twelve-modules-three-axes-four-layers.md) | One kernel, two engines and twelve modules, and each module is replaced by itself. Names of Brand v1.2. Old module names end before `0.0.1` without compatibility code | Accepted, partly built |

## Reading the safety records

Record 0010 closes the safety floor at three items, adds two gates of the owner for the data folder of a core and for sign-ins, lets no list of words judge a meaning, turns automatic masking off by default, keeps limits on spending, model options and time out of the defaults, gives ordinary use equal weight and rejects constraints that the owner did not ask for. Record 0001 keeps originals without an expiry date. Records 0002–0005 define the quiet engineering floor every agent takes for granted. They are not the product's identity, selling point, or frontline prompt stance. The core enforces these boundaries underneath, so engine design, prompts, and product framing center on capable, natural agency and never turn guardrails or refusal into the agent's character.

## Adding a record

Add a record only for durable boundary choices (safety, balance between safety and ordinary use, keeping and deleting records, core/product ownership, contract versioning, licensing) that would be costly to reverse later. Keep feature specs and implementation criteria in `.design-map/map.json`, crate READMEs, and issues.
