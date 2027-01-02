// SPDX-License-Identifier: AGPL-3.0-only
//! Short runs with no session or outward actions. Only usage and the outcome survive.

mod looks;
mod priority;
mod stream;

use super::line::{Errand, Line, Place, Rank};
use crate::drive::receipts::{ClaimLog, Outlet};
use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use priority::{Admission, Priority};
use psys_loop::{Do, Event, ModelError as Failure, Run};
use psys_outlets::{
    BoxFuture, Cancel, Json,
    commit::{Claim, Commit, Step},
    model::*,
    outlets::SourceRef,
    run::*,
    store::Files,
    usage::MeasuredModel,
};
use tokio::time::{Instant, sleep};

pub struct PrivateHost {
    model: Arc<dyn Model>,
    max_output: u32,
    priority: Arc<Priority>,
    sources: Option<(Arc<dyn Commit>, Vec<SourceRef>)>,
    recording: Option<(Arc<dyn MeasuredModel>, Arc<dyn Outlet>)>,
    routes: BTreeMap<CallKind, Route>,
    /// By the name a run has for its model, with the name that goes out.
    own: BTreeMap<String, (String, Route)>,
    log: Option<ClaimLog>,
    queue: Option<Queue>,
    /// Set in the line once the person needs the place of this step.
    place: Option<Cancel>,
    files: Option<Arc<dyn Files>>,
}

/// Where a worker of this host waits for its turn.
#[derive(Clone)]
struct Queue {
    line: Line,
    rank: Rank,
    who: String,
    /// The place it waited for, until its next step takes it.
    kept: Arc<Mutex<Option<Place>>>,
}

/// `source` stays unbound, so each claim can observe it afresh.
#[derive(Clone)]
struct Route {
    model: Arc<dyn Model>,
    source: Arc<dyn MeasuredModel>,
}

impl Queue {
    fn errand(&self, model: &str) -> Errand {
        Errand {
            rank: self.rank,
            who: self.who.clone(),
            model: model.into(),
        }
    }

    fn kept(&self) -> std::sync::MutexGuard<'_, Option<Place>> {
        self.kept.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl PrivateHost {
    pub fn new(model: Arc<dyn Model>, max_output: u32) -> Self {
        Self {
            model,
            max_output,
            priority: Arc::default(),
            sources: None,
            recording: None,
            routes: BTreeMap::new(),
            own: BTreeMap::new(),
            log: None,
            queue: None,
            place: None,
            files: None,
        }
    }

    /// Where the files that a run names are kept. Without it, or if one is gone, the model is
    /// told so in their place.
    #[must_use]
    pub fn with_files(mut self, files: Arc<dyn Files>) -> Self {
        self.files = Some(files);
        self
    }

    /// Accepted for callers. These values change nothing while automatic
    /// masking is off by default.
    pub fn with_hidden(self, _hidden: Vec<String>) -> Self {
        self
    }

    /// Opt into per-attempt receipts when this host runs under a driver.
    /// Direct private requests have no engine claim and use the original model.
    pub fn recording(
        model: Arc<dyn MeasuredModel>,
        max_output: u32,
        outlet: Arc<dyn Outlet>,
    ) -> Self {
        let mut host = Self::new(model.clone(), max_output);
        host.recording = Some((model, outlet));
        host
    }

    /// Send runs of this kind over their own connection. They keep this
    /// host's priority, sources and receipts.
    pub fn with_route(mut self, call: CallKind, source: Arc<dyn MeasuredModel>) -> Self {
        let model: Arc<dyn Model> = source.clone();
        self.routes.insert(call, Route { model, source });
        self
    }

    /// Send runs that name this model over a connection of its own, whatever their kind. There
    /// the model goes by the name `known`.
    #[must_use]
    pub fn with_model(mut self, name: &str, known: &str, source: Arc<dyn MeasuredModel>) -> Self {
        let model: Arc<dyn Model> = source.clone();
        let route = Route { model, source };
        self.own.insert(name.into(), (known.into(), route));
        self
    }

    /// Ask only when it is this worker's turn. `who` names it among those of its rank. A driver
    /// then claims no step before there is a place for it, so waiting uses up no attempt.
    #[must_use]
    pub fn in_line(mut self, line: Line, rank: Rank, who: &str) -> Self {
        self.queue = Some(Queue {
            line,
            rank,
            who: who.into(),
            kept: Arc::default(),
        });
        self
    }

    /// Whether its steps wait in a [`Line`].
    #[must_use]
    pub fn lines_up(&self) -> bool {
        self.queue.is_some()
    }

    /// Waits until a step may ask `model`. The place is kept for the next step.
    pub async fn turn(&self, model: &str) {
        if let Some(queue) = &self.queue {
            let place = queue.line.enter(queue.errand(model)).await;
            *queue.kept() = Some(place);
        }
    }

    /// Gives back a place that no step took.
    pub fn let_go(&self) {
        drop(self.queue.as_ref().and_then(|queue| queue.kept().take()));
    }

    /// Whether the provider of `model` asked for time that is not over.
    #[must_use]
    pub fn resting(&self, model: &str) -> bool {
        (self.queue.as_ref()).is_some_and(|queue| queue.line.resting(model))
    }

    /// The place for a step. An error means that it is not this worker's turn.
    pub(crate) fn admit(&self, model: &str) -> Result<Option<Place>, ()> {
        let Some(queue) = &self.queue else {
            return Ok(None);
        };
        let kept = queue.kept().take();
        // It was given for the model of an earlier scan. The next step can want another one.
        let place = kept.filter(|place| !place.cancel.is_cancelled() && !self.resting(model));
        let place = place.or_else(|| queue.line.try_enter(queue.errand(model)));
        place.map(Some).ok_or(())
    }

    pub(crate) fn with_place(mut self, place: Option<&Place>) -> Self {
        self.place = place.map(|place| place.cancel.clone());
        self
    }

    pub(crate) fn bind_receipts(&mut self, claim: &Claim) -> Option<ClaimLog> {
        let (model, outlet) = self.recording.take()?;
        let log = ClaimLog::default();
        self.model = log.observe(claim, model.as_ref(), outlet.clone());
        let own = self.own.values_mut().map(|(_, route)| route);
        for route in self.routes.values_mut().chain(own) {
            route.model = log.observe(claim, route.source.as_ref(), outlet.clone());
        }
        self.log = Some(log.clone());
        Some(log)
    }

    /// Bind this step's sources without creating a second priority domain.
    pub fn guarded(&self, seat: Arc<dyn Commit>, sources: Vec<SourceRef>) -> Self {
        Self {
            model: self.model.clone(),
            max_output: self.max_output,
            priority: self.priority.clone(),
            sources: Some((seat, sources)),
            recording: self.recording.clone(),
            routes: self.routes.clone(),
            own: self.own.clone(),
            log: None,
            queue: self.queue.clone(),
            place: None,
            files: self.files.clone(),
        }
    }

    async fn check_sources(&self) -> Result<(), PrivateEnd> {
        if let Some((seat, sources)) = &self.sources {
            let fallen = super::fallen(seat.as_ref(), sources)
                .await
                .map_err(|_| PrivateEnd::ModelFailed("source status unknown".into()))?;
            if !fallen.is_empty() {
                return Err(PrivateEnd::ModelFailed("source withdrawn".into()));
            }
        }
        Ok(())
    }

    /// Hold for the duration of interactive work, including time waiting for a model.
    #[must_use = "dropping the guard allows idle work again"]
    pub fn person(&self) -> impl Send + '_ {
        self.priority.foreground()
    }

    async fn execute(
        &self,
        run: Private,
        looks: Option<(&Step, &dyn Looks)>,
        control: &Control<'_>,
        usage: &mut Vec<Usage>,
    ) -> PrivateEnd {
        let schema = serde_json::from_str(&run.shape.schema.0)
            .ok()
            .and_then(|value| jsonschema::validator_for(&value).ok());
        let Some(schema) = schema else {
            return PrivateEnd::Unreadable;
        };
        let mut tries = run.shape.tries;
        if tries == 0 {
            return PrivateEnd::Unreadable;
        }
        let schemas = match looks::tools(&run, looks) {
            Ok(tools) => tools,
            Err(end) => return end,
        };
        let mut state = Run::new(psys_loop::Limits {
            turns: run.limits.turns,
            retries: run.limits.retries,
            deaths: run.limits.deaths,
            all_deaths: run.limits.all_deaths,
        });
        let mut request = psys_outlets::replay::private_request(&run, self.max_output);
        let own = self.own.get(&run.model);
        if let Some((known, _)) = own {
            request.model.clone_from(known);
        }
        let model = own
            .map(|(_, route)| route)
            .or_else(|| run.call.and_then(|call| self.routes.get(&call)))
            .map_or(&self.model, |route| &route.model);
        request.tools.sort_by(|a, b| a.name.cmp(&b.name));
        if !run.files.is_empty() {
            let reads = model.reads(&request.model);
            let files = self.files.as_deref();
            if crate::live::media::fill(&mut request, reads, files)
                .await
                .is_err()
            {
                return PrivateEnd::ModelLater { after_ms: 1_000 };
            }
        }
        let mut wire = None;
        let mut delay = Duration::ZERO;
        // The wait the provider named with its last refusal.
        let mut asked = None;
        let mut effects = state.on(Event::Go);
        // Write barriers need no store here. A crash discards the entire run.
        while let Some(effect) = effects.into_iter().find(|effect| *effect != Do::Write) {
            if let Some(end) = control.stopped() {
                return end;
            }
            let event = match effect {
                Do::Prepare { attempt } => Event::Ready { attempt },
                Do::WakeLater { attempt } => {
                    if delay >= control.limit.saturating_sub(control.started.elapsed()) {
                        if control.cut.load(Ordering::Relaxed) {
                            return PrivateEnd::Refused(CUT.into());
                        }
                        return later(asked, "retry would exceed private time limit");
                    }
                    sleep(delay).await;
                    Event::Wake { attempt }
                }
                Do::CallModel { attempt } => {
                    if let Err(end) = self.check_sources().await {
                        return end;
                    }
                    let result = stream::answer(
                        model.as_ref(),
                        &request,
                        &mut wire,
                        control,
                        usage,
                        self.log.as_ref(),
                    )
                    .await;
                    match result {
                        Ok(stream::Reply::Unreadable) => return PrivateEnd::Unreadable,
                        Ok(stream::Reply::Calls(blocks)) => {
                            let results = match looks::read(looks, &schemas, &blocks, control).await
                            {
                                Ok(results) => results,
                                Err(end) => return end,
                            };
                            request.messages.push(Message {
                                role: Role::Assistant,
                                blocks,
                            });
                            request.messages.push(Message {
                                role: Role::User,
                                blocks: results,
                            });
                            wire = None;
                            Event::Called {
                                attempt,
                                kinds: vec![],
                            }
                        }
                        Ok(stream::Reply::Done(text, blocks)) => {
                            if serde_json::from_str(&text)
                                .is_ok_and(|value| schema.is_valid(&value))
                            {
                                state.on(Event::Answered { attempt });
                                return PrivateEnd::Answer(Json(text));
                            }
                            tries -= 1;
                            if tries == 0 {
                                state.on(Event::Answered { attempt });
                                return PrivateEnd::Unreadable;
                            }
                            request.messages.push(Message {
                                role: Role::Assistant,
                                blocks,
                            });
                            request.messages.push(user(
                                "Return only a JSON value matching the requested schema.".into(),
                            ));
                            wire = None;
                            // A completed turn with no actions, followed by another turn.
                            Event::Called {
                                attempt,
                                kinds: vec![],
                            }
                        }
                        Err(ModelError::Later { after_ms }) => {
                            if wire.as_ref().is_some_and(|wire| model.moved(wire)) {
                                wire = None;
                            }
                            delay = Duration::from_millis(crate::retry_ms(state.fails, after_ms));
                            asked = after_ms.map(|ms| crate::retry_ms(0, Some(ms)));
                            Event::Failed {
                                attempt,
                                error: Failure::Later,
                            }
                        }
                        Err(ModelError::MalformedStream(_)) => {
                            delay = Duration::from_millis(crate::retry_ms(state.fails, None));
                            asked = None;
                            Event::Failed {
                                attempt,
                                error: Failure::MalformedStream,
                            }
                        }
                        Err(ModelError::LocalPolicyBlock) => return PrivateEnd::LocalPolicyBlock,
                        Err(ModelError::TooLong) => return PrivateEnd::TooLong,
                        Err(ModelError::Cancelled) => return PrivateEnd::Cancelled,
                        Err(ModelError::Refused(reason)) => return PrivateEnd::Refused(reason),
                        Err(ModelError::BudgetDeferred(reason)) => {
                            return PrivateEnd::BudgetDeferred(reason);
                        }
                        Err(ModelError::Fatal(reason)) => return PrivateEnd::ModelFailed(reason),
                    }
                }
                Do::Cut(_) => break,
                _ => return PrivateEnd::ModelFailed("unexpected private loop effect".into()),
            };
            effects = state.on(event);
        }
        match state.why {
            psys_loop::Why::Limit | psys_loop::Why::MalformedStream => PrivateEnd::Unreadable,
            _ if control.terminal.load(Ordering::Relaxed) => PrivateEnd::Unreadable,
            _ if control.cut.load(Ordering::Relaxed) => PrivateEnd::Refused(CUT.into()),
            _ => later(asked, "model retries exhausted"),
        }
    }
}

fn later(asked: Option<u64>, reason: &str) -> PrivateEnd {
    asked.map_or_else(
        || PrivateEnd::ModelFailed(reason.into()),
        |after_ms| PrivateEnd::ModelLater { after_ms },
    )
}

const CUT: &str = "private time limit during answer";

fn user(text: String) -> Message {
    Message {
        role: Role::User,
        blocks: vec![Block::Text(text)],
    }
}

struct Control<'a> {
    direct: bool,
    caller: &'a Cancel,
    admission: Admission<'a>,
    place: Option<&'a Cancel>,
    started: Instant,
    limit: Duration,
    attempt: Option<Duration>,
    // A preview counts for a mid-answer deadline. Only a terminal
    // answer can count against the source after transport retries.
    received: AtomicBool,
    terminal: AtomicBool,
    // A send ran out of its own time after its answer had begun. If no retry
    // finishes, the try counts, so an endless answer is not asked for forever.
    cut: AtomicBool,
}

impl Control<'_> {
    fn stopped(&self) -> Option<PrivateEnd> {
        if self.caller.is_cancelled() {
            Some(PrivateEnd::Cancelled)
        } else if self.place.is_some_and(Cancel::is_cancelled)
            || self.admission.cancel.is_cancelled() && !self.admission.cancel.expired()
        {
            Some(PrivateEnd::Yielded)
        } else if self.started.elapsed() >= self.limit {
            self.admission.cancel.expire();
            Some(if self.received.load(Ordering::Relaxed) {
                PrivateEnd::Refused(CUT.into())
            } else {
                PrivateEnd::ModelFailed("private time limit".into())
            })
        } else {
            None
        }
    }

    async fn interrupted(&self) -> PrivateEnd {
        loop {
            if let Some(end) = self.stopped() {
                self.admission.cancel.cancel();
                return end;
            }
            let left = self.limit.saturating_sub(self.started.elapsed());
            tokio::select! {
                _ = self.caller.cancelled() => {}
                _ = self.admission.cancel.cancelled() => {}
                _ = async {
                    match self.place {
                        Some(place) => place.cancelled().await,
                        None => std::future::pending().await,
                    }
                } => {}
                _ = sleep(left) => {}
            }
        }
    }
}

impl Host for PrivateHost {
    fn private<'a>(
        &'a self,
        run: Private,
        looks: Option<(&'a Step, &'a dyn Looks)>,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Finished> {
        self.private_at(run, looks, cancel, None)
    }
}

impl PrivateHost {
    pub(crate) fn private_at<'a>(
        &'a self,
        run: Private,
        looks: Option<(&'a Step, &'a dyn Looks)>,
        cancel: &'a Cancel,
        driver_start: Option<Instant>,
    ) -> BoxFuture<'a, Finished> {
        Box::pin(async move {
            let started = driver_start.unwrap_or_else(Instant::now);
            let mut usage = vec![];
            if cancel.is_cancelled() {
                return Finished {
                    end: PrivateEnd::Cancelled,
                    usage,
                };
            }
            let Some(admission) = self.priority.enter(run.urgency) else {
                return Finished {
                    end: PrivateEnd::Yielded,
                    usage,
                };
            };
            let control = Control {
                direct: driver_start.is_none(),
                caller: cancel,
                admission,
                place: self.place.as_ref(),
                started,
                limit: Duration::from_millis(run.limits.ms),
                attempt: run.attempt_ms.map(Duration::from_millis),
                received: AtomicBool::new(false),
                terminal: AtomicBool::new(false),
                cut: AtomicBool::new(false),
            };
            let model = self.queue.as_ref().map(|_| run.model.clone());
            let end = tokio::select! {
                biased;
                end = control.interrupted() => end,
                end = self.execute(run, looks, &control, &mut usage) => control.stopped().unwrap_or(end),
            };
            if let (PrivateEnd::ModelLater { after_ms }, Some(queue), Some(model)) =
                (&end, &self.queue, &model)
            {
                queue.line.rest(model, Duration::from_millis(*after_ms));
            }
            Finished { end, usage }
        })
    }
}
