// SPDX-License-Identifier: AGPL-3.0-only
//! One trusted stdio peer. The peer can address bridge sessions only in the
//! launch directory. Core sessions own execution, masking and recovery.
mod session;
mod wire;

use crate::cli::{
    Exit,
    T3Protocol::{self, Acp, Mcp},
};
use crate::hands::Workspace;
use crate::program::Failure;
use crate::session::Input;
use psys_permission::{Gate, Rules};
use psys_types::{Call, SessionKey};
use serde_json::Value;
use session::{Registration, Session};
use sha2::{Digest, Sha256};
use std::collections::{BTreeSet, HashMap};
use std::io::{self, BufRead, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
    mpsc,
};
use wire::{Wire, field};

#[derive(Clone)]
pub(crate) struct Scope {
    revoked: Arc<AtomicBool>,
    folder: PathBuf,
    identity: (u64, u64),
}

fn identity(path: &Path) -> io::Result<(u64, u64)> {
    let metadata = path.metadata()?;
    Ok((metadata.dev(), metadata.ino()))
}

impl Scope {
    fn new(cwd: &Path) -> io::Result<Self> {
        Ok(Self {
            revoked: Arc::default(),
            folder: cwd.to_owned(),
            identity: identity(cwd)?,
        })
    }

    /// The tools of a worker: looking, changing files and commands.
    pub fn allows(tool: &str) -> bool {
        crate::hands::worker_tool(tool)
    }
    fn revoke(&self) {
        self.revoked.store(true, Ordering::Release)
    }
    fn enable(&self) {
        self.revoked.store(false, Ordering::Release)
    }
    /// With a `workspace`, calls run at once unless they cross it. Without one,
    /// every change needs an answer.
    pub fn gate(
        &self,
        key: &SessionKey,
        plan: bool,
        tools: Option<BTreeSet<String>>,
        workspace: Option<Workspace>,
    ) -> Gate {
        Gate::new(Box::new(Access {
            key: key.clone(),
            scope: self.clone(),
            plan,
            tools,
            workspace,
        }))
    }
}

struct Access {
    plan: bool,
    tools: Option<BTreeSet<String>>,
    key: SessionKey,
    scope: Scope,
    workspace: Option<Workspace>,
}
impl Rules for Access {
    fn may(&self, key: &SessionKey, call: &Call, approved: bool) -> Option<bool> {
        if key != &self.key
            || self.scope.revoked.load(Ordering::Acquire)
            || !Scope::allows(&call.tool)
            || (self.plan && call.act.kind != psys_types::Kind::Read)
            || self
                .tools
                .as_ref()
                .is_some_and(|tools| !tools.contains(&call.tool))
            || call.act.kind != crate::hands::classify(&call.tool)
            || identity(&self.scope.folder).ok() != Some(self.scope.identity)
        {
            return Some(false);
        }
        let free = match &self.workspace {
            Some(workspace) => workspace.crossing(call).is_none(),
            None => call.act.kind == psys_types::Kind::Read,
        };
        (free || approved).then_some(true)
    }

    /// An approved call that never started runs after a restart if it would run
    /// without the question too.
    fn may_resume(&self, key: &SessionKey, call: &Call) -> bool {
        self.workspace.is_some() && self.may(key, call, false) == Some(true)
    }
}

/// Whether an ACP client asks for this folder. It may name it through a link,
/// such as `/var` for `/private/var` on macOS. A folder that is gone matches
/// nothing. [`identity`] still decides whether it is the one that was opened.
fn names(cwd: Option<&str>, folder: &Path) -> bool {
    cwd.map(Path::new)
        .filter(|cwd| cwd.is_absolute())
        .and_then(|cwd| cwd.canonicalize().ok())
        .is_some_and(|cwd| cwd == folder)
}

/// The names of the MCP servers an ACP client offers, or `None` if it is no
/// list of servers. T3 Code always offers its own. They are never started or
/// called, because the session keeps to its own tools, and nothing but the
/// name is read, since a server can carry a credential.
fn offered(params: &Value) -> Option<Vec<String>> {
    let Some(servers) = params.get("mcpServers") else {
        return Some(vec![]);
    };
    let name = |server: &Value| Some(field(server, "name")?.to_owned());
    servers.as_array()?.iter().map(name).collect()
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
    scope: Scope,
    dir: &'a Path,
    tx: mpsc::SyncSender<Packet>,
    sessions: HashMap<String, Session>,
    initialized: bool,
}

impl Server<'_> {
    /// Correlation tokens are echoed verbatim.
    fn token(id: &Value) -> bool {
        match id {
            Value::Number(n) => n.is_i64(),
            Value::String(text) => !text.is_empty() && text.len() <= 256,
            _ => false,
        }
    }

    fn dispatch(&mut self, msg: Value) -> io::Result<()> {
        let id = &msg["id"];
        let params = &msg["params"];
        let mode = self.wire.mode;
        if msg["jsonrpc"] != "2.0" || msg.get("id").is_some() && !Self::token(id) {
            return self.wire.error(&Value::Null, -32600, "Invalid request");
        }
        let Some(method) = msg["method"].as_str() else {
            if msg.get("method").is_some() || msg.get("params").is_some() {
                return self.wire.error(id, -32600, "Invalid request");
            }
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
        let mut unconnected = vec![];
        let (args, load, text) = match (mode, method) {
            (_, "ping") => return self.wire.reply(id, serde_json::json!({})),
            (Acp, "session/new" | "session/load") => {
                let Some(servers) =
                    offered(params).filter(|_| names(field(params, "cwd"), &self.scope.folder))
                else {
                    return invalid(&mut self.wire);
                };
                unconnected = servers;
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
        // MCP routes updates solely by token, including when open resumes a turn.
        let progress = match mode {
            Mcp => &params["_meta"]["progressToken"],
            Acp => &Value::Null,
        };
        if !progress.is_null()
            && (!Self::token(progress) || self.sessions.values().any(|s| s.streaming(progress)))
        {
            return invalid(&mut self.wire);
        }
        let name = field(args, "sessionId");
        if let Some(text) = text {
            let Some(name) = name else {
                return invalid(&mut self.wire);
            };
            let Some(session) = self.sessions.get_mut(name) else {
                return invalid(&mut self.wire);
            };
            return session.prompt(&mut self.wire, id, name, text, progress.clone());
        }
        if identity(&self.scope.folder).ok() != Some(self.scope.identity) {
            return invalid(&mut self.wire);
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
        let Some((mut session, events)) = Session::open(&self.scope, self.dir, &name, load) else {
            return self.wire.error(id, -32000, "Session unavailable");
        };
        session.unconnected = unconnected;
        let Some(session) = session.announce(&mut self.wire, id, &name, load, progress)? else {
            return Ok(());
        };
        // A failed load must never forward events into a later retry with the same ID.
        let tx = self.tx.clone();
        self.sessions.insert(name.clone(), session);
        std::thread::spawn(move || {
            for input in events {
                if tx.send(Packet::Live(name.clone(), input)).is_err() {
                    break;
                }
            }
        });
        Ok(())
    }

    fn run(&mut self, rx: mpsc::Receiver<Packet>) -> io::Result<Exit> {
        for packet in rx {
            match packet {
                Packet::End => return Ok(Exit::Success),
                Packet::Client(msg) => self.dispatch(msg)?,
                Packet::Live(_, Input::Signal(exit)) => return Ok(exit),
                Packet::Live(name, Input::Live(event)) => {
                    if let std::collections::hash_map::Entry::Occupied(mut slot) =
                        self.sessions.entry(name.clone())
                        && slot.get_mut().event(&mut self.wire, &name, *event)?
                            == Registration::Close
                    {
                        slot.remove().close()?;
                    }
                }
                // This client shows none of these, so a promise waits for another
                // conversation.
                Packet::Live(_, Input::Shown(..) | Input::Due(_)) => {}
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
    let calls = crate::calls::Calls::from_env().map_err(|e| Failure::new(Exit::Config, e))?;
    // Report settings that no session could open with before serving any.
    let mut keys = settings
        .map(crate::config::Gateway::into_hidden)
        .unwrap_or_default();
    keys.extend(calls.hidden());
    crate::config::mask_keychain(&mut keys).map_err(|e| Failure::new(Exit::Config, e))?;
    psys_model::judgment::JudgmentGateway::from_env().map_err(config)?;
    if let Ok(address) = std::env::var(crate::database::SETTING)
        && address != crate::database::MANAGED
    {
        psys_ledger_pg::local_config(&address).map_err(|_| config(crate::database::INVALID))?;
    }
    let cwd = cwd.canonicalize()?;
    let home = crate::config::home().map_err(config)?;
    let scope = Scope::new(&cwd)?;
    let digest = Sha256::new()
        .chain_update(cwd.as_os_str().as_encoded_bytes())
        .chain_update(scope.identity.0.to_be_bytes())
        .chain_update(scope.identity.1.to_be_bytes())
        .finalize();
    let dir = home
        .join("t3")
        .join(base16ct::lower::encode_string(&digest));
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&home)?;
    let (tx, rx) = mpsc::sync_channel(64);
    let mut server = Server {
        wire: Wire {
            mode,
            out,
            elicit: false,
        },
        scope,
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
    for session in server.sessions.values() {
        session.revoke();
    }
    let mut closed = Ok(());
    for session in server.sessions.into_values() {
        closed = closed.and(session.close());
    }
    closed?;
    Ok(result?)
}
