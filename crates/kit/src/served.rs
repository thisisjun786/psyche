// SPDX-License-Identifier: AGPL-3.0-only
//! One tool that this process serves itself, without a worker program.
//!
//! Its work starts only after the gate has released that exact call, and a stop
//! drops it. After a crash the product is asked what became of it.
use crate::{
    actions::{Local, gone},
    evidence,
};
use psys_outlets::BoxFuture;
use psys_session_journal::{
    Begun, Sessions,
    tools::{
        Effect, Gone, Identity, Launched, Pending, Release, Reopened, Running, Stopped, Survivors,
        Tools,
    },
};
use psys_types::{Act, ActResult, Kind, SessionKey};
use std::sync::Arc;

/// What a tool does with its arguments.
pub trait Serves: Send + Sync {
    /// Whether these arguments only look. It has to agree with
    /// [`hands::classify_call`](crate::hands::classify_call).
    fn kind(&self, args: &str) -> Kind;

    /// The whole work of one call. Nothing may happen before it is polled, and
    /// dropping it must end everything it started, at the latest when
    /// [`ended`](Self::ended) answers.
    ///
    /// # Errors
    /// Says what is wrong with the arguments. The call is refused then.
    fn act(&self, args: &str) -> Result<BoxFuture<'static, ActResult>, String>;

    /// Whether a call that was cut off took effect. This changes nothing.
    /// `None` if the arguments cannot have been this tool's.
    fn effect<'a>(&'a self, args: &str) -> Option<BoxFuture<'a, Effect>>;

    /// Wait for what dropped work still has to end, and say whether it is
    /// certain that nothing of it runs on. A stop asks this.
    fn ended(&self) -> BoxFuture<'static, bool> {
        Box::pin(std::future::ready(true))
    }
}

/// Serve the tool `name` beside the session's others.
#[must_use]
pub fn wrap(
    tools: Arc<dyn Tools>,
    sessions: Sessions,
    key: SessionKey,
    name: &'static str,
    serves: Arc<dyn Serves>,
) -> Arc<dyn Tools> {
    Arc::new(ServedTools {
        tools,
        sessions,
        key,
        name,
        serves,
    })
}

struct ServedTools {
    tools: Arc<dyn Tools>,
    sessions: Sessions,
    key: SessionKey,
    name: &'static str,
    serves: Arc<dyn Serves>,
}

impl ServedTools {
    /// What a launch without a process was asked to do, if it was this tool.
    fn recorded(&self, act: &Gone<'_>) -> Option<BoxFuture<'_, Effect>> {
        let receipt = act.receipt();
        let id = Act {
            id: receipt.act,
            rev: receipt.revision,
            kind: Kind::Outward,
        };
        let entries = self.sessions.current(&self.key).ok()?;
        let (_, tool, args) = evidence::proposal(&entries.items, receipt.run, &id)?;
        (tool == self.name)
            .then(|| self.serves.effect(args))
            .flatten()
    }
}

impl Tools for ServedTools {
    fn prerequisites(&self, begun: &Begun) -> Option<Vec<u64>> {
        if begun.call().tool == self.name {
            return Some(Vec::new());
        }
        self.tools.prerequisites(begun)
    }

    fn launch(&self, begun: Begun) -> BoxFuture<'_, Result<Box<dyn Pending>, String>> {
        if begun.call().tool != self.name {
            return self.tools.launch(begun);
        }
        Box::pin(async move {
            let call = begun.call();
            if begun.session() != &self.key || call.act.kind != self.serves.kind(&call.args) {
                return Err(format!("invalid {} authorization", self.name));
            }
            let work = self.serves.act(&call.args)?;
            let local = Local::reserve()?;
            Ok(Box::new(Waiting {
                expected: Launched {
                    run: begun.run(),
                    act: call.act.id,
                    revision: call.act.rev,
                    identity: local.identity(),
                },
                work: Work {
                    local,
                    serves: self.serves.clone(),
                    // Nothing runs before the release polls it.
                    result: Some(work),
                },
            }) as Box<dyn Pending>)
        })
    }

    fn reopen<'a>(&'a self, identity: &'a Identity) -> BoxFuture<'a, Reopened> {
        if identity.pid != 0 {
            return self.tools.reopen(identity);
        }
        Box::pin(async move { gone(identity) })
    }

    fn survivors<'a>(&'a self, identity: &'a Identity) -> BoxFuture<'a, Survivors> {
        if identity.pid != 0 {
            return self.tools.survivors(identity);
        }
        Box::pin(async move { matches!(gone(identity), Reopened::Gone).then(Vec::new) })
    }

    fn check<'a>(&'a self, act: Gone<'a>) -> BoxFuture<'a, Effect> {
        if act.receipt().identity.pid != 0 || act.session() != &self.key {
            return self.tools.check(act);
        }
        match self.recorded(&act) {
            Some(effect) => effect,
            None => self.tools.check(act),
        }
    }
}

struct Waiting {
    expected: Launched,
    work: Work,
}

impl Pending for Waiting {
    fn identity(&self) -> Identity {
        self.expected.identity.clone()
    }

    fn release(self: Box<Self>, permit: Release<'_>) -> Option<Box<dyn Running>> {
        (permit.receipt() == &self.expected).then(|| Box::new(self.work) as Box<dyn Running>)
    }
}

struct Work {
    local: Local,
    serves: Arc<dyn Serves>,
    result: Option<BoxFuture<'static, ActResult>>,
}

impl Running for Work {
    fn finish(&mut self) -> BoxFuture<'_, ActResult> {
        Box::pin(async move {
            // A cancelled wait keeps the work for the next one, or for a stop.
            let Some(result) = &mut self.result else {
                return ActResult::Unknown;
            };
            let result = result.await;
            self.result = None;
            result
        })
    }

    fn stop(self: Box<Self>) -> BoxFuture<'static, Stopped> {
        let Self {
            local,
            serves,
            result,
        } = *self;
        drop(result);
        Box::pin(async move {
            let gone = serves.ended().await;
            drop(local);
            Stopped {
                gone,
                text: String::new(),
            }
        })
    }
}
