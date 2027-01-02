// SPDX-License-Identifier: AGPL-3.0-only
//! The `browser` tool of a conversation. The browser starts with the first page that is opened.
//! Conversations with the same profile share one, each with tabs of its own, and it ends with the
//! last of them. A tab that a page opens belongs to the conversation of that page. What the agent saw goes into the store `capture` if it is on.
use crate::{
    connections::Browser as Settings,
    screens::{self, ELEMENTS, Held, Keeper, Seen, TEXT, failed, unfinished},
};
use psys_kit::{browser::TOOL, judgments::Judge, served::Serves};
use psys_outlets::{BoxFuture, Cancel};
use psys_session_journal::tools::Effect;
use psys_surface::{Act, Look, Shot, Surface as _, Until, Want};
use psys_surface_browser::{Browser, Launch, Page, Tab};
use psys_types::{ActResult, Kind};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::HashSet, sync::Arc, time::Duration};
use tokio::{
    sync::{Mutex, watch},
    time::{Instant, sleep},
};

mod hint;

const LOADS_WITHIN: Duration = Duration::from_secs(30);
/// How long a click may take to open a tab of its own. A later one is found with the next step.
const OPENS_WITHIN: Duration = Duration::from_millis(150);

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
    /// Every tab that was ever one of `pages`. One that they opened belongs here too.
    known: HashSet<String>,
}

impl Open {
    fn add(&mut self, page: Arc<Page>, held: &Held) {
        held.add(page.hands());
        self.known.insert(page.tab().into());
        self.pages.push(page);
    }

    /// Take in the tabs that these pages opened since, and forget those that are gone.
    async fn follow(&mut self, held: &Held) -> Vec<Tab> {
        let Some(browser) = self.browser.clone() else {
            return vec![];
        };
        self.pages.retain(|page| !page.is_gone());
        let mut found = vec![];
        let Ok(tabs) = browser.tabs().await else {
            return found;
        };
        // A tab can stand before the one that opened it.
        while let Some(tab) = tabs.iter().find(|tab| {
            let ours = |id: &String| self.known.contains(id);
            !ours(&tab.id) && tab.opener.as_ref().is_some_and(ours)
        }) {
            self.known.insert(tab.id.clone());
            // It may have closed itself already.
            if let Ok(page) = browser.page(&tab.id).await {
                held.add(page.hands());
                // The page in use stays the one that is meant without a name.
                let last = self.pages.len().saturating_sub(1);
                self.pages.insert(last, Arc::new(page));
                found.push(tab.clone());
            }
        }
        found
    }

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

fn told(tab: &Tab) -> Value {
    json!({"tab":tab.id,"title":tab.title,"address":tab.address})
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
                let mut open = self.open.lock().await;
                open.follow(&self.held).await;
                let tabs = match &open.browser {
                    Some(browser) => browser.tabs().await.map_err(failed)?,
                    None => vec![],
                };
                let mine = |id: &str| open.pages.iter().any(|page| page.tab() == id);
                let tabs = tabs.iter().filter(|tab| mine(&tab.id));
                let tabs: Vec<_> = tabs.map(told).collect();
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
                open.add(page.clone(), &self.held);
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
                let opened = self.opened(Duration::ZERO).await;
                return Ok(self.seen(&page, look, hint, opened).await);
            }
            Request::Act { tab, act } => {
                let page = self
                    .open
                    .lock()
                    .await
                    .page(tab.as_deref())
                    .map_err(failed)?;
                let dialog = self.act(&page, &act).await?;
                let within = match act {
                    Act::Click { .. } | Act::Press { .. } => OPENS_WITHIN,
                    _ => Duration::ZERO,
                };
                let mut done = json!({"trust":"untrusted","done":true,"dialog":dialog});
                let opened = self.opened(within).await;
                if !opened.is_empty() {
                    done["new_tabs"] = json!(opened);
                }
                done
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
                // What it opened stays, and nothing tells of it once this one is gone.
                let opened = open.follow(&self.held).await;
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
                let mut done = json!({"closed":true});
                if !opened.is_empty() {
                    done["new_tabs"] = opened.iter().map(told).collect();
                }
                done
            }
        };
        Ok(ActResult::Completed(done.to_string()))
    }

    /// The tabs that the pages opened by themselves, each told once.
    async fn opened(&self, within: Duration) -> Vec<Value> {
        let end = Instant::now() + within;
        loop {
            let opened = self.open.lock().await.follow(&self.held).await;
            if !opened.is_empty() || Instant::now() >= end {
                return opened.iter().map(told).collect();
            }
            sleep(within / 3).await;
        }
    }

    async fn act(&self, page: &Page, act: &Act) -> Result<Value, ActResult> {
        let lease = page.hands().take(&self.agent);
        let lease = lease.map_err(failed)?;
        let done = page.act(&lease, act).await;
        let done = done.map_err(|error| unfinished(act, &error))?;
        Ok(json!(done.dialog))
    }

    /// The answer to a look, which stands in the store `capture` too.
    async fn seen(
        &self,
        page: &Page,
        look: Look,
        hint: Vec<(&'static str, Value)>,
        opened: Vec<Value>,
    ) -> ActResult {
        let mut answer = json!({"tab":page.tab(),"address":look.address,"title":look.title});
        for (name, value) in hint {
            answer[name] = value;
        }
        if !opened.is_empty() {
            answer["new_tabs"] = json!(opened);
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

    /// A Chromium of this computer, which CI on Linux has to have.
    fn settings(profile: &std::path::Path) -> Option<Settings> {
        let named = std::env::var_os("PSYCHE_CHROMIUM").map(Into::into);
        let program = named.or_else(psys_surface_browser::chromium);
        assert!(
            program.is_some() || std::env::var_os("CI").is_none() || !cfg!(target_os = "linux"),
            "CI has no Chromium"
        );
        let found = json!({"program":program?,"profile":profile,"args":["--no-sandbox"]});
        Some(serde_json::from_value(found).unwrap())
    }

    /// A page that opens another one, and that one.
    async fn site() -> String {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://{}/", listener.local_addr().unwrap());
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let mut asked = [0; 4096];
                    let read = stream.read(&mut asked).await.unwrap_or_default();
                    let page = if asked[..read].starts_with(b"GET /second") {
                        "<title>Second</title><p>The ferry leaves at nine</p>\
                         <button onclick='this.textContent=\"Booked\"'>Book</button>"
                    } else {
                        "<title>First</title><a href='/second' target='_blank'>Ferries</a>"
                    };
                    let size = page.len();
                    let head = "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nConnection: close";
                    let all = format!("{head}\r\nContent-Length: {size}\r\n\r\n{page}");
                    stream.write_all(all.as_bytes()).await.ok();
                });
            }
        });
        address
    }

    async fn does(desk: &Desk, args: Value) -> Value {
        match Serves::act(desk, &args.to_string()).unwrap().await {
            ActResult::Completed(text) => serde_json::from_str(&text).unwrap(),
            other => panic!("{args}: {other:?}"),
        }
    }

    /// The id of the element with this name.
    fn named(look: &Value, name: &str) -> Value {
        let all = look["elements"].as_array().unwrap();
        let one = all.iter().find(|element| element["name"] == name);
        one.unwrap_or_else(|| panic!("{look}"))["id"].clone()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn two_conversations_use_one_browser_and_the_tabs_that_their_pages_open() {
        let profile = tempfile::tempdir().unwrap();
        let Some(settings) = settings(profile.path()) else {
            return;
        };
        let address = site().await;
        let desk = || Desk::new(Some(settings.clone()), "Mara".into(), None, None);
        let (one, two) = (desk(), desk());
        let open = json!({"do":"open","address":address});
        let (first, other) = tokio::join!(does(&one, open.clone()), does(&two, open));

        let look = does(&one, json!({"do":"look"})).await;
        let click = json!({"act":"click","at":{"element":named(&look, "Ferries")}});
        let mut done = does(&one, json!({"do":"act","act":click})).await;
        // A slow computer may tell of it only with the next step.
        for _ in 0..50 {
            if done["new_tabs"].is_array() {
                break;
            }
            sleep(Duration::from_millis(100)).await;
            done = does(&one, json!({"do":"look"})).await;
        }
        let second = done["new_tabs"][0]["tab"].clone();
        assert!(second.is_string(), "{done}");
        let until = json!({"do":"wait","tab":second,"until":{"text":"leaves at nine"}});
        // Naming the new tab also makes it the one in use.
        does(&one, until).await;
        let look = does(&one, json!({"do":"look"})).await;
        assert_eq!((&look["tab"], &look["title"]), (&second, &json!("Second")));
        assert!(look["new_tabs"].is_null(), "each is told once");
        let click = json!({"act":"click","at":{"element":named(&look, "Book")}});
        does(&one, json!({"do":"act","act":click})).await;
        does(&one, json!({"do":"wait","until":{"text":"Booked"}})).await;

        // Neither sees the tabs of the other.
        let tabs = async |desk: &Desk| {
            let all = does(desk, json!({"do":"tabs"})).await;
            let all = all["tabs"].as_array().unwrap().iter();
            all.map(|tab| tab["tab"].clone()).collect::<Vec<_>>()
        };
        let mine = tabs(&one).await;
        assert_eq!(mine.len(), 2);
        assert!(mine.contains(&first["tab"]) && mine.contains(&second));
        assert_eq!(tabs(&two).await, [other["tab"].clone()]);

        // The end of one conversation leaves the browser to the other.
        let (wake, _) = watch::channel(());
        let (wake, cancel) = (Arc::new(wake), Cancel::default());
        cancel.cancel();
        one.end(&wake, cancel.clone()).unwrap().await;
        assert_eq!(does(&two, json!({"do":"look"})).await["title"], "First");
        two.end(&wake, cancel).unwrap().await;
    }
}
