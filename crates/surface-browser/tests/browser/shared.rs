// SPDX-License-Identifier: AGPL-3.0-only
//! One browser for everybody who launches it with the same profile folder.
use super::*;
use std::{
    io::{BufRead as _, BufReader},
    path::Path,
    process::{Command, Stdio},
};

/// Set for a copy of this test that is killed with its browser open.
const VICTIM: &str = "PSYCHE_TEST_BROWSER_VICTIM";

/// The address of the browser that runs with this folder.
fn address(profile: &Path) -> String {
    let port = std::fs::read_to_string(profile.join("DevToolsActivePort")).unwrap();
    let (port, path) = port.split_once('\n').unwrap();
    format!("ws://127.0.0.1:{}{}", port.trim(), path.trim())
}

async fn visited(browser: &Browser, site: SocketAddr) -> Page {
    let page = browser.open().await.unwrap();
    let lease = page.hands().take("Mara").unwrap();
    visit(&page, &lease, &format!("http://{site}/order")).await;
    drop(lease);
    page
}

#[tokio::test(flavor = "multi_thread")]
async fn launches_with_one_profile_share_a_browser_until_the_last_one_closes() {
    let site = site::serve().await;
    let profile = tempfile::tempdir().unwrap();
    let here = || chrome(Some(profile.path().into()));
    // Both start at once, and only one browser can run with the folder.
    let (one, two) = tokio::join!(here(), here());
    let (Some(one), Some(two)) = (one, two) else {
        return;
    };
    let ours = visited(&one, site).await;
    let theirs = visited(&two, site).await;
    let endpoint = address(profile.path());
    one.close().await.unwrap();
    // Only the tab of the one that left is gone.
    assert_eq!(look(&theirs).await.title, "Order");
    let gone = tokio::time::timeout(SOON, async {
        // The browser answers before the tab has left its list.
        loop {
            let tabs = two.tabs().await.unwrap();
            assert!(tabs.iter().any(|tab| tab.id == theirs.tab()));
            if tabs.iter().all(|tab| tab.id != ours.tab()) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    });
    gone.await.expect("the tab of the one that left is closed");
    // Somebody can still join and go without a word.
    drop(here().await.unwrap());
    assert_eq!(look(&theirs).await.title, "Order");
    two.close().await.unwrap();
    assert!(Browser::connect(&endpoint).await.is_err());
    // The folder is free for the next one.
    here().await.unwrap().close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_tab_whose_opener_was_closed_still_goes_with_the_one_who_used_that() {
    let site = site::serve().await;
    let profile = tempfile::tempdir().unwrap();
    let here = || chrome(Some(profile.path().into()));
    let (Some(one), Some(two)) = (here().await, here().await) else {
        return;
    };
    let before = two.tabs().await.unwrap().len();
    let page = one.open().await.unwrap();
    let lease = page.hands().take("Mara").unwrap();
    let first = visit(&page, &lease, &format!("http://{site}/opens")).await;
    page.act(&lease, &click(find(&first, "button", "Window")))
        .await
        .unwrap();
    drop(lease);
    let count = async |wanted: usize| {
        tokio::time::timeout(SOON, async {
            while two.tabs().await.unwrap().len() != wanted {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("not {wanted} tabs"));
    };
    count(before + 2).await;
    page.close().await.unwrap();
    count(before + 1).await;
    one.close().await.unwrap();
    count(before).await;
    two.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_launch_never_gets_a_browser_that_is_ending() {
    let site = site::serve().await;
    let profile = tempfile::tempdir().unwrap();
    let here = || chrome(Some(profile.path().into()));
    let Some(mut browser) = here().await else {
        return;
    };
    for _ in 0..5 {
        // The next one joins before it ends, or starts another after it has.
        drop(browser);
        browser = here().await.unwrap();
        assert_eq!(look(&visited(&browser, site).await).await.title, "Order");
    }
    // Two that are dropped at once leave nobody behind to end it.
    let other = here().await.unwrap();
    let endpoint = address(profile.path());
    tokio::join!(async { drop(browser) }, async { drop(other) });
    ended(&endpoint).await;
}

async fn ended(endpoint: &str) {
    tokio::time::timeout(SOON, async {
        while Browser::connect(endpoint).await.is_ok() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the browser ended");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_launch_that_is_given_up_leaves_no_browser() {
    let profile = tempfile::tempdir().unwrap();
    let port = profile.path().join("DevToolsActivePort");
    let here = || chrome(Some(profile.path().into()));
    tokio::select! {
        browser = here() => if browser.is_none() { return },
        () = async { while !port.exists() { tokio::time::sleep(Duration::from_millis(5)).await } } => {}
    }
    let endpoint = loop {
        match std::fs::read_to_string(&port) {
            Ok(text) if text.contains('\n') => break address(profile.path()),
            _ => tokio::time::sleep(Duration::from_millis(5)).await,
        }
    };
    ended(&endpoint).await;
}

/// Only does something in the process that the test below starts.
#[tokio::test(flavor = "multi_thread")]
async fn victim() {
    let Some(profile) = env::var_os(VICTIM) else {
        return;
    };
    let browser = chrome(Some(profile.into())).await.unwrap();
    println!("\nopen {}", browser.open().await.unwrap().tab());
    std::future::pending::<()>().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_browser_left_by_a_killed_process_is_used_and_then_ended() {
    let profile = tempfile::tempdir().unwrap();
    // Says so on a computer without a browser.
    let Some(browser) = chrome(None).await else {
        return;
    };
    browser.close().await.unwrap();
    let mut victim = Command::new(env::current_exe().unwrap())
        .args(["--exact", "shared::victim", "--nocapture"])
        .env(VICTIM, profile.path())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let lines = BufReader::new(victim.stdout.take().unwrap()).lines();
    let mut lines = lines.map_while(Result::ok);
    let tab = lines.find_map(|line| line.strip_prefix("open ").map(str::to_owned));
    victim.kill().unwrap();
    victim.wait().unwrap();
    let tab = tab.expect("the other process opened a tab");

    let endpoint = address(profile.path());
    let site = site::serve().await;
    let browser = chrome(Some(profile.path().into())).await.unwrap();
    assert_eq!(address(profile.path()), endpoint, "no second one started");
    let tabs = browser.tabs().await.unwrap();
    assert!(tabs.iter().any(|known| known.id == tab));
    assert_eq!(look(&visited(&browser, site).await).await.title, "Order");
    browser.close().await.unwrap();
    assert!(Browser::connect(&endpoint).await.is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_browser_that_nobody_launched_here_is_used_and_kept() {
    let Some(first) = chrome(None).await else {
        return;
    };
    first.close().await.unwrap();
    let profile = tempfile::tempdir().unwrap();
    let other = chrome(Some(profile.path().into())).await.unwrap();
    // As if the person had started it.
    std::fs::remove_file(profile.path().join("psyche-browser")).unwrap();
    let endpoint = address(profile.path());
    let browser = chrome(Some(profile.path().into())).await.unwrap();
    // This one is alone with it now, and still it was not the one to start it.
    other.close().await.unwrap();
    let page = browser.open().await.unwrap();
    browser.close().await.unwrap();
    let still = Browser::connect(&endpoint).await.unwrap();
    tokio::time::timeout(SOON, async {
        while still
            .tabs()
            .await
            .unwrap()
            .iter()
            .any(|tab| tab.id == page.tab())
        {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("its tab is closed");
    // Put it away.
    std::fs::write(profile.path().join("psyche-browser"), &endpoint).unwrap();
    let last = chrome(Some(profile.path().into())).await.unwrap();
    last.close().await.unwrap();
    assert!(Browser::connect(&endpoint).await.is_err());
}
