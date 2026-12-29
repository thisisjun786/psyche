// SPDX-License-Identifier: AGPL-3.0-only
//! Receive one browser redirect on loopback.
use super::AuthError;
use reqwest::Url;
use std::{net::Ipv4Addr, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    task::JoinSet,
};

const MAX_HEAD: usize = 16 * 1024;

pub(super) struct Listener {
    socket: TcpListener,
    pub port: u16,
}

enum Outcome {
    Code(String),
    Declined,
    Unrelated,
}

impl Listener {
    pub async fn bind(ports: &[u16]) -> Result<Self, AuthError> {
        for &port in ports {
            if let Ok(socket) = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await {
                let port = socket
                    .local_addr()
                    .map_err(|_| AuthError::PortsBusy)?
                    .port();
                return Ok(Self { socket, port });
            }
        }
        Err(AuthError::PortsBusy)
    }

    /// Browsers open spare connections, so serve each one independently.
    /// A request without the exact state never ends the sign-in.
    pub async fn code(&self, state: &str) -> Result<String, AuthError> {
        let mut open = JoinSet::new();
        loop {
            tokio::select! {
                accepted = self.socket.accept() => {
                    if let Ok((stream, _)) = accepted && open.len() < 32 {
                        let state = state.to_owned();
                        open.spawn(async move {
                            tokio::time::timeout(Duration::from_secs(10), serve(stream, &state))
                                .await
                                .unwrap_or(Outcome::Unrelated)
                        });
                    }
                }
                Some(outcome) = open.join_next() => match outcome {
                    Ok(Outcome::Code(code)) => return Ok(code),
                    Ok(Outcome::Declined) => return Err(AuthError::Denied),
                    Ok(Outcome::Unrelated) | Err(_) => {}
                }
            }
        }
    }
}

fn read(target: &str, state: &str) -> (Outcome, &'static str, &'static str) {
    let unrelated = (Outcome::Unrelated, "404 Not Found", "Not found.");
    let Ok(url) = Url::parse(&format!("http://127.0.0.1{target}")) else {
        return unrelated;
    };
    if url.path() != "/auth/callback" {
        return unrelated;
    }
    let find = |name: &str| {
        url.query_pairs()
            .find(|(key, value)| key == name && !value.is_empty())
            .map(|(_, value)| value.into_owned())
    };
    if find("state").as_deref() != Some(state) {
        let text = "This sign-in link does not match. Start again in Psyche.";
        return (Outcome::Unrelated, "400 Bad Request", text);
    }
    match find("code") {
        Some(code) if find("error").is_none() => {
            let text = "Signed in. You can close this page and return to Psyche.";
            (Outcome::Code(code), "200 OK", text)
        }
        _ => {
            let text = "Sign-in was declined. You can close this page.";
            (Outcome::Declined, "200 OK", text)
        }
    }
}

async fn serve(mut stream: TcpStream, state: &str) -> Outcome {
    let mut head = Vec::new();
    while !head.windows(4).any(|end| end == b"\r\n\r\n") {
        match stream.read_buf(&mut head).await {
            Ok(1..) if head.len() <= MAX_HEAD => {}
            _ => return Outcome::Unrelated,
        }
    }
    let head = String::from_utf8_lossy(&head);
    let mut line = head.lines().next().unwrap_or_default().split(' ');
    let (outcome, status, text) = match (line.next(), line.next()) {
        (Some("GET"), Some(target)) => read(target, state),
        _ => (Outcome::Unrelated, "405 Method Not Allowed", "Not allowed."),
    };
    let reply = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nReferrer-Policy: no-referrer\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{text}",
        text.len()
    );
    // The sign-in stands even if the browser has already gone.
    let _ = stream.write_all(reply.as_bytes()).await;
    let _ = stream.shutdown().await;
    outcome
}
