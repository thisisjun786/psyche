// SPDX-License-Identifier: AGPL-3.0-only
//! The one way out of a job with an allow list. It connects to listed hosts
//! and passes bytes through. It never opens an encrypted connection.
use psys_contract::outbound::OutboundPolicy;
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, Shutdown, TcpListener, TcpStream, ToSocketAddrs};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;

const MAX_HEAD: usize = 64 * 1024;
const CONNECT: Duration = Duration::from_secs(20);

pub(super) struct Proxy {
    port: u16,
    closed: Arc<AtomicBool>,
}

impl Proxy {
    pub(super) fn open(policy: OutboundPolicy) -> io::Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let port = listener.local_addr()?.port();
        let closed = Arc::new(AtomicBool::new(false));
        let ending = closed.clone();
        let policy = Arc::new(policy);
        std::thread::Builder::new()
            .name("outbound-proxy".into())
            .spawn(move || {
                loop {
                    let client = listener.accept();
                    if ending.load(Ordering::Acquire) {
                        return;
                    }
                    let Ok((client, _)) = client else {
                        // Out of descriptors, for example. Do not spin.
                        std::thread::sleep(Duration::from_millis(50));
                        continue;
                    };
                    let policy = policy.clone();
                    // Without a thread the client is dropped and can retry.
                    let _ = std::thread::Builder::new().spawn(move || {
                        let _ = serve(client, &policy);
                    });
                }
            })?;
        Ok(Self { port, closed })
    }

    pub(super) fn port(&self) -> u16 {
        self.port
    }
}

impl Drop for Proxy {
    fn drop(&mut self) {
        self.closed.store(true, Ordering::Release);
        // Wake the thread so that it closes the port.
        let _ = TcpStream::connect((Ipv4Addr::LOCALHOST, self.port));
    }
}

fn serve(mut client: TcpStream, policy: &OutboundPolicy) -> io::Result<()> {
    client.set_read_timeout(Some(CONNECT))?;
    let (head, rest) = head(&mut client)?;
    client.set_read_timeout(None)?;
    let Some(request) = Request::read(&head) else {
        return answer(&mut client, "400 Bad Request", "The request is not valid.");
    };
    let (host, port) = (&request.host, request.port);
    if !policy.allows(host, port) {
        let text = format!("The network policy of this job does not allow {host}:{port}.");
        return answer(&mut client, "403 Forbidden", &text);
    }
    let Some(mut server) = connect(host, port) else {
        let text = format!("{host}:{port} cannot be reached.");
        return answer(&mut client, "502 Bad Gateway", &text);
    };
    match &request.forward {
        None => client.write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")?,
        Some(head) => server.write_all(head.as_bytes())?,
    }
    server.write_all(&rest)?;
    let (mut from_client, mut to_server) = (client.try_clone()?, server.try_clone()?);
    std::thread::Builder::new().spawn(move || {
        let _ = io::copy(&mut from_client, &mut to_server);
        let _ = to_server.shutdown(Shutdown::Write);
    })?;
    let done = io::copy(&mut server, &mut client);
    let _ = client.shutdown(Shutdown::Both);
    let _ = server.shutdown(Shutdown::Both);
    done.map(|_| ())
}

/// The request head, and what the client already sent after it.
fn head(client: &mut TcpStream) -> io::Result<(String, Vec<u8>)> {
    let mut bytes = Vec::new();
    let mut chunk = [0; 4096];
    loop {
        let read = client.read(&mut chunk)?;
        if read == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        let from = bytes.len().saturating_sub(3);
        bytes.extend_from_slice(&chunk[..read]);
        if let Some(at) = bytes[from..].windows(4).position(|w| w == b"\r\n\r\n") {
            let rest = bytes.split_off(from + at + 4);
            let head = String::from_utf8(bytes).map_err(|_| io::ErrorKind::InvalidData)?;
            return Ok((head, rest));
        }
        if bytes.len() > MAX_HEAD {
            return Err(io::ErrorKind::InvalidData.into());
        }
    }
}

struct Request {
    host: String,
    port: u16,
    /// The head to send on for plain HTTP. `None` opens a tunnel.
    forward: Option<String>,
}

impl Request {
    fn read(head: &str) -> Option<Self> {
        let (line, headers) = head.split_once("\r\n")?;
        let mut parts = line.split(' ');
        let (method, target, version) = (parts.next()?, parts.next()?, parts.next()?);
        if parts.next().is_some() {
            return None;
        }
        if method == "CONNECT" {
            let (host, port) = authority(target, None)?;
            return Some(Self {
                host,
                port,
                forward: None,
            });
        }
        let target = target.strip_prefix("http://")?;
        let end = target.find(['/', '?']).unwrap_or(target.len());
        let (place, path) = target.split_at(end);
        let (host, port) = authority(place, Some(80))?;
        let slash = if path.starts_with('/') { "" } else { "/" };
        let mut forward = format!("{method} {slash}{path} {version}\r\n");
        for header in headers.split("\r\n").filter(|line| !line.is_empty()) {
            let name = header.split(':').next().unwrap_or_default();
            // One request per connection, so that a later one is checked too.
            if !["connection", "proxy-connection", "proxy-authorization"]
                .iter()
                .any(|own| name.eq_ignore_ascii_case(own))
            {
                forward.push_str(header);
                forward.push_str("\r\n");
            }
        }
        forward.push_str("Connection: close\r\n\r\n");
        Some(Self {
            host,
            port,
            forward: Some(forward),
        })
    }
}

fn authority(text: &str, default: Option<u16>) -> Option<(String, u16)> {
    // An IPv6 address keeps its colons inside brackets.
    let (host, port) = match text.rfind(':').filter(|at| !text[*at..].contains(']')) {
        Some(at) => (&text[..at], text[at + 1..].parse().ok()?),
        None => (text, default?),
    };
    let host = host
        .strip_prefix('[')
        .and_then(|host| host.strip_suffix(']'))
        .unwrap_or(host);
    (!host.is_empty() && !host.contains('@')).then(|| (host.into(), port))
}

fn connect(host: &str, port: u16) -> Option<TcpStream> {
    (host, port)
        .to_socket_addrs()
        .ok()?
        .find_map(|address| TcpStream::connect_timeout(&address, CONNECT).ok())
}

fn answer(client: &mut TcpStream, status: &str, text: &str) -> io::Result<()> {
    write!(
        client,
        "HTTP/1.1 {status}\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}\n",
        text.len() + 1
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_name_one_host_and_are_forwarded_without_proxy_headers() {
        let tunnel = Request::read("CONNECT [::1]:8443 HTTP/1.1\r\nHost: x\r\n\r\n").unwrap();
        assert_eq!((&*tunnel.host, tunnel.port), ("::1", 8443));
        assert!(tunnel.forward.is_none());
        let plain = Request::read(
            "GET http://example.com?q=1 HTTP/1.1\r\nHost: example.com\r\nProxy-Connection: keep-alive\r\n\r\n",
        )
        .unwrap();
        assert_eq!((&*plain.host, plain.port), ("example.com", 80));
        assert_eq!(
            plain.forward.unwrap(),
            "GET /?q=1 HTTP/1.1\r\nHost: example.com\r\nConnection: close\r\n\r\n"
        );
        for bad in [
            "CONNECT example.com HTTP/1.1\r\n\r\n",
            "GET /local HTTP/1.1\r\n\r\n",
            concat!("GET http://example.com", "@example.org/ HTTP/1.1\r\n\r\n"),
            "GET https://example.com/ HTTP/1.1\r\n\r\n",
            "nonsense\r\n\r\n",
        ] {
            assert!(Request::read(bad).is_none(), "{bad}");
        }
    }
}
