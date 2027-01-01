// SPDX-License-Identifier: AGPL-3.0-only
use std::{
    sync::{Arc, Mutex, MutexGuard},
    time::{Duration, SystemTime},
};

use psys_model::Gateway;
use psys_outlets::{
    At, BoxFuture, Cancel,
    media::Reads,
    model::{Answering, Block, Diagnostic, Format, Model, ModelError, Piece, Request, Stop, Wire},
    usage::Measurement,
};
use serde::Serialize;
use serde_json::{Value, json};
use tokio::time::{Instant, sleep_until};

pub(super) struct Clock;

impl psys_model::Clock for Clock {
    fn now(&self) -> At {
        let elapsed = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default();
        At(u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX))
    }
}

fn lock<T>(state: &Mutex<T>) -> MutexGuard<'_, T> {
    state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[derive(Default, Serialize)]
struct Tokens {
    input: Option<u64>,
    cache_read: Option<u64>,
    cache_write: Option<u64>,
    output: Option<u64>,
}

impl Tokens {
    fn add(&mut self, counts: &Self) {
        for (total, count) in [
            (&mut self.input, counts.input),
            (&mut self.cache_read, counts.cache_read),
            (&mut self.cache_write, counts.cache_write),
            (&mut self.output, counts.output),
        ] {
            if let Some(n) = count {
                *total = Some(total.unwrap_or_default().saturating_add(n));
            }
        }
    }
}

#[derive(Default)]
struct Totals {
    stages: psys_cognition::mind::engine::usage::Tally,
    attempts: u64,
    failed: u64,
    not_received: u64,
    over_limit: u64,
    empty: u64,
    retries: u64,
    elapsed_ms: u64,
    tokens: Tokens,
}

#[derive(Default)]
pub(super) struct Report(Mutex<Totals>, String);

impl Report {
    pub(super) fn new(space: &str) -> Self {
        Self(Mutex::default(), space.into())
    }
    pub(super) fn snapshot(&self, model: &str) -> Value {
        let t = lock(&self.0);
        let mut stages = json!({});
        for (_, name, counts) in t.stages.rows() {
            stages[name] = json!({"attempts":counts.attempts,"new":counts.new,
                "cached":counts.cached,"answered":counts.answered});
        }
        json!({
            "model": model, "attempts": t.attempts, "failed": t.failed,
            "empty": t.empty, "retries": t.retries, "elapsed_ms": t.elapsed_ms,
            "not_received": t.not_received, "over_limit": t.over_limit,
            "tokens": t.tokens, "by_stage":stages
        })
    }

    fn record(&self, stage: &str, m: Measurement, outcome: &str, pending: &Pending) {
        let retry = pending.retry;
        let tokens = Tokens {
            input: m.usage.input,
            cache_read: m.usage.cache_read,
            cache_write: m.usage.cache_write,
            output: m.usage.output,
        };
        let elapsed = m.ended.0.saturating_sub(m.sent.0);
        let mut t = lock(&self.0);
        t.attempts += 1;
        t.failed += u64::from(matches!(
            outcome,
            "failed" | "empty" | "not_received" | "over_limit"
        ));
        t.over_limit += u64::from(outcome == "over_limit");
        t.not_received += u64::from(outcome == "not_received");
        t.empty += u64::from(outcome == "empty");
        t.retries += u64::from(retry);
        t.elapsed_ms = t.elapsed_ms.saturating_add(elapsed);
        if !m.rejected {
            t.tokens.add(&tokens);
            t.stages.usage(&self.1, stage, &m.usage);
        } else {
            t.stages.usage(&self.1, stage, &Default::default());
        }
        eprintln!(
            "{}",
            json!({
                "event": "model_attempt", "space": self.1, "stage":stage,"attempt": t.attempts, "model": m.model,
                "outcome": outcome, "retry": retry, "rejected": m.rejected,
                "prepare_us":pending.prepare_us,"backoff_us":pending.backoff_us,"slot_us":pending.slot_us,
                "sent_ms": m.sent.0, "first_piece_ms": m.first_piece.map(|at| at.0),
                "ended_ms": m.ended.0, "elapsed_ms": elapsed, "tokens": tokens
            })
        );
    }
}

// The gateway publishes its measurement before next() returns the terminal
// piece. Wait for the host's verdict or the next send to identify repairs.
#[derive(Default)]
struct Pending {
    assigned: Option<std::time::Instant>,
    prepare_us: u128,
    backoff_us: u128,
    slot_us: u128,
    measurement: Option<Measurement>,
    retry: bool,
    stop: Option<Stop>,
    preview: bool,
    completed: Option<bool>,
    cuts: u32,
    over_limit: bool,
}

impl Pending {
    fn text(&mut self, text: &str) {
        *self.completed.get_or_insert(false) |= !text.trim().is_empty();
    }

    fn observe(&mut self, piece: &Piece) {
        match piece {
            Piece::Text(text) => self.preview |= !text.trim().is_empty(),
            Piece::Block(Block::Text(text)) => self.text(text),
            Piece::Block(Block::Opaque { provider, raw, .. })
                if provider == Format::Responses.name() =>
            {
                if let Ok(item) = serde_json::from_str::<Value>(&raw.0)
                    && item["type"] == "message"
                    && item["role"] == "assistant"
                {
                    for part in item["content"].as_array().into_iter().flatten() {
                        if part["type"] == "output_text"
                            && let Some(text) = part["text"].as_str()
                        {
                            self.text(text);
                        }
                    }
                }
            }
            Piece::End(stop) => self.stop = Some(stop.clone()),
            Piece::Block(_) | Piece::Usage(_) => {}
        }
    }
}

pub(super) struct Meter {
    limit: Duration,
    stage: String,
    model: String,
    gateway: Gateway,
    pending: Arc<Mutex<Pending>>,
    report: Arc<Report>,
}

impl Meter {
    pub(super) fn new(
        client: &super::Client,
        stage: &str,
        run: &mut super::Private,
        assigned: std::time::Instant,
    ) -> Arc<Self> {
        // PrivateHost spans queueing, transport retries and schema repairs.
        // Enforce the original limit on each send through its last piece.
        let limit = Duration::from_millis(std::mem::replace(&mut run.limits.ms, u64::MAX));
        let pending = Arc::new(Mutex::new(Pending {
            assigned: Some(assigned),
            ..Pending::default()
        }));
        let sink = pending.clone();
        let gateway = client.gateway.with_observer(move |m| {
            let mut p = lock(&sink);
            p.assigned = Some(std::time::Instant::now());
            p.measurement = Some(m);
        });
        Arc::new(Self {
            limit,
            stage: stage.into(),
            model: client.model.clone(),
            gateway,
            pending,
            report: client.report.clone(),
        })
    }

    pub(super) fn finish(&self, accepted: bool) {
        self.flush(Some(accepted));
    }

    pub(super) fn cuts(&self) -> u32 {
        lock(&self.pending).cuts
    }

    pub(super) fn finish_answer(&self, nonempty: bool) {
        if !nonempty {
            lock(&self.pending).completed = Some(false);
        }
        self.finish(nonempty);
    }

    fn flush(&self, accepted: Option<bool>) {
        let mut pending = lock(&self.pending);
        let Some(m) = pending.measurement.take() else {
            return;
        };
        let outcome = match (&pending.stop, accepted) {
            _ if pending.over_limit => "over_limit",
            (Some(Stop::Calls), None) => "calls",
            (Some(Stop::Done), _) if !pending.completed.unwrap_or(pending.preview) => "empty",
            (Some(Stop::Done), Some(true)) => "answer",
            (None | Some(Stop::CutOff), _) if !m.rejected => "not_received",
            _ => "failed",
        };
        self.report.record(&self.stage, m, outcome, &pending);
        *pending = Pending {
            assigned: pending.assigned,
            cuts: if matches!(outcome, "not_received" | "over_limit") {
                pending.cuts + 1
            } else {
                0
            },
            retry: outcome != "calls",
            ..Pending::default()
        };
    }
}

impl Drop for Meter {
    fn drop(&mut self) {
        self.finish(false);
    }
}

impl Model for Meter {
    fn wire(&self, request: &Request) -> Result<Wire, ModelError> {
        self.gateway.wire(request)
    }

    fn reads(&self, model: &str) -> Reads {
        self.gateway.reads(model)
    }

    fn diagnostic(&self, error: &ModelError) -> Option<Diagnostic> {
        self.gateway.diagnostic(error)
    }

    fn send<'a>(
        &'a self,
        wire: &'a Wire,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
        Box::pin(async move {
            self.flush(None);
            let cuts = {
                let mut p = lock(&self.pending);
                p.prepare_us = p.assigned.map_or(0, |t| t.elapsed().as_micros());
                p.cuts
            };
            if cuts > 0 {
                let start = std::time::Instant::now();
                tokio::time::sleep(std::time::Duration::from_secs(5 << (cuts - 1).min(2))).await;
                lock(&self.pending).backoff_us = start.elapsed().as_micros();
            }
            let start = std::time::Instant::now();
            let slot = super::slots::acquire(&self.model).await?;
            lock(&self.pending).slot_us = start.elapsed().as_micros();
            let deadline = Instant::now() + self.limit;
            let stream = timed(deadline, &self.pending, self.gateway.send(wire, cancel)).await??;
            Ok(Box::new(Stream {
                deadline,
                _slot: slot,
                stream,
                pending: &self.pending,
            }) as Box<dyn Answering>)
        })
    }
}

async fn timed<T>(
    deadline: Instant,
    pending: &Mutex<Pending>,
    work: impl Future<Output = T>,
) -> Result<T, ModelError> {
    tokio::select! {
        biased;
        _ = sleep_until(deadline) => {
            lock(pending).over_limit = true;
            Err(ModelError::Later { after_ms: None })
        }
        result = work => Ok(result),
    }
}

struct Stream<'a> {
    deadline: Instant,
    _slot: Option<std::fs::File>,
    stream: Box<dyn Answering + 'a>,
    pending: &'a Mutex<Pending>,
}

impl Answering for Stream<'_> {
    fn next(&mut self) -> BoxFuture<'_, Option<Result<Piece, ModelError>>> {
        Box::pin(async move {
            let next = match timed(self.deadline, self.pending, self.stream.next()).await {
                Ok(next) => next,
                Err(error) => return Some(Err(error)),
            };
            if let Some(Ok(piece)) = &next {
                lock(self.pending).observe(piece);
            }
            next
        })
    }
}
