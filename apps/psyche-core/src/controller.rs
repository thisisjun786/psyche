// SPDX-License-Identifier: AGPL-3.0-only
//! Keep the caller's view of pending work. The runtime remains authoritative.
use crate::protocol::{Event, Request, When};
use std::collections::BTreeSet;

#[derive(Default)]
pub struct Controller {
    active: Option<String>,
    /// The active run was started by Psyche to keep a promise.
    own: bool,
    pending: BTreeSet<(u64, u64, String)>,
}

impl Controller {
    pub fn active(&self) -> Option<&str> {
        self.active.as_deref()
    }

    pub fn waiting(&self) -> bool {
        !self.pending.is_empty()
    }

    pub fn decision(&self, id: u64, allow: bool) -> Result<Request, &'static str> {
        let mut questions = self.pending.iter();
        let (act, revision, permission) = questions.next().ok_or("No open question.")?;
        if questions.next().is_some() {
            return Err("Which question? Use /yes or /no followed by RUN ACT REVISION PERMISSION.");
        }
        Ok(Request::Decision {
            id,
            run: self.active().ok_or("No matching run.")?.into(),
            act: *act,
            revision: *revision,
            permission: permission.clone(),
            allow,
            refusal_reason: None,
        })
    }

    /// Feed only current events here. A historical replay never opens an act.
    pub fn observe(&mut self, event: &Event) {
        match event {
            // Words can open a run before the previous run's end is delivered.
            Event::Accepted { id, run, .. } => {
                if self.active() != Some(run) {
                    self.own = *id == 0;
                    self.active = Some(run.clone());
                    self.pending.clear();
                }
            }
            Event::Status { run: Some(run), .. } => {
                self.active.get_or_insert_with(|| run.clone());
            }
            Event::Permission {
                run,
                act,
                revision,
                permission,
                ..
            } => {
                if self.active.get_or_insert_with(|| run.clone()) == run {
                    self.pending.insert((*act, *revision, permission.clone()));
                }
            }
            Event::PermissionClosed {
                run,
                act,
                revision,
                permission,
                ..
            } if self.active() == Some(run) => {
                self.pending.remove(&(*act, *revision, permission.clone()));
            }
            Event::Done { run, .. }
            | Event::Stopped { run, .. }
            | Event::Error { run: Some(run), .. }
                if self.active() == Some(run) =>
            {
                self.active = None;
                self.pending.clear();
            }
            _ => {}
        }
    }

    /// A caller can send a message before it hears of a run that no request
    /// started. The message then joins that run.
    pub fn joined(&self, request: Request) -> Request {
        match (request, &self.active) {
            (
                Request::Prompt {
                    id,
                    text,
                    files,
                    speaker,
                },
                Some(run),
            ) if self.own => Request::Words {
                id,
                run: run.clone(),
                when: When::Interrupt,
                text,
                files,
                speaker,
            },
            (request, _) => request,
        }
    }

    pub fn check(&self, request: &Request) -> Result<(), &'static str> {
        match request {
            Request::Prompt { .. }
            | Request::Shorten { .. }
            | Request::Compact { .. }
            | Request::ChangeModel { .. }
            | Request::SetMode { .. }
            | Request::UseSkill { .. }
            | Request::SetCase { .. }
            | Request::Close { .. }
                if self.active.is_some() =>
            {
                Err("A run is in progress.")
            }
            Request::Map { action, .. } if self.active.is_some() && action.adds() => {
                Err("A run is in progress.")
            }
            Request::Goal { action, .. } if self.active.is_some() && action.adds() => {
                Err("A run is in progress.")
            }
            Request::Words { run, .. }
            | Request::Stop { run, .. }
            | Request::Decision { run, .. }
                if Some(run.as_str()) != self.active() =>
            {
                Err("No matching run.")
            }
            Request::Decision {
                act,
                revision,
                permission,
                ..
            } if !self
                .pending
                .contains(&(*act, *revision, permission.clone())) =>
            {
                Err("No matching permission.")
            }
            _ => Ok(()),
        }
    }
}
