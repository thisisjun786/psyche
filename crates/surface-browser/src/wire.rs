// SPDX-License-Identifier: AGPL-3.0-only
//! One DevTools connection: numbered commands out, answers and the few events that matter in.
use crate::dial::Socket;
use futures_util::{SinkExt, StreamExt, stream::SplitStream};
use psys_surface::{Dialog, Error};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};
use tokio::{
    sync::{mpsc, oneshot, watch},
    time::sleep,
};
use tokio_tungstenite::tungstenite::Message;

/// Longest wait for one answer.
pub const PATIENCE: Duration = Duration::from_secs(30);

/// Why a command has no result.
#[derive(Clone, Debug)]
pub enum Fail {
    /// The browser answered with an error, so nothing was done.
    Refused {
        code: i64,
        message: String,
    },
    Unsupported(String),
    Dialog(Dialog),
    Late,
    /// The connection or the page went away after the command had left.
    Lost,
    /// It was gone before, and nothing was sent.
    Closed,
}

impl From<Fail> for Error {
    fn from(fail: Fail) -> Self {
        match fail {
            Fail::Refused { message, .. } => Self::Refused(message),
            Fail::Unsupported(method) => Self::Unsupported(method),
            Fail::Dialog(dialog) => Self::Dialog(dialog),
            Fail::Late => Self::Late,
            Fail::Lost | Fail::Closed => Self::Closed,
        }
    }
}

/// What the events say about one attached page.
#[derive(Clone, Debug, Default)]
pub struct Condition {
    pub dialog: Option<Dialog>,
    /// Dialogs that were closed so far.
    pub closed: u64,
    pub gone: bool,
}

type Answer = Result<Value, Fail>;

struct Pending {
    session: Option<String>,
    method: &'static str,
    answer: oneshot::Sender<Answer>,
}

#[derive(Default)]
struct State {
    last: u64,
    closed: bool,
    pending: HashMap<u64, Pending>,
    pages: HashMap<String, watch::Sender<Condition>>,
}

type Shared = Arc<Mutex<State>>;

fn lock(state: &Shared) -> MutexGuard<'_, State> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

pub struct Wire {
    out: mpsc::UnboundedSender<Message>,
    state: Shared,
}

/// An answer on its way. Dropping it forgets the answer and not the command.
pub struct Reply {
    id: u64,
    state: Shared,
    answer: oneshot::Receiver<Answer>,
}

impl Drop for Reply {
    fn drop(&mut self) {
        lock(&self.state).pending.remove(&self.id);
    }
}

impl Reply {
    /// Wait for the answer. With a `page`, a dialog that opens there ends the
    /// wait, since the page answers nothing until the dialog is closed.
    pub async fn get(mut self, page: Option<&watch::Receiver<Condition>>) -> Answer {
        let blocked = async {
            if let Some(page) = page
                && let Ok(now) = page.clone().wait_for(|page| page.dialog.is_some()).await
                && let Some(dialog) = now.dialog.clone()
            {
                return dialog;
            }
            std::future::pending().await
        };
        tokio::select! {
            biased;
            answer = &mut self.answer => answer.unwrap_or(Err(Fail::Lost)),
            dialog = blocked => Err(Fail::Dialog(dialog)),
            () = sleep(PATIENCE) => Err(Fail::Late),
        }
    }
}

impl Wire {
    pub fn new(socket: Socket) -> Self {
        let (mut sink, stream) = socket.split();
        let (out, mut queue) = mpsc::unbounded_channel::<Message>();
        let state = Shared::default();
        tokio::spawn(listen(stream, state.clone()));
        tokio::spawn(async move {
            while let Some(message) = queue.recv().await {
                if sink.send(message).await.is_err() {
                    return;
                }
            }
            // The listener then hears the end of the stream.
            sink.close().await.ok();
        });
        Self { out, state }
    }

    /// Commands leave in the order of these calls, before any answer is awaited.
    pub fn send(
        &self,
        session: Option<&str>,
        method: &'static str,
        params: Value,
    ) -> Result<Reply, Fail> {
        let (answer, receiver) = oneshot::channel();
        let mut state = lock(&self.state);
        if state.closed || session.is_some_and(|session| !state.pages.contains_key(session)) {
            return Err(Fail::Closed);
        }
        state.last += 1;
        let id = state.last;
        let mut command = json!({"id": id, "method": method, "params": params});
        if let Some(session) = session {
            command["sessionId"] = session.into();
        }
        self.out
            .send(Message::text(command.to_string()))
            .map_err(|_| Fail::Closed)?;
        state.pending.insert(
            id,
            Pending {
                session: session.map(Into::into),
                method,
                answer,
            },
        );
        drop(state);
        Ok(Reply {
            id,
            state: self.state.clone(),
            answer: receiver,
        })
    }

    pub async fn ask(&self, method: &'static str, params: Value) -> Answer {
        self.send(None, method, params)?.get(None).await
    }

    pub fn attach(&self, session: &str) -> watch::Receiver<Condition> {
        let (sender, receiver) = watch::channel(Condition::default());
        lock(&self.state).pages.insert(session.into(), sender);
        receiver
    }

    pub fn detach(&self, session: &str) {
        // The browser may be gone already, and then there is nothing to leave.
        self.send(
            None,
            "Target.detachFromTarget",
            json!({"sessionId": session}),
        )
        .ok();
        lock(&self.state).end(session);
    }
}

impl State {
    fn end(&mut self, session: &str) {
        if let Some(page) = self.pages.remove(session) {
            page.send_modify(|page| page.gone = true);
        }
        self.pending
            .retain(|_, pending| pending.session.as_deref() != Some(session));
    }

    fn hear(&mut self, mut message: Value) {
        if let Some(id) = message["id"].as_u64() {
            if let Some(pending) = self.pending.remove(&id) {
                let answer = match message.get("error") {
                    Some(error) => Err(refusal(pending.method, error)),
                    None => Ok(message["result"].take()),
                };
                // Nobody waits any longer when the caller has given up.
                pending.answer.send(answer).ok();
            }
            return;
        }
        let session = message["sessionId"].as_str().unwrap_or_default().to_owned();
        let params = &message["params"];
        match message["method"].as_str().unwrap_or_default() {
            "Page.javascriptDialogOpening" => {
                let dialog = Dialog {
                    kind: text(&params["type"]),
                    message: text(&params["message"]),
                };
                if let Some(page) = self.pages.get(&session) {
                    page.send_modify(|page| page.dialog = Some(dialog));
                }
            }
            "Page.javascriptDialogClosed" => {
                if let Some(page) = self.pages.get(&session) {
                    page.send_modify(|page| {
                        page.dialog = None;
                        page.closed += 1;
                    });
                }
            }
            "Inspector.targetCrashed" => self.end(&session),
            "Target.detachedFromTarget" => self.end(&text(&params["sessionId"])),
            _ => {}
        }
    }
}

pub fn text(value: &Value) -> String {
    value.as_str().unwrap_or_default().into()
}

fn refusal(method: &str, error: &Value) -> Fail {
    let code = error["code"].as_i64().unwrap_or_default();
    let message = text(&error["message"]);
    // Light browsers do not all use the code for a method they do not know.
    if code == -32601
        || matches!(
            &*message,
            "UnknownMethod" | "UnknownDomain" | "NotImplemented"
        )
    {
        Fail::Unsupported(method.into())
    } else {
        Fail::Refused { code, message }
    }
}

async fn listen(mut stream: SplitStream<Socket>, state: Shared) {
    while let Some(Ok(message)) = stream.next().await {
        let Ok(message) = message.to_text() else {
            continue;
        };
        // A document tree nests deeper than the reader allows by default.
        let mut reader = serde_json::Deserializer::from_str(message);
        reader.disable_recursion_limit();
        if let Ok(message) = Value::deserialize(&mut reader) {
            lock(&state).hear(message);
        }
    }
    let mut state = lock(&state);
    state.closed = true;
    state.pending.clear();
    for (_, page) in state.pages.drain() {
        page.send_modify(|page| page.gone = true);
    }
}
