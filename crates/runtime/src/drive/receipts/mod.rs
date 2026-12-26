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
    /// Finish writing before returning. Failure stops further sends on this claim.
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
    error: Option<Unsure>,
    pending: bool,
}

impl State {
    fn check(&self) -> Result<(), Unsure> {
        if let Some(error) = &self.error {
            return Err(Unsure(error.0.clone()));
        }
        if self.pending {
            return Err(Unsure("missing engine measurement".into()));
        }
        Ok(())
    }

    fn finish(&mut self, measurement: Measurement) -> Result<(u64, Receipt), Unsure> {
        if !std::mem::take(&mut self.pending) {
            return Err(Unsure("unexpected engine measurement".into()));
        }
        let wire = self
            .current
            .as_ref()
            .ok_or_else(|| Unsure("missing request".into()))?;
        self.attempt += 1;
        self.within_request += 1;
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
            if let Err(error) = result {
                state.error = Some(error);
            }
        }));
        (model, log)
    }

    pub(crate) fn begin(&self, wire: &Wire, new_request: bool) -> Result<(), Unsure> {
        let mut state = self.0.lock().unwrap();
        state.check()?;
        if new_request {
            state.request += 1;
            state.within_request = 0;
            state.current = Some(Arc::new(wire.clone()));
        }
        state.pending = true;
        Ok(())
    }

    pub(crate) fn check(&self) -> Result<(), Unsure> {
        self.0.lock().unwrap().check()
    }

    pub(crate) fn shortened(&self) {
        self.0.lock().unwrap().reset = Some(Reset::Shortened);
    }
}
