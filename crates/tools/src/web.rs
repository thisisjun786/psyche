// SPDX-License-Identifier: AGPL-3.0-only
//! Look up current documentation. A page and the default search are one bounded
//! GET without cookies or credentials. A search service of the host can need a
//! key: its own address may hold one, and Stencil Cloud takes one in a header.
//! No key reaches a page, a result or an error. A failure is an ordinary
//! failed result that tells the model to go on without the web.
use encoding_rs::{Encoding, UTF_8};
use regex::Regex;
use std::io::Read;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::LazyLock;
use std::time::Duration;
use ureq::{
    Agent, Error, Proxy,
    config::Config,
    http::Uri,
    unversioned::{
        resolver::{DefaultResolver, ResolvedSocketAddrs, Resolver},
        transport::{DefaultConnector, NextTimeout},
    },
};

mod cloud;
mod page;

use page::Hit;
use psys_tools::excerpt::{self, Rest};
use std::collections::BTreeSet;

/// The most of one reply that is read, before extraction.
const MAX_BODY: u64 = 4 * 1024 * 1024;
const MAX_RESULTS: usize = 8;
/// Letters of one result's excerpt. Eight of them fit whole in a model's view.
const MAX_ABOUT: usize = 2500;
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

/// For addresses a model named. A job with an outbound policy goes through
/// its proxy, which then decides which hosts are reachable.
fn public_agent(redirects: u32) -> Agent {
    let config = config().https_only(true).max_redirects(redirects);
    match proxy() {
        Some(proxy) => config.proxy(Some(proxy)).build().new_agent(),
        None => Agent::with_parts(config.build(), DefaultConnector::new(), PublicOnly),
    }
}

fn proxy() -> Option<Proxy> {
    Proxy::new(&std::env::var(psys_tools::outbound::PROXY).ok()?).ok()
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
    let charset = response.body().charset().map(str::to_owned);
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
        text: decode(&bytes, charset.as_deref(), &kind),
        kind,
        cut,
    })
}

/// How much of a page may come before it names its own encoding.
const HEAD: usize = 4096;

/// A byte order mark wins, then the header, then what the page says about
/// itself. Bytes that do not fit an encoding never make a whole reply fail.
fn decode(bytes: &[u8], charset: Option<&str>, kind: &str) -> String {
    let named = |label: &str| {
        let label = label.trim_matches(['"', '\'', ' ']);
        // Korean servers also use names that the web standard does not list.
        let korean = ["cp949", "ms949", "uhc"]
            .iter()
            .any(|name| label.eq_ignore_ascii_case(name));
        Encoding::for_label(if korean { b"euc-kr" } else { label.as_bytes() })
    };
    let encoding = charset
        .and_then(named)
        .or_else(|| {
            let markup = kind.contains("html") || kind.contains("xml");
            named(&declared(&bytes[..bytes.len().min(HEAD)]).filter(|_| markup)?)
        })
        .unwrap_or(UTF_8);
    encoding.decode(bytes).0.into_owned()
}

/// `charset=` of a meta tag, or `encoding=` of an XML declaration. A page that
/// could be read this far as single bytes is not UTF-16, whatever it says.
fn declared(head: &[u8]) -> Option<String> {
    static NAMED: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?i)(?:<meta\s[^>]*?\bcharset|^\s*<\?xml\s[^>]*?\bencoding)\s*=\s*["']?\s*([\w:.-]+)"#)
            .expect("a valid pattern")
    });
    let head = String::from_utf8_lossy(head);
    let name = NAMED.captures(&head)?.get(1)?.as_str().to_owned();
    (!name.to_ascii_lowercase().starts_with("utf-16")).then_some(name)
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

/// Fetch one public page. `offset` is the one-based line to start from. A
/// `long` text comes with what follows it, for a host that cuts it.
pub fn fetch(url: &str, offset: usize, long: bool) -> Result<(String, Option<Rest>), String> {
    let agent = public_agent(5);
    document(&agent, &secure(url), offset, long)
}

/// Documentation links often still say http.
fn secure(url: &str) -> String {
    match url.get(..7) {
        Some(scheme) if scheme.eq_ignore_ascii_case("http://") => format!("https://{}", &url[7..]),
        _ => url.into(),
    }
}

fn document(
    agent: &Agent,
    url: &str,
    offset: usize,
    long: bool,
) -> Result<(String, Option<Rest>), String> {
    let reply = get(agent, url)?;
    let text = if reply.kind.contains("html") {
        page::text(&reply.text)
    } else {
        reply.text
    };
    let skipped = text.split_inclusive('\n').take(offset - 1).map(str::len);
    let text = &text[skipped.sum::<usize>()..];
    if text.trim().is_empty() {
        return Err(if offset > 1 {
            format!("no text at line {offset}")
        } else {
            "the page has no readable text".into()
        });
    }
    let rest = Rest {
        next: None,
        cut: reply.cut,
    };
    Ok(if long {
        let (text, rest) = excerpt::piece(text, offset, excerpt::MOST, rest);
        (text, Some(rest))
    } else {
        (excerpt::page(text, offset, rest), None)
    })
}

/// Search with the host's SearXNG-compatible endpoint, else on Stencil Cloud
/// with its address and key, else on DuckDuckGo. DuckDuckGo also answers when
/// Stencil Cloud does not. The second value is how long to leave that alone.
pub fn search(
    query: &str,
    endpoint: Option<&str>,
    cloud: Option<(&str, &str)>,
) -> (Result<String, String>, Option<Duration>) {
    search_or(query, endpoint, cloud, public_search)
}

fn search_or(
    query: &str,
    endpoint: Option<&str>,
    cloud: Option<(&str, &str)>,
    public: impl FnOnce(&str) -> Result<Vec<Hit>, String>,
) -> (Result<String, String>, Option<Duration>) {
    if let Some(endpoint) = endpoint {
        return (own_search(query, endpoint).map(|hits| listed(&hits)), None);
    }
    let pause = match cloud.map(|(url, key)| cloud::search(query, url, key)) {
        Some(Ok(found)) => return (Ok(listed(&found)), None),
        Some(Err(pause)) => pause,
        None => None,
    };
    (public(query).map(|hits| listed(&hits)), pause)
}

fn own_search(query: &str, endpoint: &str) -> Result<Vec<Hit>, String> {
    // The host chose this address, so it may be on this computer.
    let agent = config().max_redirects(0).proxy(proxy()).build().new_agent();
    let join = if endpoint.contains('?') { '&' } else { '?' };
    let words = encode(query);
    let reply = get(&agent, &format!("{endpoint}{join}q={words}&format=json"))?;
    page::json_results(&reply.text)
        .ok_or_else(|| "the search service sent an unknown reply".to_owned())
}

fn public_search(query: &str) -> Result<Vec<Hit>, String> {
    let agent = public_agent(2);
    let reply = get(&agent, &format!("{DEFAULT_SEARCH}?q={}", encode(query)))?;
    page::html_results(&reply.text)
        .ok_or_else(|| "the search service refused an automated search".to_owned())
}

fn listed(found: &[Hit]) -> String {
    let mut out = String::new();
    let mut seen = BTreeSet::new();
    let fresh = found.iter().filter(|hit| seen.insert(address(&hit.url)));
    for (index, hit) in fresh.take(MAX_RESULTS).enumerate() {
        out.push_str(&format!(
            "{}. {}\n{}\n{}\n\n",
            index + 1,
            page::short(&hit.title, 200),
            page::short(&hit.url, 2048),
            page::short(&hit.about, MAX_ABOUT)
        ));
    }
    if out.is_empty() {
        "No results.".into()
    } else {
        out
    }
}

/// The page behind an address. A fragment only names a place in it, unless a
/// script reads it as a path.
fn address(url: &str) -> &str {
    let page = match url.split_once('#') {
        Some((page, place)) if !place.starts_with(['/', '!']) => page,
        _ => url,
    };
    page.trim_end_matches('/')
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

    fn serve(kind: &str, body: impl Into<Vec<u8>>) -> String {
        let body = body.into();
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
                let _ = stream.write_all(&body);
            }
        });
        url
    }

    #[test]
    fn a_page_in_an_older_encoding_is_read_as_it_was_written() {
        let agent = config().build().new_agent();
        let words = "한글 문서, 똠방각하";
        let page = |head: &str| format!("<html><head>{head}</head><body><p>{words}</p></body>");
        let meta = page(r#"<meta charset="euc-kr">"#);
        let older =
            page(r#"<META http-equiv="Content-Type" content="text/html; charset=ks_c_5601-1987">"#);
        let wrong = page(r#"<meta charset="euc-kr">"#);
        let xml = format!(r#"<?xml version="1.0" encoding="EUC-KR"?><a>{words}</a>"#);
        for (kind, text, korean) in [
            ("text/html; charset=EUC-KR", page(""), true),
            ("text/html;charset=\"euc-kr\"", page(""), true),
            ("text/html;charset=\"cp949\"", page(""), true),
            ("text/html; charset=MS949", page(""), true),
            ("text/html", page("<meta charset='cp949'>"), true),
            ("text/plain; charset=ks_c_5601-1987", words.into(), true),
            ("text/html", meta, true),
            ("text/html", older, true),
            ("application/xml", xml, true),
            // The header knows better than the page, and UTF-8 is the usual case.
            ("text/html; charset=utf-8", wrong, false),
            ("text/html", page(""), false),
            ("text/html; charset=unheard-of", page(""), false),
            // Plain text that only talks about a meta tag.
            (
                "text/plain",
                format!("<meta charset=euc-kr> {words}"),
                false,
            ),
        ] {
            let bytes = match korean {
                true => encoding_rs::EUC_KR.encode(&text).0.into_owned(),
                false => text.into_bytes(),
            };
            let found = document(&agent, &serve(kind, bytes), 1, false).unwrap().0;
            assert!(found.contains(words), "{kind}: {found}");
        }
        // An emoji is beyond both bytes of EUC-KR, and a mark decides over a header.
        assert_eq!(
            decode("\u{feff}가".as_bytes(), Some("euc-kr"), "text/plain"),
            "가"
        );
        assert_eq!(decode(b"a\xffb", None, "text/plain"), "a\u{fffd}b");
        let shift = encoding_rs::SHIFT_JIS.encode("日本語").0;
        assert_eq!(decode(&shift, Some("shift_jis"), "text/plain"), "日本語");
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
                fetch(&format!("https://{host}/"), 1, false).unwrap_err(),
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
            document(&plain, "http://1.1.1.1/", 1, false).unwrap_err(),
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
            let (text, _) = document(&agent, &url, offset, false).unwrap();
            assert!(text.len() < 48 * 1024);
            seen += text.lines().filter(|l| l.starts_with("line ")).count();
            let Some((_, next)) = text.rsplit_once("Next offset: ") else {
                break;
            };
            offset = next.trim_end().trim_end_matches(']').parse().unwrap();
        }
        assert_eq!(seen, 6000);
        assert!(document(&agent, &url, 6001, false).is_err());

        let line = serve("text/plain", "한".repeat(excerpt::PAGE));
        let (cut, _) = document(&agent, &line, 1, false).unwrap();
        assert!(cut.contains("[Line cut.]"));
        let binary = document(&agent, &serve("image/png", "x"), 1, false);
        assert_eq!(binary.unwrap_err(), "the reply is not text");
    }

    #[test]
    fn a_host_that_cuts_the_page_gets_the_same_lines_and_what_follows() {
        let agent = config().build().new_agent();
        let lines: String = (1..=30_000).map(|n| format!("line {n}\n")).collect();
        let url = serve("text/plain", lines);
        let (long, rest) = document(&agent, &url, 3, true).unwrap();
        assert!(long.len() <= excerpt::MOST && long.starts_with("line 3\n"));
        let last = long.lines().last().unwrap().strip_prefix("line ").unwrap();
        let next = last.parse::<usize>().unwrap() + 1;
        assert_eq!(rest.unwrap().next, Some(next));
        // Cut here or there, one page is the same.
        let (page, rest) = document(&agent, &url, 3, false).unwrap();
        assert_eq!(rest, None);
        assert_eq!(excerpt::page(&long, 3, Rest::default()), page);
    }

    #[test]
    fn one_page_is_listed_once_with_most_of_its_excerpt() {
        let hit = |url: &str, about: &str| Hit {
            title: "t".into(),
            url: url.into(),
            about: about.into(),
        };
        let long = "한글 ".repeat(800);
        let found = listed(&[
            hit("https://a.example/x", &long),
            hit("https://a.example/x/", "again"),
            hit("https://a.example/x#part", "again"),
            hit("https://a.example/#/x", "a path"),
            hit("https://a.example/#/y", "another"),
        ]);
        assert!(found.contains(long.trim()) && !found.contains("again"));
        assert!(found.contains("2. t\nhttps://a.example/#/x") && found.contains("3. t\n"));
        let most: Vec<_> = (0..20)
            .map(|n| hit(&format!("https://a.example/{n}"), &"x".repeat(9000)))
            .collect();
        assert!(listed(&most).len() < 48 * 1024);
    }

    #[test]
    fn a_missing_server_is_an_ordinary_failure_without_the_address() {
        let port = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let endpoint = format!("http://127.0.0.1:{port}/search?key=private");
        let error = search("rust", Some(&endpoint), None).0.unwrap_err();
        assert_eq!(error, "the server cannot be reached");
    }

    /// A service that gives one answer and returns the request it got.
    fn cloud(status: u16, extra: &str, body: &str) -> (String, std::thread::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/v1/search", listener.local_addr().unwrap());
        let reply = format!(
            "HTTP/1.1 {status} Reply\r\ncontent-type: application/json\r\n{extra}content-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        );
        let served = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            // The JSON body ends with its only closing brace.
            while !request.ends_with(b"}") {
                let mut part = [0; 4096];
                let read = stream.read(&mut part).unwrap();
                assert_ne!(read, 0);
                request.extend_from_slice(&part[..read]);
            }
            stream.write_all(reply.as_bytes()).unwrap();
            String::from_utf8(request).unwrap()
        });
        (url, served)
    }

    fn stand_in(query: &str) -> Result<Vec<Hit>, String> {
        Ok(vec![Hit {
            title: "public".into(),
            url: "https://docs.rs/".into(),
            about: query.into(),
        }])
    }

    #[test]
    fn stencil_answers_first_and_its_key_stays_in_one_header() {
        let body = r#"{"search_id":"s","results":[
            {"url":"https://docs.rs/ureq","title":"ureq","publish_date":"2026-11-02",
             "excerpts":["An HTTP\nclient","echo pass-1234"]},
            {"url":"","title":"no address"}]}"#;
        let (url, served) = cloud(200, "", body);
        let (found, pause) = search_or("rust http", None, Some((&url, "pass-1234")), |_| {
            panic!("the public search was not needed")
        });
        assert_eq!(
            found.unwrap(),
            "1. ureq\nhttps://docs.rs/ureq\n2026-11-02: An HTTP client echo [hidden]\n\n"
        );
        assert_eq!(pause, None);
        let request = served.join().unwrap();
        let (head, sent) = request.split_once("\r\n\r\n").unwrap();
        let head = head.to_ascii_lowercase();
        assert!(head.starts_with("post /v1/search http/1.1"), "{head}");
        for line in [
            "authorization: bearer pass-1234",
            "accept: application/json",
        ] {
            assert!(head.lines().any(|found| found == line), "{head}");
        }
        for name in ["user-agent: psyche/0", "x-stencil-client: psyche/0"] {
            assert!(head.lines().any(|line| line.starts_with(name)), "{head}");
        }
        let sent: serde_json::Value = serde_json::from_str(sent).unwrap();
        assert_eq!(sent["objective"], "rust http");
        assert_eq!(sent["search_queries"], serde_json::json!(["rust http"]));
    }

    #[test]
    #[ignore = "sends one search to Stencil Cloud with the key in STENCIL_API_KEY"]
    fn the_real_pass_answers_a_search() {
        let key = std::env::var(psys_tools::stencil::KEY).unwrap();
        let cloud = Some(("https://cloud.stencil.so/v1/search", key.as_str()));
        let query = "Rust programming language official website";
        let (found, pause) = search_or(query, None, cloud, |_| {
            panic!("the public search had to answer")
        });
        let found = found.unwrap();
        assert!(!found.contains(&key), "a result repeats the key");
        assert!(found.contains("rust-lang.org"), "{found}");
        assert_eq!(pause, None);
        println!("{} bytes of results", found.len());
    }

    #[test]
    fn every_failure_of_stencil_ends_with_the_public_search() {
        let hours = 6 * 3600;
        for (status, extra, body, pause) in [
            (401, "", "{}", Some(hours)),
            (402, "", r#"{"error":"insufficient_credits"}"#, Some(60)),
            (403, "", "error code: 1010", Some(hours)),
            (404, "", "{}", Some(hours)),
            (429, "retry-after: 30\r\n", "{}", Some(30)),
            (500, "", "{}", Some(60)),
            // The key must not follow a redirect.
            (302, "location: http://127.0.0.1:1/\r\n", "", Some(60)),
            (200, "", "<html>", Some(60)),
            (422, "", "{}", None),
        ] {
            let (url, served) = cloud(status, extra, body);
            let (found, rest) = search_or("rust", None, Some((&url, "pass-1234")), stand_in);
            served.join().unwrap();
            assert!(found.unwrap().starts_with("1. public"), "{status}");
            assert_eq!(rest.map(|rest| rest.as_secs()), pause, "{status}");
        }
        let gone = TcpListener::bind("127.0.0.1:0").unwrap().local_addr();
        let url = format!("http://{}/", gone.unwrap());
        let failed = |_: &str| Err("the server cannot be reached".to_owned());
        let (found, rest) = search_or("rust", None, Some((&url, "pass-1234")), failed);
        assert_eq!(found.unwrap_err(), "the server cannot be reached");
        assert_eq!(rest, Some(Duration::from_secs(60)));
    }

    #[test]
    fn no_reply_stops_a_search_or_shows_the_key() {
        let statuses = [200, 204, 400, 401, 402, 403, 408, 429, 500, 503];
        let bodies = [
            "",
            "{",
            "null",
            r#"{"results":7}"#,
            r#"{"results":[{"url":7}]}"#,
            r#"{"results":[{"url":"https://a.example/pass-1234","title":"pass-1234"}]}"#,
            r#"{"error":"Bearer pass-1234 is wrong"}"#,
        ];
        for (n, status) in statuses.into_iter().enumerate() {
            for (m, body) in bodies.into_iter().enumerate() {
                let wait = ["", "retry-after: NaN\r\n", "retry-after: -9\r\n"][(n + m) % 3];
                let (url, served) = cloud(status, wait, body);
                let (found, _) = search_or("rust", None, Some((&url, "pass-1234")), |_| {
                    Err("the server cannot be reached".into())
                });
                served.join().unwrap();
                let (Ok(text) | Err(text)) = found;
                assert!(!text.contains("pass-1234"), "{status} {body}: {text}");
            }
        }
    }

    #[test]
    fn the_hosts_own_service_comes_before_stencil() {
        let own = serve("application/json", r#"{"results":[]}"#);
        let cloud = Some(("http://127.0.0.1:1/", "pass-1234"));
        let (found, pause) = search_or("rust", Some(&own), cloud, stand_in);
        assert_eq!((found.unwrap().as_str(), pause), ("No results.", None));
    }
}
