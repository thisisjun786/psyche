// SPDX-License-Identifier: AGPL-3.0-only
use crate::{
    screen::Screen,
    wire::{Fail, Link, PATIENCE, STOPPING},
};
use psys_outlets::BoxFuture;
use psys_surface::{Credential, CredentialSource, Error, Hands};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{process::Stdio, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    process::{Child, Command},
    sync::Mutex,
    time::timeout,
};

/// The person may have to unlock the vault first.
const UNLOCKING: Duration = Duration::from_secs(300);

/// What the system allows the app that shows the desktop.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct Permissions {
    /// Read and operate the windows of other apps.
    pub accessibility: bool,
    /// Take pictures of the screen.
    pub capture: bool,
    /// Notice when the person types or moves the pointer. Without it the
    /// product has to call [`Hands::person`] itself.
    pub person: bool,
}

/// Names one window for as long as it is open.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(transparent)]
pub struct WindowId(pub u64);

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Window {
    pub id: WindowId,
    /// The identifier of the app, such as `com.apple.TextEdit`. Empty for a
    /// program without one.
    pub app: String,
    pub app_name: String,
    pub pid: u32,
    pub title: String,
    /// Takes what the person types now.
    pub focused: bool,
    pub minimized: bool,
}

/// A desktop, reached through the app that may see and operate it.
pub struct Desktop {
    link: Arc<Link>,
    hands: Hands,
    /// Ends with this value.
    app: Option<Mutex<Child>>,
}

impl Desktop {
    /// Start the app of the product and talk to it over its standard input and
    /// output. It ends with this value.
    ///
    /// macOS counts the permissions of a program to whoever started it. Started
    /// from a terminal, the app uses what the terminal is allowed. An app that
    /// was opened on its own and listens on a socket uses its own, see
    /// [`over`](Self::over).
    ///
    /// # Errors
    /// The program does not start or speaks another version.
    pub async fn launch(mut command: Command) -> Result<Self, Error> {
        let mut app = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|error| Error::Refused(format!("the app does not start: {error}")))?;
        let (Some(from), Some(to)) = (app.stdout.take(), app.stdin.take()) else {
            return Err(Error::Closed);
        };
        let mut desktop = Self::over(from, to).await?;
        desktop.app = Some(Mutex::new(app));
        Ok(desktop)
    }

    /// Talk to an app that already runs, such as over a socket.
    ///
    /// # Errors
    /// Nobody answers, or the app speaks another version.
    pub async fn over(
        from: impl AsyncRead + Send + Unpin + 'static,
        to: impl AsyncWrite + Send + Unpin + 'static,
    ) -> Result<Self, Error> {
        let hands = Hands::default();
        let link = Link::new(from, to, hands.clone());
        link.greet().await?;
        Ok(Self {
            link: Arc::new(link),
            hands,
            app: None,
        })
    }

    /// What the app may do now. The person can change it at any time.
    ///
    /// # Errors
    /// The app is gone.
    pub async fn permissions(&self) -> Result<Permissions, Error> {
        #[derive(Deserialize)]
        struct Hello {
            permissions: Permissions,
        }
        let hello: Hello = self.read("hello").await?;
        Ok(hello.permissions)
    }

    /// The windows of every app, those in front first.
    ///
    /// An app that does not answer is left out. A look at the whole desktop names it.
    ///
    /// # Errors
    /// The app is gone or may not use Accessibility.
    pub async fn windows(&self) -> Result<Vec<Window>, Error> {
        self.read("windows").await
    }

    /// Wait until input whose call was dropped has ended in the app. `false` if
    /// the app does not say so in time, and some may still go out. An app that
    /// went away without a word counts only if its program is known to be gone.
    pub async fn still(&self) -> bool {
        if self.link.still().await {
            return true;
        }
        let Some(app) = self.app.as_ref().filter(|_| self.link.closed()) else {
            return false;
        };
        let gone = async { app.lock().await.wait().await.is_ok() };
        timeout(STOPPING, gone).await.unwrap_or(false)
    }

    async fn read<T: serde::de::DeserializeOwned>(&self, ask: &str) -> Result<T, Error> {
        let answer = self.link.ask(ask, json!({}), PATIENCE).await;
        answer.map_err(Fail::of_reading)
    }

    /// One window as a [`Surface`](psys_surface::Surface). All screens of a
    /// desktop share one keyboard and pointer, and so one lease.
    #[must_use]
    pub fn window(&self, id: WindowId) -> Screen {
        Screen::new(self.link.clone(), self.hands.clone(), Some(id))
    }

    /// The whole desktop: every window in view, and the main screen in pictures.
    #[must_use]
    pub fn whole(&self) -> Screen {
        Screen::new(self.link.clone(), self.hands.clone(), None)
    }

    /// Who holds the keyboard and pointer of this computer.
    #[must_use]
    pub fn hands(&self) -> &Hands {
        &self.hands
    }
}

/// Asks the vault that the app was given.
impl CredentialSource for Desktop {
    fn credential<'a>(
        &'a self,
        place: &'a str,
    ) -> BoxFuture<'a, Result<Option<Credential>, Error>> {
        #[derive(Deserialize)]
        struct Kept {
            account: String,
            secret: String,
        }
        Box::pin(async move {
            let params: Value = json!({"place": place});
            let kept = self.link.ask("credential", params, UNLOCKING).await;
            let kept: Option<Kept> = kept.map_err(Fail::of_reading)?;
            Ok(kept.map(|Kept { account, secret }| Credential { account, secret }))
        })
    }
}
