// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! One trusted stdio peer. The peer can address bridge sessions only in the
//! launch directory. Core sessions own execution, masking and recovery.
mod session;
mod wire;

use crate::cli::{
    Exit,
    T3Protocol::{self, Acp, Mcp},
};
use crate::program::Failure;
use crate::session::Input;
use psyche_permission::{Gate, Rules};
use psyche_types::{Call, SessionKey};
use serde_json::Value;
use session::Session;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io::{self, BufRead, Read, Write};
use std::path::Path;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
    mpsc,
};
use wire::{Wire, field, token};

#[derive(Clone, Default)]
pub(crate) struct Scope(Arc<AtomicBool>);

impl Scope {
    pub fn allows(tool: &str) -> bool {
        matches!(tool, "read" | "edit" | "write")
    }
    fn revoke(&self) {
        self.0.store(true, Ordering::Release)
    }
    fn enable(&self) {
        self.0.store(false, Ordering::Release)
    }
    pub fn gate(&self, key: &SessionKey) -> Gate {
        Gate::new(Box::new(Access(key.clone(), self.clone())))
    }
}

struct Access(SessionKey, Scope);
impl Rules for Access {
    fn may(&self, key: &SessionKey, call: &Call, approved: bool) -> Option<bool> {
        if key != &self.0
            || self.1.0.load(Ordering::Acquire)
            || !Scope::allows(&call.tool)
            || call.act.kind != crate::hands::classify(&call.tool)
        {
            return Some(false);
        }
        approved.then_some(true)
    }
}

fn nonce() -> io::Result<String> {
    let mut bytes = [0; 16];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(base16ct::lower::encode_string(&bytes))
}

enum Packet {
    Client(Value),
    Live(String, Input),
    End,
}

fn read(mut input: impl BufRead, tx: mpsc::SyncSender<Packet>) -> io::Result<()> {
    loop {
        let mut line = Vec::new();
        if input
            .by_ref()
            .take(1024 * 1024)
            .read_until(b'\n', &mut line)?
            == 0
        {
            return Ok(());
        }
        let value = if line.ends_with(b"\n") {
            serde_json::from_slice(&line).unwrap_or_default()
        } else {
            input.skip_until(b'\n')?;
            Value::Null
        };
        if tx.send(Packet::Client(value)).is_err() {
            return Ok(());
        }
    }
}

struct Server<'a> {
    wire: Wire<'a>,
    cwd: &'a Path,
    dir: &'a Path,
    tx: mpsc::SyncSender<Packet>,
    sessions: HashMap<String, Session>,
    initialized: bool,
}

impl Server<'_> {
    fn dispatch(&mut self, msg: Value) -> io::Result<()> {
        let id = &msg["id"];
        let params = &msg["params"];
        let mode = self.wire.mode;
        if msg["jsonrpc"] != "2.0" || msg.get("id").is_some() && !token(id) {
            return self.wire.error(&Value::Null, -32600, "Invalid request");
        }
        let Some(method) = msg["method"].as_str() else {
            if let Some(key) = id.as_str() {
                let approved = self.wire.approved(&msg);
                for session in self.sessions.values_mut() {
                    if session.decide(key, approved)? {
                        break;
                    }
                }
            }
            return Ok(());
        };
        if id.is_null() {
            match (mode, method) {
                (Acp, "session/cancel") => {
                    if let Some(session) =
                        field(params, "sessionId").and_then(|s| self.sessions.get_mut(s))
                    {
                        session.cancel()?;
                    }
                }
                (Mcp, "notifications/cancelled") => {
                    if let Some(session) = self
                        .sessions
                        .values_mut()
                        .find(|s| s.pending(&params["requestId"]))
                    {
                        session.cancel()?;
                    }
                }
                _ => {}
            }
            return Ok(());
        }
        if method == "initialize" && !self.initialized {
            self.initialized = true;
            return self.wire.initialize(id, params);
        }
        if !self.initialized || self.sessions.values().any(|s| s.pending(id)) {
            return self
                .wire
                .error(id, -32600, "Initialize first and use distinct request IDs");
        }
        let invalid = |wire: &mut Wire<'_>| wire.error(id, -32602, "Invalid parameters or session");
        let (args, load, text) = match (mode, method) {
            (_, "ping") => return self.wire.reply(id, serde_json::json!({})),
            (Acp, "session/new" | "session/load") => {
                if field(params, "cwd").map(Path::new) != Some(self.cwd)
                    || params
                        .get("mcpServers")
                        .is_some_and(|v| !v.as_array().is_some_and(Vec::is_empty))
                {
                    return invalid(&mut self.wire);
                }
                (params, method == "session/load", None)
            }
            (Acp, "session/prompt") => {
                let Some(text) = wire::prompt(params) else {
                    return invalid(&mut self.wire);
                };
                (params, false, Some(text))
            }
            (Mcp, "tools/list") => return self.wire.reply(id, wire::tools()),
            (Mcp, "tools/call") => {
                let args = &params["arguments"];
                match field(params, "name") {
                    Some("psyche_open")
                        if args.is_null()
                            || args
                                .as_object()
                                .is_some_and(|o| o.keys().all(|k| k == "sessionId")) =>
                    {
                        (args, args.get("sessionId").is_some(), None)
                    }
                    Some("psyche_prompt") if args.as_object().is_some_and(|o| o.len() == 2) => {
                        let Some(text) = field(args, "text") else {
                            return invalid(&mut self.wire);
                        };
                        (args, false, Some(text.into()))
                    }
                    _ => return invalid(&mut self.wire),
                }
            }
            _ => return self.wire.error(id, -32601, "Method not found"),
        };
        let name = field(args, "sessionId");
        if let Some(text) = text {
            let Some(session) = name.and_then(|n| self.sessions.get_mut(n)) else {
                return invalid(&mut self.wire);
            };
            let progress = &params["_meta"]["progressToken"];
            if !progress.is_null() && !token(progress) {
                return invalid(&mut self.wire);
            }
            return session.prompt(&mut self.wire, id, text, progress.clone());
        }
        let name = match name {
            Some(n) if load && n.len() == 32 && n.bytes().all(|b| b.is_ascii_hexdigit()) => {
                n.to_owned()
            }
            None if !load => nonce()?,
            _ => return invalid(&mut self.wire),
        };
        if self.sessions.len() >= 16 || self.sessions.contains_key(&name) {
            return invalid(&mut self.wire);
        }
        let Some(mut session) = Session::open(self.cwd, self.dir, &name, load, self.tx.clone())
        else {
            return self.wire.error(id, -32000, "Session unavailable");
        };
        session.announce(&mut self.wire, id, &name, load)?;
        self.sessions.insert(name, session);
        Ok(())
    }

    fn run(&mut self, rx: mpsc::Receiver<Packet>) -> io::Result<Exit> {
        for packet in rx {
            match packet {
                Packet::End => return Ok(Exit::Success),
                Packet::Client(msg) => self.dispatch(msg)?,
                Packet::Live(_, Input::Signal(exit)) => return Ok(exit),
                Packet::Live(name, Input::Live(event)) => {
                    if let Some(session) = self.sessions.get_mut(&name) {
                        session.event(&mut self.wire, &name, *event)?;
                    }
                }
                Packet::Live(..) => return Err(io::ErrorKind::BrokenPipe.into()),
            }
        }
        Err(io::ErrorKind::BrokenPipe.into())
    }
}

pub(crate) fn serve(
    mode: T3Protocol,
    cwd: &Path,
    input: impl BufRead + Send + 'static,
    out: &mut impl Write,
) -> Result<Exit, Failure> {
    let config = |e| Failure::new(Exit::Config, e);
    let settings = crate::config::gateway().map_err(config)?;
    if !crate::config::mask_credential(&settings.api_key) {
        return Err(config("bridge credentials must be at least eight bytes"));
    }
    let cwd = cwd.canonicalize()?;
    let home = crate::config::home().map_err(config)?;
    let digest = Sha256::digest(cwd.as_os_str().as_encoded_bytes());
    let dir = home
        .join("t3")
        .join(base16ct::lower::encode_string(&digest));
    let (tx, rx) = mpsc::sync_channel(64);
    let mut server = Server {
        wire: Wire {
            mode,
            out,
            elicit: false,
        },
        cwd: &cwd,
        dir: &dir,
        tx: tx.clone(),
        sessions: HashMap::new(),
        initialized: false,
    };
    std::thread::spawn(move || {
        let _ = read(input, tx.clone());
        let _ = tx.send(Packet::End);
    });
    let result = server.run(rx);
    let mut closed = Ok(());
    for session in server.sessions.into_values() {
        closed = closed.and(session.close());
    }
    closed?;
    Ok(result?)
}
