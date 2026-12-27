// SPDX-License-Identifier: MIT
//! One fresh session on the public JSONL pipe. The core owns work and confirms its end.
#[cfg(test)]
mod tests;
mod wire;

use crate::Owner;
pub use psyche_types::{Delivery, SessionKey};
use serde_json::{Value, json};
use std::collections::HashSet;
pub use wire::{Direction, decode, max_request_bytes};

/// A handle to exactly one run. A closed mailbox must refuse words, even
/// when the run's terminal event is still in transit.
pub trait Work {
    fn words(&mut self, when: Delivery, text: &str) -> bool;
    /// Request cancellation. Only a later terminal event releases the slot.
    fn stop(&mut self);
}

struct Active<W> {
    run: String,
    work: W,
    stopping: bool,
}

/// Drive requests and terminal events serially on the same session.
/// No action, permission decision or journal write is performed here.
pub struct Slot<W> {
    key: SessionKey,
    seen: HashSet<u64>,
    active: Option<Active<W>>,
}

impl<W: Work> Slot<W> {
    /// The product authenticates the owner before opening a connection.
    pub fn new(owner: Owner, session: &str) -> Option<Self> {
        wire::token(session).then(|| Self {
            key: SessionKey {
                owner,
                name: session.into(),
            },
            seen: HashSet::new(),
            active: None,
        })
    }

    pub fn ready(&self) -> Value {
        json!({"type":"ready", "version":wire::SPEC["version"], "session":self.key.name, "resumed":false})
    }

    pub fn work(&self) -> Option<&W> {
        self.active.as_ref().map(|active| &active.work)
    }

    /// Start is called only for a valid prompt while idle. It receives the
    /// authenticated session, the new run ID and the initial text. None
    /// from start refuses the prompt. None from request awaits a stop event.
    pub fn request(
        &mut self,
        frame: &Value,
        start: impl FnOnce(&SessionKey, &str, &str) -> Option<W>,
    ) -> Option<Value> {
        let reject = |id: Option<u64>, cause: &str| {
            Some(json!({"type":"error","id":id,"run":null,"code":"invalid","cause":cause}))
        };
        let meaning = decode(Direction::Request, frame);
        if meaning == "invalid" {
            return reject(None, "Invalid request.");
        }
        let id = wire::integer(&frame["id"]).unwrap();
        if !self.seen.insert(id) {
            return reject(Some(id), "Duplicate request ID.");
        }
        let accepted =
            |run: &str| Some(json!({"type":"accepted","id":id,"run":run,"message":id.to_string()}));
        match meaning {
            "inspect" => {
                let run = self.active.as_ref().map(|a| &a.run);
                Some(json!({"type":"status","id":id,"run":run}))
            }
            "start" => {
                if self.active.is_some() {
                    return reject(Some(id), "Run in progress.");
                }
                // The prompt ID cannot be recycled for the lifetime of this slot.
                let run = id.to_string();
                let Some(work) = start(&self.key, &run, frame["text"].as_str().unwrap()) else {
                    return reject(Some(id), "Run refused.");
                };
                let response = accepted(&run);
                self.active = Some(Active {
                    run,
                    work,
                    stopping: false,
                });
                response
            }
            "cancel" | "interrupt" | "follow" => {
                let Some(active) = &mut self.active else {
                    return reject(Some(id), "No active run.");
                };
                if frame["run"] != active.run || active.stopping {
                    return reject(Some(id), "No matching live run.");
                }
                if meaning == "cancel" {
                    active.stopping = true;
                    active.work.stop();
                    return None;
                }
                let when = if meaning == "interrupt" {
                    Delivery::Immediate
                } else {
                    Delivery::FollowUp
                };
                if !active.work.words(when, frame["text"].as_str().unwrap()) {
                    return reject(Some(id), "Run no longer accepts words.");
                }
                accepted(&active.run)
            }
            _ => reject(Some(id), "Unsupported request."),
        }
    }

    /// Only forward a terminal event from the trusted core if this returns
    /// true. A late answer after cancellation cannot complete the run.
    pub fn finish(&mut self, event: &Value) -> bool {
        let Some(active) = &self.active else {
            return false;
        };
        if event["run"] != active.run {
            return false;
        }
        match decode(Direction::Event, event) {
            "completed" if !active.stopping => {}
            "stopped" | "failed" => {}
            _ => return false,
        }
        self.active = None;
        true
    }
}
