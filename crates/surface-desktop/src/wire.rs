// SPDX-License-Identifier: AGPL-3.0-only
//! One connection to the app that holds the permissions: numbered requests out,
//! answers and news of the person in, one JSON object per line.
use psys_surface::{Error, Hands, Lost};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Map, Value, json};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader},
    sync::{mpsc, oneshot},
    time::timeout,
};

/// The words both sides know. `wireVersion` in `Wire.swift` is the other half.
pub const VERSION: u64 = 1;

/// Longest wait for a look or an act.
pub const PATIENCE: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
enum Kind {
    Yielded,
    Gone,
    Hidden,
    Closed,
    Late,
    Covered,
    Refused,
    Unsupported,
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Deserialize)]
pub struct Refusal {
    kind: Kind,
    #[serde(default)]
    message: String,
    #[serde(default)]
    begun: bool,
}

/// Why a request has no result.
#[derive(Debug)]
pub enum Fail {
    Told(Refusal),
    /// The time ran out after the request had left.
    Late,
    /// The app went away after the request had left.
    Lost,
    /// The app was gone before, and nothing was sent.
    Closed,
    /// The answer is in words that this side does not know.
    Garbled(String),
}

impl Fail {
    /// For a request that changes nothing.
    pub fn of_reading(self) -> Error {
        match self {
            Self::Told(told) => told.into(),
            Self::Late => Error::Late,
            Self::Lost | Self::Closed => Error::Closed,
            Self::Garbled(why) => Error::Refused(why),
        }
    }

    /// For input, which may have arrived without an answer.
    pub fn of_acting(self) -> Error {
        match self {
            Self::Late => Error::Unknown("the app did not answer in time".into()),
            Self::Lost => Error::Unknown("the app went away".into()),
            Self::Garbled(why) => Error::Unknown(why),
            fail => fail.of_reading(),
        }
    }
}

impl From<Refusal> for Error {
    fn from(told: Refusal) -> Self {
        let Refusal {
            kind,
            message,
            begun,
        } = told;
        match kind {
            Kind::Yielded => Self::Yielded {
                why: Lost::Person,
                begun,
            },
            Kind::Gone => Self::Gone,
            Kind::Hidden => Self::Hidden,
            Kind::Closed => Self::Closed,
            Kind::Late => Self::Late,
            Kind::Covered => Self::Covered(message),
            Kind::Refused => Self::Refused(message),
            Kind::Unsupported => Self::Unsupported(message),
            Kind::Unknown => Self::Unknown(message),
        }
    }
}

type Answer = Result<Value, Fail>;

#[derive(Default)]
struct State {
    last: u64,
    closed: bool,
    pending: HashMap<u64, oneshot::Sender<Answer>>,
    /// The last news of the person. It goes along with every input, so that the
    /// app can tell whether this side has heard it.
    person: u64,
}

type Shared = Arc<Mutex<State>>;

fn lock(state: &Shared) -> MutexGuard<'_, State> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

pub struct Link {
    out: mpsc::UnboundedSender<String>,
    state: Shared,
}

/// Forgets an answer that nobody waits for any longer.
struct Waiting {
    id: u64,
    state: Shared,
}

impl Drop for Waiting {
    fn drop(&mut self) {
        lock(&self.state).pending.remove(&self.id);
    }
}

impl Link {
    pub fn new(
        from: impl AsyncRead + Send + Unpin + 'static,
        mut to: impl AsyncWrite + Send + Unpin + 'static,
        hands: Hands,
    ) -> Self {
        let (out, mut queue) = mpsc::unbounded_channel::<String>();
        let state = Shared::default();
        tokio::spawn(listen(from, state.clone(), hands));
        tokio::spawn(async move {
            while let Some(line) = queue.recv().await {
                if to.write_all(line.as_bytes()).await.is_err() || to.flush().await.is_err() {
                    return;
                }
            }
            // The app ends once it hears that nobody asks any more.
            to.shutdown().await.ok();
        });
        Self { out, state }
    }

    /// The last news of the person that has come in.
    pub fn person(&self) -> u64 {
        lock(&self.state).person
    }

    /// Says that the person took over, which this side heard elsewhere. The app
    /// stops the act under way, and that act brings the answer.
    pub fn stop(&self) {
        let mut state = lock(&self.state);
        state.last += 1;
        let line = json!({"id": state.last, "ask": "stop"});
        // An app that is gone sends nothing more either.
        self.out.send(format!("{line}\n")).ok();
    }

    pub async fn ask<T: DeserializeOwned>(
        &self,
        ask: &str,
        params: Value,
        limit: Duration,
    ) -> Result<T, Fail> {
        let (answer, receiver) = oneshot::channel();
        let waiting = {
            let mut state = lock(&self.state);
            if state.closed {
                return Err(Fail::Closed);
            }
            state.last += 1;
            let id = state.last;
            let mut request = match params {
                Value::Object(params) => params,
                _ => Map::new(),
            };
            request.insert("id".into(), id.into());
            request.insert("ask".into(), ask.into());
            let line = format!("{}\n", Value::Object(request));
            self.out.send(line).map_err(|_| Fail::Closed)?;
            state.pending.insert(id, answer);
            Waiting {
                id,
                state: self.state.clone(),
            }
        };
        let answer = timeout(limit, receiver).await;
        drop(waiting);
        let answer = answer.map_err(|_| Fail::Late)?.map_err(|_| Fail::Lost)??;
        serde_json::from_value(answer)
            .map_err(|error| Fail::Garbled(format!("the app answered in other words: {error}")))
    }

    /// The first question. Everything else depends on its answer.
    pub async fn greet(&self) -> Result<(), Error> {
        let hello: Value = self
            .ask("hello", json!({}), PATIENCE)
            .await
            .map_err(Fail::of_reading)?;
        match hello["version"].as_u64() {
            Some(VERSION) => Ok(()),
            version => Err(Error::Unsupported(format!(
                "an app with version {} of the connection, and this is {VERSION}",
                version.map_or_else(|| "no".into(), |version| version.to_string())
            ))),
        }
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Heard {
    Failed { id: u64, error: Refusal },
    // `ok` may be null, which is an answer too.
    Done { id: u64, ok: Value },
    News { event: String, count: u64 },
}

async fn listen(from: impl AsyncRead + Unpin, state: Shared, hands: Hands) {
    let mut from = BufReader::new(from);
    let mut line = Vec::new();
    while matches!(from.read_until(b'\n', &mut line).await, Ok(1..)) {
        let heard = serde_json::from_slice::<Heard>(&line);
        line.clear();
        let (id, answer) = match heard {
            Ok(Heard::Done { id, ok }) => (id, Ok(ok)),
            Ok(Heard::Failed { id, error }) => (id, Err(Fail::Told(error))),
            Ok(Heard::News { event, count }) => {
                if event == "person" {
                    // The lease ends first. Whoever sees the new count has none.
                    hands.person();
                    lock(&state).person = count;
                }
                continue;
            }
            Err(_) => continue,
        };
        if let Some(pending) = lock(&state).pending.remove(&id) {
            // Nobody waits any longer when the caller has given up.
            pending.send(answer).ok();
        }
    }
    let mut state = lock(&state);
    state.closed = true;
    state.pending.clear();
}
