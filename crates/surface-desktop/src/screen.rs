// SPDX-License-Identifier: AGPL-3.0-only
use crate::{
    desktop::WindowId,
    read::{Raw, text},
    wire::{Fail, Link, PATIENCE},
};
use psys_outlets::BoxFuture;
use psys_surface::{Act, Done, Error, Hands, Lease, Look, Missed, Picture, Surface, Until, Want};
use serde_json::{Value, json};
use std::{pin::pin, sync::Arc, time::Duration};
use tokio::time::sleep;

/// One window, or the whole desktop.
pub struct Screen {
    link: Arc<Link>,
    hands: Hands,
    window: Option<WindowId>,
}

impl Screen {
    pub(crate) fn new(link: Arc<Link>, hands: Hands, window: Option<WindowId>) -> Self {
        Self {
            link,
            hands,
            window,
        }
    }

    /// Put this window in front. Typing and pointing do it by themselves where
    /// they need it.
    ///
    /// # Errors
    /// The lease has ended, the window is closed, or the app keeps it back.
    /// [`Error::Unsupported`] for the whole desktop.
    pub async fn focus(&self, lease: &Lease) -> Result<(), Error> {
        if self.window.is_none() {
            return Err(Error::Unsupported("focus of the whole desktop".into()));
        }
        self.input(lease, "focus", json!({})).await.map(drop)
    }

    /// The lease is asked last. The app itself stops when the person took over
    /// after that, and hears it from here if it could not notice.
    async fn input(&self, lease: &Lease, ask: &str, mut params: Value) -> Result<Done, Error> {
        params["window"] = json!(self.window);
        let heard = self.link.person();
        params["person"] = heard.into();
        lease
            .check(&self.hands)
            .map_err(|why| Error::Yielded { why, begun: false })?;
        let mut act = pin!(self.link.ask(ask, params, PATIENCE));
        let mut stopped = false;
        loop {
            let done = tokio::time::timeout(Duration::from_millis(20), &mut act).await;
            if let Ok(done) = done {
                return done.map_err(Fail::of_acting);
            }
            // The app stops by itself when the news came from there.
            if !stopped && lease.taken_over() {
                stopped = true;
                if self.link.person() == heard {
                    self.link.stop();
                }
            }
        }
    }

    async fn raw(&self, picture: bool) -> Result<Raw, Error> {
        let params = json!({"window": self.window, "picture": picture});
        let raw = self.link.ask("look", params, PATIENCE).await;
        raw.map_err(Fail::of_reading)
    }

    async fn holds(&self, until: &Until) -> Result<bool, Error> {
        let raw = self.raw(false).await?;
        Ok(match until {
            // A window has no end of loading. It is there and answers.
            Until::Loaded => true,
            Until::Address(part) => raw.address.contains(part),
            Until::Text(words) => text(&raw.elements()).contains(words),
            // The words may still stand in a part that did not answer.
            Until::NoText(words) => raw.unread.is_empty() && !text(&raw.elements()).contains(words),
        })
    }
}

impl Surface for Screen {
    fn hands(&self) -> &Hands {
        &self.hands
    }

    fn look<'a>(&'a self, want: &'a Want) -> BoxFuture<'a, Result<Look, Error>> {
        Box::pin(async move {
            let mut raw = self.raw(want.picture.is_some()).await?;
            let file = raw.picture.take();
            let mut look = raw.look(want);
            if let Some(file) = file {
                match tokio::fs::read(&file).await {
                    Ok(bytes) => {
                        look.picture = Some(Picture {
                            mime: "image/png".into(),
                            bytes,
                        });
                        // It was only on its way. A copy that stays is for the product to clear.
                        tokio::fs::remove_file(&file).await.ok();
                    }
                    Err(error) => look.completeness.missed.push(Missed::Unsupported {
                        part: format!("the picture, which could not be read: {error}"),
                    }),
                }
            }
            Ok(look)
        })
    }

    fn act<'a>(&'a self, lease: &'a Lease, act: &'a Act) -> BoxFuture<'a, Result<Done, Error>> {
        Box::pin(async move {
            if let Act::Navigate { .. } | Act::Back | Act::Forward | Act::Reload = act {
                let why = "a desktop has no address to go to. Operate the browser in it";
                return Err(Error::Unsupported(why.into()));
            }
            self.input(lease, "act", json!({"act": act})).await
        })
    }

    fn wait<'a>(&'a self, until: &'a Until, limit: Duration) -> BoxFuture<'a, Result<(), Error>> {
        Box::pin(async move {
            let holds = async {
                loop {
                    match self.holds(until).await {
                        Ok(true) => return Ok(()),
                        // The app may be busy for a moment.
                        Ok(false) | Err(Error::Late) => {}
                        Err(error) => return Err(error),
                    }
                    sleep(Duration::from_millis(200)).await;
                }
            };
            tokio::time::timeout(limit, holds)
                .await
                .unwrap_or(Err(Error::Late))
        })
    }
}
