# 0038. The core slot is MIT and Psyche Core is source-available

**Accepted** · [Decision index](README.md) · [Licence policy](../licenses.md#licence-policy) · Supersedes the licence terms in [0033](0033-psyche-system.md) and [0035](0035-lina-is-built-on-psyche.md)

## The choice

A company wants to use memory and world simulation with its own agent. Another wants to run the example agent in its office. Which files can each use?

The **core slot** is the contract for plugging parts together into one agent. The [MIT licence](../../LICENSE) covers the slot and the engines, including Moirai, Cradle and Icarus. The slot includes the outlets and plugs in `crates/outlets`, their types and the runtime assembly interface (`Parts` and `Icarus::new` in `crates/runtime`).

Each product has one core. It decides who the agent is, which engines to plug in, what is allowed, what to keep as fact and what appears on screen. The parts that carry out those decisions, including permission checks and the record, are MIT licensed.

**Psyche Core** is the built-in example that occupies the slot. Its assembly, command line, controller and terminal app belong in `crates/core/` under the [Sustainable Use License 1.0](../../core/LICENSE). A product can replace the example with its own core and keep the other parts unchanged. Companies may use Psyche Core internally. Nobody may sell it or offer it as a paid service.

## Alternatives

**Give every engine separate terms.** A developer combining memory and simulation would have to trace the terms of individual files through each move.

**Apply MIT to the showroom too.** That would allow a vendor to sell the assembled example itself.

## Consequences

Keep dependencies pointing from the example to the engines. An MIT crate must build and run its tests without either core directory. Today's `core/` keeps the same source-available terms except for ten engine files with explicit MIT headers. Each remaining engine part becomes MIT when it moves to an engine crate. The inherited folder goes away once its parts have moved.

Preserve inherited notices and data restrictions. Earlier releases keep their published terms. The [licence policy](../licenses.md) records the exceptions and the notices each archive must carry.
