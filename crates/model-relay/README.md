<!-- SPDX-License-Identifier: AGPL-3.0-only -->
# psys-model-relay

One computer, the hub, answers the model calls of worker computers on a private
network. Provider keys and sign-ins never leave it. A worker holds only a token
that expires. Any core can serve a hub with this crate. Psyche Core does it with
[`psyche hub`](../../model-gateway/README.md#lend-accounts-to-worker-computers).

The hub passes requests on. The worker's core still chooses the model, encodes the
request and decides whether to try again.

## Serve a hub

1. Open one [`Gateway`](../model/README.md) for each connection. Wrap an API key with
   `Upstream::api` and a subscription with `Upstream::subscription`, which takes the
   accounts that its owner turned on for workers. Every other account stays unused.
2. Open a [`Relay`](src/desk.rs) on a private folder. One hub at a time may use it.
3. Open a [`Door`](src/server.rs) and call `serve`. When it stops, it ends all running
   attempts and waits for their receipts.
4. Make tokens with `Grants::issue`. It works on the folder, so another process of the
   same computer can do it. No HTTP request can.

## Serve the jobs of a hub

A host that already gives jobs to workers can answer their model calls in the same server. Call
`answer` for each request to `/riya/v1/` with the grant you found for its token, or `None`. You then
have three duties: check the address with `bind::allowed` and each peer with `bind::private`, call
`Relay::stop_token` when a token ends, and call `Relay::close` before the server stops.

[`psyche fleet serve`](../../apps/psyche-core/README.md#let-jobs-use-your-model-accounts) does this
with the passes of [`psys-fleet`](../fleet/README.md#offer-more-at-the-same-address). The two
packages do not depend on each other.

## What a token allows

A token is 256 random bits. The hub stores only its SHA-256, and with it the worker,
the run, the models, the accounts, the requests at once and the end of its life, at
most 168 hours. A request that carries a browser's `Origin` is refused.

Expiry stops new requests and lets a running answer finish. Revoking also ends the
running ones, at once in this process and within a second from another.

A token has no limit on model tokens. Every receipt records the reported use, and
`spent` adds it up. A lost connection or an unknown use never holds the next request back.

An owner can set a cap with `Grant::max_tokens`. Only then does a request reserve, before it
is sent, half its bytes, 5000 tokens for each picture and its largest answer. One that no
longer fits is refused. A denser prompt can pass the cap once. The receipt settles the
reservation to the reported use. If the use is unknown, the whole reservation stays spent.

## Where it listens

| Address | Needs |
| --- | --- |
| This computer, `127.0.0.1` | Nothing |
| A Tailscale or WireGuard interface | Nothing. The network encrypts |
| Another private address | A TLS certificate |
| `0.0.0.0` or `::` | A TLS certificate and an explicit choice. Public peers are dropped |
| A public address | Always refused ([0011](../../docs/decisions/0011-one-hub-many-workers.md)) |

## Accounts

Each conversation of a run gets its own gateway and stays with one subscription
account. Only a reached limit or an ended sign-in moves it. A server error does not.
After a restart the worker names the account that answered last, and the hub
accepts it only if the token allows it. `Limits` caps the requests on one account and
the official clients that run at once. A full account answers `busy` and nothing is sent.

## Protocol

| Request | Answer |
| --- | --- |
| `GET /riya/v1/routes` | The routes, accounts and models of this token |
| `POST /riya/v1/attempts` | Server-sent events: `open`, `piece`, `ping` every 15 seconds, `error` and a final `receipt` |
| `GET /riya/v1/attempts/{id}` | The receipt so far |
| `DELETE /riya/v1/attempts/{id}` | Stops the attempt and returns its receipt |

[`psys_model::relay`](../model/src/relay.rs) defines every type. The hub sends an
attempt to the provider at most once. A repeated ID gets 409 with the earlier receipt.
Closing the stream or `DELETE` ends the provider request or official client, also
before the first byte. A stream that ends without a receipt has an unknown outcome.

Receipts are kept in `attempts.jsonl` for the longest life of a token. They hold public
labels, times and counts, never a prompt, an answer, a token or a key. After a crash,
an attempt without an end is `unknown`.

## Test

```sh
cargo nextest run -p psys-model-relay
```

The tests use scripted providers on this computer and need no account.
