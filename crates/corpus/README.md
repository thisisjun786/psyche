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
| Judgments | `psys_kit::judgments::Witness` | Every question put to a judge with its prompt, answer, route and model, and what it was made from. No record has them otherwise |
| Models of recall | `Witness::tell`, called by Psyche Core | Each embedding with its model, count and size, and each ranking with the candidates, their scores and the address of the question |

The reader of a record goes on after the last number that the store has, so a
restart leaves nothing out and adds nothing twice. Only what passes through the queue
can be dropped: judgments, embeddings, rankings and signals.

Work over T3 is in the journal like any other, with each approval and refusal. All twelve
modules can use the port. A screen that Theia operates is a `screen` step and a message or
voice that Tethys carries is a `message`. Psyche Core has those as tool calls of its
journal, so it hands over no second step for them.

## What a step is

- Its ID is the hash of its stream, position and revision. The same step has the
  same ID for ever, and its fingerprint covers everything said about it. A step that
  arrives again with other contents is counted in `Kept::conflicts` and changes nothing.
- It holds short facts such as counts and names. Words stay where they are and `refs`
  has their address in the session, the ledger or the file store. Only text that is
  stored nowhere else, such as the prompt of a judgment, is kept, once per content.
- A model call, a judgment, an embedding and a ranking always name a `route` and a `model`.
  A record that lacks one gets `unrecorded`, such as a model that the host handed over
  without saying how it is reached.
- The question of a ranking is what a person said, so `journal::question` names it by its
  session and hash. An export finds its words in the conversation, and leaves the ranking out
  once nobody says them there any more. An older collection has a copy of the question, and
  `Originals::question` checks that one in the same way.
- A ranking has the references `query`, `candidate` for each document in order, and
  `made_from`. Its body has `scores` in the same order, and `chosen` with places in that
  order if the asker says which ones it used.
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
and files. Its `prompt` makes the request of a model call again, for which
`journal::front` reads a journal. If that request does not begin with what the receipt has
the hash of, the whole turn stays out as `front`. Calls that nobody could compare are taken
and counted in `Export::fronts` as unchecked.

## Files for training

`dataset::Bundle::new(format, export)` makes a file for training and one to hold out.

| Format | One line |
| --- | --- |
| `Atif` | [Agent Trajectory Interchange Format 2.0](https://atif.harborframework.com/spec/v2.0), with a line for the file, each trajectory and each step |
| `Sft` | `prompt` and `completion` as chat messages, for each whole turn and each judgment |
| `Dpo` | `prompt`, `chosen` and `rejected`, from two answers to the same prompt in one lineage that were taken well and badly |
| `Reranker` | `query` with its `positive` and `negative` documents |

- Everything of one `root` goes to the same side, and about 5% of the roots are held out. The
  side depends on the hash of the root alone, so a later export keeps it.
- A file never has an answer of a provider whose terms let no other model learn from it. At
  present these are OpenAI, Anthropic, Google and xAI. `terms::restricted` looks at the
  connection and at the model, because a gateway can have any model behind it. A model
  without a name counts as one of these. A turn that read the result of such a task stays
  out as well. All of it stays in the collection.
- A chat line has the words as the model read them: queued words at their place, a long
  result as the part it was shown, and after a summary only what that left. `tests/chat.rs`
  compares such lines with the requests of the runtime. What a fork
  said is in no chat file, because the words before it are steps of another conversation.
- `Bundle::save` never writes over a file, and writes both files or neither.

## Run again

`replay::Rerun` gives the documents of each ranking to another model, such as one of this
computer. What comes out is a new episode with `origin=replay`, `replay_of`, the next
`generation` and the same `root`, and a signal that says whether the best document stayed
the best. It can write to nothing but a `Store`.
