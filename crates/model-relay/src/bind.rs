// SPDX-License-Identifier: AGPL-3.0-only
//! Where a hub may listen. A worker token and whole conversations cross this
//! connection, so plain HTTP stays on this computer or inside an encrypted
//! overlay network, and nothing is ever served to the public internet.
use std::{
    fmt,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
};

/// The address a hub uses unless its owner names another one.
pub const DEFAULT: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 7979);

/// Why a hub does not start on an address.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Closed {
    /// The address is reachable from the public internet.
    Public,
    /// Every interface at once, without the owner's explicit choice and TLS.
    Everywhere,
    /// A LAN carries plain text for anyone on it to read.
    NeedsTls,
    /// No interface of this computer has the address.
    NotHere,
}

impl fmt::Display for Closed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Public => "a hub never listens on a public address. Use the address of a private network such as Tailscale",
            Self::Everywhere => "listening on every interface needs both --every-interface and TLS",
            Self::NeedsTls => "this address needs --tls-cert and --tls-key. Only this computer and the Tailscale or WireGuard interface work without TLS",
            Self::NotHere => "no network interface of this computer has this address",
        })
    }
}

impl std::error::Error for Closed {}

fn plain(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(ip, IpAddr::V4),
        IpAddr::V4(_) => ip,
    }
}

/// 100.64.0.0/10, which Tailscale uses and some providers use for customers.
const fn shared(ip: Ipv4Addr) -> bool {
    ip.octets()[0] == 100 && ip.octets()[1] >> 6 == 1
}

const fn link_local(ip: Ipv6Addr) -> bool {
    ip.segments()[0] & 0xffc0 == 0xfe80
}

/// Whether an address belongs to a private network or to this computer.
#[must_use]
pub fn private(ip: IpAddr) -> bool {
    match plain(ip) {
        IpAddr::V4(ip) => ip.is_loopback() || ip.is_private() || ip.is_link_local() || shared(ip),
        IpAddr::V6(ip) => ip.is_loopback() || ip.is_unique_local() || link_local(ip),
    }
}

/// Interfaces of overlay networks that encrypt what they carry.
fn encrypted(interface: &str) -> bool {
    ["tailscale", "wg", "utun"]
        .iter()
        .any(|name| interface.starts_with(name))
}

/// Decide from the interfaces that this computer has.
///
/// # Errors
/// Names what the address lacks.
pub(crate) fn judge(
    ip: IpAddr,
    tls: bool,
    everywhere: bool,
    interfaces: &[(String, IpAddr)],
) -> Result<(), Closed> {
    let ip = plain(ip);
    if ip.is_unspecified() {
        // Each connection from a public address is still closed.
        return if tls && everywhere {
            Ok(())
        } else {
            Err(Closed::Everywhere)
        };
    }
    if ip.is_loopback() {
        return Ok(());
    }
    if !private(ip) {
        return Err(Closed::Public);
    }
    let mut found = interfaces.iter().filter(|(_, own)| plain(*own) == ip);
    let Some((name, _)) = found.next() else {
        return Err(Closed::NotHere);
    };
    if tls || encrypted(name) {
        Ok(())
    } else {
        Err(Closed::NeedsTls)
    }
}

/// Whether a server that a host runs itself may answer model calls at an
/// address. It still has to refuse each peer that is not [`private`].
///
/// # Errors
/// Names what the address lacks, or fails if the interfaces cannot be listed.
pub fn allowed(ip: IpAddr, tls: bool, everywhere: bool) -> std::io::Result<()> {
    judge(ip, tls, everywhere, &interfaces()?)
        .map_err(|why| std::io::Error::new(std::io::ErrorKind::PermissionDenied, why))
}

pub(crate) fn interfaces() -> std::io::Result<Vec<(String, IpAddr)>> {
    let found = if_addrs::get_if_addrs()?;
    Ok(found
        .into_iter()
        .map(|one| (one.name.clone(), one.ip()))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_this_computer_and_an_encrypted_network_work_without_tls() {
        let ip = |text: &str| text.parse::<IpAddr>().unwrap();
        let here = [
            ("lo".to_owned(), ip("127.0.0.1")),
            ("eth0".into(), ip("192.168.1.5")),
            ("eth0".into(), ip("203.0.113.7")),
            ("eth1".into(), ip("100.70.0.9")),
            ("tailscale0".into(), ip("100.101.102.103")),
            ("wg0".into(), ip("10.8.0.1")),
            ("utun4".into(), ip("fd7a:115c:a1e0::1")),
        ];
        let judge = |text, tls, everywhere| judge(ip(text), tls, everywhere, &here);
        for open in [
            "127.0.0.1",
            "::1",
            "100.101.102.103",
            "10.8.0.1",
            "fd7a:115c:a1e0::1",
        ] {
            assert_eq!(judge(open, false, false), Ok(()), "{open}");
        }
        // The same range on another interface is a provider's network.
        for lan in ["192.168.1.5", "100.70.0.9"] {
            assert_eq!(judge(lan, false, true), Err(Closed::NeedsTls), "{lan}");
            assert_eq!(judge(lan, true, false), Ok(()), "{lan}");
        }
        assert_eq!(judge("10.8.0.2", true, false), Err(Closed::NotHere));
        for public in ["203.0.113.7", "8.8.8.8", "2001:db8::1", "::ffff:8.8.8.8"] {
            assert_eq!(judge(public, true, true), Err(Closed::Public), "{public}");
        }
        for every in ["0.0.0.0", "::"] {
            for (tls, everywhere) in [(false, false), (true, false), (false, true)] {
                assert_eq!(judge(every, tls, everywhere), Err(Closed::Everywhere));
            }
            assert_eq!(judge(every, true, true), Ok(()));
        }
    }
}
