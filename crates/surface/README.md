<!-- SPDX-License-Identifier: AGPL-3.0-only -->
# Theia

> [Psyche modules](../../docs/development/modules.md)

Theia lets an agent see a screen and operate it. **There is no code here yet.**
This page says what will live in this folder. Its work is the card
`theia/observe-and-act` of the [design map](../../.design-map/map.json), and its
boundary is [decision 0013](../../docs/decisions/0013-twelve-modules-three-axes-four-layers.md#in-kept-used).

| Package | What it will do |
| --- | --- |
| `psys-surface` | The contract: what was seen, what can be done, and who holds the keyboard and pointer |
| `psys-surface-browser` | Browser pages. Its host may be written in TypeScript |
| `psys-surface-desktop` | Windows and controls of a desktop |

`psys-surface-mobile` and `psys-surface-glasses` may follow. No package is
created before it has a working feature.

## Rules

- **No model.** Theia reports what is there and does what it is told. What it
  means is for an agent to judge. If an image needs a model, Rhea runs it.
- **Open by default.** Looking and clicking ask for nothing
  ([0010](../../docs/decisions/0010-protect-the-act-not-the-tool.md)). Only an act
  that the product configured for approval waits for one.
- **One hand on the keyboard.** An agent takes input on a short lease. It gives
  way at once when the person types or clicks.
- **The browser is a plug.** Chromium through Playwright is one choice. A light
  browser that speaks the DevTools protocol is another.
- **A browser agent from elsewhere** runs as an external worker of Icarus, with a
  kit or skill from Themis.
- **No store of its own.** What should last goes to Mnemosyne as `capture`.

## What stays with the product

The signed app, the consent screen and the vault for sign-ins. For macOS, Psyche
ships a Swift library and no app.
