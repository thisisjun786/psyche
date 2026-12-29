# 0009. All of Psyche is AGPL-3.0-only with a commercial licence, and contributors sign a CLA

**Accepted** · 2026-12-30 · [Decision index](README.md) · [Licence policy](../licenses.md#licence-policy) · Supersedes [0008](0008-licence-boundary.md) and the licence terms in [0006](0006-lina-is-built-on-psyche.md)

## The choice

A company builds a paid service on Psyche's memory and never shares its changes. Another wants to ship Psyche inside a closed product. What does each owe?

**One licence covers the repository.** The engines, the core slot and Psyche Core are all [AGPL-3.0-only](../../LICENSE). Anyone may use, change and sell them. Whoever distributes them, or lets others use a modified version over a network, offers those people the source.

**A commercial licence is the other way in.** LINA holds the copyright. It may license the same code on other terms, and the AGPL does not limit its own use in LINA. A company that cannot meet the AGPL needs a commercial licence from LINA.

**Outside contributors sign the [CLA](../../CLA.md).** They keep their copyright and grant LINA a copyright licence, a patent licence and the right to relicense. Without that grant, one merged patch could block the commercial licence.

## What does not change

**The core slot stays separate from the core that fills it.** The licences no longer force this, so the build does. A crate under `crates/` never depends on `apps/psyche-core/`, even for builds and tests. `crates/second-core/` must build and pass its tests where Psyche Core is not on disk, and CI runs it that way. Code a second product could use unchanged belongs under `crates/`.

**Third-party dependencies stay permissive.** LINA can only relicense what it has the right to. A GPL or AGPL dependency would end the commercial licence, so [`deny.toml`](../../deny.toml) refuses both.

**Inherited sources keep their own terms.** Every notice in [the licence policy](../licenses.md) stays with its code and its archives.

## Alternatives

**Keep MIT engines and a source-available core.** A vendor could close the engines, which hold most of the work, and every file move between folders changed its terms.

**AGPL without a CLA.** Outside patches would be AGPL only, and LINA could not include them in a commercial licence.

## Consequences

Versions published before this change keep the terms they were published with, so earlier MIT copies stay MIT. Applied database migrations never change, so they keep their MIT line. Some companies refuse AGPL code or a CLA and will not use Psyche or contribute to it.
