// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
#![doc = include_str!("../README.md")]
#![forbid(unsafe_code)]

mod file;
pub use file::FileStore;
pub use psyche_outlets::Store;
use psyche_outlets::store::{Opened, StoreError, Writer};
use psyche_permission::{Allowed, Gate, fingerprint};
use psyche_types::{Call, Json, Kind, SessionKey};
use serde_json::{Value, json};

#[derive(Debug)]
pub struct Begun {
    allowed: Allowed,
}

impl Begun {
    pub fn call(&self) -> &Call { self.allowed.call() }
    pub fn session(&self) -> &SessionKey { self.allowed.session() }
}

#[derive(Debug)]
pub enum Refused {
    OtherSession,
    OtherGate,
    Store(StoreError),
}

pub struct Session<S> {
    writer: Writer,
    lines: Vec<Json>,
    torn: bool,
    failed: Option<StoreError>,
    gate: u64,
    store: S,
}

fn identity(key: &SessionKey) -> Value {
    json!({
        "product": key.owner.product(),
        "person": key.owner.person(),
        "agent": key.owner.agent(),
        "name": key.name,
    })
}

fn recorded_call(allowed: &Allowed) -> Value {
    let call = allowed.call();
    let kind = match call.act.kind {
        Kind::Outward => "outward",
        Kind::Read => "read",
        Kind::Child => "child",
    };
    json!({
        "id": call.act.id,
        "rev": call.act.rev,
        "kind": kind,
        "tool": call.tool,
        "args": call.args,
        "print": fingerprint(call),
    })
}

impl<S: Store> Session<S> {
    pub async fn open(key: SessionKey, gate: &Gate, store: S) -> Result<Self, StoreError> {
        let Opened { writer, lines, torn } = store.open(key.clone()).await?;
        if writer.key() != &key { return Err(StoreError::Taken); }
        Ok(Self { writer, lines, torn, failed: None, gate: gate.id(), store })
    }

    pub fn key(&self) -> &SessionKey { self.writer.key() }
    pub fn torn(&self) -> bool { self.torn }
    pub fn read(&self) -> &[Json] { &self.lines }

    async fn append(&mut self, entry: Value) -> Result<(), StoreError> {
        if let Some(error) = &self.failed { return Err(error.clone()); }
        let after = self.lines.len() as u64;
        let line = Json(entry.to_string());
        // Cancellation during the await also requires reopening before continuing.
        self.failed = Some(StoreError::Unsure("append interrupted".into()));
        match self.store.append(&mut self.writer, after, std::slice::from_ref(&line)).await {
            Ok(seq) if seq == after + 1 => {
                self.lines.push(line);
                self.failed = None;
                Ok(())
            }
            result => {
                let error = result.err().unwrap_or_else(|| StoreError::Unsure("unexpected sequence".into()));
                self.failed = Some(error.clone());
                Err(error)
            }
        }
    }

    pub async fn note(&mut self, line: &str) -> Result<(), StoreError> {
        self.append(json!({"session": identity(self.key()), "note": line})).await
    }

    /// Validate the entire batch before writing a single durable record.
    pub async fn begin(&mut self, all: Vec<Allowed>) -> Result<Vec<Begun>, Refused> {
        if all.iter().any(|a| a.gate() != self.gate) {
            return Err(Refused::OtherGate);
        }
        if all.iter().any(|a| a.session() != self.key()) {
            return Err(Refused::OtherSession);
        }
        let Some(first) = all.first() else { return Ok(Vec::new()); };
        let entry = json!({
            "session": identity(first.session()),
            "allowed": all.iter().map(recorded_call).collect::<Vec<_>>(),
        });
        self.append(entry).await.map_err(Refused::Store)?;
        Ok(all.into_iter().map(|allowed| Begun { allowed }).collect())
    }
}
