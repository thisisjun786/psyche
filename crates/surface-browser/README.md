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
| Chromium of this computer | `Browser::launch`. Without a `program` it takes the newest one that Playwright installed, then Chrome or Chromium of the system |
| One that already runs | `Browser::connect` with its `http`, `https`, `ws` or `wss` endpoint. It keeps running afterwards |
| A light browser, such as Blood Browser | `Browser::connect` in the same way |

A browser has to know the `Target`, `Page`, `Runtime`, `DOM` and `Input` domains. Where
the accessibility tree is missing, roles and names come from the tags. Each part that a browser
does not support is listed in `completeness`, and the rest still works. The tests run the
same order form on Chromium and on a small scripted browser. Blood Browser itself has not
been tried yet.

## Sign-ins

A `profile` folder keeps cookies and site data across restarts. End the browser
with `close`, which waits until it has written them. Cookies without a date end
with the browser. To keep those too, or to move to another browser, take
`Browser::cookies` and give them to `add_cookies`. The product stores them.

## What a look does not read yet

- **Frames of another site** run in a process of their own. They are listed as
  missed with their address. A click on a point inside one still works. For a
  browser you start, `--disable-site-isolation-trials` in `args` keeps them in the page.
- **Closed shadow parts** are in the elements and not in the text.
- **Drawn areas** such as a canvas are only in a picture.

Uploads and downloads have no act of their own yet.

## Check it

```sh
cargo nextest run -p psys-surface-browser
```

The tests open only local pages. Name a browser in `PSYCHE_CHROMIUM`, or they look for one
as `launch` does. On a computer without any, the Chromium tests try nothing and say so.
