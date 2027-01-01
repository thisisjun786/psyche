// SPDX-License-Identifier: AGPL-3.0-only
//! The `desktop` tool of a conversation: the windows of this computer, seen and operated through
//! the signed app that the person named. The app starts with the first request. It notices the
//! person by itself, and then the agent lets go at once.
use crate::{
    connections::Desktop as Settings,
    screens::{self, ELEMENTS, Held, Keeper, TEXT, failed, unfinished},
};
use psys_capture_pg::PgCapture;
use psys_kit::{desktop::TOOL, served::Serves};
use psys_outlets::BoxFuture;
use psys_session_journal::tools::Effect;
use psys_surface::{Act, Error, Shot, Surface as _, Until, Want};
use psys_surface_desktop::{Desktop, Screen, WindowId};
use psys_types::{ActResult, Kind};
use serde::Deserialize;
use serde_json::json;
use std::{sync::Arc, time::Duration};
use tokio::sync::Mutex;

#[derive(Deserialize)]
// Some models fill in the fields of the other actions too.
#[serde(tag = "do", rename_all = "snake_case")]
enum Request {
    Windows,
    Look {
        window: Option<WindowId>,
        elements: Option<usize>,
        text: Option<usize>,
        #[serde(default)]
        picture: bool,
    },
    Act {
        window: Option<WindowId>,
        act: Act,
    },
    Focus {
        window: WindowId,
    },
    Wait {
        window: Option<WindowId>,
        until: Until,
        seconds: Option<u64>,
    },
}

struct Shared {
    settings: Settings,
    /// Who holds the keyboard.
    agent: String,
    keeper: Keeper,
    open: Mutex<Option<Arc<Desktop>>>,
    held: Held,
}

/// The desktop as one conversation reaches it. Without settings it only says that there is none,
/// for a saved session from a time when there was one.
pub(crate) struct Desk(Option<Arc<Shared>>);

impl Desk {
    pub fn new(
        settings: Option<Settings>,
        agent: String,
        device: String,
        capture: Option<Arc<PgCapture>>,
    ) -> Self {
        Self(settings.map(|settings| {
            Arc::new(Shared {
                settings,
                agent,
                keeper: Keeper::new(TOOL, device, capture),
                open: Mutex::default(),
                held: Held::default(),
            })
        }))
    }

    /// The person took the keyboard or pointer. This is for a product that sees it while the app
    /// does not, such as when the app may not watch the input.
    pub fn person(&self) {
        if let Some(shared) = &self.0 {
            shared.held.person();
        }
    }
}

impl Shared {
    async fn desktop(&self) -> Result<Arc<Desktop>, Error> {
        let mut open = self.open.lock().await;
        if let Some(desktop) = &*open {
            // One that ended by itself starts again. One that is busy is still there.
            if !matches!(desktop.permissions().await, Err(Error::Closed)) {
                return Ok(desktop.clone());
            }
        }
        let desktop = Arc::new(self.settings.open().await?);
        self.held.add(desktop.hands());
        *open = Some(desktop.clone());
        Ok(desktop)
    }

    async fn answer(&self, request: Request) -> Result<ActResult, ActResult> {
        let desktop = self.desktop().await.map_err(failed)?;
        let screen = |window: Option<WindowId>| match window {
            Some(id) => desktop.window(id),
            None => desktop.whole(),
        };
        let done = match request {
            Request::Windows => {
                let windows = desktop.windows().await.map_err(failed)?;
                let mut answer = json!({ "windows": windows });
                let allowed = desktop.permissions().await.map_err(failed)?;
                if !allowed.capture {
                    answer["pictures"] =
                        json!("The person has not allowed them in System Settings.");
                }
                answer
            }
            Request::Look {
                window,
                elements,
                text,
                picture,
            } => {
                let want = Want {
                    elements: Some(elements.unwrap_or(ELEMENTS)),
                    text: Some(text.unwrap_or(TEXT)),
                    markup: false,
                    picture: picture.then_some(Shot::View),
                };
                let look = screen(window).look(&want).await.map_err(failed)?;
                let mut answer = json!({"window":window,"title":look.title});
                screens::tell(&mut answer, &look);
                let app = match window {
                    Some(id) => self.app(&desktop, id).await,
                    None => None,
                };
                return Ok(self.keeper.answer(answer, look, app).await);
            }
            Request::Act { window, act } => {
                let lease = desktop.hands().take(&self.agent).map_err(failed)?;
                let done = screen(window).act(&lease, &act).await;
                let done = done.map_err(|error| unfinished(&act, &error))?;
                json!({"done":true,"dialog":done.dialog})
            }
            Request::Focus { window } => {
                let lease = desktop.hands().take(&self.agent).map_err(failed)?;
                let screen: Screen = desktop.window(window);
                screen.focus(&lease).await.map_err(failed)?;
                json!({"done":true})
            }
            Request::Wait {
                window,
                until,
                seconds,
            } => {
                let within = Duration::from_secs(seconds.unwrap_or(30).clamp(1, 120));
                let screen = screen(window);
                screen.wait(&until, within).await.map_err(failed)?;
                json!({"done":true})
            }
        };
        Ok(ActResult::Completed(done.to_string()))
    }

    /// Only a look that is kept needs the name of the program.
    async fn app(&self, desktop: &Desktop, id: WindowId) -> Option<String> {
        if !self.keeper.keeps() {
            return None;
        }
        let windows = desktop.windows().await.ok()?;
        let window = windows.into_iter().find(|window| window.id == id)?;
        Some(if window.app.is_empty() {
            window.app_name
        } else {
            window.app
        })
    }
}

impl Serves for Desk {
    fn kind(&self, args: &str) -> Kind {
        psys_kit::desktop::kind(args)
    }

    fn act(&self, args: &str) -> Result<BoxFuture<'static, ActResult>, String> {
        let request = screens::parse(TOOL, args)?;
        let shared = self.0.clone();
        Ok(Box::pin(async move {
            let Some(shared) = shared else {
                return ActResult::Failed("No app for the desktop is set up here.".into());
            };
            shared.answer(request).await.unwrap_or_else(|end| end)
        }))
    }

    /// Only the window knows what an act did.
    fn effect<'a>(&'a self, args: &str) -> Option<BoxFuture<'a, Effect>> {
        screens::parse::<Request>(TOOL, args).ok()?;
        Some(Box::pin(async { Effect::Unknown }))
    }

    /// The app goes on for a moment with what it was typing.
    fn ended(&self) -> BoxFuture<'static, bool> {
        let shared = self.0.clone();
        Box::pin(async move {
            let Some(shared) = shared else { return true };
            let desktop = shared.open.lock().await.clone();
            match desktop {
                Some(desktop) => desktop.still().await,
                None => true,
            }
        })
    }
}
