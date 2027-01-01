<!-- SPDX-License-Identifier: AGPL-3.0-only -->
# Channel: mail

> [Psyche modules](../../docs/development/modules.md)

Outgoing mail for the [channel contract](../channel/README.md) of **Tethys**. It sends
over SMTP and looks into the Sent folder over IMAP. It reads no other mail: the inbox
belongs to the `ingest` half of Tethys. Psyche Core sends with it through [`psyche mail`](../../apps/psyche-core/README.md#accounts-screens-a-browser-and-the-desktop).

```rust
use psys_channel_mail::{Login, Mail, Security, SentFolder, Server, Settings};

let server = |host: &str, port| Server {
    host: host.into(),
    port,
    security: Security::Tls,
    login: Some(Login { user: "ann@example.com".into(), password: "app password".into() }),
};
let mail = Mail::new(Settings {
    name: "mail".into(),
    from: "Ann <ann@example.com>".into(),
    smtp: server("smtp.example.com", 465),
    sent: Some(SentFolder { server: server("imap.example.com", 993), name: None, copy: true }),
})?;
// `mail.check().await` signs in to both. Then give it to `Channels::add_sender`.
# Ok::<(), &'static str>(())
```

The room of a `Place` is the address, and the `subject` is the subject. `reply_to` and
the `topic` take the Message-ID of an earlier mail and of the first one in the
conversation. The receipt of a delivery is such a Message-ID.

## What is certain

Every attempt at one delivery carries the same Message-ID, so that a mail can be found
again.

| What happened | Result |
| --- | --- |
| The server took the message | `Delivered` |
| No connection, or the sign-in failed | `Refused`, again after a minute |
| The server said "later" (4xx) | `Refused`, again after five minutes |
| The server said "no" (5xx), or this is no mail address | `Refused` for good |
| The line broke while the message was handed over | `Unknown`. The next delivery looks into the Sent folder first |
| It is in the Sent folder | `Delivered`, and nothing is sent again |
| It is not there, or nobody can look | Still `Unknown`. A person decides |

A message that is missing in the folder may still be on its way, so that is never taken
as proof. Set `copy` to `false` where the server files sent mail itself, as Gmail does.
A copy that could not be saved leaves the delivery confirmed.

It signs in with a name and a password, which for many providers is an app password.
OAuth and attachments are not supported yet.

```sh
cargo test --locked -p psys-channel-mail
```
