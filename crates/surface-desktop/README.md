<!-- SPDX-License-Identifier: AGPL-3.0-only -->
# Desktops for Theia

`psys-surface-desktop` shows the windows of a Mac as the `Surface` of
[`psys-surface`](../surface/README.md). It reads them through Accessibility, operates
them by fixed rules and calls no model.

It has two halves. macOS gives the right to see and operate other apps to a signed
app, so that half is a Swift library for the app of your product. The Rust half runs
anywhere and talks to it in JSON Lines. Psyche ships no app.

| Half | Where | What it does |
| --- | --- | --- |
| `psys-surface-desktop` | This folder | Lists windows, and looks, acts and waits in them |
| `PsycheSurface` | [`macos/`](macos/Package.swift) | Reads elements, takes pictures, sends input and notices the person |

## In your app

```swift
import PsycheSurface

let outbox = try Outbox(directory: folder)
let host = Host(outbox: outbox, credentials: MyVault())
Task { await host.run() } // while the main run loop of the app runs
```

The host uses standard input and output, or any other pair of files such as a socket.
Needs macOS 14. The app asks the person for these permissions:

| Permission | Without it |
| --- | --- |
| Accessibility | No window is read or operated, and each request says why |
| Screen Recording | No pictures. Everything else works, and the look names what is missing |

macOS counts a program to whatever started it. Started from a terminal, it uses what
the terminal is allowed. Use a socket for an app that was opened on its own.

## In your core

```rust,no_run
use psys_surface::{Act, Surface, Target, Want};
use psys_surface_desktop::Desktop;
use tokio::process::Command;

# async fn press() -> Result<(), Box<dyn std::error::Error>> {
let desktop = Desktop::launch(Command::new("/Applications/Mine.app/Contents/MacOS/Mine")).await?;
let windows = desktop.windows().await?;
let Some(window) = windows.iter().find(|w| w.app == "com.apple.TextEdit") else {
    return Ok(());
};
let screen = desktop.window(window.id);
let look = screen.look(&Want::default()).await?;
let lease = desktop.hands().take("Mara")?;
if let Some(button) = look.elements.iter().find(|e| e.role == "button" && e.name == "Save") {
    let at = Target::Element(button.id.clone());
    screen.act(&lease, &Act::Click { at, button: Default::default(), count: 1 }).await?;
}
# Ok(())
# }
```

`Desktop::whole` is every window in view at once, with a picture of the main screen.

## Rules

- **One keyboard for all windows.** All screens of a `Desktop` share one lease. It ends by
  itself when the person types, clicks, scrolls or moves the pointer. The app checks once
  more right before each input, so nothing slips through while the news is on its way. It
  counts that something happened and never what. A product that notices the person in
  another way calls `Hands::person`, and that stops an act under way too.
- **The pointer stays where it is if it can.** A single click on an element presses it
  through Accessibility, even behind other windows. Other clicks and scrolling
  move the pointer and bring the window to the front.
- **Text goes to its field or nowhere.** The cursor has to be in the field first. Where the field
  allows it, text goes in as it is, whatever keyboard the person has chosen.
- **A dialog is part of the window.** The look names it, `Act::Answer` presses its default or cancel
  button, and its other buttons can be clicked. A button that opens a dialog may answer only
  once the dialog is closed. Then the act counts as done, or as unknown if no dialog is seen.
- **Pictures pass through the outbox.** The app writes a file, and the look reads and removes it.
  Nothing in the outbox ends on its own. Call `Outbox.clear(before:)` for what a program left
  behind when it stopped midway.

## Sign-ins

The vault stays with the product. Give the host a `CredentialSource`, and `Desktop` becomes
the `CredentialSource` of Rust. `SignInForm` finds the fields, asks the vault and fills them in, so
no agent or model reads the secret. Any other vault in Rust works the same way.

## What a look does not read

- **Rows outside the view** of a list or table are counted as `scrolled`.
- **Closed menus** are not on the screen. Click one in the menu bar and look again.
- **Areas without words**, such as a drawing, are only in a picture.
- **Other screens** are missing from the picture of the whole desktop.
- **An app that hangs** is named, and the others are read.

Going to an address is for a browser: `Act::Navigate`, `Back`, `Forward` and `Reload` are
not supported here. Only macOS has an app half so far.

## Check it

```sh
swift test --package-path crates/surface-desktop/macos
cargo nextest run -p psys-surface-desktop
```

On a Mac the second command builds the library and operates a form of its own. It needs
Accessibility for the program you start it from, and says so if it is missing. It moves the pointer,
so leave the mouse alone meanwhile. Everywhere else a scripted app stands in.
