<!-- SPDX-License-Identifier: AGPL-3.0-only -->
# Theia

> [Psyche modules](../../docs/development/modules.md)

Theia lets an agent see a screen and operate it. `psys-surface` is its contract:
what was seen, what can be done, and who holds the keyboard and pointer. Its work
is the card `theia/observe-and-act` of the [design map](../../.design-map/map.json),
and its boundary is [decision 0013](../../docs/decisions/0013-twelve-modules-three-axes-four-layers.md#in-kept-used).

| Package | What it does |
| --- | --- |
| `psys-surface` | The contract, in this folder |
| [`psys-surface-browser`](../surface-browser/README.md) | Browser pages over the Chrome DevTools Protocol |
| [`psys-surface-desktop`](../surface-desktop/README.md) | Windows and controls of a Mac, through a signed app |
| `psys-capture`, `psys-capture-pg` | What was on the screen or heard by a device, and its store in PostgreSQL, in [`crates/capture/`](../capture/README.md) and [`crates/capture-pg/`](../capture-pg/README.md). Nothing records into them yet |

`psys-surface-mobile` and `psys-surface-glasses` may follow. No package is
created before it has a working feature.

## The contract

A `Surface` is one screen: a browser tab, a window or a desktop.

| Call | What it does |
| --- | --- |
| `look` | Returns the address, the title, the tree of elements, the text and, if asked, the markup and a picture |
| `act` | Navigates, clicks, types, presses a key, scrolls, chooses an option or answers a dialog |
| `wait` | Waits until the page has loaded, a text is there or gone, or the address matches |
| `hands` | Gives one agent the keyboard and pointer |

```rust
use psys_surface::{Act, Error, Surface, Target, Until, Want};
use std::time::Duration;

async fn send(screen: &dyn Surface) -> Result<(), Error> {
    let look = screen.look(&Want::default()).await?;
    let button = look.elements.iter().find(|e| e.role == "button" && e.name == "Send");
    let (Some(button), Ok(lease)) = (button, screen.hands().take("Mara")) else {
        return Ok(()); // nothing to press, or somebody else is at the keyboard
    };
    let at = Target::Element(button.id.clone());
    screen.act(&lease, &Act::Click { at, button: Default::default(), count: 1 }).await?;
    screen.wait(&Until::Text("Sent".into()), Duration::from_secs(10)).await
}
```

`Want`, `Act`, `Until` and `Look` are also JSON, so a product can offer them as tools.

## Rules

- **No model.** Theia reports what is there and does what it is told. What it
  means is for an agent to judge. If an image needs a model, Rhea runs it.
- **Says what it missed.** Each look states its `completeness`: how many elements
  it found and returned, and every part it could not read. How much time was
  captured is a separate measure, `capture.coverage`.
- **Open by default.** Looking and clicking ask for nothing
  ([0010](../../docs/decisions/0010-protect-the-act-not-the-tool.md)). Only an act
  that the product configured for approval waits for one.
- **One hand on the keyboard.** An agent takes input on a short lease. Whoever
  shows the screen calls `Hands::person` when the person types or clicks. A desktop
  does so by itself. The
  lease ends at once, and no agent gets a new one until the person has paused.
- **Says what it does not know.** `Error::may_have_acted` is true when input had
  left and no answer came. Look again before repeating it
  ([0004](../../docs/decisions/0004-check-before-retry.md)).
- **The browser is a plug.** Chromium, such as the one Playwright installs, is one
  choice. A light browser that speaks the DevTools protocol is another.
- **A browser agent from elsewhere** runs as an external worker of Icarus, with a
  kit or skill from Themis.
- **No store of its own.** What should last goes to Mnemosyne's store `capture`,
  and stays there without an expiry date
  ([0001](../../docs/decisions/0001-forget-originals-keep-later-understanding.md)).

## What stays with the product

The signed app, the consent screen and the vault for sign-ins. For macOS, Psyche
ships [a Swift library](../surface-desktop/README.md#in-your-app) and no app.

The vault implements `CredentialSource`. `SignInForm` takes what it keeps for a place and
fills it in, so the secret goes from the vault to the screen and past every agent. It finds
the fields where a secret field has the state `protected`, as on a desktop. In a browser
name them yourself for now.
