// SPDX-License-Identifier: AGPL-3.0-only
//! The same acts on a real Chromium and on a light browser. Every page is local.
mod light;
mod shared;
mod site;

use psys_surface::{
    Act, Busy, Button, Element, Error, Lease, Look, Lost, Missed, Shot, Surface, Target, Until,
    Want,
};
use psys_surface_browser::{Browser, Launch, Page, chromium};
use std::{env, net::SocketAddr, path::PathBuf, time::Duration};

const SOON: Duration = Duration::from_secs(20);

/// A real browser, or `None` on a computer without one. Name another one in
/// `PSYCHE_CHROMIUM`. In CI on Linux it has to be there.
async fn chrome(profile: Option<PathBuf>) -> Option<Browser> {
    let named = env::var_os("PSYCHE_CHROMIUM").map(PathBuf::from);
    let Some(program) = named.or_else(chromium) else {
        assert!(
            env::var_os("CI").is_none() || !cfg!(target_os = "linux"),
            "CI has no Chromium"
        );
        eprintln!("no Chromium here, so nothing was tried");
        return None;
    };
    let launch = Launch {
        program: Some(program),
        profile,
        // These pages are our own, and some systems refuse the sandbox to an unpacked browser.
        // A headless Chromium may keep two sites in one process, and a full one never does.
        args: vec!["--no-sandbox".into(), "--site-per-process".into()],
        ..Launch::default()
    };
    Some(Browser::launch(&launch).await.unwrap())
}

async fn visit(page: &Page, lease: &Lease, address: &str) -> Look {
    let address = address.to_owned();
    page.act(lease, &Act::Navigate { address }).await.unwrap();
    page.wait(&Until::Loaded, SOON).await.unwrap();
    look(page).await
}

async fn look(page: &Page) -> Look {
    page.look(&Want::default()).await.unwrap()
}

fn find<'a>(look: &'a Look, role: &str, name: &str) -> &'a Element {
    let mut elements = look.elements.iter();
    elements
        .find(|e| e.role == role && e.name == name)
        .unwrap_or_else(|| panic!("no {role} {name} in {:#?}", look.elements))
}

fn click(element: &Element) -> Act {
    Act::Click {
        at: Target::Element(element.id.clone()),
        button: Button::Left,
        count: 1,
    }
}

fn enter(element: &Element, text: &str, replace: bool) -> Act {
    Act::Type {
        text: text.into(),
        into: Some(element.id.clone()),
        replace,
    }
}

/// What every browser behind the plug has to do.
async fn order(browser: &Browser, site: SocketAddr) -> Page {
    let page = browser.open().await.unwrap();
    let lease = page.hands().take("Mara").unwrap();
    let first = visit(&page, &lease, &format!("http://{site}/order")).await;
    assert_eq!(first.title, "Order");
    assert_eq!(first.address, format!("http://{site}/order"));
    assert!(first.text.contains("Nothing yet"));
    assert_eq!(
        find(&first, "textbox", "City").value.as_deref(),
        Some("Seoul")
    );
    assert_eq!(look(&page).await, first, "the same page reads the same");

    let city = find(&first, "textbox", "City");
    page.act(&lease, &enter(city, "Busan", true)).await.unwrap();
    let send = find(&first, "button", "Send");
    page.act(&lease, &click(send)).await.unwrap();
    page.wait(&Until::Text("Sent Busan".into()), SOON)
        .await
        .unwrap();

    // The person takes over, and nothing more reaches the page.
    page.hands().person();
    let late = page.act(&lease, &enter(city, "Jeju", true)).await;
    assert_eq!(
        late.unwrap_err(),
        Error::Yielded {
            why: Lost::Person,
            begun: false
        }
    );
    let after = look(&page).await;
    assert_eq!(
        find(&after, "textbox", "City").value.as_deref(),
        Some("Busan")
    );
    drop(lease);

    // Elements of a page that is gone are refused.
    tokio::time::sleep(Duration::from_millis(2100)).await;
    let lease = page.hands().take("Mara").unwrap();
    visit(&page, &lease, &format!("http://{site}/order")).await;
    let old = page.act(&lease, &click(send)).await;
    assert_eq!(old.unwrap_err(), Error::Gone);
    assert!(look(&page).await.text.contains("Nothing yet"));
    drop(lease);
    page
}

#[tokio::test(flavor = "multi_thread")]
async fn chromium_takes_an_order() {
    let site = site::serve().await;
    let Some(browser) = chrome(None).await else {
        return;
    };
    let page = order(&browser, site).await;
    assert!(look(&page).await.completeness.whole());
    browser.close().await.unwrap();
    assert_eq!(
        page.look(&Want::default()).await.unwrap_err(),
        Error::Closed
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_light_browser_takes_the_same_order_and_says_what_it_cannot_tell() {
    let site = site::serve().await;
    let (address, light) = light::serve().await;
    let browser = Browser::connect(&format!("http://{address}"))
        .await
        .unwrap();
    let page = order(&browser, site).await;
    let missed = look(&page).await.completeness.missed;
    let unsupported = |part: &str| Missed::Unsupported { part: part.into() };
    assert_eq!(
        missed,
        [
            unsupported("Accessibility.getFullAXTree"),
            unsupported("DOMSnapshot.captureSnapshot")
        ]
    );

    // A browser that cannot tell the size of the page gives no picture of all of it.
    let whole = Want {
        picture: Some(Shot::Whole),
        ..Want::default()
    };
    let seen = page.look(&whole).await.unwrap();
    assert!(seen.picture.is_none());
    let size = unsupported("Page.getLayoutMetrics");
    assert!(seen.completeness.missed.contains(&size));

    // An act leaves no handle behind in the browser.
    let lease = page.hands().take("Mara").unwrap();
    let order = look(&page).await;
    let city = find(&order, "textbox", "City");
    page.act(&lease, &enter(city, "Jeju", true)).await.unwrap();
    look(&page).await;
    assert_eq!(light.lock().unwrap().handles, 0);

    // A command without an answer may have worked. It left exactly once.
    light.lock().unwrap().heard.clear();
    light.lock().unwrap().die_at = Some("Input.insertText");
    let text = Act::Type {
        text: "Jeju".into(),
        into: None,
        replace: false,
    };
    let lost = page.act(&lease, &text).await.unwrap_err();
    assert!(lost.may_have_acted(), "{lost:?}");
    assert_eq!(light.lock().unwrap().heard, ["Input.insertText"]);
    assert_eq!(page.act(&lease, &text).await.unwrap_err(), Error::Closed);

    drop(lease);

    // Bringing an element into view already moves the page, whatever fails next.
    let endpoint = format!("ws://{address}/session");
    for (at, acted) in [
        ("Page.getFrameTree", false),
        ("DOM.scrollIntoViewIfNeeded", true),
        ("DOM.getContentQuads", true),
        ("Page.getLayoutMetrics", true),
    ] {
        light.lock().unwrap().die_at = Some(at);
        let again = Browser::connect(&endpoint).await.unwrap();
        let again = again.page(&address.to_string()).await.unwrap();
        let lease = again.hands().take("Mara").unwrap();
        let lost = again.act(&lease, &click(city)).await.unwrap_err();
        assert_eq!(lost.may_have_acted(), acted, "{at}: {lost:?}");
    }

    // It was only connected, so it is still there for another connection.
    light.lock().unwrap().die_at = None;
    browser.close().await.unwrap();
    let again = Browser::connect(&format!("ws://{address}/session")).await;
    again.unwrap().page(&address.to_string()).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_look_reads_frames_and_shadow_parts_and_names_the_rest() {
    let site = site::serve().await;
    let Some(browser) = chrome(None).await else {
        return;
    };
    let page = browser.open().await.unwrap();
    let lease = page.hands().take("Mara").unwrap();
    let seen = visit(&page, &lease, &format!("http://{site}/parts")).await;
    for words in ["Tea\t4", "Open part", "Inner words"] {
        assert!(seen.text.contains(words), "{words} in {}", seen.text);
    }
    assert!(!seen.text.contains("Not shown") && !seen.text.contains("color"));
    find(&seen, "button", "Closed part");
    let other = format!("http://localhost:{}/other", site.port());
    assert_eq!(
        seen.completeness.missed,
        [
            Missed::Frame {
                address: other.clone()
            },
            Missed::Frame {
                address: format!("{other}?overlay")
            },
            Missed::Closed { parts: 1 },
            Missed::Drawn { areas: 1 }
        ]
    );

    // What a frame of another site says is not known, so no words are surely gone.
    let gone = Until::NoText("never there".into());
    let waited = page.wait(&gone, Duration::from_millis(500)).await;
    assert_eq!(waited, Err(Error::Late));

    page.act(&lease, &click(find(&seen, "button", "Inner")))
        .await
        .unwrap();
    page.wait(&Until::Text("Pressed".into()), SOON)
        .await
        .unwrap();

    // Without a name the text goes where the cursor is, also inside a frame.
    page.act(&lease, &click(find(&seen, "textbox", "Inside")))
        .await
        .unwrap();
    let text = Act::Type {
        text: "new".into(),
        into: None,
        replace: true,
    };
    page.act(&lease, &text).await.unwrap();
    let typed = look(&page).await;
    assert_eq!(
        find(&typed, "textbox", "Inside").value.as_deref(),
        Some("new")
    );

    let want = Want {
        elements: Some(2),
        text: Some(3),
        markup: true,
        picture: Some(Shot::Whole),
    };
    let part = page.look(&want).await.unwrap();
    assert_eq!((part.elements.len(), &*part.text), (2, "Tea"));
    assert_eq!(part.completeness.read, 2);
    assert!(part.completeness.found > 2);
    assert!(part.markup.unwrap().contains("<canvas"));
    assert!(part.picture.unwrap().bytes.starts_with(b"\x89PNG"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_frame_that_nobody_sees_has_no_words() {
    let site = site::serve().await;
    let Some(browser) = chrome(None).await else {
        return;
    };
    let page = browser.open().await.unwrap();
    let lease = page.hands().take("Mara").unwrap();
    let seen = visit(&page, &lease, &format!("http://{site}/hidden")).await;
    // One is inside of a frame that is hidden itself.
    assert_eq!(seen.text.matches("Inner words").count(), 1, "{}", seen.text);
    for words in ["Lift", "Cookies", "Nothing yet"] {
        assert!(!seen.text.contains(words), "{words} in {}", seen.text);
    }
    let hide = click(find(&seen, "button", "Hide"));
    page.act(&lease, &hide).await.unwrap();
    // The page also hides a frame of another site, and that one holds nothing up.
    let gone = Until::NoText("Inner words".into());
    page.wait(&gone, SOON).await.unwrap();
    let inner = Until::Text("Inner words".into());
    let waited = page.wait(&inner, Duration::from_millis(500)).await;
    assert_eq!(waited, Err(Error::Late));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_form_is_filled_with_every_kind_of_input() {
    let site = site::serve().await;
    let Some(browser) = chrome(None).await else {
        return;
    };
    let page = browser.open().await.unwrap();
    let lease = page.hands().take("Mara").unwrap();
    let form = visit(&page, &lease, &format!("http://{site}/form")).await;
    let does = async |act: Act| page.act(&lease, &act).await;
    let choose_from = |list: &str, option: &str| Act::Choose {
        from: find(&form, "combobox", list).id.clone(),
        option: option.into(),
    };
    let choose = |option: &str| choose_from("Size", option);
    does(choose("Large")).await.unwrap();
    assert!(
        matches!(does(choose("Huge")).await, Err(Error::Refused(why)) if why.contains("Small, Large"))
    );
    let note = find(&form, "textbox", "Note");
    does(enter(note, " 둘째", false)).await.unwrap();
    does(enter(find(&form, "textbox", "Free"), "new", true))
        .await
        .unwrap();
    does(Act::Press {
        key: "ArrowLeft".into(),
        with: vec![],
    })
    .await
    .unwrap();
    let day = form.elements.iter().find(|e| e.name == "Day").unwrap();
    does(enter(day, "2027-01-02", true)).await.unwrap();
    let named = |name: &str| form.elements.iter().find(|e| e.name == name).unwrap();
    does(enter(named("Volume"), "7", true)).await.unwrap();
    does(enter(named("Paint"), "#ff0000", true)).await.unwrap();
    // A value that a field does not take leaves the old one in place.
    for (name, wrong) in [
        ("Day", "2027-02-31"),
        ("Volume", "loud"),
        ("Paint", "nothing"),
    ] {
        let refused = does(enter(named(name), wrong, true)).await;
        assert!(
            matches!(refused, Err(Error::Refused(_))),
            "{name}: {refused:?}"
        );
    }
    let locked = does(enter(find(&form, "textbox", "Locked"), "x", true)).await;
    assert!(matches!(locked, Err(Error::Refused(_))));
    // The form around these two is locked, and not they themselves.
    let closed = does(enter(find(&form, "textbox", "Closed"), "x", true)).await;
    assert!(matches!(closed, Err(Error::Refused(why)) if why.contains("locked")));
    let later = does(choose_from("Later", "Two")).await;
    assert!(matches!(later, Err(Error::Refused(why)) if why.contains("locked")));
    // A dialog that opens first keeps the text out, and that is not a success.
    let asks = does(enter(find(&form, "textbox", "Asks"), "x", false)).await;
    assert!(asks.unwrap_err().may_have_acted());
    let answer = Act::Answer {
        accept: true,
        text: None,
    };
    does(answer).await.unwrap();
    // This click also takes one list off the page.
    does(click(find(&form, "checkbox", "Agree"))).await.unwrap();
    let short = does(choose_from("Short", "Two")).await;
    assert_eq!(short.unwrap_err(), Error::Gone);

    let filled = look(&page).await;
    let value = |role, name| find(&filled, role, name).value.clone().unwrap_or_default();
    assert_eq!(value("combobox", "Size"), "Large");
    assert_eq!(value("textbox", "Note"), "first 둘째");
    assert_eq!(value("textbox", "Free"), "new");
    let day = filled.elements.iter().find(|e| e.name == "Day").unwrap();
    assert!(format!("{day:?}").contains("2027"), "{day:?}");
    let volume = filled.elements.iter().find(|e| e.name == "Volume").unwrap();
    assert_eq!(volume.value.as_deref(), Some("7"));
    let paint = filled.elements.iter().find(|e| e.name == "Paint").unwrap();
    assert_eq!(paint.value.as_deref(), Some("#ff0000"));
    let agree = find(&filled, "checkbox", "Agree");
    assert!(agree.states.contains(&"checked".into()), "{agree:?}");
    assert!(filled.text.contains("ArrowLeft"));
    does(enter(note, "", true)).await.unwrap();
    assert_eq!(
        find(&look(&page).await, "textbox", "Note")
            .value
            .as_deref()
            .unwrap_or(""),
        ""
    );
}

/// The attributes of a field stay as they were while a person fills it.
#[tokio::test(flavor = "multi_thread")]
async fn fields_tell_what_they_hold_without_an_accessibility_tree() {
    let site = site::serve().await;
    let profile = tempfile::tempdir().unwrap();
    let Some(chromium) = chrome(Some(profile.path().into())).await else {
        return;
    };
    let port = std::fs::read_to_string(profile.path().join("DevToolsActivePort")).unwrap();
    let (port, path) = port.split_once('\n').unwrap();
    let address = SocketAddr::from(([127, 0, 0, 1], port.parse().unwrap()));
    const TREE: &str = "Accessibility.getFullAXTree";
    for hidden in [&[TREE][..], &[TREE, "Page.createIsolatedWorld"]] {
        let endpoint = light::without(address, path.trim(), hidden).await;
        let browser = Browser::connect(&endpoint).await.unwrap();
        let page = browser.open().await.unwrap();
        let lease = page.hands().take("Mara").unwrap();
        let form = visit(&page, &lease, &format!("http://{site}/form")).await;
        let missed = &form.completeness.missed;
        assert!(missed.contains(&Missed::Unsupported {
            part: "Accessibility.getFullAXTree".into()
        }));
        let holds = |look: &Look| {
            let value = |role, name| find(look, role, name).value.clone().unwrap();
            let chosen = |role, name| find(look, role, name).states.join(" ");
            [
                value("combobox", "Size"),
                value("textbox", "Note"),
                value("textbox", "Volume"),
                chosen("checkbox", ""),
                chosen("option", "Small"),
                chosen("option", "Large"),
            ]
        };
        assert_eq!(holds(&form), ["Small", "first", "4", "", "selected", ""]);
        let choose = Act::Choose {
            from: find(&form, "combobox", "Size").id.clone(),
            option: "Large".into(),
        };
        for act in [
            choose,
            enter(find(&form, "textbox", "Note"), "second", true),
            enter(find(&form, "textbox", "Volume"), "7", true),
            enter(find(&form, "textbox", "Free"), "new", true),
            click(find(&form, "checkbox", "")),
        ] {
            page.act(&lease, &act).await.unwrap();
        }
        let filled = look(&page).await;
        assert_eq!(
            holds(&filled),
            ["Large", "second", "7", "checked", "", "selected"]
        );
        // What a text area began with is nowhere, and text that is edited in place is.
        find(&filled, "StaticText", "new");
        assert!(!filled.elements.iter().any(|e| e.name == "first"));
        // A frame of the same site is read too, and its fields as well.
        let parts = visit(&page, &lease, &format!("http://{site}/parts")).await;
        for words in ["Inner words", "Tea"] {
            assert_eq!(parts.text.matches(words).count(), 1, "{}", parts.text);
        }
        let inner = Until::Text("Inner words".into());
        page.wait(&inner, SOON).await.unwrap();
        let inside = find(&parts, "textbox", "Inside");
        assert_eq!(inside.value.as_deref(), Some("old"));
        let act = enter(inside, "new", true);
        page.act(&lease, &act).await.unwrap();
        let parts = look(&page).await;
        let inside = find(&parts, "textbox", "Inside");
        assert_eq!(inside.value.as_deref(), Some("new"));
        // The cursor is in the frame now.
        let act = Act::Type {
            text: "newer".into(),
            into: None,
            replace: true,
        };
        page.act(&lease, &act).await.unwrap();
        let parts = look(&page).await;
        let inside = find(&parts, "textbox", "Inside");
        assert_eq!(inside.value.as_deref(), Some("newer"));
        let frames = parts.completeness.missed.iter();
        let frames = frames.filter(|missed| matches!(missed, Missed::Frame { .. }));
        assert_eq!(
            frames.count(),
            2,
            "only the two frames of another site are missed"
        );
    }
    chromium.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn clicks_reach_what_they_name_or_say_why_not() {
    let site = site::serve().await;
    let Some(browser) = chrome(None).await else {
        return;
    };
    let page = browser.open().await.unwrap();
    let lease = page.hands().take("Mara").unwrap();
    let form = visit(&page, &lease, &format!("http://{site}/form")).await;
    let does = async |act: Act| page.act(&lease, &act).await;

    let under = does(click(find(&form, "button", "Under"))).await;
    assert_eq!(under.unwrap_err(), Error::Covered("<div.veil>".into()));
    does(Act::Click {
        at: Target::Element(find(&form, "button", "Far").id.clone()),
        button: Button::Left,
        count: 2,
    })
    .await
    .unwrap();
    page.wait(&Until::Text("far twice".into()), SOON)
        .await
        .unwrap();
    let scrolled = look(&page).await.view.unwrap().top;
    assert!(scrolled > 1000.0);
    does(Act::Scroll {
        at: None,
        right: 0.0,
        down: -300.0,
    })
    .await
    .unwrap();
    // The very next look sees where it ended.
    let after = look(&page).await.view.unwrap().top;
    assert!((after - scrolled + 300.0).abs() < 1.5, "{scrolled} {after}");

    // A dialog ends the wait for the click, and the page goes on once it is answered.
    let asked = does(click(find(&form, "button", "Ask"))).await.unwrap();
    assert_eq!(asked.dialog.as_ref().unwrap().message, "Sure?");
    let held = look(&page).await;
    assert_eq!(held.dialog, asked.dialog);
    assert!(!held.completeness.whole());
    let blocked = does(Act::Reload).await;
    assert!(matches!(blocked, Err(Error::Dialog(_))));
    let answer = Act::Answer {
        accept: true,
        text: None,
    };
    assert_eq!(does(answer.clone()).await.unwrap().dialog, None);
    page.wait(&Until::Text("yes".into()), SOON).await.unwrap();
    assert!(matches!(does(answer).await, Err(Error::Refused(_))));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_click_is_refused_where_another_frame_lies_above() {
    let site = site::serve().await;
    let Some(browser) = chrome(None).await else {
        return;
    };
    let page = browser.open().await.unwrap();
    let lease = page.hands().take("Mara").unwrap();
    let layers = visit(&page, &lease, &format!("http://{site}/layers")).await;
    let does = async |act: Act| page.act(&lease, &act).await;
    let inner = click(find(&layers, "button", "Inner"));

    let veiled = does(inner.clone()).await;
    assert_eq!(veiled.unwrap_err(), Error::Covered("<div#veil>".into()));
    let below = does(click(find(&layers, "button", "Below"))).await;
    assert_eq!(below.unwrap_err(), Error::Covered("<iframe.ad>".into()));
    // A control that lets clicks through is not clicked. An icon in a link passes them on.
    let inert = does(click(find(&layers, "button", "Inert"))).await;
    assert_eq!(inert.unwrap_err(), Error::Covered("<div.box>".into()));
    let icon = layers
        .elements
        .iter()
        .find(|e| e.name == "Disk" && e.role != "link");
    does(click(icon.unwrap())).await.unwrap();
    page.wait(&Until::Address("#saved".into()), SOON)
        .await
        .unwrap();
    // What is inside a frame does not cover the frame.
    let mut frames = layers.elements.iter().rev();
    let ad = frames.find(|e| e.role == "Iframe").unwrap();
    does(click(ad)).await.unwrap();

    does(click(find(&layers, "button", "Lift"))).await.unwrap();
    does(inner).await.unwrap();
    page.wait(&Until::Text("Pressed".into()), SOON)
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn tabs_and_history_can_be_walked() {
    let site = site::serve().await;
    let Some(browser) = chrome(None).await else {
        return;
    };
    let page = browser.open().await.unwrap();
    let lease = page.hands().take("Mara").unwrap();
    let form = visit(&page, &lease, &format!("http://{site}/form")).await;
    let does = async |act: Act| page.act(&lease, &act).await;
    let order = Until::Address("/order".into());

    does(click(find(&form, "link", "New tab"))).await.unwrap();
    let opened = async {
        loop {
            let tabs = browser.tabs().await.unwrap();
            if let Some(tab) = tabs.into_iter().find(|tab| tab.address.ends_with("/order")) {
                return tab;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };
    let tab = tokio::time::timeout(SOON, opened).await.unwrap();
    let other = browser.page(&tab.id).await.unwrap();
    other
        .wait(&Until::Text("Nothing yet".into()), SOON)
        .await
        .unwrap();
    // Two views of one tab share its keyboard. Another tab has its own.
    let same = browser.page(page.tab()).await.unwrap();
    assert!(same.hands().take("Ben").is_err());
    assert!(other.hands().take("Ben").is_ok());
    other.close().await.unwrap();

    does(click(find(&form, "link", "Same tab"))).await.unwrap();
    page.wait(&order, SOON).await.unwrap();
    does(Act::Back).await.unwrap();
    page.wait(&Until::Address("/form".into()), SOON)
        .await
        .unwrap();
    does(Act::Forward).await.unwrap();
    page.wait(&order, SOON).await.unwrap();
    assert!(matches!(does(Act::Forward).await, Err(Error::Refused(_))));
    page.wait(&Until::Loaded, SOON).await.unwrap();
    let before = look(&page).await;
    does(Act::Reload).await.unwrap();
    page.wait(&Until::Loaded, SOON).await.unwrap();
    assert_ne!(
        find(&look(&page).await, "button", "Send").id,
        find(&before, "button", "Send").id
    );

    let nowhere = Act::Navigate {
        address: "http://127.0.0.1:1/".into(),
    };
    assert!(matches!(does(nowhere).await, Err(Error::Refused(_))));
    let never = Until::Text("never".into());
    let waited = page.wait(&never, Duration::from_millis(300)).await;
    assert_eq!(waited, Err(Error::Late));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_tab_that_a_page_opened_names_the_page_it_came_from() {
    let site = site::serve().await;
    let Some(browser) = chrome(None).await else {
        return;
    };
    let page = browser.open().await.unwrap();
    let lease = page.hands().take("Mara").unwrap();
    let first = visit(&page, &lease, &format!("http://{site}/opens")).await;
    for (role, name) in [
        ("link", "Link"),
        ("link", "Kept"),
        ("button", "Window"),
        ("button", "Alone"),
    ] {
        let click = click(find(&first, role, name));
        page.act(&lease, &click).await.unwrap();
        let opened = tokio::time::timeout(SOON, async {
            loop {
                let tabs = browser.tabs().await.unwrap();
                let ours = |tab: &&_| matches!(tab, psys_surface_browser::Tab { opener: Some(id), .. } if id == page.tab());
                if let Some(tab) = tabs.iter().find(ours) {
                    return tab.id.clone();
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        });
        let opened = opened.await.unwrap_or_else(|_| panic!("{name}"));
        let opened = browser.page(&opened).await.unwrap();
        opened
            .wait(&Until::Text("Nothing yet".into()), SOON)
            .await
            .unwrap();
        assert_eq!(look(&opened).await.title, "Order", "{name}");
        opened.close().await.unwrap();
    }
    drop(lease);
    browser.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_scroll_is_done_once_the_page_or_the_box_stands_still() {
    let site = site::serve().await;
    let Some(browser) = chrome(None).await else {
        return;
    };
    let page = browser.open().await.unwrap();
    let lease = page.hands().take("Mara").unwrap();
    let long = visit(&page, &lease, &format!("http://{site}/long")).await;
    let scroll = async |at: Option<Target>, down: f64| {
        let act = Act::Scroll {
            at,
            right: 0.0,
            down,
        };
        page.act(&lease, &act).await.unwrap();
        look(&page).await
    };
    // Every turn of the wheel counts from where the one before it ended.
    for turns in 1..=4 {
        let seen = scroll(None, 400.0).await;
        let top = seen.view.unwrap().top;
        assert!(
            (top - 400.0 * f64::from(turns)).abs() < 1.5,
            "{turns} {top}"
        );
    }
    // At the end nothing moves, and that is no reason to wait for long.
    scroll(None, -9000.0).await;
    let start = std::time::Instant::now();
    assert!(scroll(None, -400.0).await.view.unwrap().top < 1.0);
    assert!(start.elapsed() < Duration::from_secs(3));
    // A box or a frame inside the page moves alone.
    for name in ["Box", "Frame"] {
        let button = find(&long, "button", name).id.clone();
        let seen = scroll(Some(Target::Element(button)), 300.0).await;
        assert!(
            seen.text.contains(&format!("{name} at 300")),
            "{}",
            seen.text
        );
    }
}

/// A browser that glides to its place, without a real one.
#[tokio::test(flavor = "multi_thread")]
async fn a_scroll_waits_for_a_page_that_glides() {
    let (address, light) = light::serve().await;
    let (_browser, page) = lit(address, &format!("ws://{address}/session")).await;
    let lease = page.hands().take("Mara").unwrap();
    visit(&page, &lease, "http://light/order").await;
    let scroll = Act::Scroll {
        at: None,
        right: 0.0,
        down: 300.0,
    };
    for (glides, looks) in [
        // It starts late and moves for a while.
        (&[0, 0, 0, 90, 210, 300][..], 7),
        (&[0, 300], 3),
        // The look before the wheel failed, and nobody knows that it will move.
        (&[light::UNSEEN, 0, 0, 90, 210, 300], 0),
    ] {
        {
            let mut light = light.lock().unwrap();
            light.tops = glides.iter().copied().collect();
            light.heard.clear();
        }
        page.act(&lease, &scroll).await.unwrap();
        let light = light.lock().unwrap();
        assert_eq!(light.tops, [300], "it was done before the page was there");
        let asked = light.heard.iter().filter(|m| *m == "Runtime.evaluate");
        // Without a place to compare with, it looks for as long as it may take to start.
        assert!(looks == 0 || asked.count() == looks);
    }
}

/// The person may take over while the browser still looks for the element.
#[tokio::test(flavor = "multi_thread")]
async fn nothing_changes_once_the_person_takes_over_during_an_act() {
    let choose = |element: &Element| Act::Choose {
        from: element.id.clone(),
        option: "Large".into(),
    };
    let types = |element: &Element| enter(element, "Jeju", true);
    type Make<'a> = &'a dyn Fn(&Element) -> Act;
    let scroll = |element: &Element| Act::Scroll {
        at: Some(Target::Element(element.id.clone())),
        right: 0.0,
        down: 100.0,
    };
    // In the last two the page has already moved to bring the element into view.
    let acts: [(Make, &str, bool); 6] = [
        (&click, "Page.getFrameTree", false),
        (&scroll, "Page.getFrameTree", false),
        (&choose, "DOM.resolveNode", false),
        (&types, "DOM.resolveNode", false),
        (&click, "DOM.getContentQuads", true),
        (&scroll, "DOM.getContentQuads", true),
    ];
    for (act, at, begun) in acts {
        let (address, light) = light::serve().await;
        let browser = Browser::connect(&format!("ws://{address}/session"))
            .await
            .unwrap();
        let page = browser.open().await.unwrap();
        let lease = page.hands().take("Mara").unwrap();
        let order = visit(&page, &lease, "http://light/order").await;
        {
            let mut light = light.lock().unwrap();
            light.person_at = Some((at, page.hands().clone()));
            light.heard.clear();
        }
        let act = act(find(&order, "textbox", "City"));
        assert_eq!(
            page.act(&lease, &act).await.unwrap_err(),
            Error::Yielded {
                why: Lost::Person,
                begun
            }
        );
        let heard = &light.lock().unwrap().heard;
        let taken = heard.iter().position(|command| command == at).unwrap();
        let input = |command: &String| {
            command.starts_with("Input.")
                || command == "Runtime.callFunctionOn"
                || command == "DOM.scrollIntoViewIfNeeded"
        };
        assert!(!heard[taken..].iter().any(input), "{heard:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn two_views_of_one_tab_take_turns() {
    let (address, light) = light::serve().await;
    let browser = Browser::connect(&format!("ws://{address}/session"))
        .await
        .unwrap();
    let page = browser.open().await.unwrap();
    let same = browser.page(page.tab()).await.unwrap();
    let lease = page.hands().take("Mara").unwrap();
    let order = visit(&page, &lease, "http://light/order").await;
    let types = enter(find(&order, "textbox", "City"), "Jeju", true);
    light.lock().unwrap().heard.clear();
    let (one, other) = tokio::join!(page.act(&lease, &types), same.act(&lease, &types));
    one.unwrap();
    other.unwrap();
    look(&page).await;
    let heard = &light.lock().unwrap().heard;
    let marks: Vec<&str> = heard
        .iter()
        .map(String::as_str)
        .filter(|command| matches!(*command, "DOM.resolveNode" | "Runtime.releaseObjectGroup"))
        .collect();
    // The look at the end asks about the field as well.
    let turn = ["DOM.resolveNode", "Runtime.releaseObjectGroup"];
    assert_eq!(marks, [turn, turn, turn].concat());
}

/// A page on a light browser, and the connection it came over.
async fn lit(address: SocketAddr, endpoint: &str) -> (Browser, Page) {
    let browser = Browser::connect(endpoint).await.unwrap();
    let page = browser.page(&address.to_string()).await.unwrap();
    (browser, page)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_frame_that_refuses_its_words_is_missed_once() {
    let (address, light) = light::serve().await;
    let (_browser, page) = lit(address, &format!("ws://{address}/session")).await;
    let lease = page.hands().take("Mara").unwrap();
    visit(&page, &lease, "http://light/order").await;
    for inner in [light::Inner::Refused, light::Inner::Elsewhere] {
        light.lock().unwrap().inner = Some(inner);
        let seen = look(&page).await;
        // The elements of the first one are there all the same.
        let button = seen.elements.iter().any(|e| e.name == "Inner");
        assert_eq!(button, inner == light::Inner::Refused);
        let missed = seen.completeness.missed.iter();
        let frames: Vec<_> = missed
            .filter(|missed| matches!(missed, Missed::Frame { .. }))
            .collect();
        let address = "http://light/inner".into();
        assert_eq!(frames, [&Missed::Frame { address }]);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn words_are_not_gone_while_a_frame_is_missed() {
    let (address, light) = light::serve().await;
    let (_browser, page) = lit(address, &format!("ws://{address}/session")).await;
    let lease = page.hands().take("Mara").unwrap();
    visit(&page, &lease, "http://light/order").await;
    let gone = Until::NoText("never there".into());
    let short = Duration::from_millis(400);
    for inner in [light::Inner::Refused, light::Inner::Elsewhere] {
        light.lock().unwrap().inner = Some(inner);
        assert_eq!(page.wait(&gone, short).await, Err(Error::Late));
        // Words that are there are found without it.
        let there = Until::Text("Nothing yet".into());
        page.wait(&there, SOON).await.unwrap();
    }
    for inner in [Some(light::Inner::Hidden), None] {
        light.lock().unwrap().inner = inner;
        page.wait(&gone, SOON).await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn connections_to_one_tab_share_its_keyboard() {
    let (address, light) = light::serve().await;
    let (one, page) = lit(address, &format!("http://{address}")).await;
    let (other, same) = lit(address, &format!("ws://{address}/session")).await;
    let lease = page.hands().take("Mara").unwrap();
    let busy = same.hands().take("Ben").unwrap_err();
    assert_eq!(busy, Busy::Agent("Mara".into()));

    // The acts of both take turns.
    let order = visit(&page, &lease, "http://light/order").await;
    let types = enter(find(&order, "textbox", "City"), "Jeju", true);
    light.lock().unwrap().heard.clear();
    let (first, second) = tokio::join!(page.act(&lease, &types), same.act(&lease, &types));
    first.unwrap();
    second.unwrap();
    let marks: Vec<String> = light.lock().unwrap().heard.clone();
    let typed = marks.iter().filter(|heard| *heard == "Input.insertText");
    assert_eq!(typed.count(), 2);
    let first_done = marks.iter().position(|heard| heard == "Input.insertText");
    let resolved = marks.iter().rposition(|heard| heard == "DOM.resolveNode");
    assert!(first_done < resolved, "{marks:?}");

    // A person seen over one connection ends the lease of the other.
    same.hands().person();
    light.lock().unwrap().heard.clear();
    let late = page.act(&lease, &types).await.unwrap_err();
    let why = Lost::Person;
    assert_eq!(late, Error::Yielded { why, begun: false });
    let heard = light.lock().unwrap().heard.clone();
    assert!(!heard.iter().any(|heard| heard.starts_with("Input.")));

    // The pause of the person holds for a connection that comes after all others have gone.
    drop((lease, page, one, same, other));
    let (_again, page) = lit(address, &format!("ws://{address}/session")).await;
    assert_eq!(page.hands().take("Ben").unwrap_err(), Busy::Person);

    // A tab that was closed leaves nothing to a new one under its id.
    page.close().await.unwrap();
    let (_new, page) = lit(address, &format!("ws://{address}/session")).await;
    assert!(page.hands().take("Ben").is_ok());
}

#[tokio::test(flavor = "multi_thread")]
async fn reusing_a_tab_before_close_answers_still_has_one_keyboard() {
    let (address, light) = light::serve().await;
    let endpoint = format!("ws://{address}/session");
    let (_one, page) = lit(address, &endpoint).await;
    let (_old, stale) = lit(address, &endpoint).await;
    let other = Browser::connect(&endpoint).await.unwrap();
    let (gone, closed) = tokio::sync::oneshot::channel();
    let (resume, wait) = tokio::sync::oneshot::channel();
    light.lock().unwrap().closing = Some((gone, wait));
    let tab = page.tab().to_owned();
    let closing = tokio::spawn(page.close());
    closed.await.unwrap();
    // Start attaching during the gap between closing the tab and receiving the reply.
    let mut attaching = std::pin::pin!(other.page(&tab));
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    assert!(attaching.as_mut().poll(&mut cx).is_pending());
    resume.send(()).unwrap();
    closing.await.unwrap().unwrap();
    let first = attaching.await.unwrap();
    let _lease = first.hands().take("Mara").unwrap();
    let (_new, second) = lit(address, &endpoint).await;
    assert_eq!(
        second.hands().take("Ben").unwrap_err(),
        Busy::Agent("Mara".into())
    );
    assert_eq!(stale.close().await, Err(Error::Closed));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_short_tab_id_also_holds_behind_a_relay() {
    let (address, _) = light::serve().await;
    let (_one, page) = lit(address, &format!("ws://{address}/session")).await;
    let relay = light::without(address, "/session", &[]).await;
    let (_other, same) = lit(address, &relay).await;
    let _lease = page.hands().take("Mara").unwrap();
    assert_eq!(
        same.hands().take("Ben").unwrap_err(),
        Busy::Agent("Mara".into())
    );
}

/// A relay gives the same browser another address, and the ids of its tabs stay.
#[tokio::test(flavor = "multi_thread")]
async fn a_chromium_tab_has_one_keyboard_over_every_address() {
    let profile = tempfile::tempdir().unwrap();
    let Some(browser) = chrome(Some(profile.path().into())).await else {
        return;
    };
    let port = std::fs::read_to_string(profile.path().join("DevToolsActivePort")).unwrap();
    let (port, path) = port.split_once('\n').unwrap();
    let address = SocketAddr::from(([127, 0, 0, 1], port.parse().unwrap()));
    let page = browser.open().await.unwrap();
    let lease = page.hands().take("Mara").unwrap();
    let direct = format!("http://{address}");
    let relayed = light::without(address, path.trim(), &[]).await;
    for endpoint in [direct, relayed] {
        let other = Browser::connect(&endpoint).await.unwrap();
        let same = other.page(page.tab()).await.unwrap();
        let busy = same.hands().take("Ben").unwrap_err();
        assert_eq!(busy, Busy::Agent("Mara".into()));
        let own = other.open().await.unwrap();
        assert!(own.hands().take("Ben").is_ok());
    }
    drop(lease);
    browser.close().await.unwrap();
}

/// A person signs in once. It holds after a restart and in another browser.
#[tokio::test(flavor = "multi_thread")]
async fn a_sign_in_outlives_the_browser() {
    let site = site::serve().await;
    let profile = tempfile::tempdir().unwrap();
    let Some(browser) = chrome(Some(profile.path().into())).await else {
        return;
    };
    let who = async |browser: &Browser| {
        let page = browser.open().await.unwrap();
        let lease = page.hands().take("Mara").unwrap();
        visit(&page, &lease, &format!("http://{site}/who"))
            .await
            .text
    };
    let page = browser.open().await.unwrap();
    let lease = page.hands().take("Mara").unwrap();
    visit(&page, &lease, &format!("http://{site}/sign-in")).await;
    let both = who(&browser).await;
    assert!(both.contains("kept=for-a-year") && both.contains("brief=until-the-end"));
    let cookies = browser.cookies().await.unwrap();
    assert_eq!(format!("{cookies:?}"), "Cookies(2)");
    browser.close().await.unwrap();

    let restarted = chrome(Some(profile.path().into())).await.unwrap();
    assert!(who(&restarted).await.contains("kept=for-a-year"));
    restarted.close().await.unwrap();

    // A product stores them as text and gives them to a browser with an empty profile.
    let stored = serde_json::to_string(&cookies).unwrap();
    let fresh = chrome(None).await.unwrap();
    assert!(who(&fresh).await.contains("none"));
    let carried = serde_json::from_str(&stored).unwrap();
    fresh.add_cookies(&carried).await.unwrap();
    assert_eq!(who(&fresh).await, both);
    // They still belong to one host and end when they ended before.
    assert_eq!(fresh.cookies().await.unwrap(), cookies);
    fresh.close().await.unwrap();
}
