// SPDX-License-Identifier: AGPL-3.0-only
//! Join external tool servers to a session, for any core.
//!
//! The client in `psys_tools::mcp` only carries messages. Here each call passes
//! the same gate, journal and launch receipt as every other tool. A server
//! grants nothing, and what it says about its own tools changes no approval.
use crate::actions::{Local, gone};
use psys_outlets::BoxFuture;
use psys_record::{
    Begun,
    tools::{
        Effect, Gone, Identity, Launched, Pending, Release, Reopened, Running, Stopped, Survivors,
        Tools,
    },
};
pub use psys_tools::mcp::{CALL, FIND, Link, Server};
use psys_tools::mcp::{Flight, Servers, called};
use psys_types::{ActResult, Entry, Item, Kind, Opening, SessionKey};
use std::borrow::Cow;
use std::path::PathBuf;
use std::sync::Arc;

/// The tool a call is really for. A [`CALL`] stands for the tool it names, so
/// permission for one external tool says nothing about the next.
#[must_use]
pub fn named<'a>(tool: &'a str, args: &str) -> Cow<'a, str> {
    match called(args).filter(|_| tool == CALL) {
        Some((name, _)) => name.into(),
        None => tool.into(),
    }
}

/// The external tool servers of one session.
#[derive(Clone)]
pub struct External(Arc<Servers>);

impl External {
    /// Programs start in `folder`, the session's own. Nothing starts yet.
    ///
    /// # Errors
    ///
    /// Names the server whose settings are wrong.
    pub fn new(servers: Vec<Server>, folder: impl Into<PathBuf>) -> Result<Self, String> {
        Servers::new(servers, folder.into()).map(|servers| Self(Arc::new(servers)))
    }

    /// Complete the opening's tools. `recorded` is what the session already
    /// holds. A saved session keeps the tools it opened with, so its fixed part
    /// stays byte for byte the same whatever the settings say now. A new one
    /// without a server gets nothing.
    ///
    /// Only an eager server of a new session is contacted. Each returned line
    /// names one that is not available, and the session opens without its tools.
    pub async fn offer(&self, opening: &mut Opening, recorded: &[Item]) -> Vec<String> {
        if let Some(Entry::Opened(saved)) = recorded.first().map(|item| &item.event) {
            opening.tools.clone_from(&saved.tools);
            opening.grant.tools.clone_from(&saved.grant.tools);
            return Vec::new();
        }
        let (tools, absent) = self.0.opening().await;
        let names = tools.iter().map(|tool| tool.name.clone());
        opening.grant.tools.extend(names);
        opening.tools.extend(tools);
        absent
    }

    /// Serve the external tools beside the session's other ones.
    #[must_use]
    pub fn wrap(&self, tools: Arc<dyn Tools>, key: SessionKey) -> Arc<dyn Tools> {
        Arc::new(ExternalTools {
            servers: self.0.clone(),
            tools,
            key,
        })
    }

    /// The same for a session without any other tool.
    #[must_use]
    pub fn alone(&self, key: SessionKey) -> Arc<dyn Tools> {
        self.wrap(Arc::new(Nothing), key)
    }
}

struct Nothing;

impl Tools for Nothing {
    fn launch(&self, _: Begun) -> BoxFuture<'_, Result<Box<dyn Pending>, String>> {
        Box::pin(async { Err("There is no such tool.".into()) })
    }

    fn reopen<'a>(&'a self, _: &'a Identity) -> BoxFuture<'a, Reopened> {
        Box::pin(async { Reopened::CannotTell })
    }

    fn check<'a>(&'a self, _: Gone<'a>) -> BoxFuture<'a, Effect> {
        Box::pin(async { Effect::Unknown })
    }
}

struct ExternalTools {
    servers: Arc<Servers>,
    tools: Arc<dyn Tools>,
    key: SessionKey,
}

impl Tools for ExternalTools {
    fn prerequisites(&self, begun: &Begun) -> Option<Vec<u64>> {
        if self.servers.owns(&begun.call().tool) {
            return Some(Vec::new());
        }
        self.tools.prerequisites(begun)
    }

    fn launch(&self, begun: Begun) -> BoxFuture<'_, Result<Box<dyn Pending>, String>> {
        if !self.servers.owns(&begun.call().tool) {
            return self.tools.launch(begun);
        }
        Box::pin(async move {
            let call = begun.call();
            let kind = if call.tool == FIND {
                Kind::Read
            } else {
                Kind::Outward
            };
            if begun.session() != &self.key || call.act.kind != kind {
                return Err("session or tool kind does not match authorization".into());
            }
            let ask = match call.tool.as_str() {
                FIND => Ask::Find(call.args.clone()),
                CALL => {
                    let (tool, args) = called(&call.args)
                        .ok_or(format!("{CALL} needs a name and an object of arguments"))?;
                    Ask::Call(tool, args)
                }
                tool => Ask::Call(tool.into(), call.args.clone()),
            };
            let local = Local::reserve()?;
            Ok(Box::new(Request {
                expected: Launched {
                    run: begun.run(),
                    act: call.act.id,
                    revision: call.act.rev,
                    identity: local.identity(),
                },
                _local: local,
                servers: self.servers.clone(),
                ask: Some(ask),
                flight: Flight::default(),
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

    // No server can prove what a lost call did. The adapter below answers for
    // its own calls and calls everything else unknown.
    fn check<'a>(&'a self, act: Gone<'a>) -> BoxFuture<'a, Effect> {
        self.tools.check(act)
    }
}

enum Ask {
    Find(String),
    Call(String, String),
}

/// One allowed call. Nothing is sent before the journal released it.
struct Request {
    expected: Launched,
    _local: Local,
    servers: Arc<Servers>,
    /// Taken when it is sent, so a second `finish` cannot send it again.
    ask: Option<Ask>,
    flight: Flight,
}

impl Pending for Request {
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

impl Running for Request {
    fn finish(&mut self) -> BoxFuture<'_, ActResult> {
        Box::pin(async move {
            match self.ask.take() {
                Some(Ask::Find(args)) => self.servers.find(&args).await,
                Some(Ask::Call(tool, args)) => self.servers.call(&tool, &args, &self.flight).await,
                None => ActResult::Unknown,
            }
        })
    }

    fn stop(self: Box<Self>) -> BoxFuture<'static, Stopped> {
        Box::pin(async move {
            let text = if self.flight.sent() {
                "The server had the call when it was stopped, so it may have taken effect."
            } else {
                ""
            };
            Stopped {
                gone: self.servers.abort(&self.flight).await,
                text: text.into(),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_call_is_named_after_the_tool_it_reaches() {
        let args = r#"{"name":"mail__send","arguments":{}}"#;
        assert_eq!(named(CALL, args), "mail__send");
        assert_eq!(named(CALL, "{}"), CALL);
        assert_eq!(named("write", args), "write");
        assert_eq!(crate::hands::classify(FIND), Kind::Read);
        for tool in [CALL, "mail__send"] {
            assert_eq!(crate::hands::classify(tool), Kind::Outward);
            assert!(!crate::hands::worker_tool(tool));
        }
    }
}
