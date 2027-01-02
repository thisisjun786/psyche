// SPDX-License-Identifier: AGPL-3.0-only
//! A machine that works for a hub. It opens every connection itself, keeps
//! working while the hub is away and delivers what it has when the hub is back.
use crate::{
    key::{Digest, Secret, Token, fresh_id},
    ledger::{BoxFuture, Error, Refusal},
    pass::Pass,
    records::*,
    spool::{Identity, Left, Spool},
};
use serde_json::{Value, json};
use std::{collections::HashMap, sync::Arc, time::Duration};
use tokio::{
    sync::{Notify, watch},
    task::JoinSet,
    time::{Instant, sleep, sleep_until, timeout},
};

/// The node and its key, for one request.
#[derive(Clone, Debug)]
pub struct Auth {
    node: String,
    key: Secret,
}

impl Auth {
    #[must_use]
    pub fn new(node: &str, key: &str) -> Self {
        Self {
            node: node.into(),
            key: Secret::from_text(key),
        }
    }

    pub(crate) fn proof(&self) -> Proof {
        Proof {
            node: self.node.clone(),
            key: self.key.digest(),
        }
    }

    pub(crate) fn reveal(&self) -> String {
        format!("{}.{}", self.node, self.key.reveal())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum LinkError {
    /// Nobody knows whether the hub received the request.
    #[error("the hub cannot be reached: {0}")]
    Away(String),
    #[error(transparent)]
    Refused(Refusal),
}

/// The way to the hub. Every request may be repeated.
pub trait Link: Send + Sync {
    /// Returns the node's ID.
    fn enroll(&self, enroll: Enroll) -> BoxFuture<'_, Result<String, LinkError>>;
    fn rotate(&self, auth: Auth, key: Digest) -> BoxFuture<'_, Result<(), LinkError>>;
    fn poll(&self, auth: Auth, poll: Poll) -> BoxFuture<'_, Result<Orders, LinkError>>;
    /// Repeat the same attempt ID only when retrying the same request.
    fn begin(
        &self,
        auth: Auth,
        job: String,
        epoch: u64,
        act: String,
        attempt: String,
    ) -> BoxFuture<'_, Result<(), LinkError>>;
    fn report(
        &self,
        auth: Auth,
        reports: Vec<Report>,
    ) -> BoxFuture<'_, Result<Vec<Ack>, LinkError>>;
}

/// How a run ended. The runner answers for everything that the run started.
#[derive(Clone, Debug, PartialEq)]
pub enum Ended {
    /// There is a result, and nothing of the run is left.
    Finished { ok: bool, result: Value },
    /// There is no result, and nothing of the run is left.
    Terminated(Exit),
    /// Something may still be running, or nobody here can tell. The worker
    /// writes the reason down and asks [`Runner::recover`] again until this is
    /// settled or a person says that nothing is left, with [`Decision::Ended`]
    /// at the hub or [`crate::spool::check`] here. The run keeps its slot until
    /// then.
    Unconfirmed(String),
}

/// What the worker can do. The product writes this.
pub trait Runner: Send + Sync {
    /// Do the work. When [`Task::stopping`] completes, end everything first
    /// and then return.
    fn run(&self, task: Task) -> BoxFuture<'static, Ended>;
    /// The run was cut off, for example because the worker was killed. End
    /// what is left of it. Never start the work again: that is for the hub to
    /// decide.
    fn recover(&self, left: Left) -> BoxFuture<'static, Ended>;
}

/// One run, as the runner sees it.
#[derive(Clone)]
pub struct Task {
    pub job: String,
    pub epoch: u64,
    pub payload: Value,
    shared: Arc<Shared>,
    stop: watch::Receiver<bool>,
}

struct Shared {
    spool: Spool,
    link: Arc<dyn Link>,
    /// There is something to deliver.
    filled: Notify,
    /// A person settled a run that the runner could not.
    checked: Notify,
    /// The worker is about to return and waits for no person any more.
    leaving: watch::Sender<bool>,
    pace: Pace,
}

/// How often a worker asks and how long it waits after a failure.
#[derive(Clone, Debug)]
pub struct Pace {
    /// How long the hub may hold a poll. Keep it well below the hub's lease,
    /// because the lease is renewed by each new poll.
    pub poll: Duration,
    /// The first pause after a failure. It doubles up to `patience`.
    pub pause: Duration,
    pub patience: Duration,
}

impl Default for Pace {
    fn default() -> Self {
        Self {
            poll: Duration::from_secs(15),
            pause: Duration::from_millis(500),
            patience: Duration::from_secs(15),
        }
    }
}

impl Shared {
    /// Read for each request, so that a new key is used at once everywhere.
    fn auth(&self) -> Result<Auth, LinkError> {
        let who = self.spool.identity().map_err(local)?;
        let who = who.ok_or(LinkError::Refused(Refusal::Key))?;
        Ok(Auth {
            node: who.node,
            key: who.key,
        })
    }

    fn push(&self, job: &str, epoch: u64, body: &Body) -> Result<(), Error> {
        // After the end of a run there is nothing left to tell.
        if self.spool.push(job, epoch, body)? {
            self.filled.notify_one();
        }
        Ok(())
    }
}

/// A failure of this machine's disk. Asking again later is all that helps.
fn local(error: Error) -> LinkError {
    LinkError::Away(error.to_string())
}

impl Task {
    /// Tell the hub how far the work is. It arrives once and in order, also if
    /// the hub is away now.
    ///
    /// # Errors
    /// Fails if the report is too large or the spool cannot be written.
    pub fn progress(&self, body: Value) -> Result<(), Error> {
        self.shared
            .push(&self.job, self.epoch, &Body::Progress(body))
    }

    /// A word that shows a service beside the hub that its bearer belongs to
    /// this run. See [`crate::hub::Hub::bearer`]. Give it to the work, but keep
    /// it out of files and reports.
    ///
    /// # Errors
    /// Fails if the spool cannot be read.
    pub fn pass(&self) -> Result<String, Error> {
        let none = || Error::Store("this machine has no key".into());
        let who = self.shared.spool.identity()?.ok_or_else(none)?;
        Pass::seal(&who.key.digest(), &who.node, &self.job, self.epoch).ok_or_else(none)
    }

    /// Write down what [`Runner::recover`] needs, before starting anything.
    ///
    /// # Errors
    /// Fails if the spool cannot be written. Do not start anything then.
    pub fn trace(&self, trace: &Value) -> Result<(), Error> {
        self.shared.spool.trace(&self.job, self.epoch, trace)
    }

    /// Ask the hub before an act outside, such as a message or a payment. The
    /// act may start only after `Ok`. While the hub is away this waits.
    /// A lost reply is retried within this call. Two calls for the same act
    /// compete for one grant, even on clones of the same task.
    ///
    /// # Errors
    /// Fails if this run no longer holds the job, the job is stopping, or an
    /// earlier call may have done the same act.
    pub async fn begin(&self, act: &str) -> Result<(), Refusal> {
        let mut attempt = String::new();
        let mut pause = self.shared.pace.pause;
        loop {
            if *self.stop.borrow() {
                return Err(Refusal::Stopping);
            }
            // What became of an earlier try must reach the hub first. It would
            // otherwise arrive late and be taken for the outcome of this one.
            if !matches!(self.shared.spool.told(&self.job, self.epoch, act), Ok(true)) {
                tokio::select! {
                    () = sleep(Duration::from_millis(20)) => continue,
                    () = self.stopping() => return Err(Refusal::Stopping),
                }
            }
            let asked = async {
                let auth = self.shared.auth()?;
                // Keep this call's ID across lost answers and key changes.
                if attempt.is_empty() {
                    attempt = fresh_id("act").map_err(local)?;
                }
                self.shared
                    .link
                    .begin(
                        auth,
                        self.job.clone(),
                        self.epoch,
                        act.into(),
                        attempt.clone(),
                    )
                    .await
            };
            match asked.await {
                Ok(()) if *self.stop.borrow() => return Err(Refusal::Stopping),
                Ok(()) => return Ok(()),
                // The key may have changed while the request was under way.
                Err(LinkError::Refused(Refusal::Key) | LinkError::Away(_)) => {}
                Err(LinkError::Refused(refusal)) => return Err(refusal),
            }
            tokio::select! {
                () = sleep(pause) => {}
                () = self.stopping() => return Err(Refusal::Stopping),
            }
            pause = (pause * 2).min(self.shared.pace.patience);
        }
    }

    /// Say what became of an act. `done: false` means that it is certain that
    /// nothing happened. Without this the act counts as possibly done.
    ///
    /// # Errors
    /// Fails if the spool cannot be written.
    pub fn acted(&self, act: &str, done: bool) -> Result<(), Error> {
        let name = act.into();
        self.shared
            .push(&self.job, self.epoch, &Body::Act { name, done })
    }

    /// Completes when the run has to end.
    pub async fn stopping(&self) {
        let mut stop = self.stop.clone();
        // A worker that is gone has nobody left to run for.
        let _ = stop.wait_for(|stop| *stop).await;
    }
}

/// Why a worker returned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Quit {
    /// The person ended it. Its runs have ended and their reports are in the
    /// spool, if not at the hub. A run that the runner could not confirm as
    /// ended stays in the spool, and the next worker looks again.
    Asked,
    /// The hub no longer accepts this machine. Its runs have ended, with the
    /// same exception.
    Removed(Refusal),
}

pub struct Worker {
    shared: Arc<Shared>,
    runner: Arc<dyn Runner>,
    slots: usize,
}

/// Join a hub with a one-time token and remember it in the spool.
///
/// # Errors
/// Fails if the hub cannot be reached or refuses the token. The same token may
/// be tried again after an outage. Until it succeeds, the machine stays a
/// member of the hub it had joined before.
pub async fn join(
    spool: &Spool,
    link: &dyn Link,
    hub: &str,
    token: &Token,
    name: &str,
) -> Result<Identity, LinkError> {
    // The key is on disk before the hub learns of it. If the answer gets lost,
    // the next try shows the same key and gets the same node.
    let key = spool.joining(hub, &token.invite).map_err(local)?;
    let node = link
        .enroll(Enroll {
            invite: token.invite.clone(),
            secret: token.secret.clone(),
            key: key.digest(),
            name: name.into(),
            facts: crate::hub::facts(),
        })
        .await?;
    let who = Identity {
        hub: hub.into(),
        node,
        key,
        next: None,
        pin: token.pin.clone(),
    };
    spool.enter(&who).map_err(local)?;
    Ok(who)
}

type Run = (String, u64);

impl Worker {
    /// `slots` is how many jobs may run at once.
    #[must_use]
    pub fn new(
        spool: Spool,
        link: Arc<dyn Link>,
        runner: Arc<dyn Runner>,
        slots: usize,
        pace: Pace,
    ) -> Self {
        Self {
            shared: Arc::new(Shared {
                spool,
                link,
                filled: Notify::new(),
                checked: Notify::new(),
                leaving: watch::Sender::new(false),
                pace,
            }),
            runner,
            slots,
        }
    }

    /// Work until `quit` turns true or the hub removes this machine.
    ///
    /// # Errors
    /// Fails only if the spool cannot be read at the start.
    pub async fn work(self, mut quit: watch::Receiver<bool>) -> Result<Quit, Error> {
        let mut running: HashMap<Run, watch::Sender<bool>> = HashMap::new();
        let mut runs = JoinSet::new();
        let mut strays = JoinSet::new();
        if !clear(&self.shared, &*self.runner).await {
            // It can take a person to end it. New work does not wait for that.
            let (shared, runner) = (self.shared.clone(), self.runner.clone());
            strays.spawn(async move {
                let mut pause = shared.pace.pause;
                while !clear(&shared, &*runner).await {
                    sleep(pause).await;
                    pause = (pause * 2).min(shared.pace.patience);
                }
            });
        }
        for left in self.shared.spool.held()? {
            if !left.ended {
                let run = (left.job.clone(), left.epoch);
                let (stop, _) = watch::channel(true);
                running.insert(run.clone(), stop);
                let (shared, runner) = (self.shared.clone(), self.runner.clone());
                runs.spawn(async move {
                    recover(&shared, &*runner, &run).await;
                    run
                });
            }
        }
        let mut deliveries = JoinSet::new();
        deliveries.spawn(deliver(self.shared.clone()));

        let mut pause = self.shared.pace.pause;
        let mut after = Instant::now();
        let why = loop {
            let room = self.slots.saturating_sub(running.len());
            let answer = async {
                sleep_until(after).await;
                self.ask(&running, room).await
            };
            let answer = tokio::select! {
                biased;
                _ = quit.wait_for(|quit| *quit) => break Quit::Asked,
                // A free slot changes the question. The hub sends again what
                // it had answered to the one given up here.
                Some(done) = runs.join_next() => {
                    if let Ok(run) = done {
                        running.remove(&run);
                    }
                    continue;
                }
                answer = answer => answer,
            };
            match answer {
                Ok(orders) => {
                    pause = self.shared.pace.pause;
                    for (job, epoch) in &orders.ended {
                        // If the disk refuses, the hub says it again.
                        if self.shared.spool.checked(job, *epoch).is_ok() {
                            self.shared.checked.notify_waiters();
                        } else {
                            after = Instant::now() + pause;
                        }
                    }
                    for run in &orders.stops {
                        if let Some(stop) = running.get(run) {
                            stop.send_replace(true);
                            continue;
                        }
                        // Unknown here too, so its offer got lost with an
                        // earlier poll. The hub makes no new one for a
                        // stopping job. Write it down and report its end.
                        let offer = Offer {
                            job: run.0.clone(),
                            epoch: run.1,
                            payload: Value::Null,
                        };
                        if matches!(self.shared.spool.take(&offer), Ok(true)) {
                            running.insert(run.clone(), watch::channel(true).0);
                            let (shared, run) = (self.shared.clone(), run.clone());
                            runs.spawn(async move {
                                let exit = Exit::note("it never arrived");
                                finish(&shared, &run, Ended::Terminated(exit)).await;
                                run
                            });
                        }
                    }
                    for offer in orders.offers {
                        // Without a record on disk the run must not start. The
                        // hub offers it again.
                        let run = (offer.job.clone(), offer.epoch);
                        if running.contains_key(&run)
                            || !matches!(self.shared.spool.take(&offer), Ok(true))
                        {
                            continue;
                        }
                        let (stop, stopped) = watch::channel(false);
                        running.insert(run.clone(), stop);
                        let task = Task {
                            job: offer.job,
                            epoch: offer.epoch,
                            payload: offer.payload,
                            shared: self.shared.clone(),
                            stop: stopped,
                        };
                        let runner = self.runner.clone();
                        runs.spawn(async move {
                            drive(runner, task).await;
                            run
                        });
                    }
                }
                Err(LinkError::Refused(refusal @ (Refusal::Key | Refusal::Revoked))) => {
                    break Quit::Removed(refusal);
                }
                Err(_) => {
                    after = Instant::now() + pause;
                    pause = (pause * 2).min(self.shared.pace.patience);
                }
            }
        };

        for stop in running.values() {
            stop.send_replace(true);
        }
        self.shared.leaving.send_replace(true);
        while runs.join_next().await.is_some() {}
        deliveries.shutdown().await;
        if why == Quit::Asked {
            // The spool keeps whatever does not get through now.
            let _ = timeout(Duration::from_secs(5), async {
                while let Ok(true) = send(&self.shared).await {}
            })
            .await;
        }
        Ok(why)
    }

    async fn ask(
        &self,
        running: &HashMap<Run, watch::Sender<bool>>,
        room: usize,
    ) -> Result<Orders, LinkError> {
        self.settle_key().await?;
        let held = self.shared.spool.held().map_err(local)?;
        let held = held
            .into_iter()
            .map(|left| {
                let run = (left.job, left.epoch);
                let stopping = running.get(&run).is_none_or(|stop| *stop.borrow());
                // Nobody has to look any more once it ended or was checked.
                let open = !left.ended && !left.checked;
                Held {
                    ending: left.ended || stopping,
                    unconfirmed: left.unconfirmed.filter(|_| open),
                    job: run.0,
                    epoch: run.1,
                }
            })
            .collect();
        let poll = Poll {
            version: Some(env!("CARGO_PKG_VERSION").into()),
            held,
            room,
            wait: self.shared.pace.poll.as_millis() as u64,
        };
        let orders = self.shared.link.poll(self.shared.auth()?, poll).await?;
        if orders.rotate {
            let mut who = self.identity()?;
            who.next = Some(Secret::fresh().map_err(local)?);
            self.shared.spool.identify(&who).map_err(local)?;
            // What else the hub said still counts. The next round sends the key.
        }
        Ok(orders)
    }

    fn identity(&self) -> Result<Identity, LinkError> {
        let who = self.shared.spool.identity().map_err(local)?;
        who.ok_or(LinkError::Refused(Refusal::Key))
    }

    /// Finish a change of the key. The new one was on disk before the hub
    /// heard of it, so a lost answer or a restart loses neither.
    async fn settle_key(&self) -> Result<(), LinkError> {
        let mut who = self.identity()?;
        let Some(next) = who.next.take() else {
            return Ok(());
        };
        let auth = self.shared.auth()?;
        match self.shared.link.rotate(auth, next.digest()).await {
            // A refused old key means that the hub has the new one already. If
            // it does not, the next poll is refused and the worker ends.
            Ok(()) | Err(LinkError::Refused(Refusal::Key)) => {}
            Err(error) => return Err(error),
        }
        who.key = next;
        self.shared.spool.identify(&who).map_err(local)
    }
}

/// Run one job to its confirmed end, even if the runner panics.
async fn drive(runner: Arc<dyn Runner>, task: Task) {
    let shared = task.shared.clone();
    let run = (task.job.clone(), task.epoch);
    let started = runner.clone();
    let ended = tokio::spawn(async move { started.run(task).await }).await;
    let confirmed = match ended {
        Ok(ended) => finish(&shared, &run, ended).await,
        Err(_) => false,
    };
    if !confirmed {
        recover(&shared, &*runner, &run).await;
    }
}

/// End what is left from the time with another hub. False if something may
/// still be running.
async fn clear(shared: &Shared, runner: &dyn Runner) -> bool {
    let Ok(strays) = shared.spool.strays() else {
        return false;
    };
    let mut ended = true;
    for stray in strays {
        if stray.checked {
            continue;
        }
        if let Ended::Unconfirmed(why) = runner.recover(stray.clone()).await {
            ended = false;
            let _ = shared.spool.doubt(&stray, true, &why);
        }
    }
    ended && shared.spool.cleared().is_ok()
}

/// Ask the runner until the run has ended for certain or a person says so. It
/// gives up only when the worker leaves, and the spool keeps the run.
async fn recover(shared: &Shared, runner: &dyn Runner, run: &Run) {
    let mut pause = shared.pace.pause;
    let mut leaving = shared.leaving.subscribe();
    let mut told = false;
    loop {
        let checked = shared.checked.notified();
        tokio::pin!(checked);
        checked.as_mut().enable();
        // Read again, because the runner may have written a trace since.
        let left = shared.spool.held().ok().and_then(|held| {
            held.into_iter()
                .find(|left| (&left.job, left.epoch) == (&run.0, run.1))
        });
        if let Some(left) = left {
            let ended = left.ended || {
                let ended = if left.checked {
                    Ended::Terminated(Exit::note("a person found that nothing of it is left"))
                } else {
                    runner.recover(left.clone()).await
                };
                if let Ended::Unconfirmed(why) = &ended {
                    // Before the report, which must not say more than the disk.
                    let _ = shared.spool.doubt(&left, false, why);
                    if !std::mem::replace(&mut told, true) {
                        let body = Body::Progress(json!({"unconfirmed": why}));
                        let _ = shared.push(&run.0, run.1, &body);
                    }
                }
                finish(shared, run, ended).await
            };
            if ended {
                return;
            }
        }
        tokio::select! {
            () = sleep(pause) => {}
            () = &mut checked => {}
            _ = leaving.wait_for(|leaving| *leaving) => return,
        }
        pause = (pause * 2).min(shared.pace.patience);
    }
}

/// Put the end of a run into the spool. False if it has not ended for certain.
async fn finish(shared: &Shared, run: &Run, ended: Ended) -> bool {
    let body = match ended {
        Ended::Finished { ok, result } => Body::Finished { ok, result },
        Ended::Terminated(exit) => Body::Terminated { exit },
        Ended::Unconfirmed(_) => return false,
    };
    // A full disk must not lose the result. Wait for room.
    while shared.push(&run.0, run.1, &body).is_err() {
        sleep(shared.pace.patience).await;
    }
    true
}

/// Send one batch. False if there was nothing to send.
async fn send(shared: &Shared) -> Result<bool, LinkError> {
    let reports = shared.spool.outbox().map_err(local)?;
    if reports.is_empty() {
        return Ok(false);
    }
    let acks = shared.link.report(shared.auth()?, reports.clone()).await?;
    if acks.len() != reports.len() {
        return Err(LinkError::Away("the hub's answer is incomplete".into()));
    }
    // Every answer ends the report: it was recorded, it had been, or the job
    // has moved on and the hub kept what it needs.
    for report in &reports {
        shared.spool.confirmed(report).map_err(local)?;
    }
    Ok(true)
}

async fn deliver(shared: Arc<Shared>) {
    let mut pause = shared.pace.pause;
    loop {
        match send(&shared).await {
            Ok(true) => pause = shared.pace.pause,
            Ok(false) => shared.filled.notified().await,
            // The main loop finds out by itself when the machine was removed.
            Err(_) => {
                sleep(pause).await;
                pause = (pause * 2).min(shared.pace.patience);
            }
        }
    }
}
