// SPDX-License-Identifier: AGPL-3.0-only
use super::driver::Driver;
use super::*;
use crate::children::script::{self, CODE_TOOL};
pub(super) use crate::children::spec::NAME;
use crate::children::{Children, WorkerSpec};
use psys_loop::Event as Input;
use psys_types::{Call, ChildGrant, ChildStarted, Entry, Item};

/// The host binds this adapter to the supplied child, never to the parent.
pub type ChildHands =
    dyn Fn(&SessionKey, &ChildGrant) -> Result<Arc<dyn Tools>, Error> + Send + Sync;

/// What the product wants to have back when this child ends. The parent's key and the approved call come in.
pub type ChildCarry = dyn Fn(&SessionKey, &Call) -> Option<Json> + Send + Sync;

/// Whether a call to this tool runs in a session of its own.
pub(super) fn opens_session(tool: &str) -> bool {
    tool == NAME || tool == CODE_TOOL
}

/// A fresh session of the parent's owner. The name only helps a reader.
pub(super) fn key(name: &str, parent: &SessionKey) -> Result<SessionKey, Error> {
    use std::io::Read;
    let mut nonce = [0; 16];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut nonce))
        .map_err(|_| Error::Invalid("cannot allocate child identity"))?;
    let label: String = name.chars().filter(char::is_ascii_alphanumeric).collect();
    Ok(SessionKey {
        owner: parent.owner.clone(),
        name: format!("child-{label}-{:032x}", u128::from_be_bytes(nonce)),
    })
}

pub(super) fn settings(items: &[Item]) -> Result<&Opening, Error> {
    match items.first().map(|i| &i.event) {
        Some(Entry::Opened(o)) => Ok(o),
        _ => Err(Error::Invalid("missing opening")),
    }
}

impl Driver {
    pub(super) async fn refuse_question(&mut self, act: Act) -> Result<(), Error> {
        let id = self
            .session
            .items()?
            .iter()
            .rev()
            .find_map(|item| match &item.event {
                Entry::Question { id, call, .. }
                    if item.run == self.session.run() && call.act == act =>
                {
                    Some(*id)
                }
                _ => None,
            })
            .ok_or(Error::Invalid("missing child question"))?;
        self.decide(id, Decision::No).await?;
        Ok(())
    }

    pub(super) fn child_grant(&self, call: &Call, opening: &Opening) -> Option<ChildGrant> {
        if call.tool == CODE_TOOL {
            return self.script_grant(call, opening);
        }
        // A pending approval cannot authorize a different task after erasure.
        if opening.parent.is_some()
            || call.tool != NAME
            || call.act.kind != Kind::Child
            || call.args.contains(psys_record::WITHDRAWN)
        {
            return None;
        }
        let spec = WorkerSpec::parse(&call.args)?;
        let worker = match &spec.kit {
            Some(kit) => Some(self.app.parts.kit_workers.get(kit)?),
            None => self.app.parts.worker.as_ref(),
        };
        spec.grant(
            &opening.grant,
            &opening.tools,
            self.run.turns,
            |name| {
                self.app.parts.child_hands.is_some()
                    && (self.app.parts.child_tools)(name)
                    && worker.is_none_or(|w| w.permits(name))
                    && self
                        .app
                        .parts
                        .external_tool
                        .as_ref()
                        .is_none_or(|tool| tool == name)
            },
            self.app.parts.classify,
        )
        // The call can narrow a kit it chose. The product's own worker
        // kit stays whole.
        .filter(|grant| spec.kit.is_some() || worker.is_none_or(|w| w.compatible(grant)))
    }

    pub(super) fn children_book(&self, items: &[Item]) -> Result<Children, Error> {
        Children::replay(self.session.key(), self.session.run(), items)
            .map_err(|_| Error::Invalid("invalid child history"))
    }

    pub(super) async fn authorize_child(
        &mut self,
        allowed: psys_permission::Allowed,
        grant: ChildGrant,
        carry: Option<Json>,
    ) -> Result<(), Error> {
        let act = allowed.call().act;
        let (call_id, call) = self.call(act)?;
        let name = if call.tool == CODE_TOOL {
            script::parse(&call.args).map_err(|_| Error::Invalid("missing program"))?;
            CODE_TOOL.into()
        } else {
            WorkerSpec::parse(&call.args)
                .ok_or(Error::Invalid("missing child task"))?
                .name
        };
        let start = ChildStarted {
            call_id,
            child: key(&name, self.session.key())?,
            grant,
            carry,
        };
        let mut book = self.children_book(self.session.items()?)?;
        match self.session.begin(vec![allowed]).await {
            Ok(_) => {}
            // A crash after begin but before the batch below leaves the
            // same proposal under judgment. Policy has just allowed it again.
            Err(psys_record::Refused::Duplicate)
                if self
                    .session
                    .proposed(self.session.run(), act.id)
                    .is_some_and(|seq| seq <= self.opened)
                    && !book.pending().any(|c| c.call_id == start.call_id) => {}
            Err(psys_record::Refused::Store(e)) => return Err(e.into()),
            Err(_) => return Err(Error::Invalid("child authorization rejected")),
        }
        // The queued Spawn cannot run until both the start and reducer input
        // have synced. Verify the actual receipt against the pre-write book.
        self.transition(
            Input::Allowed {
                id: act.id,
                rev: act.rev,
            },
            vec![Entry::ChildStarted(start.clone())],
        )
        .await?;
        let items = self.session.items()?;
        book.start(start, |entry| {
            items
                .iter()
                .rev()
                .find(|i| i.event == entry)
                .cloned()
                .ok_or_else(|| std::io::Error::other("missing child start"))
        })
        .map_err(|_| Error::Invalid("invalid child start"))
    }
}
