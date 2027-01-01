// SPDX-License-Identifier: AGPL-3.0-only
//! Observe one search or one space, even when the encoder is shared.
use psys_outlets::{
    BoxFuture, Cancel, Embed, PortError, Use,
    outlets::{Heard, Outlet},
};
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering::Relaxed},
    },
    time::Duration,
};

pub struct Measured {
    model: Arc<dyn Embed>,
    late: AtomicUsize,
    failed: AtomicUsize,
}

impl Measured {
    pub fn new(model: Arc<dyn Embed>) -> Self {
        Self {
            model,
            late: AtomicUsize::new(0),
            failed: AtomicUsize::new(0),
        }
    }

    pub fn counts(&self) -> (usize, usize) {
        (self.late.load(Relaxed), self.failed.load(Relaxed))
    }
}

impl Embed for Measured {
    fn name(&self) -> &str {
        self.model.name()
    }

    fn dims(&self) -> usize {
        self.model.dims()
    }

    fn floor(&self) -> Option<f32> {
        self.model.floor()
    }

    fn embed<'a>(
        &'a self,
        texts: &'a [String],
        purpose: Use,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<Vec<Vec<f32>>, PortError>> {
        Box::pin(async move {
            let start = tokio::time::Instant::now();
            let result = self.model.embed(texts, purpose, cancel).await;
            // Observe the live question budget without discarding late vectors.
            if start.elapsed() >= Duration::from_millis(Heard::LIMIT_MS) / 3 {
                self.late.fetch_add(1, Relaxed);
            }
            if !result.as_ref().is_ok_and(|rows| {
                rows.len() == texts.len()
                    && rows.iter().all(|v| {
                        !v.is_empty() && v.len() == self.dims() && v.iter().all(|n| n.is_finite())
                    })
            }) {
                self.failed.fetch_add(1, Relaxed);
            }
            result
        })
    }
}
