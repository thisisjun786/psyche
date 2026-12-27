// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use super::{Input, Packet, Scope, Wire, nonce};
use crate::bridge::Bridge;
use crate::cli::{
    Options,
    T3Protocol::{Acp, Mcp},
};
use crate::controller::Controller;
use crate::live::App;
use crate::program::{Backend, Connection, Folder, Start};
use crate::protocol::{Event, Request, Role};
use serde_json::{Value, json};
use std::{collections::HashMap, io, path::Path, sync::mpsc};

struct Turn {
    id: Value,
    progress: Value,
    index: u64,
    loading: bool,
    stopping: bool,
}

pub(super) struct Session {
    connection: Bridge,
    scope: Scope,
    state: Controller,
    turn: Option<Turn>,
    // Only the server can construct a decision. Client replies select one
    // single-use request, never a tool, a run or replacement arguments.
    questions: HashMap<String, Request>,
}

impl Session {
    pub fn open(
        workspace: &Scope,
        dir: &Path,
        name: &str,
        resume: bool,
        tx: mpsc::SyncSender<Packet>,
    ) -> Option<Self> {
        let options = Options {
            session: Some(name.into()),
            engines: Some("none".into()),
            ..Default::default()
        };
        let folder = Folder::at(&workspace.folder, vec![], &options).ok()?;
        let scope = Scope {
            revoked: Default::default(),
            ..workspace.clone()
        };
        let (events, rx) = mpsc::sync_channel(32);
        let start = if resume { Start::Resume } else { Start::Either };
        let connection = App::for_bridge(scope.clone())
            .open(dir, options, start, folder, events)
            .ok()?;
        let mut state = Controller::default();
        // Ready and any recovery status are queued synchronously by Bridge::new.
        let Input::Live(ready) = rx.recv().ok()? else {
            return None;
        };
        if !matches!(*ready, Event::Ready{resumed,..} if resumed==resume) {
            return None;
        }
        let mut first = rx.try_recv().ok();
        if let Some(Input::Live(event)) = &first
            && matches!(**event, Event::Status { .. })
        {
            state.observe(event);
            first = None;
        }
        let key = name.to_owned();
        std::thread::spawn(move || {
            for input in first.into_iter().chain(rx) {
                if tx.send(Packet::Live(key.clone(), input)).is_err() {
                    break;
                }
            }
        });
        Some(Self {
            connection,
            scope,
            state,
            turn: None,
            questions: HashMap::new(),
        })
    }

    pub fn announce(
        &mut self,
        wire: &mut Wire<'_>,
        id: &Value,
        name: &str,
        resume: bool,
    ) -> io::Result<()> {
        if resume && wire.mode == Acp {
            for event in self.connection.send(Request::History { id: 1 })? {
                let Event::History { messages, .. } = event else {
                    return wire.error(id, -32000, "History unavailable");
                };
                for msg in messages {
                    match msg.role {
                        Role::User if msg.seq.is_none() => continue, // Never replay an injected note.
                        Role::User => wire.text(name, &msg.text, true)?,
                        Role::Assistant => wire.text(name, &msg.text, false)?,
                    }
                }
            }
        }
        if self.state.active().is_some() {
            self.turn = Some(Turn {
                id: id.clone(),
                progress: Value::Null,
                index: 0,
                loading: true,
                stopping: false,
            });
            Ok(())
        } else {
            wire.opened(id, name, resume, None)
        }
    }

    pub fn pending(&self, id: &Value) -> bool {
        self.turn.as_ref().is_some_and(|t| &t.id == id)
    }

    pub fn prompt(
        &mut self,
        wire: &mut Wire<'_>,
        id: &Value,
        text: String,
        progress: Value,
    ) -> io::Result<()> {
        let request = Request::Prompt { id: 1, text };
        if self.turn.is_some() || self.state.check(&request).is_err() {
            return wire.error(id, -32000, "Session is busy");
        }
        self.scope.enable();
        let events = self.connection.send(request)?;
        for event in events {
            if matches!(event, Event::Accepted { .. }) {
                self.state.observe(&event);
                self.turn = Some(Turn {
                    id: id.clone(),
                    progress,
                    index: 0,
                    loading: false,
                    stopping: false,
                });
                return Ok(());
            }
        }
        wire.error(id, -32000, "Turn was not started")
    }

    pub fn decide(&mut self, id: &str, approved: bool) -> io::Result<bool> {
        let Some(mut request) = self.questions.remove(id) else {
            return Ok(false);
        };
        if let Request::Decision { allow, .. } = &mut request {
            *allow = approved
        }
        if self.state.check(&request).is_ok() {
            self.connection.send(request)?;
        }
        Ok(true)
    }

    pub fn revoke(&self) {
        self.scope.revoke();
    }

    pub fn cancel(&mut self) -> io::Result<()> {
        self.revoke();
        self.questions.clear();
        let Some(turn) = &mut self.turn else {
            return Ok(());
        };
        turn.stopping = true;
        if let Some(run) = self.state.active() {
            let result = self.connection.send(Request::Stop {
                id: 1,
                run: run.to_owned(),
            })?;
            if !result.is_empty() {
                return Err(io::Error::other("Stop unconfirmed"));
            }
        }
        Ok(())
    }

    pub fn close(mut self) -> io::Result<()> {
        let stopped = self.cancel();
        self.connection.close().and(stopped)
    }

    pub fn event(&mut self, wire: &mut Wire<'_>, name: &str, event: Event) -> io::Result<()> {
        let Some(turn) = &mut self.turn else {
            return Ok(());
        };
        let Some(active) = self.state.active() else {
            return Ok(());
        };
        let run = match &event {
            Event::Text { run, .. }
            | Event::Permission { run, .. }
            | Event::PermissionClosed { run, .. }
            | Event::Done { run, .. }
            | Event::Stopped { run, .. }
            | Event::Error { run: Some(run), .. } => run,
            _ => return Ok(()),
        };
        if run != active {
            return Ok(());
        }
        self.state.observe(&event);
        match &event {
            Event::Text { text, .. } if !turn.stopping => {
                if wire.mode == Acp {
                    wire.text(name, text, false)?;
                } else if !turn.progress.is_null() {
                    turn.index += 1;
                    wire.progress(&turn.progress, turn.index, text)?;
                }
            }
            Event::Permission {
                act,
                revision,
                permission,
                ..
            } if !turn.stopping => {
                let id = nonce()?;
                self.questions.insert(
                    id.clone(),
                    Request::Decision {
                        id: 1,
                        run: run.clone(),
                        act: *act,
                        revision: *revision,
                        permission: permission.clone(),
                        allow: false,
                    },
                );
                if wire.mode == Mcp && !wire.elicit {
                    self.decide(&id, false)?;
                } else {
                    wire.ask(name, &id, &event)?;
                }
            }
            Event::PermissionClosed { permission, .. } => {
                self.questions.retain(
                    |_, q| !matches!(q,Request::Decision{permission:p,..} if p==permission),
                );
            }
            Event::Done { .. } | Event::Stopped { .. } | Event::Error { .. } => {
                self.questions.clear();
                let turn = self.turn.take().unwrap();
                let id = &turn.id;
                if matches!(event, Event::Error { .. }) {
                    return wire.error(id, -32000, "Turn failed or termination unconfirmed");
                }
                if turn.stopping || matches!(event, Event::Stopped { .. }) {
                    // MCP cancellation is a notification. The caller has discarded this request.
                    if wire.mode == Mcp {
                        return Ok(());
                    }
                    if turn.loading {
                        return wire.error(id, -32000, "Recovery cancelled");
                    }
                    return wire.reply(id, json!({"stopReason":"cancelled"}));
                }
                if let Event::Done { answer, .. } = event {
                    if turn.loading {
                        return wire.opened(id, name, true, Some(&answer));
                    }
                    let result = match wire.mode {
                        Acp => json!({"stopReason":"end_turn"}),
                        Mcp => json!({"content":[{"type":"text","text":answer}]}),
                    };
                    wire.reply(id, result)?;
                }
            }
            _ => {}
        }
        Ok(())
    }
}
