// SPDX-License-Identifier: AGPL-3.0-only
//! One model for both arms. Every send is counted and its settings are read
//! back from the bytes that leave, not from what an arm says it used.
use psys_outlets::{
    BoxFuture, Cancel,
    model::{Answering, Diagnostic, Model, ModelError, Receipt, Request, Wire},
};
use serde_json::Value;
use std::sync::{Arc, Mutex};

/// What both arms have to share.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Profile {
    pub model: String,
    pub effort: String,
    pub max_output: u64,
}

fn profile(body: &Value) -> Option<Profile> {
    Some(Profile {
        model: body["model"].as_str()?.into(),
        effort: body["reasoning"]["effort"].as_str()?.into(),
        max_output: body["max_output_tokens"].as_u64()?,
    })
}

/// The whole run's allowance.
pub struct Meter {
    model: Arc<dyn Model>,
    cap: usize,
    used: Mutex<usize>,
}

impl Meter {
    pub fn new(model: Arc<dyn Model>, cap: usize) -> Arc<Self> {
        Arc::new(Self {
            model,
            cap,
            used: Mutex::default(),
        })
    }

    pub fn used(&self) -> usize {
        *self.used.lock().unwrap()
    }

    /// The same model with its own count, for one arm of one case.
    pub fn tap(self: &Arc<Self>, cap: usize) -> Arc<Tap> {
        Arc::new(Tap {
            meter: self.clone(),
            cap,
            sent: Mutex::default(),
        })
    }
}

pub struct Tap {
    meter: Arc<Meter>,
    cap: usize,
    sent: Mutex<Vec<Value>>,
}

impl Tap {
    /// The bodies of every send so far.
    pub fn sent(&self) -> Vec<Value> {
        self.sent.lock().unwrap().clone()
    }

    pub fn profiles(&self) -> Result<Vec<Profile>, String> {
        let sent = self.sent();
        let read = sent.iter().map(profile).collect::<Option<_>>();
        read.ok_or_else(|| "a request without model, effort or output limit".into())
    }
}

impl Model for Tap {
    fn wire(&self, request: &Request) -> Result<Wire, ModelError> {
        self.meter.model.wire(request)
    }

    fn wire_after(&self, request: &Request, prior: Option<&Receipt>) -> Result<Wire, ModelError> {
        self.meter.model.wire_after(request, prior)
    }

    fn diagnostic(&self, error: &ModelError) -> Option<Diagnostic> {
        self.meter.model.diagnostic(error)
    }

    fn send<'a>(
        &'a self,
        wire: &'a Wire,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
        let admitted = {
            let mut used = self.meter.used.lock().unwrap();
            let mut sent = self.sent.lock().unwrap();
            let free = *used < self.meter.cap && sent.len() < self.cap;
            if free {
                *used += 1;
                sent.push(serde_json::from_slice(&wire.bytes).unwrap_or_default());
            }
            free
        };
        if !admitted {
            return Box::pin(async { Err(ModelError::Fatal("The call budget is spent.".into())) });
        }
        self.meter.model.send(wire, cancel)
    }
}
