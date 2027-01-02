// SPDX-License-Identifier: AGPL-3.0-only
use super::{Input, Scope, Wire, nonce};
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
    /// What Core reported about this message. MCP repeats it in the result.
    notice: String,
    loading: bool,
    stopping: bool,
}

#[derive(Debug, PartialEq)]
pub(super) enum Registration {
    Keep,
    Close,
}

pub(super) struct Session<C = Bridge> {
    connection: C,
    scope: Scope,
    state: Controller,
    turn: Option<Turn>,
    // Only the server can construct a decision. Client replies select one
    // single-use request, never a tool, a run or replacement arguments.
    questions: HashMap<String, Request>,
    /// What the core must tell the person as the session opens.
    notice: Option<String>,
    /// MCP servers the client offered. Nothing connects to them.
    pub unconnected: Vec<String>,
}

impl Session {
    pub fn open(
        workspace: &Scope,
        dir: &Path,
        name: &str,
        resume: bool,
    ) -> Option<(Self, impl Iterator<Item = Input> + Send + use<>)> {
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
        let mut notice = None;
        if let Some(Input::Live(event)) = &first
            && let Event::PrivacyNotice { scope, .. } = &**event
        {
            notice = Some(scope.clone());
            first = rx.try_recv().ok();
        }
        if let Some(Input::Live(event)) = &first
            && matches!(**event, Event::Status { .. })
        {
            state.observe(event);
            first = None;
        }
        Some((
            Self {
                connection,
                scope,
                state,
                turn: None,
                questions: HashMap::new(),
                notice,
                unconnected: vec![],
            },
            first.into_iter().chain(rx),
        ))
    }
}

impl<C: Connection> Session<C> {
    pub fn announce(
        mut self,
        wire: &mut Wire<'_>,
        id: &Value,
        name: &str,
        resume: bool,
        progress: &Value,
    ) -> io::Result<Option<Self>> {
        if resume && wire.mode == Acp {
            let events = self.connection.send(Request::History { id: 1 });
            let Ok([Event::History { messages, .. }]) = events.as_deref() else {
                self.close()?;
                wire.error(id, -32000, "History unavailable")?;
                return Ok(None);
            };
            for msg in messages {
                match msg.role {
                    Role::User if msg.seq.is_none() => continue, // Never replay an injected note.
                    Role::User => wire.text(name, &msg.text, true)?,
                    Role::Assistant => wire.text(name, &msg.text, false)?,
                }
            }
        }
        // MCP has no message outside a call, so its open result holds this.
        if wire.mode == Acp
            && let Some(notice) = self.notice.take()
        {
            wire.text(name, &notice, false)?;
        }
        if self.state.active().is_some() {
            self.turn = Some(Turn {
                id: id.clone(),
                progress: progress.clone(),
                index: 0,
                notice: String::new(),
                loading: true,
                stopping: false,
            });
        } else {
            wire.opened(
                id,
                name,
                resume,
                None,
                self.notice.as_deref(),
                &self.unconnected,
            )?;
        }
        Ok(Some(self))
    }

    pub fn pending(&self, id: &Value) -> bool {
        self.turn.as_ref().is_some_and(|t| &t.id == id)
    }

    pub fn streaming(&self, token: &Value) -> bool {
        self.turn.as_ref().is_some_and(|t| &t.progress == token)
    }

    pub fn prompt(
        &mut self,
        wire: &mut Wire<'_>,
        id: &Value,
        name: &str,
        text: String,
        progress: Value,
    ) -> io::Result<()> {
        let request = Request::Prompt {
            id: 1,
            text,
            files: Vec::new(),
            speaker: None,
        };
        if self.turn.is_some() || self.state.check(&request).is_err() {
            return wire.error(id, -32000, "Session is busy");
        }
        self.scope.enable();
        let events = self.connection.send(request)?;
        // Core resolves withdrawal requests synchronously, without starting a run.
        let Some(event) = events.iter().find(|e| matches!(e, Event::Accepted { .. })) else {
            return wire.immediate_reply(id, name, &progress, &events);
        };
        // The person sees what Core kept before the model says anything.
        let notice = events.iter().find_map(|event| match event {
            Event::PrivacyNotice { scope, .. } => Some(format!("{scope}\n\n")),
            _ => None,
        });
        let mut index = 0;
        if let Some(notice) = &notice {
            if wire.mode == Acp {
                wire.text(name, notice, false)?;
            } else if !progress.is_null() {
                index = 1;
                wire.progress(&progress, index, notice)?;
            }
        }
        self.state.observe(event);
        self.turn = Some(Turn {
            id: id.clone(),
            progress,
            index,
            notice: notice.unwrap_or_default(),
            loading: false,
            stopping: false,
        });
        Ok(())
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

    pub fn event(
        &mut self,
        wire: &mut Wire<'_>,
        name: &str,
        event: Event,
    ) -> io::Result<Registration> {
        let Some(turn) = &mut self.turn else {
            return Ok(Registration::Keep);
        };
        let Some(active) = self.state.active() else {
            return Ok(Registration::Keep);
        };
        let run = match &event {
            Event::Text { run, .. }
            | Event::Progress { run, .. }
            | Event::Permission { run, .. }
            | Event::PermissionClosed { run, .. }
            | Event::Done { run, .. }
            | Event::Stopped { run, .. }
            | Event::Error { run: Some(run), .. } => run,
            _ => return Ok(Registration::Keep),
        };
        if run != active {
            return Ok(Registration::Keep);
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
            // ACP joins every message chunk into the answer. MCP has a place for this.
            Event::Progress { text, .. }
                if !turn.stopping && wire.mode == Mcp && !turn.progress.is_null() =>
            {
                turn.index += 1;
                wire.progress(&turn.progress, turn.index, text)?;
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
                        refusal_reason: None,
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
                let on_failure = if turn.loading {
                    Registration::Close
                } else {
                    Registration::Keep
                };
                // Only notifications/cancelled discards an outstanding MCP request.
                if wire.mode == Mcp && turn.stopping {
                    return Ok(on_failure);
                }
                if matches!(event, Event::Error { .. }) {
                    wire.error(id, -32000, "Turn failed or termination unconfirmed")?;
                } else if turn.stopping || matches!(event, Event::Stopped { .. }) {
                    if turn.loading {
                        wire.error(id, -32000, "Recovery stopped")?;
                    } else if wire.mode == Mcp {
                        wire.error(id, -32000, "Turn stopped")?;
                    } else {
                        wire.reply(id, json!({"stopReason":"cancelled"}))?;
                    }
                } else if let Event::Done { answer, .. } = event {
                    if turn.loading {
                        wire.opened(
                            id,
                            name,
                            true,
                            Some(&answer),
                            self.notice.as_deref(),
                            &self.unconnected,
                        )?;
                        return Ok(Registration::Keep);
                    }
                    wire.answer(id, &(turn.notice + &answer), None)?;
                    return Ok(Registration::Keep);
                }
                return Ok(on_failure);
            }
            _ => {}
        }
        Ok(Registration::Keep)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    struct Reader<'a>(&'a Cell<bool>);

    impl Connection for Reader<'_> {
        fn opened_at(&self) -> u64 {
            0
        }

        fn send(&mut self, request: Request) -> io::Result<Vec<Event>> {
            assert!(matches!(request, Request::History { .. }));
            Ok(vec![Event::Error {
                id: Some(1),
                run: None,
                code: "invalid".into(),
                cause: "unavailable".into(),
            }])
        }

        fn add_note(&mut self, _: String, _: &crate::guides::Snapshot) -> io::Result<()> {
            unreachable!()
        }

        fn close(self) -> io::Result<()> {
            self.0.set(true);
            Ok(())
        }
    }

    fn session(closed: &Cell<bool>) -> Session<Reader<'_>> {
        Session {
            connection: Reader(closed),
            scope: Scope::new(Path::new(".")).unwrap(),
            state: Controller::default(),
            turn: None,
            questions: HashMap::new(),
            notice: None,
            unconnected: vec![],
        }
    }

    #[test]
    fn a_failed_history_request_closes_the_writer_before_a_retry() {
        let closed = Cell::new(false);
        let mut bytes = Vec::new();
        let mut wire = Wire {
            mode: Acp,
            out: &mut bytes,
            elicit: false,
        };
        let loaded = session(&closed)
            .announce(&mut wire, &json!(5), "s", true, &Value::Null)
            .unwrap();
        assert!(loaded.is_none());
        assert!(closed.get());
        let reply: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(reply["id"], 5);
        assert!(reply.get("error").is_some());
    }

    #[test]
    fn mcp_reports_an_internal_stop_during_a_prompt_or_recovery() {
        for loading in [false, true] {
            let closed = Cell::new(false);
            let mut s = session(&closed);
            s.state.observe(&Event::Status {
                id: 0,
                run: Some("1".into()),
                model: None,
                effort: None,
                provider: None,
                window: None,
                tally: None,
            });
            s.turn = Some(Turn {
                id: json!(7),
                loading,
                stopping: false,
                index: 0,
                notice: String::new(),
                progress: Value::Null,
            });
            let mut bytes = Vec::new();
            let mut wire = Wire {
                mode: Mcp,
                out: &mut bytes,
                elicit: false,
            };
            let registration = s
                .event(
                    &mut wire,
                    "s",
                    Event::Stopped {
                        seq: 3,
                        run: "1".into(),
                    },
                )
                .unwrap();
            let reply: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(reply["id"], 7);
            assert!(reply.get("error").is_some());
            assert!(!s.pending(&json!(7)));
            assert_eq!(
                registration,
                if loading {
                    Registration::Close
                } else {
                    Registration::Keep
                }
            );
        }
    }
}
