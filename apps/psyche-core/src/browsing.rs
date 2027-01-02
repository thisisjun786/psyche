// SPDX-License-Identifier: AGPL-3.0-only
//! The `browser` tool of a conversation. The browser starts with the first page that is opened
//! and ends with the conversation. What the agent saw goes into the store `capture` if it is on.
use crate::{connections::Browser as Settings, live::Wall};
use psys_capture::{Kind as Seen, Original, Span};
use psys_capture_pg::PgCapture;
use psys_kit::{browser::TOOL, judgments::Judge, served::Serves};
use psys_model::Clock as _;
use psys_outlets::{BoxFuture, Cancel, original::OriginalRef, store::Files};
use psys_session_journal::{Sessions, tools::Effect};
use psys_surface::{Act, Look, Shot, Surface as _, Until, Want};
use psys_surface_browser::{Browser, Launch, Page};
use psys_types::{ActResult, Attachment, FileRef, Kind, SessionKey, SourceRef};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::sync::{Mutex, watch};

mod hint;

/// What one look returns, unless the model asks for another amount.
const ELEMENTS: usize = 400;
const TEXT: usize = 24_000;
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

/// Some models name every field.
fn without_nulls(value: &mut Value) {
    if let Some(fields) = value.as_object_mut() {
        fields.retain(|_, value| !value.is_null());
        fields.values_mut().for_each(without_nulls);
    }
}

fn parse(args: &str) -> Result<Request, String> {
    let wrong = |error| format!("invalid {TOOL} arguments: {error}");
    let mut args: Value = serde_json::from_str(args).map_err(wrong)?;
    without_nulls(&mut args);
    serde_json::from_value(args).map_err(wrong)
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

pub(crate) struct Capture {
    pub store: Arc<PgCapture>,
    pub db: Sessions,
    pub key: SessionKey,
    pub journal: String,
}

struct Shared {
    settings: Settings,
    /// Who holds the keyboard.
    agent: String,
    capture: Option<Capture>,
    /// Points at the element that a look seeks.
    judge: Option<Judge>,
    open: Mutex<Open>,
    count: AtomicU64,
}

/// The browser of one conversation. Without settings it only says that there is none, for a
/// saved session from a time when there was one.
pub(crate) struct Desk(Option<Arc<Shared>>);

impl Desk {
    pub fn new(
        settings: Option<Settings>,
        agent: String,
        capture: Option<Capture>,
        judge: Option<Judge>,
    ) -> Self {
        Self(settings.map(|settings| {
            Arc::new(Shared {
                settings,
                agent,
                capture,
                judge,
                open: Mutex::default(),
                count: AtomicU64::new(0),
            })
        }))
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

fn failed(error: impl ToString) -> ActResult {
    ActResult::Failed(error.to_string())
}

/// How an act ended that gave no clean answer. One that may have sent something stays open, so
/// that the runtime does not repeat it by itself.
fn unfinished(act: &Act, error: &psys_surface::Error) -> ActResult {
    if !error.may_have_acted() {
        return failed(error);
    }
    let text = format!("{error}. Look before you repeat it.");
    match act {
        // These only fetch or move, like a web fetch, and a slow page is simply tried again.
        Act::Navigate { .. } | Act::Back | Act::Forward | Act::Scroll { .. } => {
            ActResult::Failed(text)
        }
        _ => ActResult::Stopped { gone: false, text },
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
                let within = Duration::from_secs(seconds.unwrap_or(30).clamp(1, 120));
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
    async fn seen(
        &self,
        page: &Page,
        mut look: Look,
        hint: Vec<(&'static str, Value)>,
    ) -> ActResult {
        let picture = look.picture.take().map(|picture| {
            let end = picture.mime.rsplit('/').next().unwrap_or("png");
            Attachment {
                name: format!("page.{end}"),
                mime: picture.mime.clone(),
                bytes: picture.bytes.into(),
            }
        });
        let mut answer = json!({"trust":"untrusted","tab":page.tab(),"address":look.address,"title":look.title,
            "text":look.text,"view":look.view,"dialog":look.dialog,
            "completeness":look.completeness});
        for (name, value) in hint {
            answer[name] = value;
        }
        let lines = look.elements.iter().map(|one| {
            let mut line = json!({"id":one.id.0,"role":one.role,"name":one.name,"depth":one.depth});
            if let Some(value) = &one.value {
                line["value"] = json!(value);
            }
            if !one.states.is_empty() {
                line["states"] = json!(one.states);
            }
            line
        });
        answer["elements"] = lines.collect();
        if let Some(store) = &self.capture {
            match self.keep(store, &look, picture.clone()).await {
                Ok((name, from, files)) => {
                    answer["source"] = json!(name.to_string());
                    return ActResult::Quoted {
                        text: answer.to_string(),
                        from,
                        files,
                    };
                }
                // The look itself worked.
                Err(cause) => answer["not_kept"] = json!(cause),
            }
        }
        let text = answer.to_string();
        match picture {
            Some(picture) => ActResult::Attached {
                text,
                files: vec![picture],
            },
            None => ActResult::Completed(text),
        }
    }

    async fn keep(
        &self,
        capture: &Capture,
        look: &Look,
        picture: Option<Attachment>,
    ) -> Result<(OriginalRef, Vec<SourceRef>, Vec<FileRef>), String> {
        let entries = capture
            .db
            .current(&capture.key)
            .map_err(|_| "cannot read the browser request")?;
        let from = crate::forget::browser_sources(&capture.key, &entries)?;
        let now = Wall.now();
        let count = self.count.fetch_add(1, Ordering::Relaxed);
        let id = format!("browser-{}-{}-{count}", now.0, std::process::id());
        // The capture transaction gives the journal access to this picture.
        // Keep the bytes pinned until both the original and its holder commit.
        let (files, hold) = match picture {
            Some(picture) => {
                let stored = capture.store.files().put(vec![picture]).await;
                let (files, hold) = stored.map_err(|_| "the picture could not be stored")?;
                (files, Some(hold))
            }
            None => (vec![], None),
        };
        // A page can hold a zero character, and PostgreSQL's text cannot.
        let words = |text: &str| text.replace('\0', "\u{fffd}");
        let original = Original {
            id: id.clone(),
            device: "browser".into(),
            kind: Seen::Screen,
            span: Span::at(now),
            app: Some(TOOL.into()),
            title: Some(words(&look.title)),
            address: Some(words(&look.address)),
            text: words(&look.text),
            detail: None,
            files: files.clone(),
        };
        capture
            .store
            .put_browser(original, &capture.journal, &from)
            .await
            .map_err(|error| error.to_string())?;
        if let Some(hold) = hold {
            hold.commit();
        }
        Ok((OriginalRef::Capture { id }, from, files))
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

    #[test]
    fn an_act_without_an_answer_stays_open() {
        use psys_surface::{Error, Lost};
        let act = |act: Value| serde_json::from_value::<Act>(act).unwrap();
        let cut = Error::Unknown("the connection ended".into());
        let click = act(json!({"act":"click","at":{"element":"e"}}));
        let open = |end: &ActResult| matches!(end, ActResult::Stopped { gone: false, .. });
        assert!(open(&unfinished(&click, &cut)));
        assert!(open(&unfinished(&act(json!({"act":"reload"})), &cut)));
        let begun = |begun| Error::Yielded {
            why: Lost::Person,
            begun,
        };
        assert!(open(&unfinished(&click, &begun(true))));
        for (act, error) in [
            (click.clone(), begun(false)),
            (click, Error::Gone),
            (act(json!({"act":"navigate","address":"a"})), cut),
        ] {
            let end = unfinished(&act, &error);
            assert!(matches!(end, ActResult::Failed(_)), "{act:?}");
        }
    }
}
