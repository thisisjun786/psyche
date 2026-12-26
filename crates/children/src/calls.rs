// SPDX-License-Identifier: MIT
use super::invalid;
use psyche_types::{Answer, Block, ChildHistory, RunId, Stop};
use std::{collections::HashMap, io};

struct Call {
    run: RunId,
    position: (u64, usize),
    // Pending answers the provider, even if permission is still undecided.
    deferred: bool,
}

#[derive(Default)]
pub(super) struct Calls(HashMap<String, Call>);

impl Calls {
    pub fn answer(&mut self, run: RunId, seq: u64, answer: &Answer) -> io::Result<()> {
        if self.0.values().any(|call| !call.deferred) {
            return Err(invalid("missing provider result"));
        }
        if answer.end == Some(Stop::Calls) {
            for (index, block) in answer.blocks.iter().enumerate() {
                let Block::Call { id, tool, .. } = block else {
                    continue;
                };
                let call = Call {
                    run,
                    position: (seq, index),
                    deferred: false,
                };
                if id.trim().is_empty()
                    || tool.trim().is_empty()
                    || self.0.insert(id.clone(), call).is_some()
                {
                    return Err(invalid("missing tool name or invalid call id"));
                }
            }
        }
        Ok(())
    }

    fn recorded(&self, run: RunId, id: &str) -> io::Result<&Call> {
        self.0
            .get(id)
            .filter(|c| c.run == run)
            .ok_or_else(|| invalid("missing recorded call"))
    }

    pub fn check_start(&self, run: RunId, id: &str, history: &ChildHistory) -> io::Result<()> {
        let call = self.recorded(run, id)?;
        // Deferral changes provider ordering only. A running child still
        // occupies its original position until its final settlement.
        if history
            .pending_in(run)
            .filter_map(|s| self.0.get(&s.call_id))
            .any(|other| other.position > call.position)
        {
            return Err(invalid("calls out of order"));
        }
        Ok(())
    }

    pub fn has_slot(&self, id: &str) -> bool {
        self.0.get(id).is_some_and(|call| !call.deferred)
    }

    fn check_slot(&self, run: RunId, id: &str) -> io::Result<()> {
        let call = self.recorded(run, id)?;
        if call.deferred
            || self
                .0
                .values()
                .any(|other| !other.deferred && other.position < call.position)
        {
            return Err(invalid("duplicate or out of order result"));
        }
        Ok(())
    }

    pub fn defer(&mut self, run: RunId, id: &str) -> io::Result<()> {
        self.check_slot(run, id)?;
        self.0.get_mut(id).expect("checked slot").deferred = true;
        Ok(())
    }

    pub fn finish(&mut self, run: RunId, id: &str, late: bool) -> io::Result<()> {
        if !late {
            self.check_slot(run, id)?;
        } else if !self.recorded(run, id)?.deferred {
            return Err(invalid("late result without pending call"));
        }
        self.0.remove(id);
        Ok(())
    }

    // The record writer synced placeholders for preceding slots in the
    // same batch. A late settlement leaves the current answer untouched.
    pub fn recorded_settlement(&mut self, run: RunId, id: &str) -> io::Result<()> {
        let call = self.recorded(run, id)?;
        if !call.deferred {
            let position = call.position;
            for other in self.0.values_mut().filter(|c| c.position < position) {
                other.deferred = true;
            }
        }
        self.0.remove(id);
        Ok(())
    }
}
