// SPDX-License-Identifier: AGPL-3.0-only
//! The agent's side of `psyche login`, `logout` and `accounts`. The model reads
//! only the texts written here. A sign-in that waits for the person goes on in
//! this process after the call has returned, and ends with the session.
use crate::{
    program::Failure,
    subscription::{self, Lookup},
};
use psys_kit::provider_auth::{Request, SignIns};
use psys_model::{ClientStep, Provider, Subscription, chatgpt::AuthError, keychain::Entry};
use psys_outlets::BoxFuture;
use psys_session_journal::tools::Effect;
use psys_types::{Cancel, ModelError};
use std::{
    collections::BTreeMap,
    fmt::Write,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};
use tokio::{sync::mpsc, task::JoinHandle};

/// A little longer than a provider keeps a code.
const PATIENCE: Duration = Duration::from_secs(16 * 60);
/// A page that is already approved finishes within this time.
const AT_ONCE: Duration = Duration::from_secs(1);

type Read = Arc<dyn Fn(&str) -> Result<Option<String>, String> + Send + Sync>;
/// The provider that answers this conversation.
type Active = Arc<dyn Fn() -> Option<Provider> + Send + Sync>;
type Waiting = Arc<Mutex<BTreeMap<(Provider, String), Pending>>>;

/// A sign-in that has started. Dropping it ends the client it runs.
struct Pending {
    task: JoinHandle<()>,
    state: Arc<Mutex<String>>,
}

impl Drop for Pending {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn held<T>(lock: &Mutex<T>) -> MutexGuard<'_, T> {
    lock.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(crate) struct Accounts {
    lookup: Read,
    active: Active,
    waiting: Waiting,
}

impl Accounts {
    pub fn new(active: Active) -> Self {
        Self {
            active,
            ..Self::reading(Arc::new(subscription::variable))
        }
    }

    fn reading(lookup: Read) -> Self {
        Self {
            lookup,
            active: Arc::new(|| None),
            waiting: Waiting::default(),
        }
    }

    fn lookup(&self) -> Lookup<'_> {
        &*self.lookup
    }

    async fn status(&self) -> Result<String, String> {
        // Read these first. A sign-in that ends meanwhile then shows in the rows.
        let mut waiting = String::new();
        for ((provider, account), pending) in held(&self.waiting).iter() {
            let state = held(&pending.state);
            let _ = writeln!(
                waiting,
                "Sign-in to {} ({account}): {state}",
                provider.name()
            );
        }
        let lookup = self.lookup.clone();
        // The keychain can wait for a person.
        let active = (self.active)();
        let rows = move || subscription::rows(true, active, &*lookup);
        let rows = tokio::task::spawn_blocking(rows).await;
        let rows = rows
            .map_err(|_| "the sign-ins cannot be read")?
            .map_err(|Failure(_, why)| why)?;
        let mut text = String::from("provider | account | state\n");
        for row in rows {
            let _ = writeln!(text, "{} | {} | {}", row.provider, row.account, row.state);
        }
        text.push_str(&waiting);
        Ok(text)
    }

    async fn login(&self, name: &str, account: Option<&str>) -> Result<String, String> {
        let Some(provider) = Provider::parse(name) else {
            return key(name);
        };
        if provider == Provider::Antigravity {
            let account = account.map(|a| format!(" '{a}'")).unwrap_or_default();
            return Ok(format!(
                "Nothing was started. The official {name} client asks for a code to be pasted, which must not enter this conversation. Ask the person to run `psyche login {name}{account}` in a terminal."
            ));
        }
        let (settings, account) = subscription::prepare(provider, account, self.lookup())
            .map_err(|Failure(_, why)| why)?;
        // A new attempt replaces the one before it.
        held(&self.waiting).remove(&(provider, account.clone()));
        let (steps, mut heard) = mpsc::unbounded_channel();
        let state = Arc::new(Mutex::new("starting".to_owned()));
        let task = tokio::spawn({
            let (state, lookup, account) = (state.clone(), self.lookup.clone(), account.clone());
            async move {
                let show = |step: String| {
                    held(&state).clone_from(&step);
                    let _ = steps.send(step);
                };
                let signing = sign_in(&settings, &account, &show);
                let ended = tokio::time::timeout(PATIENCE, signing).await;
                let ended = ended.unwrap_or_else(|_| Err("nobody finished it in time".into()));
                let ended = ended.and_then(|()| {
                    subscription::finished(&settings, &account, &*lookup)
                        .map_err(|Failure(_, why)| why)
                });
                show(match ended {
                    Ok(new) => signed_in(provider, &account, new),
                    Err(why) => format!("The sign-in failed: {why}"),
                });
            }
        });
        // Until the call returns, a stop drops this and ends the client.
        let pending = Pending { task, state };
        // The task always says something before it ends.
        let first = heard.recv().await.ok_or("the sign-in was stopped")?;
        let last = match tokio::time::timeout(AT_ONCE, heard.recv()).await {
            // The only step was the last one.
            Ok(None) => Some(first.clone()),
            Ok(last) => last,
            Err(_) => None,
        };
        match last {
            Some(done) if done.starts_with("The sign-in failed") => Err(done),
            Some(done) => Ok(done),
            None => {
                held(&self.waiting).insert((provider, account), pending);
                Ok(format!(
                    "{first} The sign-in waits in the background for up to 15 minutes, while this session is open. Use status to see whether it finished."
                ))
            }
        }
    }

    async fn logout(&self, name: &str, account: Option<&str>) -> Result<String, String> {
        if let Some(provider) = Provider::parse(name) {
            let mine = |known: &(Provider, String)| {
                known.0 == provider && account.is_none_or(|account| known.1 == account)
            };
            held(&self.waiting).retain(|known, _| !mine(known));
        }
        subscription::sign_out(name, account, self.lookup())
            .await
            .map_err(|Failure(_, why)| why)
    }

    fn known(name: &str) -> Result<Provider, String> {
        Provider::parse(name).ok_or_else(|| {
            let names = Provider::ALL.map(Provider::name).join(", ");
            format!("unknown provider. Use {names}")
        })
    }
}

fn signed_in(provider: Provider, account: &str, new: bool) -> String {
    let mut text = format!("Signed in to {} (account: {account}).", provider.name());
    if new {
        text.push_str(" Psyche remembers the account and uses it in new conversations.");
    }
    text
}

/// A key goes from the person's keyboard to the system keychain. The
/// conversation is recorded, so it must never pass through there.
fn key(name: &str) -> Result<String, String> {
    let name = name.strip_prefix("key:").unwrap_or(name);
    let plain = |b: u8| b.is_ascii_alphanumeric() || b"-_./".contains(&b);
    // What does not look like a name could be a key, so it is not repeated.
    if name.len() > 32 || !name.bytes().all(plain) || Entry::parse(name).is_err() {
        return Err("this is no provider name. Never put a key into the conversation".into());
    }
    Ok(format!(
        "{name} is no subscription. It needs an API key, which must not enter this conversation. Ask the person to run `psyche key set {name}` in a terminal. It reads the key without showing it and stores it in the system keychain."
    ))
}

/// Sign in to one account. `show` receives what the person has to do.
async fn sign_in(
    settings: &Subscription,
    account: &str,
    show: &(dyn Fn(String) + Send + Sync),
) -> Result<(), String> {
    let code = |url: &str, code: &str| {
        show(format!(
            "Open {url} and enter the code {code} to finish signing in."
        ));
    };
    match settings.provider {
        Provider::ChatGpt => {
            let why = |error: AuthError| error.to_string();
            match settings
                .chatgpt_login(Some(account))
                .map_err(why)?
                .device()
                .await
            {
                Ok(login) => {
                    code(&login.verification_url, &login.user_code);
                    login.finish().await.map_err(why)
                }
                Err(AuthError::DeviceCodeUnavailable) => {
                    let login = settings.chatgpt_login(Some(account)).map_err(why)?;
                    let login = login.browser().await.map_err(why)?;
                    show(format!(
                        "Open this link in a browser on the computer that runs Psyche: {}",
                        login.url
                    ));
                    login.finish().await.map_err(why)
                }
                Err(error) => Err(why(error)),
            }
        }
        Provider::GrokDirect => {
            if settings.oauth.is_none() {
                return Err(subscription::missing(settings.provider));
            }
            let why = |error| match error {
                ModelError::Fatal(why) => why,
                _ => "xAI did not answer. Try again later".into(),
            };
            let session = settings.grok_session(Some(account)).map_err(why)?;
            let shown = |prompt: &psys_model::DevicePrompt| code(&prompt.url, &prompt.code);
            let cancel = Cancel::default();
            session.login_device(shown, &cancel).await.map_err(why)
        }
        provider => {
            let why = |error| match error {
                ModelError::Fatal(why) => why,
                _ => "the official client did not start".into(),
            };
            if settings.login(Some(account)).is_err() {
                return Err(subscription::missing(provider));
            }
            let mut client = settings.client_login(account).map_err(why)?;
            match client.step().await.map_err(why)? {
                ClientStep::Code { url, code: word } => code(&url, &word),
                ClientStep::Browser => show(format!(
                    "The {0} client opens its sign-in page in a browser on the computer that runs Psyche. Without a browser there, run `psyche login {0} {account}` in a terminal instead.",
                    provider.name()
                )),
                ClientStep::Ended => {}
            }
            let done = client.finish().await;
            done.then_some(())
                .ok_or_else(|| format!("the official {} client did not sign in", provider.name()))
        }
    }
}

impl SignIns for Accounts {
    fn act<'a>(&'a self, request: &'a Request) -> BoxFuture<'a, Result<String, String>> {
        Box::pin(async move {
            match request {
                Request::Status => self.status().await,
                Request::Login { provider, account } => {
                    self.login(provider, account.as_deref()).await
                }
                Request::Logout { provider, account } => {
                    self.logout(provider, account.as_deref()).await
                }
                Request::Pin { provider, account } => {
                    subscription::pin(Self::known(provider)?, Some(account), self.lookup())
                }
                Request::Unpin { provider } => {
                    subscription::pin(Self::known(provider)?, None, self.lookup())
                }
                Request::Order { provider, accounts } => {
                    subscription::order(Self::known(provider)?, accounts, self.lookup())
                }
            }
        })
    }

    fn effect<'a>(&'a self, request: &'a Request) -> BoxFuture<'a, Effect> {
        Box::pin(async move { subscription::effect(request, self.lookup()) })
    }
}

#[cfg(test)]
mod tests;
