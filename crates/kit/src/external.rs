// SPDX-License-Identifier: AGPL-3.0-only
//! Join external tool servers to a session, for any core.
//!
//! The client in `psys_tools::mcp` only carries messages, and it comes with the feature
//! `tools`. Here each call passes the same gate, journal and launch receipt as every
//! other tool. A server grants nothing, and what it says about its own tools changes
//! no approval.
#[cfg(feature = "tools")]
mod client;

#[cfg(feature = "tools")]
pub use client::External;
use psys_outlets::catalog::called;
#[cfg(feature = "tools")]
pub use psys_tools::mcp::{Link, Server, shown};
/// Calls a tool that [`FIND`] returned, under the host's usual approval.
pub use psys_types::CALL_TOOL as CALL;
/// Looks up tools of the external servers. It changes nothing.
pub use psys_types::structured::FIND_TOOL as FIND;
use psys_types::{Kind, structured};
use std::borrow::Cow;
use std::collections::BTreeSet;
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

/// Whether this is an external tool, the lookup, or the call of one.
#[must_use]
pub fn is(tool: &str) -> bool {
    structured::declares(tool)
}

/// The external tools that the host declared to change nothing. Only the person
/// or the product can name one. A server cannot.
#[derive(Clone, Debug, Default)]
pub struct ReadOnly(Arc<BTreeSet<String>>);

impl ReadOnly {
    /// The kind of one call. Pass it as `Parts::classify_call` together with
    /// [`external_gate`](crate::hands::external_gate), so that both agree.
    #[must_use]
    pub fn kind(&self, tool: &str, args: &str) -> Kind {
        if is(tool) && self.0.contains(&*named(tool, args)) {
            Kind::Read
        } else {
            crate::hands::classify_call(tool, args)
        }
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
