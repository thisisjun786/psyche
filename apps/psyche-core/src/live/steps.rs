// SPDX-License-Identifier: AGPL-3.0-only
//! Drives one space from the command line, step by step and without a conversation. Every step
//! is committed on its own, so a stop at any moment loses at most the step that was out.
use super::{Calls, Wall};
use crate::{calls::Plan, cli::Exit, config, pieria::Product, program::Failure};
use psys_model::Clock;
use psys_outlets::run::Worker;
use psys_runtime::{
    drive::{Driver, DriverSeat, Outcome, Runner},
    host::private::PrivateHost,
};
use psys_types::{At, BudgetStop, CallProfile, Cancel, Committed, Owner, Refusal, Usage};
use std::{sync::Arc, time::Duration};

const MAX_FAILURES: u32 = 5;

pub(super) enum Moved {
    /// The records of one step.
    Step(Vec<u64>),
    /// Nothing is due at this moment.
    Quiet,
}

pub(super) struct Walk {
    /// What the person is told it is.
    pub name: &'static str,
    pub owner: Owner,
    pub seat: Arc<dyn DriverSeat>,
    pub host: Arc<PrivateHost>,
    pub cancel: Cancel,
    /// Follows a report that the model refused or did not answer.
    pub advice: String,
    /// What the provider reported for each send, in order.
    pub usage: Vec<Usage>,
    /// The end of the last claim that a try of this process left behind.
    leased: u64,
    counted: bool,
}

/// Why a send was held back before it left.
pub(super) fn deferred(reason: BudgetStop) -> String {
    match reason {
        BudgetStop::Retries => "rests after repeated failures".into(),
        reason => format!("is held back by the product's limit ({reason:?})"),
    }
}

pub(super) fn stopped() -> Failure {
    Failure::new(Exit::Stopped, "stopped. What was recorded stays")
}

impl Walk {
    pub fn new(
        name: &'static str,
        owner: Owner,
        seat: Arc<dyn DriverSeat>,
        host: Arc<PrivateHost>,
    ) -> Self {
        Self {
            name,
            owner,
            seat,
            host,
            cancel: Cancel::default(),
            advice: String::new(),
            usage: vec![],
            leased: 0,
            counted: false,
        }
    }

    /// Lets the engine write, also after it was halted. Asking for it again is the person's word.
    pub async fn open(&self, engine: &str) -> Result<(), Failure> {
        let storage = |_| Failure::new(Exit::Session, "engine storage unavailable");
        self.seat.start(engine).await.map_err(storage)?;
        let halted = self.seat.halted(engine, &self.owner).await;
        if halted.map_err(storage)?.is_some() {
            let resumed = self.seat.resume(engine, &self.owner).await;
            resumed.map_err(storage)?;
        }
        Ok(())
    }

    pub async fn rest(&self, time: Duration) -> Result<(), Failure> {
        tokio::select! {
            () = self.cancel.cancelled() => Err(stopped()),
            () = tokio::time::sleep(time) => Ok(()),
        }
    }

    /// Takes the next step of `worker`, asking again while the model or the storage is busy.
    pub async fn step(&mut self, worker: &dyn Worker) -> Result<Moved, Failure> {
        let mut failures = 0_u32;
        loop {
            let now = At(Wall.now().0.max(self.leased));
            let driver = Driver {
                seat: self.seat.clone(),
                host: Runner::Private(&self.host),
                owner: &self.owner,
                hold_ms: 30_000,
                max_tries: 3,
            };
            let name = self.name;
            let work = driver.work(worker, now, &self.cancel).await;
            self.usage.extend(work.usage);
            if work.lost_receipts != 0 {
                eprintln!(
                    "psyche: missing {} usage receipts for {name}",
                    work.lost_receipts
                );
            }
            let counted = std::mem::take(&mut self.counted);
            let mut asked = Duration::ZERO;
            let reason = match work.outcome {
                Outcome::Committed(Committed::Written(seqs) | Committed::Already(seqs)) => {
                    return Ok(Moved::Step(seqs));
                }
                Outcome::Already => return Ok(Moved::Step(vec![])),
                Outcome::Quiet => return Ok(Moved::Quiet),
                Outcome::Cancelled => return Err(stopped()),
                // The try that holds it was this one's own and is over, so there is nothing to
                // wait for. The seat has counted it.
                Outcome::Held(until) if counted => {
                    self.leased = until.0;
                    continue;
                }
                Outcome::Held(until) => {
                    eprintln!(
                        "psyche: waiting for {name} until {} (Unix milliseconds)",
                        until.0
                    );
                    let left = until.0.saturating_sub(now.0).max(1);
                    self.rest(Duration::from_millis(left)).await?;
                    continue;
                }
                Outcome::Unreadable => {
                    self.counted = true;
                    "unreadable answer"
                }
                Outcome::TimedOut => {
                    self.counted = true;
                    "ran out of time before a model call"
                }
                Outcome::ModelRefused(..) => {
                    self.counted = true;
                    "model refused the request"
                }
                Outcome::ModelFailed(_) => "model unavailable",
                Outcome::ModelLater { after_ms } => {
                    asked = Duration::from_millis(after_ms);
                    "model busy"
                }
                Outcome::BudgetDeferred(BudgetStop::Busy)
                | Outcome::Yielded
                | Outcome::InLine(_) => "background model busy",
                Outcome::BudgetDeferred(reason) => {
                    return Err(Failure::new(
                        Exit::Failed,
                        format!("{name} {}", deferred(reason)),
                    ));
                }
                Outcome::LocalPolicyBlock => {
                    return Err(Failure::new(
                        Exit::Failed,
                        format!("{name} stopped by local policy"),
                    ));
                }
                Outcome::Halted(_) | Outcome::Refused(Refusal::Stopped) => {
                    return Err(Failure::new(
                        Exit::Failed,
                        format!(
                            "{name} stopped after three consecutive give-ups. Run this again to retry"
                        ),
                    ));
                }
                Outcome::Worker(_) => "it could not select its step",
                Outcome::Unsure(_) => "engine storage could not confirm the step",
                Outcome::Refused(_) | Outcome::Committed(Committed::Refused(_)) => "step refused",
            };
            failures += 1;
            let advice = match reason {
                "model refused the request" | "model unavailable" if !self.advice.is_empty() => {
                    format!(". {}", self.advice)
                }
                _ => ".".into(),
            };
            if failures >= MAX_FAILURES {
                return Err(Failure::new(
                    Exit::Failed,
                    format!(
                        "{name} could not finish its step ({reason}). It stays pending{advice}"
                    ),
                ));
            }
            eprintln!(
                "psyche: {name} could not finish its step ({reason}). Will ask again{advice}"
            );
            let wait = Duration::from_secs(1 << (failures - 1)).max(asked);
            self.rest(wait).await?;
        }
    }
}

/// Where the calls of this product go.
pub(super) struct Routed {
    pub plan: Plan,
    /// The model of a conversation, with its own effort.
    pub chat: CallProfile,
    /// What must never be shown.
    pub hidden: Vec<String>,
}

pub(super) fn routed(product: &Product) -> Result<Routed, Failure> {
    let invalid = |e: String| Failure::new(Exit::Config, e);
    let credentials = config::gateway().map_err(|e| Failure::new(Exit::Config, e))?;
    let calls = Calls::from_env().map_err(invalid)?;
    calls.probe().map_err(invalid)?;
    let model = config::model_with_default(None, product.agent.model.as_deref())
        .map_err(|e| Failure::new(Exit::Config, e))?;
    let (effort, thinking) = calls
        .chat_thinking()
        .unwrap_or_else(|| (product.agent.effort.clone().unwrap_or_default(), None));
    let plan = calls
        .plan(
            model.format,
            &model.model,
            &effort,
            thinking.as_ref(),
            calls.chat_max_output(),
        )
        .map_err(invalid)?;
    let chat = CallProfile {
        thinking,
        max_output: Some(calls.chat_max_output()),
        ..CallProfile::new(&model.model, &effort)
    };
    let mut hidden = credentials
        .map(config::Gateway::into_hidden)
        .unwrap_or_default();
    hidden.extend(calls.hidden());
    config::mask_keychain(&mut hidden).map_err(|e| Failure::new(Exit::Config, e))?;
    Ok(Routed { plan, chat, hidden })
}
