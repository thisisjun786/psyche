// SPDX-License-Identifier: AGPL-3.0-only
//! Which network addresses one job may reach. The default is all of them.
//!
//! An owner can narrow a single job, for example in a company that requires
//! it. Nothing here asks a person, and no other job is affected.
//! `psys-tools` enforces the choice.
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum OutboundPolicy {
    /// Ordinary network access, with nothing in between.
    #[default]
    Unrestricted,
    AllowList {
        /// A host name or address, or `*.example.com` for every name below
        /// `example.com`.
        hosts: BTreeSet<String>,
        /// Empty means every port.
        #[serde(default)]
        ports: BTreeSet<u16>,
    },
    DenyAll,
}

impl OutboundPolicy {
    /// Whether anything has to be enforced.
    #[must_use]
    pub fn restricts(&self) -> bool {
        *self != Self::Unrestricted
    }

    /// Whether the job may connect there.
    #[must_use]
    pub fn allows(&self, host: &str, port: u16) -> bool {
        match self {
            Self::Unrestricted => true,
            Self::DenyAll => false,
            Self::AllowList { hosts, ports } => {
                let host = plain(host);
                !host.is_empty()
                    && (ports.is_empty() || ports.contains(&port))
                    && hosts.iter().any(|rule| match rule.strip_prefix("*.") {
                        Some(parent) => host
                            .strip_suffix(&plain(parent))
                            .is_some_and(|name| name.len() > 1 && name.ends_with('.')),
                        None => host == plain(rule),
                    })
            }
        }
    }
}

/// One spelling for a name: no case, no brackets around IPv6 and no final dot.
fn plain(host: &str) -> String {
    let host = host
        .strip_prefix('[')
        .and_then(|host| host.strip_suffix(']'))
        .unwrap_or(host);
    host.strip_suffix('.').unwrap_or(host).to_ascii_lowercase()
}
