// SPDX-License-Identifier: AGPL-3.0-only
//! Lets a program on a worker reach the hub without knowing its certificate.
use crate::{http::address, key::Digest, ledger::Error, tls::Caller};
use std::{io, sync::Arc, time::Duration};
use tokio::{
    io::copy_bidirectional,
    net::{TcpListener, TcpStream},
    task::{JoinHandle, JoinSet},
    time::{sleep, timeout},
};

const CONNECT: Duration = Duration::from_secs(10);

/// An address on this computer alone that leads to one hub. Only the hub that
/// made the pin can be at the other end. The tunnel passes bytes on and adds no
/// key, so the hub still checks whoever uses it. It closes when dropped.
pub struct Tunnel {
    url: String,
    task: JoinHandle<()>,
}

impl Tunnel {
    /// `hub` and `pin` are those of [`crate::http::HttpLink::new`].
    ///
    /// # Errors
    /// Fails if the hub's address is unusable or no local port is free.
    pub async fn open(hub: &str, pin: Option<&Digest>) -> Result<Self, Error> {
        let (url, _) = address(hub)?;
        let host = url.host_str().unwrap_or_default();
        let host = host
            .trim_start_matches('[')
            .trim_end_matches(']')
            .to_owned();
        let port = url.port_or_known_default().unwrap_or(443);
        let caller = match url.scheme() {
            "https" => Some(Caller::new(&host, pin.cloned())?),
            _ => None,
        };
        let closed = |error: io::Error| Error::Store(format!("no local port: {error}"));
        let listener = TcpListener::bind("127.0.0.1:0").await.map_err(closed)?;
        let here = listener.local_addr().map_err(closed)?;
        let path = url.path().trim_end_matches('/');
        Ok(Self {
            url: format!("http://{here}{path}"),
            task: tokio::spawn(lead(listener, Arc::new((host, port, caller)))),
        })
    }

    /// Where a program on this computer reaches the hub.
    #[must_use]
    pub fn url(&self) -> &str {
        &self.url
    }
}

impl Drop for Tunnel {
    fn drop(&mut self) {
        self.task.abort();
    }
}

type Way = (String, u16, Option<Caller>);

async fn lead(listener: TcpListener, way: Arc<Way>) {
    // Dropped with this task, which closes every connection.
    let mut open = JoinSet::new();
    loop {
        tokio::select! {
            Some(_) = open.join_next() => {}
            accepted = listener.accept() => match accepted {
                Ok((near, _)) => {
                    let way = way.clone();
                    open.spawn(async move { pass(near, &way).await });
                }
                // Out of file descriptors, for example. It can pass.
                Err(_) => sleep(Duration::from_millis(100)).await,
            },
        }
    }
}

async fn pass(mut near: TcpStream, (host, port, caller): &Way) -> io::Result<()> {
    let mut far = timeout(CONNECT, TcpStream::connect((host.as_str(), *port))).await??;
    let _ = near.set_nodelay(true);
    let _ = far.set_nodelay(true);
    match caller {
        Some(caller) => copy_bidirectional(&mut near, &mut caller.greet(far).await?).await?,
        None => copy_bidirectional(&mut near, &mut far).await?,
    };
    Ok(())
}
