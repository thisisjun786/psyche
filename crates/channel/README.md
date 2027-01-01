<!-- SPDX-License-Identifier: AGPL-3.0-only -->
# Channel

> [Psyche modules](../../docs/development/modules.md)

One contract for every way an agent talks with people: messengers and mail. It is the
half of **Tethys** that converses. This package has only the shapes and the traits. It
opens no connection, keeps no record and decides nothing about permission.

| Part | What it is |
| --- | --- |
| `Place`, `Author`, `Attachment` | Where a message belongs, who wrote it and which files it names |
| `Inbound`, `Batch`, `Receives` | Messages that come in, each with an ID that repeats share |
| `Outbound`, `Payload`, `Payloads`, `Sends` | Messages that go out, with their words or a reference to them |
| `Sent`, `Found`, `Receipt` | What came of an attempt, and what a later look at the provider showed |

An adapter implements `Sends`, `Receives` or both for one service:
[`psys-channel-telegram`](../channel-telegram/README.md) and
[`psys-channel-mail`](../channel-mail/README.md). A product registers it with
`Channels` in [`psys-backend`](../backend/README.md), which takes each message in once
and keeps the ledger of deliveries.

- **Be certain or say so.** `send` tries once. It answers `Sent::Unknown` unless it
  knows what happened, and nothing is sent again before `look_up` has looked
  ([0004](../../docs/decisions/0004-check-before-retry.md)).
- **Recordings are files here.** What writes speech down or says an answer aloud is a
  port of its own, `SpeechToText` and `TextToSpeech` in
  [`psys-outlets`](../outlets/README.md). The product connects the two, so no channel
  names a model.
- **Reading along is not talking.** Collecting messages that were meant for the person
  belongs to the other half of Tethys, `ingest`, which cannot send.

```rust
use psys_channel::{Outbound, Payload, Place};

let place = Place { channel: "mail".into(), room: "bo@example.org".into(), topic: None };
let words = Payload::of("note/1", "Three jars");
assert!(words.matches("Three jars"));
assert!(Outbound::referring(place, words).with_subject("Plums").check().is_ok());
```

```sh
cargo test --locked -p psys-channel
```
