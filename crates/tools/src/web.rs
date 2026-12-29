// SPDX-License-Identifier: AGPL-3.0-only
//! Look up current documentation. Both tools send one bounded GET without
//! cookies or credentials and return plain text. A failure is an ordinary
//! failed result that tells the model to go on without the web.
use std::io::Read;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::time::Duration;
use ureq::{
    Agent, Error,
    config::Config,
    http::Uri,
    unversioned::{
        resolver::{DefaultResolver, ResolvedSocketAddrs, Resolver},
        transport::{DefaultConnector, NextTimeout},
    },
};

mod page;

/// The most of one reply that is read, before extraction.
const MAX_BODY: u64 = 4 * 1024 * 1024;
/// Text of one page of a document. It fits whole in a model's view.
const PAGE: usize = 40 * 1024;
const MAX_RESULTS: usize = 8;
const TIMEOUT: Duration = Duration::from_secs(25);
const DEFAULT_SEARCH: &str = "https://html.duckduckgo.com/html/";

/// Refuse names and redirects that lead into the person's own network. The
/// check covers the very addresses that are then connected to.
#[derive(Debug)]
struct PublicOnly;

const PRIVATE: &str = "the address is not on the public internet";

impl Resolver for PublicOnly {
    fn resolve(
        &self,
        uri: &Uri,
        config: &Config,
        timeout: NextTimeout,
    ) -> Result<ResolvedSocketAddrs, Error> {
        let found = DefaultResolver::default().resolve(uri, config, timeout)?;
        if found.iter().any(|addr| !public(addr.ip())) {
            return Err(Error::Io(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                PRIVATE,
            )));
        }
        Ok(found)
    }
}

fn public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => public_v4(ip),
        IpAddr::V6(ip) => public_v6(ip),
    }
}

fn public_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    !(ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_multicast()
        || ip.is_documentation()
        || a == 0
        || a >= 240
        || (a == 100 && (64..128).contains(&b))
        || (a == 192 && b == 0 && c == 0)
        || (a == 198 && (18..20).contains(&b)))
}

fn public_v6(ip: Ipv6Addr) -> bool {
    let part = ip.segments();
    // Global unicast only, without the ranges that embed or tunnel an IPv4
    // address, which could name a private one.
    (part[0] & 0xe000) == 0x2000
        && part[0] != 0x2002
        && !(part[0] == 0x2001 && (part[1] < 0x200 || part[1] == 0xdb8))
}

fn config() -> ureq::config::ConfigBuilder<ureq::typestate::AgentScope> {
    Agent::config_builder()
        .timeout_global(Some(TIMEOUT))
        .http_status_as_error(false)
        // The host's own proxy settings never reach a worker.
        .proxy(None)
        .user_agent("Mozilla/5.0 (compatible; psyche)")
}

struct Reply {
    kind: String,
    text: String,
    cut: bool,
}

fn get(agent: &Agent, url: &str) -> Result<Reply, String> {
    let mut response = agent.get(url).call().map_err(|e| describe(&e))?;
    let status = response.status();
    if !status.is_success() {
        return Err(format!("the server answered HTTP {}", status.as_u16()));
    }
    let kind = response
        .body()
        .mime_type()
        .unwrap_or("text/plain")
        .to_ascii_lowercase();
    let textual = kind.starts_with("text/")
        || ["json", "xml", "yaml", "toml", "javascript"]
            .iter()
            .any(|name| kind.contains(name));
    if !textual {
        return Err("the reply is not text".into());
    }
    let mut bytes = Vec::new();
    response
        .body_mut()
        .as_reader()
        .take(MAX_BODY + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "the reply ended early".to_owned())?;
    let cut = bytes.len() as u64 > MAX_BODY;
    bytes.truncate(MAX_BODY as usize);
    Ok(Reply {
        kind,
        text: String::from_utf8_lossy(&bytes).into_owned(),
        cut,
    })
}

/// Never repeat an address. A configured one can hold a key.
fn describe(error: &Error) -> String {
    match error {
        Error::Io(e) if e.kind() == std::io::ErrorKind::PermissionDenied => PRIVATE.into(),
        Error::Timeout(_) => format!("no reply within {} seconds", TIMEOUT.as_secs()),
        Error::RequireHttpsOnly(_) => "a redirect left https".into(),
        Error::TooManyRedirects | Error::RedirectFailed => "too many redirects".into(),
        Error::BadUri(_) | Error::Http(_) => "the address is invalid".into(),
        Error::Tls(_) | Error::Rustls(_) => "the secure connection failed".into(),
        _ => "the server cannot be reached".into(),
    }
}

/// Fetch one public page. `offset` is the one-based line to start from.
pub fn fetch(url: &str, offset: usize) -> Result<String, String> {
    let agent = Agent::with_parts(
        config().https_only(true).max_redirects(5).build(),
        DefaultConnector::new(),
        PublicOnly,
    );
    document(&agent, &secure(url), offset)
}

/// Documentation links often still say http.
fn secure(url: &str) -> String {
    match url.get(..7) {
        Some(scheme) if scheme.eq_ignore_ascii_case("http://") => format!("https://{}", &url[7..]),
        _ => url.into(),
    }
}

fn document(agent: &Agent, url: &str, offset: usize) -> Result<String, String> {
    let reply = get(agent, url)?;
    let text = if reply.kind.contains("html") {
        page::text(&reply.text)
    } else {
        reply.text
    };
    let mut out = String::new();
    let mut next = None;
    for (index, line) in text.lines().enumerate().skip(offset - 1) {
        if out.len() + line.len() + 1 > PAGE {
            if out.is_empty() {
                out.push_str(&line[..line.floor_char_boundary(PAGE)]);
                out.push_str("\n[Line cut.]\n");
                next = Some(index + 2);
            } else {
                next = Some(index + 1);
            }
            break;
        }
        out.push_str(line);
        out.push('\n');
    }
    if out.trim().is_empty() {
        return Err(if offset > 1 {
            format!("no text at line {offset}")
        } else {
            "the page has no readable text".into()
        });
    }
    if let Some(next) = next {
        out.push_str(&format!("[More text. Next offset: {next}]\n"));
    } else if reply.cut {
        out.push_str("[The rest of this large document was not read.]\n");
    }
    Ok(out)
}

/// Search with the host's SearXNG-compatible endpoint, or DuckDuckGo.
pub fn search(query: &str, endpoint: Option<&str>) -> Result<String, String> {
    let words = encode(query);
    let found = if let Some(endpoint) = endpoint {
        // The host chose this address, so it may be on this computer.
        let agent = config().max_redirects(0).build().new_agent();
        let join = if endpoint.contains('?') { '&' } else { '?' };
        let reply = get(&agent, &format!("{endpoint}{join}q={words}&format=json"))?;
        page::json_results(&reply.text).ok_or("the search service sent an unknown reply")?
    } else {
        let agent = Agent::with_parts(
            config().https_only(true).max_redirects(2).build(),
            DefaultConnector::new(),
            PublicOnly,
        );
        let reply = get(&agent, &format!("{DEFAULT_SEARCH}?q={words}"))?;
        page::html_results(&reply.text).ok_or("the search service refused an automated search")?
    };
    let mut out = String::new();
    for (index, hit) in found.iter().take(MAX_RESULTS).enumerate() {
        out.push_str(&format!(
            "{}. {}\n{}\n{}\n\n",
            index + 1,
            page::short(&hit.title, 200),
            page::short(&hit.url, 2048),
            page::short(&hit.about, 500)
        ));
    }
    Ok(if out.is_empty() {
        "No results.".into()
    } else {
        out
    })
}

fn encode(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            out.push(byte.into());
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::net::TcpListener;

    fn serve(kind: &str, body: String) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/doc", listener.local_addr().unwrap());
        let head = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: {kind}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
            body.len()
        );
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut request = [0; 4096];
                let read = stream.read(&mut request).unwrap();
                assert!(request[..read].starts_with(b"GET "));
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(body.as_bytes());
            }
        });
        url
    }

    #[test]
    fn only_public_addresses_can_be_fetched() {
        for ip in [
            "127.0.0.1",
            "10.1.2.3",
            "172.16.0.1",
            "192.168.1.1",
            "169.254.169.254",
            "100.64.0.1",
            "0.0.0.0",
            "255.255.255.255",
            "224.0.0.1",
            "::1",
            "::",
            "fe80::1",
            "fd00::1",
            "ff02::1",
            "::ffff:127.0.0.1",
            "64:ff9b::7f00:1",
            "2002:7f00:1::",
        ] {
            assert!(!public(ip.parse().unwrap()), "{ip}");
        }
        for ip in ["1.1.1.1", "93.184.216.34", "2606:4700:4700::1111"] {
            assert!(public(ip.parse().unwrap()), "{ip}");
        }
        for host in ["127.0.0.1", "[::1]", "[::ffff:127.0.0.1]", "localhost"] {
            assert_eq!(
                fetch(&format!("https://{host}/"), 1).unwrap_err(),
                PRIVATE,
                "{host}"
            );
        }
        // An http address is never fetched without encryption.
        assert_eq!(secure("HTTP://docs.rs/a"), "https://docs.rs/a");
        let plain = Agent::with_parts(
            config().https_only(true).build(),
            DefaultConnector::new(),
            PublicOnly,
        );
        assert_eq!(
            document(&plain, "http://1.1.1.1/", 1).unwrap_err(),
            "a redirect left https"
        );
    }

    #[test]
    fn a_long_document_is_read_in_pages_and_a_binary_one_is_refused() {
        let agent = config().build().new_agent();
        let lines: String = (1..=6000).map(|n| format!("line {n} 한글\n")).collect();
        let url = serve("text/plain; charset=utf-8", lines);
        let mut offset = 1;
        let mut seen = 0;
        loop {
            let text = document(&agent, &url, offset).unwrap();
            assert!(text.len() < 48 * 1024);
            seen += text.lines().filter(|l| l.starts_with("line ")).count();
            let Some((_, next)) = text.rsplit_once("Next offset: ") else {
                break;
            };
            offset = next.trim_end().trim_end_matches(']').parse().unwrap();
        }
        assert_eq!(seen, 6000);
        assert!(document(&agent, &url, 6001).is_err());

        let long = document(&agent, &serve("text/plain", "한".repeat(PAGE)), 1).unwrap();
        assert!(long.contains("[Line cut.]"));
        let binary = document(&agent, &serve("image/png", "x".into()), 1);
        assert_eq!(binary.unwrap_err(), "the reply is not text");
    }

    #[test]
    fn a_missing_server_is_an_ordinary_failure_without_the_address() {
        let port = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let endpoint = format!("http://127.0.0.1:{port}/search?key=private");
        let error = search("rust", Some(&endpoint)).unwrap_err();
        assert_eq!(error, "the server cannot be reached");
    }
}
