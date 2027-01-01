// SPDX-License-Identifier: AGPL-3.0-only
//! The Swift library on a real window. macOS has to allow Accessibility to
//! whatever starts the tests, and Screen Recording for the pictures.
use super::{SOON, click, enter, find, look, order, shows, shows_dialog};
use psys_surface::{
    Act, Button, Error, Lost, Missed, Modifier, Shot, Surface, Target, Until, Want,
};
use psys_surface_desktop::{Desktop, Permissions, Window};
use std::{env, path::PathBuf, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    process::{Child, Command},
    time::sleep,
};

struct Mac {
    desktop: Desktop,
    allowed: Permissions,
    programs: PathBuf,
    _outbox: tempfile::TempDir,
}

/// Builds the library and starts its smallest host. `None` where nobody has
/// allowed Accessibility. In CI it has to be allowed.
async fn mac() -> Option<Mac> {
    let package = concat!(env!("CARGO_MANIFEST_DIR"), "/macos");
    let build = ["build", "--package-path", package];
    let built = Command::new("swift").args(build).output().await.unwrap();
    assert!(
        built.status.success(),
        "{}{}",
        String::from_utf8_lossy(&built.stdout),
        String::from_utf8_lossy(&built.stderr)
    );
    let mut place = Command::new("swift");
    place.args(build).arg("--show-bin-path");
    let mut place = place.output().await.unwrap().stdout;
    place.truncate(place.trim_ascii_end().len());
    let programs = PathBuf::from(String::from_utf8(place).unwrap());
    let outbox = tempfile::tempdir().unwrap();
    let mut host = Command::new(programs.join("TestHost"));
    host.arg(outbox.path());
    let desktop = Desktop::launch(host).await.unwrap();
    let allowed = desktop.permissions().await.unwrap();
    if !allowed.accessibility {
        assert!(env::var_os("CI").is_none(), "CI may not use Accessibility");
        let refused = desktop.windows().await.unwrap_err();
        assert!(matches!(&refused, Error::Refused(why) if why.contains("Accessibility")));
        eprintln!("Accessibility is not allowed here, so no window was tried");
        return None;
    }
    Some(Mac {
        desktop,
        allowed,
        programs,
        _outbox: outbox,
    })
}

impl Mac {
    async fn form(&self) -> (Child, Window) {
        let mut form = Command::new(self.programs.join("TestForm"))
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let mut lines = BufReader::new(form.stdout.take().unwrap()).lines();
        assert_eq!(lines.next_line().await.unwrap().as_deref(), Some("ready"));
        for _ in 0..50 {
            let windows = self.desktop.windows().await.unwrap();
            let ours = |window: &Window| Some(window.pid) == form.id() && window.title == "Order";
            if let Some(window) = windows.into_iter().find(ours) {
                return (form, window);
            }
            sleep(Duration::from_millis(100)).await;
        }
        panic!("the form does not show up");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_window_of_this_mac_takes_the_whole_order() {
    let Some(mac) = mac().await else { return };
    let desktop = &mac.desktop;
    {
        let (_form, window) = mac.form().await;
        order(desktop, window.id).await;
    }
    pointer_and_keys(&mac).await;
    two_windows(&mac).await;
    dialog_that_blocks(&mac).await;
    pictures(&mac).await;
    person(&mac).await;
}

/// What goes through real events instead of Accessibility.
async fn pointer_and_keys(mac: &Mac) {
    let (_form, window) = mac.form().await;
    let screen = mac.desktop.window(window.id);
    let lease = mac.desktop.hands().take("Mara").unwrap();
    let first = look(&screen).await;
    let notes = find(&first, "textbox", "Notes");
    let middle = |element: &_| Act::Click {
        at: Target::Element(psys_surface::Element::clone(element).id),
        button: Button::Left,
        count: 2,
    };
    // A double click needs the pointer and puts the cursor there.
    screen.act(&lease, &middle(notes)).await.unwrap();
    let type_on = |text: &str| Act::Type {
        text: text.into(),
        into: None,
        replace: false,
    };
    screen.act(&lease, &type_on("one two")).await.unwrap();
    shows(&screen, "one two").await;
    let press = |key: &str, with: Vec<Modifier>| Act::Press {
        key: key.into(),
        with,
    };
    screen.act(&lease, &press("Enter", vec![])).await.unwrap();
    screen.act(&lease, &press("z", vec![])).await.unwrap();
    shows(&screen, "one two\nz").await;
    let back = press("Backspace", vec![Modifier::Alt]);
    screen.act(&lease, &back).await.unwrap();
    let gone = Until::NoText("one two\nz".into());
    screen.wait(&gone, SOON).await.unwrap();

    // An editor that takes only keys. The characters arrive whatever input method is on.
    let code = find(&first, "textbox", "Code");
    screen.act(&lease, &middle(code)).await.unwrap();
    screen.act(&lease, &type_on("go ")).await.unwrap();
    screen.act(&lease, &press("z", vec![])).await.unwrap();
    shows(&screen, "go z").await;

    let locked = click(find(&first, "button", "Locked"));
    assert!(matches!(
        screen.act(&lease, &locked).await,
        Err(Error::Refused(_))
    ));

    let gift = |look: &_| find(look, "checkbox", "Gift").states.clone();
    assert!(gift(&first).contains(&"checked=false".into()));
    let on = click(find(&first, "checkbox", "Gift"));
    screen.act(&lease, &on).await.unwrap();
    assert!(gift(&look(&screen).await).contains(&"checked".into()));

    // Rows come into view by scrolling.
    assert!(first.text.contains("Item 0") && !first.text.contains("Item 30\n"));
    let row = first
        .elements
        .iter()
        .find(|e| e.value.as_deref() == Some("Item 1") || e.name == "Item 1");
    let scroll = Act::Scroll {
        at: row.map(|row| Target::Element(row.id.clone())),
        right: 0.0,
        down: 600.0,
    };
    screen.act(&lease, &scroll).await.unwrap();
    screen
        .wait(&Until::NoText("Item 0\n".into()), SOON)
        .await
        .unwrap();

    // The whole desktop shows the same form, and its elements have names of their own.
    let whole = mac.desktop.whole();
    let all = look(&whole).await;
    let send = find(&all, "button", "Send");
    assert!(screen.act(&lease, &click(send)).await.is_err());
    whole.act(&lease, &click(send)).await.unwrap();
    shows(&screen, "Sent Seoul, Small").await;
    let city = find(&first, "textbox", "City");
    screen.act(&lease, &enter(city, "")).await.unwrap();
    screen
        .act(&lease, &click(find(&first, "button", "Send")))
        .await
        .unwrap();
    shows(&screen, "Sent , Small").await;

    // A field that ignores the keys is not taken for a filled one.
    let receipt = find(&first, "textbox", "Receipt");
    for text in ["Free", ""] {
        assert!(screen.act(&lease, &enter(receipt, text)).await.is_err());
    }
    // The cursor is still there, so no name is needed.
    let all = Act::Type {
        text: "Free".into(),
        into: None,
        replace: true,
    };
    assert!(screen.act(&lease, &all).await.is_err());
    assert!(look(&screen).await.text.contains("Paid"));

    // A secret of the same length looks the same, and is taken all the same.
    let again = find(&first, "textbox", "Password");
    for text in ["first", "other", "", ""] {
        screen.act(&lease, &enter(again, text)).await.unwrap();
    }

    // A field that takes only keys. Tab leaves it, and the rest of the text goes nowhere else.
    let secret = find(&first, "textbox", "Password");
    let left = screen.act(&lease, &enter(secret, "one\tstray")).await;
    assert!(left.unwrap_err().may_have_acted());
    assert!(!look(&screen).await.text.contains("stray"));
    // The same where the cursor is, without a name.
    screen.act(&lease, &enter(secret, "")).await.unwrap();
    let all = Act::Type {
        text: "one\tstray".into(),
        into: None,
        replace: true,
    };
    let left = screen.act(&lease, &all).await;
    assert!(left.unwrap_err().may_have_acted());
    assert!(!look(&screen).await.text.contains("stray"));
}

/// Two windows of one app. What is meant for one never lands in the other.
async fn two_windows(mac: &Mac) {
    let (_form, first) = mac.form().await;
    let screen = mac.desktop.window(first.id);
    let lease = mac.desktop.hands().take("Mara").unwrap();
    let another = click(find(&look(&screen).await, "button", "Another window"));
    screen.act(&lease, &another).await.unwrap();
    let end = tokio::time::Instant::now() + SOON;
    let second = loop {
        let windows = mac.desktop.windows().await.unwrap();
        let other = |w: &Window| w.pid == first.pid && w.title == "Another";
        if let Some(window) = windows.into_iter().find(other) {
            break mac.desktop.window(window.id);
        }
        assert!(tokio::time::Instant::now() < end, "no second window");
        sleep(Duration::from_millis(50)).await;
    };
    let city = find(&look(&screen).await, "textbox", "City").clone();
    screen.act(&lease, &enter(&city, "Busan")).await.unwrap();
    second.focus(&lease).await.unwrap();
    let on = Act::Type {
        text: "!".into(),
        into: None,
        replace: false,
    };
    screen.act(&lease, &on).await.unwrap();
    let value = |look: &psys_surface::Look, name: &str| find(look, "textbox", name).value.clone();
    let city = value(&look(&screen).await, "City").unwrap();
    assert!(city.contains('!'), "{city}");
    let other = value(&look(&second).await, "Other").unwrap_or_default();
    assert_eq!(other, "");
}

/// The button answers only once the dialog is closed.
async fn dialog_that_blocks(mac: &Mac) {
    let (_form, window) = mac.form().await;
    let screen = mac.desktop.window(window.id);
    let lease = mac.desktop.hands().take("Mara").unwrap();
    let ask = click(find(&look(&screen).await, "button", "Ask first"));
    let outcome = screen.act(&lease, &ask).await;
    assert!(
        outcome.as_ref().is_ok() || outcome.as_ref().unwrap_err().may_have_acted(),
        "{outcome:?}"
    );
    let all = mac.desktop.whole();
    shows_dialog(&all).await;
    let yes = Act::Answer {
        accept: true,
        text: None,
    };
    all.act(&lease, &yes).await.unwrap();
    shows(&screen, "Cancelled").await;
}

async fn pictures(mac: &Mac) {
    let (_form, window) = mac.form().await;
    let want = Want {
        picture: Some(Shot::View),
        ..Want::default()
    };
    for screen in [mac.desktop.window(window.id), mac.desktop.whole()] {
        let look = screen.look(&want).await.unwrap();
        if mac.allowed.capture {
            let picture = look
                .picture
                .unwrap_or_else(|| panic!("{:?}", look.completeness));
            assert!(picture.bytes.starts_with(b"\x89PNG") && picture.bytes.len() > 2000);
        } else {
            let named = |missed: &Missed| matches!(missed, Missed::Unsupported { part } if part.contains("Screen Recording"));
            assert!(look.completeness.missed.iter().any(named));
        }
    }
    assert_eq!(std::fs::read_dir(mac._outbox.path()).unwrap().count(), 0);
}

/// An event that is not the library's own counts as the person's.
async fn person(mac: &Mac) {
    let (_form, window) = mac.form().await;
    let screen = mac.desktop.window(window.id);
    let city = find(&look(&screen).await, "textbox", "City").clone();
    let lease = mac.desktop.hands().take("Mara").unwrap();
    screen.act(&lease, &enter(&city, "Busan")).await.unwrap();
    assert!(mac.allowed.person);
    let mut moved = Command::new(mac.programs.join("TestForm"));
    assert!(moved.arg("--person").status().await.unwrap().success());
    let end = tokio::time::Instant::now() + SOON;
    while lease.check(mac.desktop.hands()).is_ok() {
        assert!(
            tokio::time::Instant::now() < end,
            "nobody noticed the person"
        );
        sleep(Duration::from_millis(20)).await;
    }
    let late = screen.act(&lease, &enter(&city, "Jeju")).await;
    let why = Lost::Person;
    assert_eq!(late, Err(Error::Yielded { why, begun: false }));
    let after = look(&screen).await;
    assert_eq!(
        find(&after, "textbox", "City").value.as_deref(),
        Some("Busan")
    );
}
