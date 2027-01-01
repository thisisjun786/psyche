// SPDX-License-Identifier: AGPL-3.0-only
//! The same acts on a scripted app everywhere and on a real window of a Mac.
#[cfg(target_os = "macos")]
mod mac;
mod script;

use psys_surface::{
    Act, Button, CredentialSource, Element, ElementId, Error, Lease, Look, Lost, Missed, Shot,
    SignInForm, Surface, Target, Until, Want,
};
use psys_surface_desktop::{Desktop, Screen, WindowId};
use std::time::Duration;
use tokio::io::split;

const SOON: Duration = Duration::from_secs(10);

async fn look(screen: &Screen) -> Look {
    screen.look(&Want::default()).await.unwrap()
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

fn enter(element: &Element, text: &str) -> Act {
    Act::Type {
        text: text.into(),
        into: Some(element.id.clone()),
        replace: true,
    }
}

async fn shows(screen: &Screen, words: &str) {
    if let Err(error) = screen.wait(&Until::Text(words.into()), SOON).await {
        panic!("{words:?}: {error}, and there is {:#?}", look(screen).await);
    }
}

/// What every desktop behind the connection has to do.
async fn order(desktop: &Desktop, form: WindowId) {
    let screen = desktop.window(form);
    screen.wait(&Until::Loaded, SOON).await.unwrap();
    let first = look(&screen).await;
    assert_eq!(first.title, "Order");
    assert!(first.text.contains("Nothing yet"));
    let value = |look: &Look, name: &str| find(look, "textbox", name).value.clone();
    assert_eq!(value(&first, "City").as_deref(), Some("Seoul"));
    assert_eq!(look(&screen).await, first, "the same window reads the same");
    let scrolled = |missed: &Missed| matches!(missed, Missed::Scrolled { left: 400.. });
    assert!(first.completeness.missed.iter().any(scrolled));

    let lease = desktop.hands().take("Mara").unwrap();
    let act = async |act: &Act| screen.act(&lease, act).await;
    act(&enter(find(&first, "textbox", "City"), "부산 🚢"))
        .await
        .unwrap();
    let size = find(&first, "combobox", "Size").id.clone();
    let choose = |option: &str| Act::Choose {
        from: size.clone(),
        option: option.into(),
    };
    let none = act(&choose("Huge")).await.unwrap_err();
    assert!(matches!(&none, Error::Refused(why) if why.contains("Small, Large")));
    act(&choose("Large")).await.unwrap();
    act(&click(find(&first, "button", "Send"))).await.unwrap();
    shows(&screen, "Sent 부산 🚢, Large").await;

    // A dialog holds the window until it is answered.
    act(&click(find(&first, "button", "Cancel order")))
        .await
        .unwrap();
    shows_dialog(&screen).await;
    let keep = Act::Answer {
        accept: false,
        text: None,
    };
    act(&keep).await.unwrap();
    shows(&screen, "Kept").await;
    assert!(matches!(act(&keep).await, Err(Error::Refused(_))));

    sign_in(desktop, &screen, &lease).await;
    let back = act(&Act::Back).await;
    assert!(matches!(back, Err(Error::Unsupported(_))));
    let nobody = ElementId("0.1.1".into());
    let gone = Act::Choose {
        from: nobody,
        option: "Large".into(),
    };
    assert_eq!(act(&gone).await, Err(Error::Gone));
}

async fn shows_dialog(screen: &Screen) {
    for _ in 0..50 {
        if let Some(dialog) = look(screen).await.dialog {
            assert!(dialog.message.contains("Really cancel?"), "{dialog:?}");
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("no dialog in {:#?}", look(screen).await);
}

/// The vault behind the app fills the form, and the secret shows up nowhere.
async fn sign_in(desktop: &Desktop, screen: &Screen, lease: &Lease) {
    let form = SignInForm::find(&look(screen).await).unwrap();
    let nothing = form.sign_in(screen, lease, desktop, "nowhere").await;
    assert!(matches!(nothing, Err(Error::Refused(_))));
    form.sign_in(screen, lease, desktop, "dev.psyche.test")
        .await
        .unwrap();
    shows(screen, "Hello mara").await;
    assert!(!format!("{:?}", look(screen).await).contains("open sesame"));
    let kept = desktop.credential("dev.psyche.test").await.unwrap();
    assert_eq!(format!("{:?}", kept.unwrap()), "Credential(mara)");
}

#[tokio::test]
async fn a_scripted_app_takes_the_whole_order() {
    let (app, desktop) = script::open().await;
    let windows = desktop.windows().await.unwrap();
    assert_eq!(windows[0].title, "Order");
    order(&desktop, windows[0].id).await;
    assert!(desktop.permissions().await.unwrap().person);
    // Nothing but the acts arrived, with no question in between.
    let acts = app.form.lock().await.acts.clone();
    let names: Vec<_> = acts
        .iter()
        .map(|act| act["act"].as_str().unwrap())
        .collect();
    assert_eq!(names[..4], ["type", "choose", "choose", "click"]);
}

#[tokio::test]
async fn the_person_ends_the_lease_and_nothing_more_arrives() {
    let (app, desktop) = script::open().await;
    let screen = desktop.window(WindowId(1));
    let lease = desktop.hands().take("Mara").unwrap();
    assert!(desktop.hands().take("Ben").is_err());
    let city = find(&look(&screen).await, "textbox", "City").clone();
    app.person().await;
    // The news is on its way before the answer to this look.
    look(&screen).await;
    let late = screen.act(&lease, &enter(&city, "Jeju")).await.unwrap_err();
    let yielded = Error::Yielded {
        why: Lost::Person,
        begun: false,
    };
    assert_eq!(late, yielded);
    assert!(app.form.lock().await.acts.is_empty());
}

#[tokio::test]
async fn the_app_stops_what_left_before_the_news_came() {
    let (app, desktop) = script::open().await;
    let screen = desktop.window(WindowId(1));
    let city = find(&look(&screen).await, "textbox", "City").clone();
    let lease = desktop.hands().take("Mara").unwrap();
    // The person has just taken over, and only the app knows.
    app.form.lock().await.person += 1;
    let late = screen.act(&lease, &enter(&city, "Jeju")).await;
    let why = Lost::Person;
    assert_eq!(late, Err(Error::Yielded { why, begun: false }));
    assert!(app.form.lock().await.acts.is_empty());
}

#[tokio::test]
async fn a_product_that_sees_the_person_stops_the_act_under_way() {
    let (app, desktop) = script::open().await;
    let screen = desktop.window(WindowId(1));
    let city = find(&look(&screen).await, "textbox", "City").clone();
    let lease = desktop.hands().take("Mara").unwrap();
    app.form.lock().await.slow = true;
    let person = async {
        tokio::time::sleep(Duration::from_millis(50)).await;
        desktop.hands().person();
    };
    let typing = enter(&city, "a long text");
    let (stopped, ()) = tokio::join!(screen.act(&lease, &typing), person);
    let why = Lost::Person;
    assert_eq!(stopped, Err(Error::Yielded { why, begun: true }));
    assert!(app.form.lock().await.acts.is_empty());
}

#[tokio::test]
async fn an_act_stops_even_when_another_agent_has_the_keyboard_by_then() {
    let (app, desktop) = script::open().await;
    let screen = desktop.window(WindowId(1));
    let city = find(&look(&screen).await, "textbox", "City").clone();
    let lease = desktop.hands().take("Mara").unwrap();
    app.form.lock().await.slow = true;
    let typing = enter(&city, "a long text");
    let mut act = std::pin::pin!(screen.act(&lease, &typing));
    let short = Duration::from_millis(60);
    assert!(tokio::time::timeout(short, &mut act).await.is_err());
    // The person paused, and the next agent began before this act was asked again.
    desktop.hands().person();
    tokio::time::sleep(Duration::from_millis(2100)).await;
    let _next = desktop.hands().take("Ben").unwrap();
    assert!(matches!(act.await, Err(Error::Yielded { .. })));
    assert_eq!(app.form.lock().await.stops.len(), 1);
}

#[tokio::test]
async fn an_act_that_nobody_waits_for_stops_in_the_app() {
    let (app, desktop) = script::open().await;
    let screen = desktop.window(WindowId(1));
    let city = find(&look(&screen).await, "textbox", "City").clone();
    let lease = desktop.hands().take("Mara").unwrap();
    app.form.lock().await.slow = true;
    let typing = enter(&city, "a long text");
    let short = Duration::from_millis(60);
    let given_up = tokio::time::timeout(short, screen.act(&lease, &typing)).await;
    assert!(given_up.is_err());
    // This question comes after the stop.
    look(&screen).await;
    assert_eq!(app.form.lock().await.stops.len(), 1);
    assert_eq!(lease.check(desktop.hands()), Ok(()), "no person took over");
}

#[tokio::test]
async fn an_app_that_goes_away_leaves_the_act_open_and_the_rest_closed() {
    let (app, desktop) = script::open().await;
    let screen = desktop.window(WindowId(1));
    let closed = desktop.window(WindowId(9)).look(&Want::default()).await;
    assert_eq!(closed, Err(Error::Closed));
    let lease = desktop.hands().take("Mara").unwrap();
    app.form.lock().await.silent = true;
    drop(app);
    let lost = screen.focus(&lease).await.unwrap_err();
    assert!(lost.may_have_acted(), "{lost}");
    // Nothing leaves any more, so nothing can have happened.
    let after = screen.focus(&lease).await.unwrap_err();
    assert_eq!(after, Error::Closed);
}

#[tokio::test]
async fn a_picture_is_taken_out_of_the_outbox() {
    let (app, desktop) = script::open().await;
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("one.png");
    std::fs::write(&file, b"png").unwrap();
    app.form.lock().await.picture = Some(file.clone());
    let want = Want {
        picture: Some(Shot::View),
        ..Want::default()
    };
    let screen = desktop.window(WindowId(1));
    let first = screen.look(&want).await.unwrap();
    assert_eq!(first.picture.unwrap().bytes, b"png");
    assert!(!file.exists());
    // A picture that is not there is named, and the rest is read.
    let second = screen.look(&want).await.unwrap();
    assert!(second.picture.is_none() && !second.elements.is_empty());
    let named = |missed: &Missed| matches!(missed, Missed::Unsupported { part } if part.contains("picture"));
    assert!(second.completeness.missed.iter().any(named));
}

#[tokio::test]
async fn words_are_not_gone_while_a_part_does_not_answer() {
    let (app, desktop) = script::open().await;
    let screen = desktop.whole();
    let gone = Until::NoText("Uploading".into());
    app.form.lock().await.unread = vec!["Mail, which does not answer".into()];
    let unsure = screen.wait(&gone, Duration::from_millis(500)).await;
    assert_eq!(unsure, Err(Error::Late));
    // What can be read still counts.
    shows(&screen, "Nothing yet").await;
    app.form.lock().await.unread.clear();
    screen.wait(&gone, SOON).await.unwrap();
}

#[tokio::test]
async fn an_app_of_another_version_is_refused() {
    let (_app, stream) = script::start(2);
    let (from, to) = split(stream);
    let refused = Desktop::over(from, to).await.err();
    assert!(matches!(refused, Some(Error::Unsupported(_))));
}

#[cfg(unix)]
#[tokio::test]
async fn input_of_an_app_that_has_ended_is_over() {
    let script = r#"read l; echo '{"id":1,"ok":{"version":1}}'; read l; read l"#;
    let mut app = tokio::process::Command::new("sh");
    app.args(["-c", script]);
    let desktop = psys_surface_desktop::Desktop::launch(app).await.unwrap();
    let lease = desktop.hands().take("Mara").unwrap();
    let screen = desktop.window(WindowId(1));
    let short = Duration::from_millis(30);
    let given_up = tokio::time::timeout(short, screen.focus(&lease)).await;
    assert!(given_up.is_err());
    assert!(desktop.still().await);
}
