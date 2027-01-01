// SPDX-License-Identifier: AGPL-3.0-only
//! One connection to the app that holds the permissions: numbered requests out,
//! answers and news of the person in, one JSON object per line.
use psys_surface::{Error, Hands, Lost};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Map, Value, json};
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader},
    sync::{mpsc, oneshot, watch},
    time::{Instant, timeout},
};

/// The words both sides know. `wireVersion` in `Wire.swift` is the other half.
pub const VERSION: u64 = 1;

/// Longest wait for a look or an act.
pub const PATIENCE: Duration = Duration::from_secs(30);

/// Longest wait for the end of input that was told to stop.
pub const STOPPING: Duration = Duration::from_secs(5);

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
    pending: HashMap<u64, Pending>,
    /// Acts that nobody waits for and that the app has not ended yet.
    left: watch::Sender<Left>,
    /// The last news of the person. It goes along with every input, so that the
    /// app can tell whether this side has heard it.
    person: u64,
}

struct Pending {
    act: bool,
    answer: oneshot::Sender<Answer>,
}

#[derive(Default)]
struct Left {
    acts: HashSet<u64>,
    /// The app answers nothing more.
    closed: bool,
}

type Shared = Arc<Mutex<State>>;

fn lock(state: &Shared) -> MutexGuard<'_, State> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

pub struct Link {
    out: mpsc::UnboundedSender<String>,
    state: Shared,
}

/// A request that left. Dropped without an answer, it is forgotten here. An act
/// stops in the app as well, and [`Link::still`] waits for its end.
struct Waiting {
    id: u64,
    act: bool,
    answer: oneshot::Receiver<Answer>,
    out: mpsc::UnboundedSender<String>,
    state: Shared,
}

impl Waiting {
    /// Tell the app to send nothing more of this act.
    fn stop(&self) {
        let mut state = lock(&self.state);
        state.last += 1;
        let line = json!({"id": state.last, "ask": "stop", "of": self.id});
        // An app that is gone sends nothing more either.
        self.out.send(format!("{line}\n")).ok();
    }
}

impl Drop for Waiting {
    fn drop(&mut self) {
        {
            let mut state = lock(&self.state);
            if !self.act {
                state.pending.remove(&self.id);
                return;
            }
            if !state.pending.contains_key(&self.id) {
                return;
            }
            state.left.send_modify(|left| _ = left.acts.insert(self.id));
        }
        self.stop();
    }
}

fn read<T: DeserializeOwned>(answer: Result<Answer, oneshot::error::RecvError>) -> Result<T, Fail> {
    let answer = answer.map_err(|_| Fail::Lost)??;
    serde_json::from_value(answer)
        .map_err(|error| Fail::Garbled(format!("the app answered in other words: {error}")))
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

    fn send(&self, ask: &str, params: Value, act: bool) -> Result<Waiting, Fail> {
        let (sender, answer) = oneshot::channel();
        let pending = Pending {
            act,
            answer: sender,
        };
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
        state.pending.insert(id, pending);
        Ok(Waiting {
            id,
            act,
            answer,
            out: self.out.clone(),
            state: self.state.clone(),
        })
    }

    pub async fn ask<T: DeserializeOwned>(
        &self,
        ask: &str,
        params: Value,
        limit: Duration,
    ) -> Result<T, Fail> {
        let mut waiting = self.send(ask, params, false)?;
        let answer = timeout(limit, &mut waiting.answer).await;
        read(answer.map_err(|_| Fail::Late)?)
    }

    /// Ask for input. It stops in the app when `ended` turns true, when `limit`
    /// is over and when nobody waits for it any longer.
    pub async fn act<T: DeserializeOwned>(
        &self,
        ask: &str,
        params: Value,
        limit: Duration,
        ended: impl Fn() -> bool,
    ) -> Result<T, Fail> {
        let end = Instant::now() + limit;
        let mut waiting = self.send(ask, params, true)?;
        let mut stopped = false;
        loop {
            let look = Duration::from_millis(20).min(limit);
            if let Ok(answer) = timeout(look, &mut waiting.answer).await {
                return read(answer);
            }
            if Instant::now() >= end {
                return Err(Fail::Late);
            }
            if !stopped && ended() {
                stopped = true;
                waiting.stop();
            }
        }
    }

    /// Wait until the app has ended all input that nobody waits for any longer.
    /// `false` if it does not say so in time, or went away without saying it.
    pub async fn still(&self) -> bool {
        let mut left = lock(&self.state).left.subscribe();
        let over = left.wait_for(|left| left.closed || left.acts.is_empty());
        let over = timeout(STOPPING, over).await;
        over.is_ok_and(|left| left.is_ok_and(|left| left.acts.is_empty()))
    }

    pub fn closed(&self) -> bool {
        lock(&self.state).closed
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
        let mut state = lock(&state);
        state.left.send_if_modified(|left| left.acts.remove(&id));
        if let Some(pending) = state.pending.remove(&id) {
            // Nobody waits any longer when the caller has given up.
            pending.answer.send(answer).ok();
        }
    }
    let mut state = lock(&state);
    state.closed = true;
    let lost = std::mem::take(&mut state.pending);
    // What it was doing may go on, also if someone still waited for it.
    state.left.send_modify(|left| {
        let acts = lost.iter().filter(|(_, pending)| pending.act);
        left.acts.extend(acts.map(|(id, _)| id));
        left.closed = true;
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn an_act_past_its_limit_stops_in_the_app() {
        let (ours, app) = tokio::io::duplex(1 << 12);
        let (from, to) = tokio::io::split(ours);
        let link = Link::new(from, to, Hands::default());
        let limit = Duration::from_millis(60);
        let late = link.act::<Value>("act", json!({}), limit, || false).await;
        assert!(matches!(late, Err(Fail::Late)));
        let mut lines = BufReader::new(app).lines();
        let mut next = async || {
            let line = lines.next_line().await.unwrap().unwrap();
            serde_json::from_str::<Value>(&line).unwrap()
        };
        let act = next().await;
        let stop = next().await;
        assert_eq!((&stop["ask"], &stop["of"]), (&json!("stop"), &act["id"]));
    }

    #[tokio::test]
    async fn input_is_over_when_the_app_says_so_and_not_when_it_goes_away() {
        for answers in [true, false] {
            let (ours, app) = tokio::io::duplex(1 << 12);
            let (from, to) = tokio::io::split(ours);
            let link = Link::new(from, to, Hands::default());
            let limit = Duration::from_millis(30);
            let late = link.act::<Value>("act", json!({}), limit, || false).await;
            assert!(matches!(late, Err(Fail::Late)));
            let (_from, mut to) = tokio::io::split(app);
            if answers {
                to.write_all(b"{\"id\":1,\"ok\":null}\n").await.unwrap();
            } else {
                drop((_from, to));
            }
            assert_eq!(link.still().await, answers);
        }
    }

    #[tokio::test]
    async fn an_act_that_is_lost_with_the_app_may_go_on() {
        let (ours, app) = tokio::io::duplex(1 << 12);
        let (from, to) = tokio::io::split(ours);
        let link = Link::new(from, to, Hands::default());
        let act = link.act::<Value>("act", json!({}), PATIENCE, || false);
        let (lost, ()) = tokio::join!(act, async {
            tokio::time::sleep(Duration::from_millis(30)).await;
            drop(app);
        });
        assert!(matches!(lost, Err(Fail::Lost)));
        assert!(!link.still().await);
    }
}
