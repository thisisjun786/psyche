// SPDX-License-Identifier: AGPL-3.0-only
//! An owner can hold one job to a list of addresses. Every other job is
//! started as if that did not exist.
#![cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
use psys_contract::outbound::OutboundPolicy;
use psys_tools::outbound::Outbound;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream, UdpSocket};
use std::path::PathBuf;
use std::process::Command;

const WORKER: &str = env!("CARGO_BIN_EXE_psyche-worker");

fn list(hosts: &[&str], ports: &[u16]) -> OutboundPolicy {
    OutboundPolicy::AllowList {
        hosts: hosts.iter().map(|host| (*host).into()).collect(),
        ports: ports.iter().copied().collect(),
    }
}

/// Answers every request with the request line it got.
fn server() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for client in listener.incoming() {
            let mut client = client.unwrap();
            let mut bytes = [0; 4096];
            let read = client.read(&mut bytes).unwrap_or(0);
            let text = String::from_utf8_lossy(&bytes[..read]);
            let line = text.lines().next().unwrap_or_default().to_owned();
            let _ = write!(
                client,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{line}",
                line.len()
            );
        }
    });
    port
}

/// This test binary again, as a program of the job.
fn job(outbound: &Outbound, act: &str, port: u16) -> String {
    let mut command = outbound.command(std::env::current_exe().unwrap());
    command
        .args(["--exact", "a_program_of_the_job", "--nocapture"])
        .env("OUTBOUND_ACT", act)
        .env("OUTBOUND_PORT", port.to_string());
    outbound.environment(&mut command);
    let output = command.output().unwrap();
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    let (_, said) = text
        .split_once("said:")
        .unwrap_or_else(|| panic!("{output:?}"));
    said.split_once(":end").unwrap().0.into()
}

#[test]
fn a_program_of_the_job() {
    let Ok(act) = std::env::var("OUTBOUND_ACT") else {
        return;
    };
    let port: u16 = std::env::var("OUTBOUND_PORT").unwrap().parse().unwrap();
    let ask = |at: String, request: String| -> std::io::Result<String> {
        let mut stream = TcpStream::connect(at)?;
        stream.write_all(request.as_bytes())?;
        let mut reply = String::new();
        stream.read_to_string(&mut reply)?;
        Ok(reply)
    };
    let proxy = || {
        let url = std::env::var("HTTPS_PROXY").unwrap();
        url.strip_prefix("http://").unwrap().to_owned()
    };
    let said = match act.as_str() {
        "direct" => ask(
            format!("127.0.0.1:{port}"),
            "GET /direct HTTP/1.1\r\n\r\n".into(),
        ),
        "udp" => UdpSocket::bind("127.0.0.1:0").map(|_| "bound".into()),
        "plain" => ask(
            proxy(),
            format!("GET http://127.0.0.1:{port}/plain HTTP/1.1\r\n\r\n"),
        ),
        "tunnel" => ask(
            proxy(),
            format!("CONNECT 127.0.0.1:{port} HTTP/1.1\r\n\r\nGET /tunnel HTTP/1.1\r\n\r\n"),
        ),
        "unix" => std::os::unix::net::UnixStream::pair().map(|_| "paired".into()),
        "below" => {
            // Whatever a program starts keeps to the policy as well.
            let output = Command::new("/bin/sh")
                .args([
                    "-c",
                    r#"exec "$0" --exact a_program_of_the_job --nocapture"#,
                ])
                .arg(std::env::current_exe().unwrap())
                .env("OUTBOUND_ACT", "direct")
                .output()
                .unwrap();
            Ok(String::from_utf8_lossy(&output.stdout).into_owned())
        }
        "variables" => Ok(std::env::vars()
            .filter(|(name, _)| name.to_lowercase().ends_with("_proxy"))
            .map(|(name, value)| format!("{name}={value} "))
            .collect()),
        other => panic!("{other}"),
    };
    println!(
        "said:{}:end",
        said.unwrap_or_else(|error| format!("refused {:?}", error.kind()))
    );
}

#[test]
fn an_ordinary_job_is_started_without_anything_in_between() {
    // A launcher that does not exist shows that nothing touches it.
    let open = Outbound::open(&OutboundPolicy::default(), "/does/not/exist".into()).unwrap();
    let mut command = open.command("git");
    open.environment(&mut command);
    assert_eq!(command.get_program(), "git");
    assert_eq!(command.get_args().count() + command.get_envs().count(), 0);
    let port = server();
    assert!(job(&open, "direct", port).ends_with("GET /direct HTTP/1.1"));
    assert_eq!(job(&open, "udp", port), "bound");
}

#[test]
fn a_job_without_network_reaches_nothing_and_its_neighbour_is_unaffected() {
    let port = server();
    let closed = Outbound::open(&OutboundPolicy::DenyAll, WORKER.into()).unwrap();
    assert_eq!(job(&closed, "direct", port), "refused PermissionDenied");
    assert_eq!(job(&closed, "udp", port), "refused PermissionDenied");
    assert!(job(&closed, "below", port).contains("said:refused PermissionDenied"));
    assert_eq!(job(&closed, "unix", port), "paired");
    assert_eq!(job(&closed, "variables", port), "");
    let open = Outbound::default();
    assert!(job(&open, "direct", port).ends_with("GET /direct HTTP/1.1"));
}

#[test]
fn a_listed_address_is_reached_through_the_proxy_and_no_other() {
    let (listed, other) = (server(), server());
    let policy = list(&["127.0.0.1"], &[listed]);
    let narrow = Outbound::open(&policy, WORKER.into()).unwrap();
    assert!(job(&narrow, "plain", listed).ends_with("GET /plain HTTP/1.1"));
    assert!(job(&narrow, "tunnel", listed).ends_with("GET /tunnel HTTP/1.1"));
    for act in ["plain", "tunnel"] {
        let said = job(&narrow, act, other);
        assert!(said.starts_with("HTTP/1.1 403"), "{said}");
        assert!(said.contains(&format!("does not allow 127.0.0.1:{other}")));
    }
    // Leaving the proxy out does not help, even for a listed address.
    for port in [listed, other] {
        assert_eq!(job(&narrow, "direct", port), "refused PermissionDenied");
    }
    assert_eq!(job(&narrow, "udp", listed), "refused PermissionDenied");
}

#[test]
fn a_closed_job_leaves_no_proxy_behind() {
    let narrow = Outbound::open(&list(&["127.0.0.1"], &[]), WORKER.into()).unwrap();
    let mut command = Command::new("true");
    narrow.environment(&mut command);
    let url = command
        .get_envs()
        .find(|(name, _)| *name == "https_proxy")
        .and_then(|(_, value)| value)
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();
    let address = url.strip_prefix("http://").unwrap();
    assert!(TcpStream::connect(address).is_ok());
    drop(narrow);
    let gone = (0..100).any(|_| {
        std::thread::sleep(std::time::Duration::from_millis(20));
        TcpStream::connect(address).is_err()
    });
    assert!(gone);
}

#[test]
fn a_policy_that_cannot_be_enforced_starts_nothing() {
    for launcher in ["psyche-worker", "/does/not/exist", "/bin/false"] {
        let opened = Outbound::open(&OutboundPolicy::DenyAll, PathBuf::from(launcher));
        assert!(opened.is_err(), "{launcher}");
    }
}
