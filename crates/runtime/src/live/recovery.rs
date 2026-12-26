// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use super::*;
use psyche_loop::{Event as Input, Limits, Run, State};
use std::collections::HashSet;

pub(super) fn restore(
    bounds: Limits,
    session: &Session<Journal>,
    items: &[Item],
) -> Result<(Run, bool), Error> {
    let run_id = session.run();
    let mut withdrawn = HashSet::new();
    let mut parked = HashSet::new();
    let mut clean = false;
    let mut typed = items.iter().peekable();
    for (index, line) in session.read().iter().enumerate() {
        if let Some(item) = typed.next_if(|item| item.seq == index as u64 + 1) {
            // Opening words may arrive between a clean close and PowerOn.
            if clean && item.run == run_id && !matches!(item.event, Entry::Words(_)) {
                if matches!(item.event, Entry::Loop(Input::PowerOn)) {
                    parked.insert(item.seq);
                }
                clean = false;
            }
            continue;
        }
        if !line.0.contains("take-back ") && !line.0.contains("parked") {
            continue;
        }
        let raw: serde_json::Value = serde_json::from_str(&line.0)
            .map_err(|_| Error::Invalid("invalid journal metadata"))?;
        if raw["run"] != run_id.0 {
            continue;
        }
        if raw["note"] == "parked" {
            clean = true;
        } else if let Some(id) = raw["note"]
            .as_str()
            .and_then(|s| s.strip_prefix("take-back "))
            .and_then(|s| s.parse::<u64>().ok())
        {
            withdrawn.insert(id);
        }
    }
    let run = replay::restore(bounds, run_id, items, &withdrawn, &parked);
    Ok((run, clean))
}

impl Driver {
    pub(super) async fn resume(
        &mut self,
        items: &[Item],
        mut first: Option<(String, Delivery)>,
        clean: bool,
    ) -> Result<(), Error> {
        let continuing = self.active && !matches!(self.run.state, State::Stopping | State::Ended);
        if continuing && let Some((text, _)) = first.take() {
            // An unsuccessful reconciliation leaves its arrival at the tail.
            // An intervening placement, withdrawal or park makes it distinct.
            let retry = items.last().is_some_and(|i| {
                i.seq == self.opened
                    && i.run == self.session.run()
                    && matches!(&i.event, Entry::Words(m)
                        if m.delivery == Delivery::Boundary && m.text == text)
            });
            if !retry {
                self.say(text, Delivery::Boundary).await?;
            }
        }
        workers::settle(&mut self.session, items, self.app.parts.hands.as_deref()).await?;
        if continuing {
            if self.run.state != State::Ended {
                self.queue.clear();
                self.power_on(clean).await?;
            }
            return Ok(());
        }
        if self.run.state == State::Stopping {
            // Reconciliation confirmed the pending cut, even if its original
            // handle died before it could report Gone.
            self.input(Input::Gone {
                cut: self.run.cuts,
                sure: true,
            })
            .await?;
        }
        if self.active && self.run.state == State::Ended {
            self.effects().await?;
        }
        if let Some((text, delivery)) = first {
            self.say(text, delivery).await?;
        }
        Ok(())
    }

    async fn power_on(&mut self, clean: bool) -> Result<(), Error> {
        if !clean {
            return self.input(Input::PowerOn).await;
        }
        let deaths = (self.run.deaths, self.run.all_deaths);
        let bounds = self.run.limits;
        self.run.deaths = 0;
        self.run.all_deaths = 0;
        self.run.limits.deaths = u64::MAX;
        self.run.limits.all_deaths = u64::MAX;
        self.input(Input::PowerOn).await?;
        (self.run.deaths, self.run.all_deaths) = deaths;
        self.run.limits = bounds;
        Ok(())
    }
}
