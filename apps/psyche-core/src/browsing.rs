// SPDX-License-Identifier: AGPL-3.0-only
//! The `browser` tool of a conversation. The browser starts with the first page that is opened
//! and ends with the conversation. What the agent saw goes into the store `capture` if it is on.
use crate::{
    connections::Browser as Settings,
    screens::{self, ELEMENTS, Held, Keeper, Seen, TEXT, failed, unfinished},
};
use psys_kit::{browser::TOOL, judgments::Judge, served::Serves};
use psys_outlets::{BoxFuture, Cancel};
use psys_session_journal::tools::Effect;
use psys_surface::{Act, Look, Shot, Surface as _, Until, Want};
use psys_surface_browser::{Browser, Launch, Page};
use psys_types::{ActResult, Kind};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
use tokio::sync::{Mutex, watch};

mod hint;

const LOADS_WITHIN: Duration = Duration::from_secs(30);

#[derive(Deserialize)]
// Some models fill in the fields of the other actions too.
#[serde(tag = "do", rename_all = "snake_case")]
enum Request {
    Tabs,
    Open {
        address: String,
    },
    Look {
        tab: Option<String>,
        elements: Option<usize>,
        text: Option<usize>,
        picture: Option<Shot>,
        seek: Option<String>,
    },
    Act {
        tab: Option<String>,
        act: Act,
    },
    Wait {
        tab: Option<String>,
        until: Until,
        seconds: Option<u64>,
    },
    Close {
        tab: Option<String>,
    },
}

fn parse(args: &str) -> Result<Request, String> {
    screens::parse(TOOL, args)
}

#[derive(Default)]
struct Open {
    browser: Option<Browser>,
    /// The one that was used last stands at the end.
    pages: Vec<Arc<Page>>,
}

impl Open {
    fn page(&mut self, tab: Option<&str>) -> Result<Arc<Page>, String> {
        let at = match tab {
            Some(tab) => self.pages.iter().position(|page| page.tab() == tab),
            None => self.pages.len().checked_sub(1),
        };
        let at = at.ok_or("There is no such tab. Open a page first, or name one of tabs.")?;
        let page = self.pages.remove(at);
        self.pages.push(page.clone());
        Ok(page)
    }
}

struct Shared {
    settings: Settings,
    /// Who holds the keyboard.
    agent: String,
    keeper: Keeper,
    /// Points at the element that a look seeks.
    judge: Option<Judge>,
    open: Mutex<Open>,
    held: Held,
}

/// The browser of one conversation. Without settings it only says that there is none, for a
/// saved session from a time when there was one.
pub(crate) struct Desk(Option<Arc<Shared>>);

impl Desk {
    pub fn new(
        settings: Option<Settings>,
        agent: String,
        capture: Option<Arc<Seen>>,
        judge: Option<Judge>,
    ) -> Self {
        Self(settings.map(|settings| {
            Arc::new(Shared {
                settings,
                agent,
                keeper: Keeper::new(TOOL, "browser".into(), capture),
                judge,
                open: Mutex::default(),
                held: Held::default(),
            })
        }))
    }

    /// The person took the keyboard or pointer of a page. Whatever the agent is doing in one ends.
    pub fn person(&self) {
        if let Some(shared) = &self.0 {
            shared.held.person();
        }
    }

    /// Ends the browser with the conversation, so that its sign-ins are saved. `None` if there
    /// never is a browser.
    pub fn end(
        &self,
        wake: &Arc<watch::Sender<()>>,
        cancel: Cancel,
    ) -> Option<impl Future<Output = ()> + Send + 'static> {
        let (shared, mut open) = (self.0.clone()?, wake.subscribe());
        Some(async move {
            tokio::select! {
                () = cancel.cancelled() => {}
                () = async { while open.changed().await.is_ok() {} } => {}
            }
            let last = std::mem::take(&mut *shared.open.lock().await);
            drop(last.pages);
            if let Some(browser) = last.browser
                && let Err(error) = browser.close().await
            {
                crate::report()(&format!("the browser did not save everything ({error})"));
            }
        })
    }
}

impl Shared {
    async fn start(&self) -> Result<Browser, psys_surface::Error> {
        if let Some(endpoint) = &self.settings.connect {
            return Browser::connect(endpoint).await;
        }
        let home = crate::config::home().ok().map(|home| home.join("browser"));
        let launch = Launch {
            program: self.settings.program.clone(),
            profile: self.settings.profile.clone().or(home),
            window: self.settings.window,
            args: self.settings.args.iter().map(Into::into).collect(),
        };
        Browser::launch(&launch).await
    }

    async fn answer(&self, request: Request, cancel: &Cancel) -> Result<ActResult, ActResult> {
        let done = match request {
            Request::Tabs => {
                let open = self.open.lock().await;
                let tabs = match &open.browser {
                    Some(browser) => browser.tabs().await.map_err(failed)?,
                    None => vec![],
                };
                let mine = |id: &str| open.pages.iter().any(|page| page.tab() == id);
                let tabs = tabs.iter().filter(|tab| mine(&tab.id));
                let tabs: Vec<_> = tabs
                    .map(|tab| json!({"tab":tab.id,"title":tab.title,"address":tab.address}))
                    .collect();
                json!({"trust":"untrusted","tabs":tabs})
            }
            Request::Open { address } => {
                let mut open = self.open.lock().await;
                // One that ended by itself starts again.
                if let Some(browser) = &open.browser
                    && browser.tabs().await.is_err()
                {
                    *open = Open::default();
                }
                if open.browser.is_none() {
                    open.browser = Some(self.start().await.map_err(failed)?);
                }
                let Some(browser) = &open.browser else {
                    return Err(failed("the browser did not start"));
                };
                let page = Arc::new(browser.open().await.map_err(failed)?);
                self.held.add(page.hands());
                open.pages.push(page.clone());
                drop(open);
                self.act(&page, &Act::Navigate { address }).await?;
                let loaded = page.wait(&Until::Loaded, LOADS_WITHIN).await.is_ok();
                json!({"tab":page.tab(),"loaded":loaded})
            }
            Request::Look {
                tab,
                elements,
                text,
                picture,
                seek,
            } => {
                let page = self
                    .open
                    .lock()
                    .await
                    .page(tab.as_deref())
                    .map_err(failed)?;
                let want = Want {
                    elements: Some(elements.unwrap_or(ELEMENTS)),
                    text: Some(text.unwrap_or(TEXT)),
                    markup: false,
                    picture,
                };
                let look = page.look(&want).await.map_err(failed)?;
                let hint = match (&self.judge, seek.filter(|seek| !seek.trim().is_empty())) {
                    (Some(judge), Some(seek)) => {
                        let view = picture == Some(Shot::View);
                        hint::find(judge, &seek, &look, view, cancel).await
                    }
                    _ => vec![],
                };
                return Ok(self.seen(&page, look, hint).await);
            }
            Request::Act { tab, act } => {
                let page = self
                    .open
                    .lock()
                    .await
                    .page(tab.as_deref())
                    .map_err(failed)?;
                let dialog = self.act(&page, &act).await?;
                json!({"trust":"untrusted","done":true,"dialog":dialog})
            }
            Request::Wait {
                tab,
                until,
                seconds,
            } => {
                let page = self
                    .open
                    .lock()
                    .await
                    .page(tab.as_deref())
                    .map_err(failed)?;
                let within = Duration::from_secs(seconds.unwrap_or(30));
                page.wait(&until, within).await.map_err(failed)?;
                json!({"done":true})
            }
            Request::Close { tab } => {
                let mut open = self.open.lock().await;
                let page = open.page(tab.as_deref()).map_err(failed)?;
                open.pages.pop();
                let page = match Arc::try_unwrap(page) {
                    Ok(page) => page,
                    Err(page) => {
                        open.pages.push(page);
                        return Err(failed("something still happens in this tab"));
                    }
                };
                drop(open);
                page.close().await.map_err(failed)?;
                json!({"closed":true})
            }
        };
        Ok(ActResult::Completed(done.to_string()))
    }

    async fn act(&self, page: &Page, act: &Act) -> Result<Value, ActResult> {
        let lease = page.hands().take(&self.agent);
        let lease = lease.map_err(failed)?;
        let done = page.act(&lease, act).await;
        let done = done.map_err(|error| unfinished(act, &error))?;
        Ok(json!(done.dialog))
    }

    /// The answer to a look, which stands in the store `capture` too.
    async fn seen(&self, page: &Page, look: Look, hint: Vec<(&'static str, Value)>) -> ActResult {
        let mut answer = json!({"tab":page.tab(),"address":look.address,"title":look.title});
        for (name, value) in hint {
            answer[name] = value;
        }
        screens::tell(&mut answer, &look);
        self.keeper.answer(answer, look, None).await
    }
}

impl Serves for Desk {
    fn kind(&self, args: &str) -> Kind {
        psys_kit::browser::kind(args)
    }

    fn act(&self, args: &str) -> Result<BoxFuture<'static, ActResult>, String> {
        let request = parse(args)?;
        let shared = self.0.clone();
        Ok(Box::pin(async move {
            let Some(shared) = shared else {
                return ActResult::Failed("No browser is set up here.".into());
            };
            shared
                .answer(request, &Cancel::default())
                .await
                .unwrap_or_else(|end| end)
        }))
    }

    /// The browser ended with the process. Only its site knows what an act did.
    fn effect<'a>(&'a self, args: &str) -> Option<BoxFuture<'a, Effect>> {
        parse(args).ok()?;
        Some(Box::pin(async { Effect::Unknown }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_offered_action_and_act_is_understood() {
        let schema = psys_kit::browser::tool().schema.0;
        let schema: Value = serde_json::from_str(&schema).unwrap();
        let more =
            json!({"open":{"address":"a"},"act":{"act":{"act":"back"}},"wait":{"until":"loaded"}});
        for name in schema["properties"]["do"]["enum"].as_array().unwrap() {
            let mut args = more[name.as_str().unwrap()].clone();
            if args.is_null() {
                args = json!({});
            }
            args["do"] = name.clone();
            args["tab"] = json!("t");
            assert!(parse(&args.to_string()).is_ok(), "{args}");
        }
        let full = json!({"address":"a","at":{"element":"e"},"text":"t","key":"Enter","from":"e",
            "option":"o","accept":true,"into":null});
        let acts = &schema["properties"]["act"]["properties"]["act"]["enum"];
        for act in acts.as_array().unwrap() {
            let mut args = full.clone();
            args["act"] = act.clone();
            let args = json!({"do":"act","act":args});
            assert!(parse(&args.to_string()).is_ok(), "{args}");
        }
        assert!(parse(r#"{"do":"wait","until":{"no_text":"Loading"},"seconds":3}"#).is_ok());
        assert!(parse(r#"{"do":"upload"}"#).is_err());
    }
}
