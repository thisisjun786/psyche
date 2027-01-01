// SPDX-License-Identifier: AGPL-3.0-only
//! Hand one message to the server, and say what is certain when that fails.
use crate::{Security, Server, never};
use lettre::{
    address::Envelope,
    transport::smtp::{
        Error,
        authentication::{Credentials, Mechanism},
        client::{AsyncSmtpConnection, TlsParameters},
        extension::ClientId,
    },
};
use psys_channel::Sent;
use std::time::Duration;
use tokio::time::timeout;

/// Until the server is ready for a message.
const OPENS_WITHIN: Duration = Duration::from_secs(30);
/// A server may check a message for minutes before it answers (RFC 5321, 4.5.3.2).
const TAKES_WITHIN: Duration = Duration::from_secs(600);
/// A goodbye that nobody needs.
const LEAVES_WITHIN: Duration = Duration::from_secs(5);
/// The server or the sign-in did not work, whatever the message is.
const SERVER_RETRY_MS: u64 = 60_000;
/// The server asked to come back later with this message.
const MESSAGE_RETRY_MS: u64 = 5 * 60_000;

async fn connect(server: &Server) -> Result<AsyncSmtpConnection, Error> {
    let tls = || TlsParameters::new(server.host.clone());
    let address = (server.host.as_str(), server.port);
    let hello = ClientId::default();
    let first = match server.security {
        Security::Tls => Some(tls()?),
        Security::StartTls | Security::Plain => None,
    };
    let connected = AsyncSmtpConnection::connect_tokio1(address, None, &hello, first, None);
    let mut connection = connected.await?;
    if server.security == Security::StartTls {
        connection.starttls(tls()?, &hello).await?;
    }
    if let Some(login) = &server.login {
        let credentials = Credentials::new(login.user.clone(), login.password.clone());
        let ways = [Mechanism::Plain, Mechanism::Login];
        connection.auth(&ways, &credentials).await?;
    }
    Ok(connection)
}

async fn open(server: &Server) -> Result<AsyncSmtpConnection, String> {
    match timeout(OPENS_WITHIN, connect(server)).await {
        Ok(Ok(connection)) => Ok(connection),
        Ok(Err(error)) => Err(error.to_string()),
        Err(_) => Err("the mail server did not answer in time".into()),
    }
}

async fn leave(mut connection: AsyncSmtpConnection) {
    let _ = timeout(LEAVES_WITHIN, connection.quit()).await;
}

pub async fn check(server: &Server) -> Result<(), String> {
    leave(open(server).await?).await;
    Ok(())
}

/// What an error during the handover says about the message.
fn failed(error: &Error) -> Sent {
    let reason = error.to_string();
    let later = |ms| Sent::Refused {
        reason: reason.clone(),
        retry_after_ms: Some(ms),
    };
    match error.status().map(u16::from) {
        // The account was refused, not the message.
        Some(530 | 534 | 535 | 538) => later(SERVER_RETRY_MS),
        _ if error.is_transient() => later(MESSAGE_RETRY_MS),
        // A client error is found before the message leaves.
        _ if error.is_permanent() || error.is_client() => never(reason),
        _ => Sent::Unknown { reason },
    }
}

/// Once.
pub async fn send(server: &Server, envelope: &Envelope, mail: &[u8]) -> Result<(), Sent> {
    // Nothing of the message has left before the connection stands.
    let mut connection = open(server).await.map_err(|reason| Sent::Refused {
        reason,
        retry_after_ms: Some(SERVER_RETRY_MS),
    })?;
    match timeout(TAKES_WITHIN, connection.send(envelope, mail)).await {
        Ok(Ok(_)) => {
            leave(connection).await;
            Ok(())
        }
        Ok(Err(error)) => Err(failed(&error)),
        Err(_) => Err(Sent::Unknown {
            reason: "the mail server did not say whether it took the message".into(),
        }),
    }
}
