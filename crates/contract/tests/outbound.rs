// SPDX-License-Identifier: AGPL-3.0-only
use psys_contract::outbound::OutboundPolicy;

fn list(hosts: &[&str], ports: &[u16]) -> OutboundPolicy {
    OutboundPolicy::AllowList {
        hosts: hosts.iter().map(|host| (*host).into()).collect(),
        ports: ports.iter().copied().collect(),
    }
}

#[test]
fn nothing_is_restricted_unless_an_owner_asks() {
    let policy = OutboundPolicy::default();
    assert!(!policy.restricts());
    for host in ["registry.npmjs.org", "github.com", "10.0.0.1", "[::1]"] {
        assert!(policy.allows(host, 443));
    }
}

#[test]
fn a_list_covers_exactly_what_it_names() {
    let policy = list(
        &["github.com", "*.crates.io", "::1", "10.0.0.7"],
        &[443, 22],
    );
    assert!(policy.restricts());
    for host in [
        "github.com",
        "GitHub.com.",
        "static.crates.io",
        "a.b.crates.io",
        "[::1]",
        "10.0.0.7",
    ] {
        assert!(policy.allows(host, 443), "{host}");
        assert!(!policy.allows(host, 80), "{host}");
    }
    for host in [
        "crates.io",
        ".crates.io",
        "evilcrates.io",
        "github.com.evil.org",
        "api.github.com",
        "10.0.0.70",
        "",
    ] {
        assert!(!policy.allows(host, 443), "{host}");
    }
    assert!(list(&["example.com"], &[]).allows("example.com", 8443));
    assert!(!list(&[], &[]).allows("example.com", 443));
    assert!(!OutboundPolicy::DenyAll.allows("localhost", 80));
}
