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

    pub fn allows(tool: &str) -> bool {
        matches!(tool, "read" | "edit" | "write")
    }
    fn revoke(&self) {
        self.revoked.store(true, Ordering::Release)
    }
    fn enable(&self) {
        self.revoked.store(false, Ordering::Release)
    }
    pub fn gate(&self, key: &SessionKey, plan: bool, tools: Option<BTreeSet<String>>) -> Gate {
        Gate::new(Box::new(Access {
            key: key.clone(),
            scope: self.clone(),
            plan,
            tools,
        }))
    }
}

struct Access {
    plan: bool,
    tools: Option<BTreeSet<String>>,
    key: SessionKey,
    scope: Scope,
}
impl Rules for Access {
    fn may(&self, key: &SessionKey, call: &Call, approved: bool) -> Option<bool> {
        if key != &self.key
            || self.scope.revoked.load(Ordering::Acquire)
            || !Scope::allows(&call.tool)
            || (self.plan && call.act.kind != psyche_types::Kind::Read)
            || self
                .tools
                .as_ref()
                .is_some_and(|tools| !tools.contains(&call.tool))
            || call.act.kind != crate::hands::classify(&call.tool)
            || identity(&self.scope.folder).ok() != Some(self.scope.identity)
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
    scope: Scope,
    dir: &'a Path,
    tx: mpsc::SyncSender<Packet>,
    sessions: HashMap<String, Session>,
    initialized: bool,
    hidden: Vec<String>,
}

impl Server<'_> {
    // Correlation tokens are echoed verbatim. Reject one that would require masking.
    fn token(&self, id: &Value) -> bool {
        let number;
        let text = match id {
            Value::Number(n) if n.is_i64() => {
                number = n.to_string();
                number.as_str()
            }
            Value::String(text) if !text.is_empty() && text.len() <= 256 => text.as_str(),
            _ => return false,
        };
        let mut masker = psyche_record::StreamingMasker::new(self.hidden.clone());
        let mut safe = masker.push(text);
        safe.push_str(&masker.finish());
        safe == text
    }

    fn dispatch(&mut self, msg: Value) -> io::Result<()> {
        let id = &msg["id"];
        let params = &msg["params"];
        let mode = self.wire.mode;
        if msg["jsonrpc"] != "2.0" || msg.get("id").is_some() && !self.token(id) {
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
        let (args, load, text) = match (mode, method) {
            (_, "ping") => return self.wire.reply(id, serde_json::json!({})),
            (Acp, "session/new" | "session/load") => {
                if field(params, "cwd").map(Path::new) != Some(self.scope.folder.as_path())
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
        // MCP routes updates solely by token, including when open resumes a turn.
        let progress = match mode {
            Mcp => &params["_meta"]["progressToken"],
            Acp => &Value::Null,
        };
        if !progress.is_null()
            && (!self.token(progress) || self.sessions.values().any(|s| s.streaming(progress)))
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
        let Some((session, events)) = Session::open(&self.scope, self.dir, &name, load) else {
            return self.wire.error(id, -32000, "Session unavailable");
        };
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
    // Identifiers can be echoed before any session opens. Include the
    // auxiliary credentials that Core masks when it opens the journal.
    const SHORT: &str = "bridge credentials must be at least eight bytes";
    let judgment = std::env::var("PSYCHE_JUDGMENT_API_KEY").ok();
    let short = |s: &str| !crate::config::mask_credential(s);
    if settings.as_ref().is_some_and(|g| short(&g.api_key))
        || !calls.maskable()
        || judgment.as_deref().is_some_and(short)
    {
        return Err(config(SHORT));
    }
    let mut hidden = settings
        .map(crate::config::Gateway::into_hidden)
        .unwrap_or_default();
    hidden.extend(calls.hidden());
    hidden.extend(judgment);
    // That setting can be a reference to a file, so ask for the key itself.
    let dedicated = psyche_model::judgment::JudgmentGateway::from_env().map_err(config)?;
    if let Some(key) = dedicated.as_ref().and_then(|gateway| gateway.hidden()) {
        if short(key) {
            return Err(config(SHORT));
        }
        hidden.push(key.to_owned());
    }
    crate::config::mask_keychain(&mut hidden).map_err(|e| Failure::new(Exit::Config, e))?;
    if let Ok(address) = std::env::var(crate::database::SETTING)
        && address != crate::database::MANAGED
    {
        let (_, secrets) =
            psyche_seat_pg::local_config(&address).map_err(|_| config(crate::database::INVALID))?;
        // The whole address needs masking even for a passwordless socket.
        if secrets.iter().any(|s| s != &address && short(s)) {
            return Err(config(SHORT));
        }
        hidden.extend(secrets);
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
    if home.canonicalize()?.starts_with(&cwd) {
        return Err(config("keep the Psyche home outside the working folder"));
    }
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
        hidden,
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
