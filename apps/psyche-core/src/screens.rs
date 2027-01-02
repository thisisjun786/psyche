// SPDX-License-Identifier: AGPL-3.0-only
//! What the tools for pages and for windows share: how a request is read, how a look is told and
//! kept, and what an act that got no clean answer counts as.
use crate::{browsing, connections::Connections, desktop, live::Wall};
use psys_capture::{Kind as Shown, Original, Span};
use psys_capture_pg::PgCapture;
use psys_kit::judgments::Judge;
use psys_model::Clock as _;
use psys_outlets::{original::OriginalRef, store::Files};
use psys_session_journal::{Sessions, tools::Tools};
use psys_surface::{Act, Hands, Look};
use psys_types::{ActResult, Attachment, FileRef, SessionKey, SourceRef};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::sync::{
    Arc, Mutex, MutexGuard, PoisonError,
    atomic::{AtomicU64, Ordering},
};

/// What one look returns, unless the model asks for another amount.
pub(crate) const ELEMENTS: usize = 400;
pub(crate) const TEXT: usize = 24_000;

/// Where a conversation keeps what it saw. Each look names the messages that it was for, and goes
/// when one of them is withdrawn.
pub(crate) struct Seen {
    pub store: Arc<PgCapture>,
    pub db: Sessions,
    pub key: SessionKey,
    /// The name of its journal.
    pub journal: String,
}

/// The screens that one conversation can operate.
#[derive(Clone)]
pub(crate) struct Screens {
    pub browser: Arc<browsing::Desk>,
    pub desktop: Arc<desktop::Desk>,
}

impl Screens {
    /// `seen` is the store for what the agent sees, if there is one.
    /// `judge` can point at an element of a page.
    pub fn new(
        connected: &Connections,
        seen: Option<Arc<Seen>>,
        agent: &str,
        judge: Option<Judge>,
    ) -> Self {
        let kept = connected.capture.as_ref();
        let store = |on: Option<bool>| seen.clone().filter(|_| on == Some(true));
        let browser = browsing::Desk::new(
            connected.browser.clone(),
            agent.into(),
            store(kept.map(|capture| capture.browser)),
            judge,
        );
        let desktop = desktop::Desk::new(
            connected.desktop.clone(),
            agent.into(),
            kept.map_or_else(String::new, |capture| capture.device.clone()),
            store(kept.map(|capture| capture.desktop)),
        );
        Self {
            browser: Arc::new(browser),
            desktop: Arc::new(desktop),
        }
    }

    pub fn wrap(&self, tools: Arc<dyn Tools>, db: &Sessions, key: &SessionKey) -> Arc<dyn Tools> {
        let browser = self.browser.clone();
        let tools = psys_kit::browser::wrap(tools, db.clone(), key.clone(), browser);
        let desktop = self.desktop.clone();
        psys_kit::desktop::wrap(tools, db.clone(), key.clone(), desktop)
    }

    /// Whoever shows a screen saw the person use its keyboard or pointer.
    pub fn person(&self) {
        self.browser.person();
        self.desktop.person();
    }
}

/// The keyboards and pointers that the agent has used. Telling them of the person waits for
/// nothing, also while a screen opens or does not answer.
#[derive(Default)]
pub(crate) struct Held(Mutex<Vec<Hands>>);

impl Held {
    pub fn add(&self, hands: &Hands) {
        self.all().push(hands.clone());
    }

    pub fn person(&self) {
        self.all().iter().for_each(Hands::person);
    }

    fn all(&self) -> MutexGuard<'_, Vec<Hands>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Some models name every field.
fn without_nulls(value: &mut Value) {
    if let Some(fields) = value.as_object_mut() {
        fields.retain(|_, value| !value.is_null());
        fields.values_mut().for_each(without_nulls);
    }
}

pub(crate) fn parse<T: DeserializeOwned>(tool: &str, args: &str) -> Result<T, String> {
    let wrong = |error| format!("invalid {tool} arguments: {error}");
    let mut args: Value = serde_json::from_str(args).map_err(wrong)?;
    without_nulls(&mut args);
    serde_json::from_value(args).map_err(wrong)
}

pub(crate) fn failed(error: impl ToString) -> ActResult {
    ActResult::Failed(error.to_string())
}

/// How an act ended that gave no clean answer. One that may have sent something stays open, so
/// that the runtime does not repeat it by itself.
pub(crate) fn unfinished(act: &Act, error: &psys_surface::Error) -> ActResult {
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

/// Everything that a look read, except its picture.
pub(crate) fn tell(answer: &mut Value, look: &Look) {
    answer["trust"] = json!("untrusted");
    answer["text"] = json!(look.text);
    answer["view"] = json!(look.view);
    answer["dialog"] = json!(look.dialog);
    answer["completeness"] = json!(look.completeness);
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
}

/// Puts what the agent saw into the store `capture`, if it is on.
pub(crate) struct Keeper {
    tool: &'static str,
    device: String,
    store: Option<Arc<Seen>>,
    count: AtomicU64,
}

impl Keeper {
    pub fn new(tool: &'static str, device: String, store: Option<Arc<Seen>>) -> Self {
        Self {
            tool,
            device,
            store,
            count: AtomicU64::new(0),
        }
    }

    pub const fn keeps(&self) -> bool {
        self.store.is_some()
    }

    /// Add to the answer where this look is kept, and give its picture along. `app` is the
    /// program that showed it, or the tool itself.
    pub async fn answer(
        &self,
        mut answer: Value,
        mut look: Look,
        app: Option<String>,
    ) -> ActResult {
        let picture = look.picture.take().map(|picture| {
            let end = picture.mime.rsplit('/').next().unwrap_or("png");
            Attachment {
                name: format!("{}.{end}", self.tool),
                mime: picture.mime.clone(),
                bytes: picture.bytes.into(),
            }
        });
        if let Some(store) = &self.store {
            match self.keep(store, &look, app, picture.clone()).await {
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
        seen: &Seen,
        look: &Look,
        app: Option<String>,
        picture: Option<Attachment>,
    ) -> Result<(OriginalRef, Vec<SourceRef>, Vec<FileRef>), String> {
        let entries = seen.db.current(&seen.key);
        let entries = entries.map_err(|_| "cannot read the request")?;
        let from = crate::forget::screen_sources(&seen.key, &entries)?;
        let now = Wall.now();
        let count = self.count.fetch_add(1, Ordering::Relaxed);
        let id = format!("{}-{}-{}-{count}", self.tool, now.0, std::process::id());
        // The capture transaction gives the journal access to this picture.
        // Keep the bytes pinned until both the original and its holder commit.
        let (files, hold) = match picture {
            Some(picture) => {
                let stored = seen.store.files().put(vec![picture]).await;
                let (files, hold) = stored.map_err(|_| "the picture could not be stored")?;
                (files, Some(hold))
            }
            None => (vec![], None),
        };
        // A screen can hold a zero character, and PostgreSQL's text cannot.
        let words = |text: &str| text.replace('\0', "\u{fffd}");
        let original = Original {
            id: id.clone(),
            device: self.device.clone(),
            kind: Shown::Screen,
            span: Span::at(now),
            app: Some(app.unwrap_or_else(|| self.tool.into())),
            title: Some(words(&look.title)),
            address: Some(words(&look.address)).filter(|address| !address.is_empty()),
            text: words(&look.text),
            detail: None,
            files: files.clone(),
        };
        let kept = seen.store.put_browser(original, &seen.journal, &from);
        kept.await.map_err(|error| error.to_string())?;
        if let Some(hold) = hold {
            hold.commit();
        }
        Ok((OriginalRef::Capture { id }, from, files))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
