<!-- SPDX-License-Identifier: AGPL-3.0-only -->
# Captures

> [Psyche modules](../../docs/development/modules.md)

What was on a person's screen and what their devices heard, kept as it was. This
package has the shapes, the `Store` contract and a [`Recorder`](#a-recorder).
[`psys-capture-pg`](../capture-pg/README.md) keeps them in PostgreSQL. It
belongs to [Theia](../surface/README.md). Its store, `capture`, is one of the three
stores of originals of [Mnemosyne](../storage/README.md).

| `Kind` | What it is | `text` |
| --- | --- | --- |
| `Window` | An app or a window in front, for the whole span | What the device adds, or nothing |
| `Screen` | The words on a screen, from the app itself or from OCR | Those words |
| `Sound` | Speech or another sound | The transcript |
| `Share` | Something the person shared or saved on purpose | What was shared |

An original also has its device, its span of time, the app, the window title, the
full address and anything else the device knows as JSON (`detail`). Screenshots and
recordings are `FileRef`s, and the large-file store has their bytes.

- **Nothing is changed or left out.** No text is masked. An original has no expiry
  date ([0001](../../docs/decisions/0001-forget-originals-keep-later-understanding.md)).
- **Capture is a feature that the owner turns on.** The program that records decides
  what it records and which apps or sites it skips. It opens a store only when it is on.
- **Sending twice is safe.** A device gives every original an ID of its own and sends
  a batch again until it gets an answer. An ID with other contents is an error.
- **Coverage says when a device was capturing.** A quiet hour has coverage and no
  originals. An hour with the device off has neither. `missed` lists such gaps.
- **Deleting is plain.** `Delete` takes IDs or a span of time. It leaves no mark and
  follows no links.

## A recorder

`Recorder` runs a program of the owner once for each round, as
[`psys-connector-runner`](../connector-runner/README.md) describes. `call` is `record`, and
`cursor` is what the last round returned:

```json
{"v":1,"call":"record","input":{"device":"laptop","cursor":null}}
```

The items are originals and the time that was covered, in milliseconds since the epoch:

```json
{"v":1,"item":{"kind":"original","capture":"screen","id":"a1","from_ms":1000,"until_ms":2000,"app":"Mail","title":"Inbox","text":"Lunch at noon","detail":{"monitor":1},"files":[{"name":"shot.png","media_type":"image/png","path":"1.png"}]}}
{"v":1,"item":{"kind":"covered","capture":"screen","from_ms":0,"until_ms":2000}}
{"v":1,"done":{"cursor":"17","more":false}}
```

- `capture` is `window`, `screen`, `sound` or `share`. Only `id`, `capture` and `from_ms` are needed.
- The program writes a file into the folder it starts in and gives its bare name as `path`.
- A round is kept whole with its cursor, or not at all. The next one then reads the same again.

## Spans

```rust
use psys_capture::{Span, covered, missed, site};
use psys_types::At;

let day = Span::new(At(0), At(24));
let parts = covered(day, vec![Span::new(At(9), At(12)), Span::new(At(11), At(18))]);
assert_eq!(parts, [Span::new(At(9), At(18))]);
assert_eq!(missed(day, &parts).len(), 2);
assert_eq!(site("https://www.example.com/inbox").as_deref(), Some("example.com"));
```

```sh
cargo test --locked -p psys-capture
```
