// SPDX-License-Identifier: AGPL-3.0-only
//! Short runs with no session or outward actions. Only usage and the outcome survive.

mod looks;
mod priority;
mod stream;

use crate::drive::receipts::{ClaimLog, Outlet};
use std::{
    collections::BTreeMap,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use priority::{Admission, Priority};
use psyche_loop::{Do, Event, ModelError as Failure, Run};
use psyche_outlets::{
    BoxFuture, Cancel, Json,
    commit::{Claim, Commit, Step},
    model::*,
    outlets::SourceRef,
    run::*,
    usage::MeasuredModel,
};
use tokio::time::{Instant, sleep};

pub struct PrivateHost {
    hidden: Arc<[String]>,
    model: Arc<dyn Model>,
    max_output: u32,
    priority: Arc<Priority>,
    sources: Option<(Arc<dyn Commit>, Vec<SourceRef>)>,
    recording: Option<(Arc<dyn MeasuredModel>, Arc<dyn Outlet>)>,
    routes: BTreeMap<CallKind, Route>,
    log: Option<ClaimLog>,
}

/// `source` stays unbound, so each claim can observe it afresh.
#[derive(Clone)]
struct Route {
    model: Arc<dyn Model>,
    source: Arc<dyn MeasuredModel>,
}

impl PrivateHost {
    pub fn new(model: Arc<dyn Model>, max_output: u32) -> Self {
        Self {
            model,
            hidden: Arc::default(),
            max_output,
            priority: Arc::default(),
            sources: None,
            recording: None,
            routes: BTreeMap::new(),
            log: None,
        }
    }

    /// Apply the product's hidden literals to private requests as well.
    pub fn with_hidden(mut self, hidden: Vec<String>) -> Self {
        self.hidden = hidden.into();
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
    /// host's priority, sources, hidden values and receipts.
    pub fn with_route(mut self, call: CallKind, source: Arc<dyn MeasuredModel>) -> Self {
        let model: Arc<dyn Model> = source.clone();
        self.routes.insert(call, Route { model, source });
        self
    }

    pub(crate) fn bind_receipts(&mut self, claim: &Claim) -> Option<ClaimLog> {
        let (model, outlet) = self.recording.take()?;
        let log = ClaimLog::default();
        self.model = log.observe(claim, model.as_ref(), outlet.clone());
        for route in self.routes.values_mut() {
            route.model = log.observe(claim, route.source.as_ref(), outlet.clone());
        }
        self.log = Some(log.clone());
        Some(log)
    }

    /// Bind this step's sources without creating a second priority domain.
    pub fn guarded(&self, seat: Arc<dyn Commit>, sources: Vec<SourceRef>) -> Self {
        Self {
            model: self.model.clone(),
            hidden: self.hidden.clone(),
            max_output: self.max_output,
            priority: self.priority.clone(),
            sources: Some((seat, sources)),
            recording: self.recording.clone(),
            routes: self.routes.clone(),
            log: None,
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
        let mut state = Run::new(psyche_loop::Limits {
            turns: run.limits.turns,
            retries: run.limits.retries,
            deaths: run.limits.deaths,
            all_deaths: run.limits.all_deaths,
        });
        let mut request = psyche_outlets::replay::private_request(&run, self.max_output);
        let model = run
            .call
            .and_then(|call| self.routes.get(&call))
            .map_or(&self.model, |route| &route.model);
        request.tools.sort_by(|a, b| a.name.cmp(&b.name));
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
                        &mut request,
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
            psyche_loop::Why::Limit | psyche_loop::Why::MalformedStream => PrivateEnd::Unreadable,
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
    hidden: &'a [String],
    direct: bool,
    caller: &'a Cancel,
    admission: Admission<'a>,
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
        } else if self.admission.cancel.is_cancelled() && !self.admission.cancel.expired() {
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
                hidden: &self.hidden,
                direct: driver_start.is_none(),
                caller: cancel,
                admission,
                started,
                limit: Duration::from_millis(run.limits.ms),
                attempt: run.attempt_ms.map(Duration::from_millis),
                received: AtomicBool::new(false),
                terminal: AtomicBool::new(false),
                cut: AtomicBool::new(false),
            };
            let end = tokio::select! {
                biased;
                end = control.interrupted() => end,
                end = self.execute(run, looks, &control, &mut usage) => control.stopped().unwrap_or(end),
            };
            Finished { end, usage }
        })
    }
}
