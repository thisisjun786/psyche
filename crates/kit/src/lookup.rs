// SPDX-License-Identifier: AGPL-3.0-only
//! A tool that reads something this process already holds, such as the host's own
//! text or the state of its engines. It starts no worker and changes nothing.
use crate::actions::{Local, gone};
use psys_outlets::BoxFuture;
use psys_record::Begun;
use psys_record::tools::{
    Effect, Gone, Identity, Launched, Pending, Release, Reopened, Running, Stopped, Survivors,
    Tools,
};
use psys_types::ActResult;
use std::sync::Arc;

/// The tool that tells how the engines of this process are. The product answers it.
pub const STATUS: &str = "engine_status";

pub trait Lookup: Send + Sync {
    /// The name of the one tool this answers.
    /// [`hands::classify`](crate::hands::classify) must know it as a read.
    fn tool(&self) -> &str;

    /// The gate has already allowed the call.
    fn answer<'a>(&'a self, args: &'a str) -> BoxFuture<'a, ActResult>;
}

/// Serve `lookup` beside the session's other tools.
#[must_use]
pub fn wrap(tools: Arc<dyn Tools>, lookup: Arc<dyn Lookup>) -> Arc<dyn Tools> {
    Arc::new(LookupTools { tools, lookup })
}

struct LookupTools {
    tools: Arc<dyn Tools>,
    lookup: Arc<dyn Lookup>,
}

impl Tools for LookupTools {
    fn prerequisites(&self, begun: &Begun) -> Option<Vec<u64>> {
        if begun.call().tool == self.lookup.tool() {
            return Some(Vec::new());
        }
        self.tools.prerequisites(begun)
    }

    fn launch(&self, begun: Begun) -> BoxFuture<'_, Result<Box<dyn Pending>, String>> {
        if begun.call().tool != self.lookup.tool() {
            return self.tools.launch(begun);
        }
        Box::pin(async move {
            let result = self.lookup.answer(&begun.call().args).await;
            let local = Local::reserve()?;
            let act = begun.call().act;
            Ok(Box::new(Ready {
                expected: Launched {
                    run: begun.run(),
                    act: act.id,
                    revision: act.rev,
                    identity: local.identity(),
                },
                _local: local,
                result,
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
        self.tools.check(act)
    }
}

struct Ready {
    expected: Launched,
    _local: Local,
    result: ActResult,
}

impl Pending for Ready {
    fn identity(&self) -> Identity {
        self.expected.identity.clone()
    }

    fn release(self: Box<Self>, permit: Release<'_>) -> Option<Box<dyn Running>> {
        if permit.receipt() != &self.expected {
            return None;
        }
        Some(self)
    }
}

impl Running for Ready {
    fn finish(&mut self) -> BoxFuture<'_, ActResult> {
        let result = self.result.clone();
        Box::pin(async move { result })
    }

    fn stop(self: Box<Self>) -> BoxFuture<'static, Stopped> {
        Box::pin(async {
            Stopped {
                gone: true,
                text: String::new(),
            }
        })
    }
}
