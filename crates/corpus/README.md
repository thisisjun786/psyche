<!-- SPDX-License-Identifier: AGPL-3.0-only -->
# Training collection

> [Psyche modules](../../docs/development/modules.md)

Collects what agents did and how people took it, so that a model can learn from it
later. It belongs to [Mnemosyne](../storage/README.md) and stands apart from the
ledger. No conversation waits for it, no running agent reads it, and it asks no
model anything.

[`psys-corpus-pg`](../corpus-pg/README.md) stores it in PostgreSQL. Implement
`Store` for another place.

## Collect

`Collector::new` returns the port and its worker. Hand the `Collector` to whatever
implements against [`outlets::corpus::Corpus`](../outlets/src/corpus.rs) and run the
`Worker` beside the conversation.

- `observe` and `signal` return at once. They hold up to 1,024 handovers. What comes
  after that is dropped and counted in `Health::dropped`.
- A store that is down is tried again with growing pauses. A row that it refuses is
  counted in `Health::refused` and holds up no other.

Most of the collection comes from records that exist anyway:

| Source | Reader | What it gives |
| --- | --- | --- |
| Session journal | `journal::Session` | Model calls, tools, compactions and stages of a conversation or a delegated task, with approvals, refusals and corrections as signals |
| Ledger | `seat::Stream::finished` | What Atropos, Lachesis and Clotho decided, also to stay silent, to doubt or to drop a candidate |
| Receipts of engine calls | `seat::Stream::asked` | The calls made for those decisions |
| Judgments | `psys_kit::judgments::Witness` | Every question put to a judge with its prompt, answer, route and model. No record has them otherwise |

The reader of a record goes on after the last number that the store has, so a
restart leaves nothing out and adds nothing twice. Only judgments and signals that
pass through the queue can be dropped.

## What a step is

- Its ID is the hash of its stream, position and revision. The same step has the
  same ID for ever, and its fingerprint covers everything said about it. A step that
  arrives again with other contents is counted in `Kept::conflicts` and changes nothing.
- It holds short facts such as counts and names. Words stay where they are and `refs`
  has their address in the session, the ledger or the file store. Only text that is
  stored nowhere else, such as the prompt of a judgment, is kept, once per content.
- A model call and a judgment always name a `route` and a `model`. A record that lacks
  one gets `unrecorded`.
- An episode has `origin`, `generation`, `replay_of`, `root` and `job` from its first
  day. `Lineage::replayed` links another run to the work it repeats.

## Take out

`export::Export::take` chooses by owner, module, origin, generation and route. The
default takes real use over every route and leaves out replays and generated work.

The collection never changes, so other criteria give another result from the same
rows. Each step that is left out is counted with its `Reason`. An original that was
deleted or changed since is not an error: its step is left out as `gone` or `changed`.
A model call over a route that is not allowed leaves out its whole turn, because what
follows came from its answer.

`Originals` reads the words at an address. The host implements it over its own journals
and files.
