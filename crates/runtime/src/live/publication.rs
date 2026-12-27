// SPDX-License-Identifier: MIT
//! The worker gate controls both the first preview and durable replay.
use super::{Error, EventKind, Publication, WORKERS, driver::Driver};
use psyche_loop::Why;
use psyche_record::publication::{DISCARDED, PENDING, RELEASED};
use psyche_types::Entry;

impl Driver {
    async fn decision(&mut self, note: &str) -> Result<(), Error> {
        if self.session.stored_text(note) != note {
            return Err(Error::Unavailable(crate::Module::Mnemosyne));
        }
        self.session.note(note).await?;
        let saved = self
            .session
            .read()
            .last()
            .and_then(|line| serde_json::from_str::<serde_json::Value>(&line.0).ok());
        if !saved.is_some_and(|v| v["note"] == note) {
            return Err(Error::Unavailable(crate::Module::Mnemosyne));
        }
        Ok(())
    }

    fn guarded_answer(&self) -> bool {
        !self.app.child
            && WORKERS
                .iter()
                .any(|(part, _)| self.app.health.required().contains(part))
    }

    pub(super) async fn hold_answer(&mut self) -> Result<(), Error> {
        if self.guarded_answer() {
            self.decision(PENDING).await?;
        }
        Ok(())
    }

    pub(super) async fn save_end(&mut self, entries: Vec<Entry>) -> Result<(), Error> {
        let held = self.held.is_some();
        let guarded = held
            || (self.guarded_answer()
                && Publication::pending(self.session.read(), self.session.run()));
        self.check_health()?;
        if !held {
            self.session.record_batch(entries).await?;
        }
        // The end append can overlap a worker halt. Only decide once it
        // has returned, leaving a pending end private on every failure path.
        self.check_health()?;
        let discard = self.run.why == Why::Stopped;
        if guarded {
            self.decision(if discard { DISCARDED } else { RELEASED })
                .await?;
        }

        // The receipt itself can overlap a halt. Serialize the final handoff
        // with the stop signal without holding a lock across any journal I/O.
        let run = self.session.run();
        let preview = if self.defer_preview() && self.run.why == Why::Answer {
            self.session
                .items()?
                .iter()
                .rev()
                .find_map(|item| match &item.event {
                    Entry::Ended {
                        answer: Some(text), ..
                    } if item.run == run && !text.is_empty() => Some(text),
                    _ => None,
                })
        } else {
            None
        };
        let released = self.app.health.release(|| {
            if let Some(text) = preview {
                self.feed.transient(run, EventKind::Text(text.clone()));
            }
            Some(())
        });
        if released.is_none() {
            if guarded && !discard {
                self.decision(PENDING).await?;
            }
            return self.check_health();
        }
        self.held = None;
        Ok(())
    }
}
