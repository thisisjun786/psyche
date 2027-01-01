# psys-ingest

The half of **Tethys** that only reads: mail, chats and calendars that were meant for
the person. It hands them to a store of originals and judges nothing. Talking and
sending are in [`psys-backend`](../backend/README.md), and nothing here can send.

| Part | What it does |
| --- | --- |
| `Reader` | Reads one account from a cursor on. The only thing that it can return is what it saw |
| `Maildir` | A `Reader` of mail that another program keeps on this computer. [See below](#a-folder-of-mail) |
| `Program` | A `Reader` that runs a [connector program](#a-connector-program) of the owner |
| `Originals` | The port of the store. [`psys-ingest-pg`](../ingest-pg/README.md) keeps it in PostgreSQL |
| `collect` | Runs one round: reads from the cursor, keeps everything or nothing and moves the cursor |

Readers for single services start as modules in this package. One gets a package of
its own when it brings a heavy dependency or needs one operating system.

## What is kept

- **Every version.** An edit or a deletion at the source adds a version. Earlier ones
  stay readable, and a message that comes again unchanged adds nothing. The same words
  with a new `revised_ms` are an edit.
- **Order of the source.** A dated edit that arrives late takes its place in the
  history and does not replace a newer state. An undated difference is the newest state.
- **What was covered.** A page lists the parts of its span that nobody read, so an
  empty page is not mistaken for silence. A reader claims a stretch with `Covered`.
- **Rooms that are left out.** Nothing of them is kept, and their time counts as
  unread. What was kept before stays.
- **No expiry and no masking** ([0001](../../docs/decisions/0001-forget-originals-keep-later-understanding.md)).
  `delete` removes the messages it is given, and nothing else follows from it. If the
  source sends such a message again, it is kept again.

## A folder of mail

`Maildir` reads the folders that mbsync, OfflineIMAP, getmail and mail servers write. They sign in
and fetch, so this package needs no password and no network. It changes nothing in the folder.

- The folder itself is `INBOX`. Each other one is a room by its path, and `.Work` is `Work`.
- The cursor is the time at which a file came or changed, so an old mailbox comes in rounds and
  later ones only bring what is new.
- The text is the subject and the plain text of a mail, or its HTML as text. Attachments are files,
  and `raw` has the whole source.
- A mail that is moved or deleted in the folder stays as it was read.

## A connector program

`Program` runs one program for each round, as
[`psys-connector-runner`](../connector-runner/README.md) describes. `call` is `read`:

```json
{"v":1,"call":"read","input":{"account":"ann@harbor.example","cursor":null,"excluded":["spam"]}}
```

The items are the events, in the order they happened, and times are milliseconds
since the epoch:

```json
{"v":1,"item":{"kind":"room","room":"inbox","name":"Inbox"}}
{"v":1,"item":{"kind":"message","room":"inbox","id":"a1","sent_ms":1000,"sender":{"id":"bo@x.example","name":"Bo"},"text":"Hello","files":[{"name":"plan.pdf","media_type":"application/pdf","path":"1.bin"}],"raw":"From: Bo ..."}}
{"v":1,"item":{"kind":"deleted","room":"inbox","id":"a0","at_ms":2000}}
{"v":1,"item":{"kind":"covered","room":"inbox","from_ms":0,"to_ms":3000}}
{"v":1,"done":{"cursor":"17","more":false}}
```

- The program writes a file into the folder it starts in and gives its bare name as
  `path`. The folder is removed after the round.
- A source that dates its edits sends `revised_ms` with every message, and the value
  of `sent_ms` for one that was never edited.
- The cursor is the connector's own. It comes back unchanged in the next round, and
  only after everything before it was kept.

```sh
cargo test --locked -p psys-ingest
```
