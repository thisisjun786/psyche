# Design decision records

[Documentation map](../README.md)

This folder holds only constitutional boundary decisions (safety, withdrawal, core/product ownership, contract versioning, licensing). Feature specs and implementation criteria live in `.design-map/map.json`, crate READMEs, and issues. Product-specific LINA records live in LINA's repository.

| Record | Decision | Status |
| --- | --- | --- |
| [0003](0003-forget-originals-keep-later-understanding.md) | Forgetting removes the original and its direct copies, and does not rewind what followed | Accepted |
| [0013](0013-approve-the-exact-act.md) | Approval covers one exact act, and preparation needs none | Accepted |
| [0014](0014-core-proves-completion.md) | A result is done when the core has checked its evidence | Accepted |
| [0015](0015-check-before-retry.md) | An unknown outcome is checked before it is repeated | Accepted |
| [0034](0034-psyche-proposes-core-commits.md) | Psyche proposes, the core commits, and foundation engines keep what lasts | Accepted, partly built |
| [0035](0035-lina-is-built-on-psyche.md) | Psyche sets the rules of a core and brings one, and LINA is a product built on them | Accepted, partly built. Licence superseded by 0038 |
| [0037](0037-release-number-names-the-contract.md) | A release number says which contract it keeps, and counts releases | Accepted, not built |
| [0038](0038-licence-boundary.md) | The core slot is MIT and Psyche Core is source-available | Accepted |

## Adding a record

Add a record only for durable boundary choices (safety, withdrawal, core/product ownership, contract versioning, licensing) that would be costly to reverse later. Keep feature specs and implementation criteria in `.design-map/map.json`, crate READMEs, and issues.
