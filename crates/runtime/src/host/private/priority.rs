// SPDX-License-Identifier: AGPL-3.0-only
use std::sync::Mutex;

use psyche_outlets::{Cancel, run::Urgency};

#[derive(Default)]
pub(super) struct Priority(Mutex<Active>);

#[derive(Default)]
struct Active {
    foreground: usize,
    idle: Option<Cancel>,
}

pub(super) struct Admission<'a> {
    priority: &'a Priority,
    idle: bool,
    pub cancel: Cancel,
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
        active.idle = Some(admission.cancel.clone());
        Some(admission)
    }

    pub fn foreground(&self) -> Admission<'_> {
        let mut active = self.0.lock().unwrap();
        active.foreground += 1;
        let idle = active.idle.clone();
        drop(active);
        if let Some(cancel) = idle {
            cancel.cancel();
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
