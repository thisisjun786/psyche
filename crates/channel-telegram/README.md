<!-- SPDX-License-Identifier: AGPL-3.0-only -->
# Channel: Telegram

> [Psyche modules](../../docs/development/modules.md)

Telegram for the [channel contract](../channel/README.md) of **Tethys**. It knows the
Bot API and nothing about sessions, models, permissions or promises.
[Psyche Core](../../apps/psyche-core/README.md) builds its `psyche telegram` gateway on
it and keeps those parts itself.

| Module | What it does |
| --- | --- |
| `api` | `Bot`: calls, updates, files and waiting as long as Telegram asks. No error shows the token |
| `channel` | `Channel` sends through the shared ledger |
| `route` | Which chat, group or topic a message belongs to, whether it addresses the bot, and the commands of a gateway |
| `state` | Pending updates and their offset saved together, chat sessions and missing receipts |
| `text` | Markdown as Telegram shows it, split into messages that fit |

- The Bot API shows no sent messages, so `look_up` cannot tell. A delivery whose answer
  was lost stays unknown until a person decides. Only connection failures before
  sending and explicit rate limits allow another attempt at a new message.
- A gateway calls `update_batch` and `State::received` before advancing its offset.
  It starts work with `State::start`, removes finished updates with `State::complete`
  and dispatches `State::waiting` when it restarts.
- Voice messages are bytes here. `Bot::load` fetches a recording and `Bot::speak` sends
  one. The product puts its own `SpeechToText` and `TextToSpeech` from
  [`psys-outlets`](../outlets/README.md) between them.

```rust
use psys_channel_telegram::{route::{Command, Scope}, text::{LIMIT, chunks}};

assert_eq!(Scope::named("topic:-7:3"), Some(Scope::Topic(-7, 3)));
assert_eq!(Command::read("/stop"), Command::Stop);
assert_eq!(chunks("Three jars", LIMIT), ["Three jars"]);
```

```sh
cargo test --locked -p psys-channel-telegram
```
