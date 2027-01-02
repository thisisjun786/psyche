// SPDX-License-Identifier: AGPL-3.0-only
use crate::{
    dial::dial,
    launch::{Launch, Running, start},
    page::Page,
    profile::Seat,
    tabs::Shared,
    wire::{Wire, text},
};
use psys_surface::Error;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};
use tokio::time::timeout;

/// A browser that speaks the DevTools protocol. Clones and pages share the
/// connection.
#[derive(Clone)]
pub struct Browser {
    pub(crate) link: Arc<Link>,
}

pub struct Link {
    pub wire: Arc<Wire>,
    /// The tabs used here. They keep their keyboard for as long as this connection lives.
    used: Mutex<HashMap<String, Shared>>,
    /// Every tab that was ever used here, and those that they opened.
    mine: Mutex<HashSet<String>>,
    life: tokio::sync::Mutex<Life>,
}

/// What ends with this connection.
#[derive(Default)]
enum Life {
    /// Nothing. The browser belongs to somebody else, or has ended.
    #[default]
    Free,
    /// A browser of its own.
    Own(Running),
    /// A part in the browser of a profile folder.
    Shared {
        seat: Seat,
        /// A launch started it, so the last user ends it.
        started: bool,
        /// Set if it was this launch.
        running: Option<Running>,
    },
}

/// Longest wait for a browser that somebody else started. It is running already.
const FOUND_WITHIN: Duration = Duration::from_secs(5);
/// Longest wait for a browser to end, which writes its profile first.
const ENDS_WITHIN: Duration = Duration::from_secs(15);

/// An open tab.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Tab {
    pub id: String,
    pub title: String,
    pub address: String,
    /// The tab whose page opened this one.
    pub opener: Option<String>,
}

/// The cookies of a browser, session cookies included, to carry sign-ins to
/// another one. They open the person's accounts, so a product keeps them in
/// its own vault. Debug output shows only how many there are.
#[derive(Clone, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(transparent)]
pub struct Cookies(Vec<Value>);

impl std::fmt::Debug for Cookies {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Cookies({})", self.0.len())
    }
}

impl Browser {
    /// Start a Chromium on this computer. It ends with [`close`](Self::close)
    /// or with the last clone and page of this browser.
    ///
    /// With a profile folder, the browser that already runs there is used, also one that
    /// another process started or left behind. It ends after the last one that launched it.
    ///
    /// # Errors
    /// No browser was found, or it did not start.
    pub async fn launch(launch: &Launch) -> Result<Self, Error> {
        let Some(folder) = &launch.profile else {
            let (running, address) = start(launch).await?;
            let wire = Wire::new(dial(&address).await?);
            return Ok(Self::new(wire, Life::Own(running)));
        };
        // A relative folder would depend on where each process runs.
        let folder = std::path::absolute(folder)
            .map_err(|error| Error::Refused(format!("the browser's profile folder: {error}")))?;
        // Given up halfway, it would leave a browser that nobody ends. As a task it goes on,
        // and what nobody takes then ends as always.
        let shared = tokio::spawn(Self::share(launch.clone(), folder));
        shared.await.unwrap_or(Err(Error::Closed))
    }

    async fn share(launch: Launch, folder: PathBuf) -> Result<Self, Error> {
        let (seat, _turn) = Seat::take(folder).await?;
        for (address, started) in seat.addresses() {
            if let Ok(Ok(wire)) = timeout(FOUND_WITHIN, found(&address)).await {
                let running = None;
                return Ok(Self::new(
                    wire,
                    Life::Shared {
                        seat,
                        started,
                        running,
                    },
                ));
            }
        }
        let (mut running, address) = start(&launch).await?;
        let wire = async {
            seat.started(&address)?;
            Ok(Wire::new(dial(&address).await?))
        };
        match wire.await {
            Ok(wire) => Ok(Self::new(
                wire,
                Life::Shared {
                    seat,
                    started: true,
                    running: Some(running),
                },
            )),
            Err(error) => {
                running.child.kill().await.ok();
                Err(error)
            }
        }
    }

    /// Connect to a browser that already runs: any endpoint that speaks the
    /// protocol, given as `ws`, `wss`, `http` or `https`. It keeps running
    /// when this connection ends.
    ///
    /// # Errors
    /// Nothing answers there, or it is no such endpoint.
    pub async fn connect(endpoint: &str) -> Result<Self, Error> {
        let wire = Wire::new(dial(endpoint).await?);
        Ok(Self::new(wire, Life::Free))
    }

    fn new(wire: Wire, life: Life) -> Self {
        Self {
            link: Arc::new(Link {
                wire: Arc::new(wire),
                used: Mutex::default(),
                mine: Mutex::default(),
                life: tokio::sync::Mutex::new(life),
            }),
        }
    }

    /// The open tabs, among them those that a page opened itself.
    ///
    /// # Errors
    /// The browser refused or is gone.
    pub async fn tabs(&self) -> Result<Vec<Tab>, Error> {
        tabs(&self.link.wire).await
    }

    /// Open an empty tab.
    ///
    /// # Errors
    /// The browser refused or is gone.
    pub async fn open(&self) -> Result<Page, Error> {
        let blank = json!({"url": "about:blank"});
        let made = self.link.wire.ask("Target.createTarget", blank).await?;
        self.page(&text(&made["targetId"])).await
    }

    /// Use a tab that is already open. Every page of it in this process shares
    /// one keyboard and pointer, also over another connection.
    ///
    /// # Errors
    /// No such tab is open.
    pub async fn page(&self, tab: &str) -> Result<Page, Error> {
        loop {
            let shared = Shared::of(tab);
            let _turn = shared.turn.lock().await;
            // A close may have finished while we waited. Use the new tab's keyboard.
            if !shared.current(tab) {
                continue;
            }
            let page = Page::attach(self.link.clone(), tab, shared.clone()).await?;
            self.link.used().insert(tab.into(), shared.clone());
            self.link.mine().insert(tab.into());
            return Ok(page);
        }
    }

    /// Every cookie of the browser.
    ///
    /// # Errors
    /// This browser keeps none or does not tell them.
    pub async fn cookies(&self) -> Result<Cookies, Error> {
        let mut kept = self.link.wire.ask("Storage.getCookies", json!({})).await?;
        Ok(match kept["cookies"].take() {
            Value::Array(cookies) => Cookies(cookies),
            _ => Cookies::default(),
        })
    }

    /// Add cookies that [`cookies`](Self::cookies) returned.
    ///
    /// # Errors
    /// The browser did not take them.
    pub async fn add_cookies(&self, cookies: &Cookies) -> Result<(), Error> {
        let cookies: Vec<Value> = cookies.0.iter().map(settable).collect();
        let cookies = json!({"cookies": cookies});
        self.link.wire.ask("Storage.setCookies", cookies).await?;
        Ok(())
    }

    /// End a browser that was launched, after it has written its profile. While others still
    /// use the one of a profile folder, only the tabs used here close, with those that they
    /// opened. A browser it only connected to keeps running.
    ///
    /// # Errors
    /// The browser did not end by itself and was stopped. The last changes to
    /// its profile may be missing.
    pub async fn close(self) -> Result<(), Error> {
        let life = std::mem::take(&mut *self.link.life.lock().await);
        let mine = self.link.mine().clone();
        // Given up halfway, it still ends.
        let ended = tokio::spawn(end(self.link.wire.clone(), life, mine));
        ended.await.unwrap_or(Err(Error::Closed))
    }
}

async fn tabs(wire: &Wire) -> Result<Vec<Tab>, Error> {
    let mut targets = wire.ask("Target.getTargets", json!({})).await?;
    let Value::Array(targets) = targets["targetInfos"].take() else {
        return Ok(Vec::new());
    };
    Ok(targets
        .iter()
        .filter(|target| target["type"] == "page")
        .map(|target| Tab {
            id: text(&target["targetId"]),
            title: text(&target["title"]),
            address: text(&target["url"]),
            opener: target["openerId"].as_str().map(Into::into),
        })
        .collect())
}

/// What [`Browser::close`] does, also for one that was only dropped.
async fn end(wire: Arc<Wire>, life: Life, mine: HashSet<String>) -> Result<(), Error> {
    // The turn is kept until the browser has ended, so that nobody finds it meanwhile.
    let (left, running) = match life {
        Life::Free => return Ok(()),
        Life::Own(running) => (None, Some(running)),
        Life::Shared {
            seat,
            started,
            running,
        } => {
            let left = seat.leave().await?;
            if !(left.last && started) {
                return close_tabs(&wire, mine).await;
            }
            (Some(left), running)
        }
    };
    // The socket may close before the answer. Only the end of the program counts.
    let asked = wire.send(None, "Browser.close", json!({}));
    let ended = match (running, &left) {
        (Some(mut running), _) => match timeout(ENDS_WITHIN, running.child.wait()).await {
            Ok(Ok(_)) => true,
            _ => {
                let killed = running.child.kill().await;
                killed.map_err(|error| Error::Refused(format!("stop the browser: {error}")))?;
                false
            }
        },
        (None, Some(left)) => left.released(ENDS_WITHIN).await,
        (None, None) => true,
    };
    drop(asked);
    if ended { Ok(()) } else { Err(Error::Late) }
}

/// Add the tabs that these opened.
fn opened(tabs: &[Tab], mine: &mut HashSet<String>) {
    // A tab can stand before the one that opened it.
    while let Some(tab) = tabs.iter().find(|tab| {
        !mine.contains(&tab.id) && tab.opener.as_ref().is_some_and(|id| mine.contains(id))
    }) {
        mine.insert(tab.id.clone());
    }
}

/// Close these tabs and those that they opened.
async fn close_tabs(wire: &Wire, mut mine: HashSet<String>) -> Result<(), Error> {
    let tabs = tabs(wire).await?;
    opened(&tabs, &mut mine);
    for tab in tabs.iter().filter(|tab| mine.contains(&tab.id)) {
        let target = json!({"targetId": tab.id});
        // One may close itself meanwhile.
        wire.ask("Target.closeTarget", target).await.ok();
    }
    Ok(())
}

/// The browser at this address, if it answers.
async fn found(address: &str) -> Result<Wire, Error> {
    let wire = Wire::new(dial(address).await?);
    wire.ask("Browser.getVersion", json!({})).await?;
    Ok(wire)
}

/// Nobody closed it. One of its own ends with its process handle.
impl Drop for Link {
    fn drop(&mut self) {
        let life = std::mem::take(self.life.get_mut());
        if !matches!(life, Life::Shared { .. }) {
            return;
        }
        // Without a runtime the next launch finds the browser and ends it after its own use.
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            let mine = self.mine().clone();
            runtime.spawn(end(self.wire.clone(), life, mine));
        }
    }
}

impl Link {
    fn used(&self) -> MutexGuard<'_, HashMap<String, Shared>> {
        self.used.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn mine(&self) -> MutexGuard<'_, HashSet<String>> {
        self.mine.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Once a tab has closed, nothing tells any longer what it opened.
    pub async fn before_close(&self) {
        // A browser that lists no tabs closes them all the same.
        if let Ok(tabs) = tabs(&self.wire).await {
            opened(&tabs, &mut self.mine());
        }
    }

    pub fn forget(&self, tab: &str, shared: &Shared) {
        shared.forget(tab);
        let mut used = self.used();
        if used.get(tab).is_some_and(|now| now.same(shared)) {
            used.remove(tab);
        }
    }
}

/// A cookie as the browser reports it is not one that it takes back.
fn settable(cookie: &Value) -> Value {
    let mut cookie = cookie.clone();
    let Some(fields) = cookie.as_object_mut() else {
        return cookie;
    };
    fields.remove("size");
    // A session cookie has no date. The browser reports -1.
    if fields.remove("session") == Some(Value::Bool(true)) {
        fields.remove("expires");
    }
    // With a domain it would go to every subdomain too. Without the dot it was for one host only.
    let domain = text(fields.get("domain").unwrap_or(&Value::Null));
    if !domain.starts_with('.') {
        let scheme = match fields.get("secure") {
            Some(Value::Bool(true)) => "https",
            _ => "http",
        };
        let path = text(fields.get("path").unwrap_or(&Value::Null));
        fields.remove("domain");
        fields.insert("url".into(), format!("{scheme}://{domain}{path}").into());
    }
    cookie
}
