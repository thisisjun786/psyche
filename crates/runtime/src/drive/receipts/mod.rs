// SPDX-License-Identifier: MIT
//! One measurement per engine send. No engine events enter a session.
mod file;
pub use file::{FileReceipts, Report};
use psyche_model::{Gateway, Measurement};
use psyche_outlets::{
    Owner,
    commit::{Claim, Unsure},
    model::{Model, Receipt, Reset, Wire},
};
use std::sync::{Arc, Mutex};

/// Metadata only. The fence distinguishes a new claim of the same step.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Attempt {
    pub engine: String,
    pub step: String,
    pub fence: u64,
    pub attempt: u64,
    #[serde(with = "file::Stored")]
    pub receipt: Receipt,
}

pub trait Outlet: Send + Sync {
    /// Finish writing before returning. Failures count toward `Work::lost_receipts`.
    fn append(&self, owner: &Owner, attempt: &Attempt) -> Result<(), Unsure>;
}

/// Bind a fresh observer to a shared transport. Emit exactly once at the
/// end of each send, including on error or when a stream is dropped.
pub trait MeasuredModel: Model {
    fn observed(&self, emit: Arc<dyn Fn(Measurement) + Send + Sync>) -> Arc<dyn Model>;
}

impl MeasuredModel for Gateway {
    fn observed(&self, emit: Arc<dyn Fn(Measurement) + Send + Sync>) -> Arc<dyn Model> {
        Arc::new(self.with_observer(move |measurement| emit(measurement)))
    }
}

#[derive(Default)]
struct State {
    request: u64,
    attempt: u64,
    within_request: u64,
    current: Option<Arc<Wire>>,
    previous: Option<(Arc<Wire>, Receipt)>,
    reset: Option<Reset>,
    lost: usize,
    pending: bool,
}

impl State {
    fn finish(&mut self, measurement: Measurement) -> Result<(u64, Receipt), Unsure> {
        if !std::mem::take(&mut self.pending) {
            return Err(Unsure("unexpected engine measurement".into()));
        }
        let wire = self
            .current
            .as_ref()
            .ok_or_else(|| Unsure("missing request".into()))?;
        let receipt = measurement.receipt(
            (self.request, self.within_request),
            wire,
            self.reset.take(),
            self.previous
                .as_ref()
                .map(|(wire, receipt)| (wire.as_ref(), receipt)),
        );
        self.previous = Some((wire.clone(), receipt.clone()));
        Ok((self.attempt, receipt))
    }
}

#[derive(Clone)]
pub(crate) struct ClaimLog(Arc<Mutex<State>>);

impl ClaimLog {
    pub(crate) fn bind(
        claim: &Claim,
        model: &dyn MeasuredModel,
        outlet: Arc<dyn Outlet>,
    ) -> (Arc<dyn Model>, Self) {
        let state = Arc::new(Mutex::new(State::default()));
        let log = Self(state.clone());
        let step = claim.step();
        let (owner, engine, key, fence) = (
            step.owner.clone(),
            step.engine.clone(),
            step.key.0.clone(),
            claim.fence(),
        );
        let observer = state.clone();
        let model = model.observed(Arc::new(move |measurement| {
            let mut state = observer.lock().unwrap();
            let result = state.finish(measurement).and_then(|(attempt, receipt)| {
                outlet.append(
                    &owner,
                    &Attempt {
                        engine: engine.clone(),
                        step: key.clone(),
                        fence,
                        attempt,
                        receipt,
                    },
                )
            });
            if result.is_err() {
                state.lost += 1;
            }
        }));
        (model, log)
    }

    pub(crate) fn begin(&self, wire: &Wire, new_request: bool) -> SendGuard<'_> {
        let mut state = self.0.lock().unwrap();
        if new_request {
            state.request += 1;
            state.within_request = 0;
            state.current = Some(Arc::new(wire.clone()));
        }
        // A missing measurement must leave a gap, not renumber the next send.
        state.attempt += 1;
        state.within_request += 1;
        state.pending = true;
        SendGuard(&self.0)
    }

    pub(crate) fn lost(&self) -> usize {
        self.0.lock().unwrap().lost
    }

    pub(crate) fn shortened(&self) {
        self.0.lock().unwrap().reset = Some(Reset::Shortened);
    }
}

// Dropped after the stream (including on cancellation), so its final
// measurement has already had a chance to arrive.
pub(crate) struct SendGuard<'a>(&'a Mutex<State>);

impl Drop for SendGuard<'_> {
    fn drop(&mut self) {
        let mut state = self.0.lock().unwrap();
        if std::mem::take(&mut state.pending) {
            state.lost += 1;
            state.previous = None;
            state.reset = None;
        }
    }
}
