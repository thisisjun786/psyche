// SPDX-License-Identifier: AGPL-3.0-only
//! Receipts for a question the host asks without a driver, such as a judgment.
use super::{ClaimLog, Outlet, SendGuard};
use psys_outlets::{
    BoxFuture, Cancel, Owner,
    media::Reads,
    model::{Answering, Diagnostic, Model, ModelError, Piece, Receipt, Request, Wire},
    usage::MeasuredModel,
};
use std::sync::{Arc, Mutex};

/// Names the receipts. Give each question its own `step`, because no claim
/// tells two of them apart. Their fence is always 0.
pub struct Source {
    pub owner: Owner,
    pub engine: String,
    pub step: String,
}

type Report = dyn Fn(usize) + Send + Sync;

/// A model that appends a receipt for every send, like a claimed step does.
/// It serves one question, whose sends must not overlap. Sending the same
/// bytes again is another attempt at the same request.
pub struct Recorded {
    model: Arc<dyn Model>,
    log: ClaimLog,
    last: Mutex<Option<Vec<u8>>>,
    missing: Arc<Report>,
}

impl Recorded {
    /// `missing` hears how many receipts were lost, once the question is done.
    pub fn new(
        model: &dyn MeasuredModel,
        source: Source,
        outlet: Arc<dyn Outlet>,
        missing: Arc<Report>,
    ) -> Self {
        let log = ClaimLog::default();
        Self {
            model: log.bind(source, 0, model, outlet),
            log,
            last: Mutex::default(),
            missing,
        }
    }

    fn begin(&self, wire: &Wire) -> SendGuard<'_> {
        let mut last = self.last.lock().unwrap();
        let repeated = last.as_ref() == Some(&wire.bytes);
        if !repeated {
            *last = Some(wire.bytes.clone());
        }
        self.log.begin(wire, !repeated)
    }
}

impl Drop for Recorded {
    fn drop(&mut self) {
        let lost = self.log.lost();
        if lost != 0 {
            (self.missing)(lost);
        }
    }
}

/// The answer drops first, so its measurement arrives before the guard looks.
struct Measured<'a> {
    answer: Box<dyn Answering + 'a>,
    _guard: SendGuard<'a>,
}

impl Answering for Measured<'_> {
    fn next(&mut self) -> BoxFuture<'_, Option<Result<Piece, ModelError>>> {
        self.answer.next()
    }
}

impl Model for Recorded {
    fn wire(&self, request: &Request) -> Result<Wire, ModelError> {
        self.model.wire(request)
    }

    fn wire_after(&self, request: &Request, prior: Option<&Receipt>) -> Result<Wire, ModelError> {
        self.model.wire_after(request, prior)
    }

    fn reads(&self, model: &str) -> Reads {
        self.model.reads(model)
    }

    fn diagnostic(&self, error: &ModelError) -> Option<Diagnostic> {
        self.model.diagnostic(error)
    }

    fn send<'a>(
        &'a self,
        wire: &'a Wire,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
        Box::pin(async move {
            let guard = self.begin(wire);
            match self.model.send(wire, cancel).await {
                Ok(answer) => Ok(Box::new(Measured {
                    answer,
                    _guard: guard,
                }) as Box<dyn Answering>),
                Err(error) => {
                    // A closed budget made no send to measure.
                    if matches!(error, ModelError::BudgetDeferred(_)) {
                        guard.deferred();
                    }
                    Err(error)
                }
            }
        })
    }
}
