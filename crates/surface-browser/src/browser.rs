// SPDX-License-Identifier: AGPL-3.0-only
use crate::{
    dial::dial,
    launch::{Launch, Running, start},
    page::Page,
    tabs::Shared,
    wire::{Wire, text},
};
use psys_surface::Error;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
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
    pub wire: Wire,
    /// The tabs used here. They keep their keyboard for as long as this connection lives.
    used: Mutex<HashMap<String, Shared>>,
    running: tokio::sync::Mutex<Option<Running>>,
}

/// An open tab.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Tab {
    pub id: String,
    pub title: String,
    pub address: String,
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
    /// # Errors
    /// No browser was found, or it did not start.
    pub async fn launch(launch: &Launch) -> Result<Self, Error> {
        let (running, address) = start(launch).await?;
        let wire = Wire::new(dial(&address).await?);
        Ok(Self::new(wire, Some(running)))
    }

    /// Connect to a browser that already runs: any endpoint that speaks the
    /// protocol, given as `ws`, `wss`, `http` or `https`. It keeps running
    /// when this connection ends.
    ///
    /// # Errors
    /// Nothing answers there, or it is no such endpoint.
    pub async fn connect(endpoint: &str) -> Result<Self, Error> {
        Ok(Self::new(Wire::new(dial(endpoint).await?), None))
    }

    fn new(wire: Wire, running: Option<Running>) -> Self {
        Self {
            link: Arc::new(Link {
                wire,
                used: Mutex::default(),
                running: tokio::sync::Mutex::new(running),
            }),
        }
    }

    /// The open tabs, among them those that a page opened itself.
    ///
    /// # Errors
    /// The browser refused or is gone.
    pub async fn tabs(&self) -> Result<Vec<Tab>, Error> {
        let mut targets = self.link.wire.ask("Target.getTargets", json!({})).await?;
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
            })
            .collect())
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

    /// End a browser that this process started, after it has written its
    /// profile. A browser it only connected to keeps running.
    ///
    /// # Errors
    /// The browser did not end by itself and was stopped. The last changes to
    /// its profile may be missing.
    pub async fn close(self) -> Result<(), Error> {
        let Some(mut running) = self.link.running.lock().await.take() else {
            return Ok(());
        };
        // The socket may close before the answer. Only the end of the program counts.
        let asked = self.link.wire.send(None, "Browser.close", json!({}));
        let ended = timeout(Duration::from_secs(15), running.child.wait()).await;
        drop(asked);
        if matches!(ended, Ok(Ok(_))) {
            return Ok(());
        }
        running
            .child
            .kill()
            .await
            .map_err(|error| Error::Refused(format!("stop the browser: {error}")))?;
        Err(Error::Late)
    }
}

impl Link {
    fn used(&self) -> MutexGuard<'_, HashMap<String, Shared>> {
        self.used.lock().unwrap_or_else(PoisonError::into_inner)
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
