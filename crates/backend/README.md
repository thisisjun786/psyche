# psys-backend

Three parts that every product with agents needs in the background. Each
product, also one that is not [Psyche Core](../../apps/psyche-core/README.md),
uses them unchanged ([0011](../../docs/decisions/0011-one-hub-many-workers.md)).

| Part | Psyche does | The product does |
| --- | --- | --- |
| [`clock`](src/clock.rs) | Wakes on time, once for each slot, with a receipt | Says what a schedule means and runs it |
| [`channel`](src/channel.rs), [`delivery`](src/delivery.rs), used by the messengers and mail of **Tethys** | Takes messages in once, sends each once and keeps the proof | Chooses the messengers, the words, and who is told what |
| [`approval`](src/approval.rs) | Carries one exact act to a person's screens and one answer back | Draws the card, signs people in and pushes |

The feature `channel`, which is on by default, brings the second part and with it
[`psys-channel`](../channel/README.md). The clock and the approval relay work without it.

All three keep their records in a [`Store`](src/store.rs), the contract
[`outlets::rows`](../outlets/src/rows.rs). `FileStore` is a folder
for one program on one computer, and `SharedStore` is the same folder for several
programs that take turns. [`PgStore`](../seat-pg/src/backend.rs) in
`psys-ledger-pg` keeps them in PostgreSQL, also inside a transaction the product has
open. For another database a product implements the methods of the trait.

The restore policy is to resume schedules and approvals as saved in the backup.
A one-time schedule can therefore wake again. Only the ledger of
[delivery attempts](../outlets/src/delivery.rs) stays outside the backup.
A store with that ledger (`PgStore::open_with_ledger`, `SharedStore::with_attempts`)
checks it before every send and automatically skips messages already delivered.
A permanent refusal stays final. A temporary refusal keeps its original retry
time. An unknown outcome still needs confirmation before another attempt.

It also keeps the SHA-256 of what each delivery ID names. An ID that was first used
after the backup is refused for another message, and for the same one it returns the
receipt.

The [restore handler](src/restored.rs) leaves schedules and approvals as they were
and holds no message back. Slots that passed since the backup follow the misfire
rule of their schedule at the next poll.

## Clock

```rust
use psys_backend::{clock::{Clock, Misfire, Plan, When}, store::FileStore};
use psys_types::At;

# let folder = tempfile::tempdir()?;
# let folder = folder.path();
# tokio::runtime::Runtime::new()?.block_on(async {
let store = FileStore::open(folder)?;
let clock = Clock::new(&store);
let six = When::Cron { expression: "0 6 * * *".into(), zone: "Asia/Seoul".into() };
clock.put("morning", Plan::new(six, Misfire::CoalesceOne), At(0)).await?;

// Sleep until `clock.next_wake()`, then:
for fire in clock.poll(At(1_804_896_000_000)).await?.fires {
    // Run what "morning" means here, under the ID `fire.id`.
    clock.finish(&fire.id).await?;
}
# Ok::<(), Box<dyn std::error::Error>>(())
# })?;
# Ok::<(), Box<dyn std::error::Error>>(())
```

- `poll` hands out each slot once in the current history. A fire handed out
  but not finished stays in `unfinished`. After a crash, compare its ID with the product's journal.
- Declare the same schedules at every start. An unchanged plan keeps its place.
- `Misfire` says what happens to slots that passed during sleep: `Skip`,
  `CoalesceOne` or `CatchUp`. Slots that were left out are counted and returned.
- A cron time that daylight saving skips comes later by as much, and a repeated
  one comes once. A schedule for every hour follows the hours that pass.
- Slots that a repeating schedule missed before `put` changes its plan follow the
  misfire rule they had. The next `poll` hands them out.
- `resume` goes on with the next slot. `cancel` is final.

## Messages and deliveries

An adapter implements `Sends`, `Receives` or both from [`psys-channel`](../channel/README.md),
and the product registers it with `Channels`. A filter keeps a message from being saved at all.
[Telegram](../channel-telegram/README.md) and [mail](../channel-mail/README.md) are ready to use.

```text
Planned ──claim──▶ Dispatching ──▶ Delivered { receipt }
   ▲                  ├──────────▶ Failed { reason, retry_ms }
   │                  └──────────▶ Uncertain { reason } ──other content──▶ Altered { reason }
   ├── certainly did not arrive ───────┘
   └──cancel──▶ Cancelled
```

1. `Deliveries::enqueue` records the message under an ID that the product chooses.
   The same ID never names two messages.
2. `Channels::deliver` sends it. It takes a clock, because a wait that a provider
   asks for starts when its answer is in. If an earlier attempt is unknown, it asks the
   provider first and sends again only when the message certainly did not arrive.
3. Call `Deliveries::recover` once at the start. What was in flight is unknown.
4. If the provider cannot tell, a person decides: `accept_duplicate` or `give_up`.
5. `Deliveries::cancel` takes back a message that is not on its way. It never goes out,
   and its ID stays taken.

If a person may withdraw the words later, record `Outbound::referring` with a `Payload`,
which holds a handle and a SHA-256. `Channels::set_payloads` opens the words when the
message goes out. Withdrawn words cancel the delivery, and changed ones end it as `Altered`.
A `subject` stays in the ledger until the delivery ends, so it should name nothing private.

A product's journal and the ledger never tell two stories. Either give
`Deliveries` a `Store` over the product's open database transaction, so that both
commit together, or take each end from `notices`, write its `key` under a unique
index and then call `noted`. Sending itself happens outside a transaction, and
the ledger refuses it inside one. [The tests](tests/delivery.rs) stop the program after every
step of both.

## Approvals

A core asks only when its [gate](../permission/README.md) returned `Ask`, so work
that needs no approval sends no question.

1. `Relay::ask` saves the question and shows it on every surface of that person.
   It holds the exact tool and arguments. The same revision with other content is
   refused, and a newer revision replaces the card everywhere.
2. A surface answers with a `Vote` for the card it showed. `SurfaceKeys` checks
   a signature with the key of that surface. A product with its own sign-in
   implements `Approvers` instead.
3. The first valid vote counts. Every surface gets `Resolved` and drops the card.
   Later votes get `AlreadyResolved`, and votes for an older revision `Stale`.
   `Relay::wait` ends only with the revision it was asked about, or a newer one.
4. `Relay::answer` returns an `Answer` for the core's gate, which compares it with
   the act it is about to run. The relay itself permits nothing.

Silence is never a yes. An expired question ends without an answer, only its act
waits, and the core may ask again. A surface that lost its connection subscribes
again and gets the cards that are open now.

`Question`, `Vote` and `Event` serialize, and the hub's transport carries them.
This crate opens no connection.

```sh
cargo test --locked -p psys-backend
cargo test --locked -p psys-backend --no-default-features --tests
```
