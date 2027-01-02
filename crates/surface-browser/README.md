<!-- SPDX-License-Identifier: AGPL-3.0-only -->
# Browser pages for Theia

`psys-surface-browser` shows browser tabs as the `Surface` of
[`psys-surface`](../surface/README.md). It speaks the Chrome DevTools Protocol itself,
needs no Node.js and calls no model.

```rust,no_run
use psys_surface::{Act, Surface, Until, Want};
use psys_surface_browser::{Browser, Launch};
use std::time::Duration;

# async fn read() -> Result<(), Box<dyn std::error::Error>> {
let browser = Browser::launch(&Launch {
    profile: Some("agent-profile".into()), // keeps sign-ins
    ..Launch::default()
}).await?;
let page = browser.open().await?;
let lease = page.hands().take("Mara")?;
page.act(&lease, &Act::Navigate { address: "https://example.com/".into() }).await?;
page.wait(&Until::Loaded, Duration::from_secs(30)).await?;
let look = page.look(&Want::default()).await?;
println!("{}\n{:?}", look.text, look.completeness);
browser.close().await?;
# Ok(())
# }
```

## Choose the browser

| Browser | How |
| --- | --- |
| Chromium of this computer | `Browser::launch`, which [shares one per profile](#one-browser-per-profile). Without a `program` it takes the newest one that Playwright installed, then Chrome or Chromium of the system |
| One that already runs | `Browser::connect` with its `http`, `https`, `ws` or `wss` endpoint. It keeps running afterwards |
| A light browser, such as Blood Browser | `Browser::connect` in the same way |

A browser has to know the `Target`, `Page`, `Runtime`, `DOM` and `Input` domains. Where
the accessibility tree is missing, roles and names come from the tags. Each part that a browser
does not support is listed in `completeness`, and the rest still works. The tests run the
same order form on Chromium and on a small scripted browser. Blood Browser itself has not
been tried yet.

## One keyboard per tab

All pages of one tab in this process share its `hands`, also over separate connections.
One agent holds the lease, and when the person takes over on one of them, it ends for all.
The tab ID also identifies a tab behind a relay. Browsers that reuse the same ID for
unrelated tabs in one process will share the lease for those tabs.

**Another process does not know of the lease.** When several programs use one tab, let one
of them own it and have the others ask it, or coordinate them in the product.

## One browser per profile

Chromium runs once for each profile folder. Everybody who launches with the same `profile`, also from
another process, uses that one browser, with the window and arguments of its first launch. `close`
closes the tabs used here and those that they opened, and the last user ends the browser. File locks
in the folder count the users, so a process that was killed counts no longer. The browser that it
left behind is used again and then ends like any other. One that runs with the folder and was not
started by a launch is used too, and it keeps running.

## Tabs that a page opens

`Browser::tabs` names the `opener` of each tab. Use the new one with `Browser::page`.

## Sign-ins

A `profile` folder keeps cookies and site data across restarts. End the browser
with `close`, which waits until it has written them. Cookies without a date end
with the browser. To keep those too, or to move to another browser, take
`Browser::cookies` and give them to `add_cookies`. The product stores them.

## What a look does not read yet

- **Frames of another site** run in a process of their own. They are listed as
  missed with their address. A click on a point inside one still works. For a
  browser you start, `--disable-site-isolation-trials` in `args` keeps them in the page.
- **Words that are gone** cannot be told while a frame that a person can see is not read.
  `Until::NoText` then keeps waiting. A hidden frame holds nothing up.
- **Closed shadow parts** are in the elements and not in the text.
- **Drawn areas** such as a canvas are only in a picture.

Uploads and downloads have no act of their own yet.

## Check it

```sh
cargo nextest run -p psys-surface-browser
```

The tests open only local pages. Name a browser in `PSYCHE_CHROMIUM`, or they look for one
as `launch` does. On a computer without any, the Chromium tests try nothing and say so.
