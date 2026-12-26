// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use std::sync::{Arc, Mutex};

use psyche_outlets::{Cancel, run::Urgency};
use tokio::sync::Notify;

#[derive(Default)]
pub(super) struct Priority(Mutex<Active>);

#[derive(Default)]
struct Active {
    foreground: usize,
    idle: Option<(Cancel, Arc<Notify>)>,
}

pub(super) struct Admission<'a> {
    priority: &'a Priority,
    idle: bool,
    pub cancel: Cancel,
    pub wake: Arc<Notify>,
}

impl Priority {
    pub fn enter(&self, urgency: Urgency) -> Option<Admission<'_>> {
        if urgency != Urgency::Idle {
            return Some(self.foreground());
        }
        let mut active = self.0.lock().unwrap();
        if active.foreground != 0 || active.idle.is_some() {
            return None;
        }
        let admission = Admission::new(self, true);
        active.idle = Some((admission.cancel.clone(), admission.wake.clone()));
        Some(admission)
    }

    pub fn foreground(&self) -> Admission<'_> {
        let mut active = self.0.lock().unwrap();
        active.foreground += 1;
        if let Some((cancel, wake)) = &active.idle {
            cancel.cancel();
            wake.notify_one();
        }
        Admission::new(self, false)
    }
}

impl<'a> Admission<'a> {
    fn new(priority: &'a Priority, idle: bool) -> Self {
        Self {
            priority,
            idle,
            cancel: Cancel::default(),
            wake: Arc::default(),
        }
    }
}

impl Drop for Admission<'_> {
    fn drop(&mut self) {
        self.cancel.cancel();
        let mut active = self.priority.0.lock().unwrap();
        if self.idle {
            active.idle = None;
        } else {
            active.foreground -= 1;
        }
    }
}
