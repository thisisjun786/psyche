<!-- SPDX-License-Identifier: AGPL-3.0-only -->
# Theia

> [Psyche modules](../../docs/development/modules.md)

Theia lets an agent see a screen and operate it. **There is no code in this folder yet.**
This page says what will live in this folder. Its work is the card
`theia/observe-and-act` of the [design map](../../.design-map/map.json), and its
boundary is [decision 0013](../../docs/decisions/0013-twelve-modules-three-axes-four-layers.md#in-kept-used).

| Package | What it will do |
| --- | --- |
| `psys-surface` | The contract: what was seen, what can be done, and who holds the keyboard and pointer |
| `psys-surface-browser` | Browser pages. Its host may be written in TypeScript |
| `psys-surface-desktop` | Windows and controls of a desktop |
| `psys-capture`, `psys-capture-pg` | What was on the screen or heard by a device, and its store in PostgreSQL. These exist, in [`crates/capture/`](../capture/README.md) and [`crates/capture-pg/`](../capture-pg/README.md) |

`psys-surface-mobile` and `psys-surface-glasses` may follow. No package is
created before it has a working feature.

## Rules

- **No model.** Theia reports what is there and does what it is told. What it
  means is for an agent to judge. If an image needs a model, Rhea runs it.
- **Says what it missed.** Each look states its `completeness`. How much time was
  captured is a separate measure, `capture.coverage`.
- **Open by default.** Looking and clicking ask for nothing
  ([0010](../../docs/decisions/0010-protect-the-act-not-the-tool.md)). Only an act
  that the product configured for approval waits for one.
- **One hand on the keyboard.** An agent takes input on a short lease. It gives
  way at once when the person types or clicks.
- **The browser is a plug.** Chromium through Playwright is one choice. A light
  browser that speaks the DevTools protocol is another.
- **A browser agent from elsewhere** runs as an external worker of Icarus, with a
  kit or skill from Themis.
- **No store of its own.** What should last goes to Mnemosyne's store `capture`,
  and stays there without an expiry date
  ([0001](../../docs/decisions/0001-forget-originals-keep-later-understanding.md)).

## What stays with the product

The signed app, the consent screen and the vault for sign-ins. For macOS, Psyche
ships a Swift library, with `Outbox.swift`, and no app.
