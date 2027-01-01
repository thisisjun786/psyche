// SPDX-License-Identifier: AGPL-3.0-only
//! The hub proves who it is with a certificate that it made itself. A worker
//! learns its digest from the invitation and accepts no other hub, so nobody in
//! between can read a key or hand out work.
use crate::{
    key::{Digest, fresh_id},
    ledger::Error,
};
use axum::serve::Listener;
use rustls::{
    ClientConfig, DigitallySignedStruct, RootCertStore, ServerConfig, SignatureScheme,
    client::{
        WebPkiServerVerifier,
        danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    },
    crypto::CryptoProvider,
    pki_types::{CertificateDer, PrivatePkcs8KeyDer, ServerName, UnixTime},
};
use serde::{Deserialize, Serialize};
use std::{
    fs::OpenOptions,
    io::{self, Write},
    net::SocketAddr,
    os::unix::fs::OpenOptionsExt,
    path::Path,
    sync::Arc,
    time::Duration,
};
use tokio::{
    net::{TcpListener, TcpStream},
    task::JoinSet,
    time::timeout,
};
use tokio_rustls::{TlsAcceptor, TlsConnector, server::TlsStream};

const HANDSHAKE: Duration = Duration::from_secs(10);
/// Connections that may be greeting the hub at once.
const GREETING: usize = 256;

/// An own provider, so that this never fights with the host over the one that
/// a process can install.
fn provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::aws_lc_rs::default_provider())
}

fn failed(error: impl std::fmt::Display) -> Error {
    Error::Store(format!("the hub's certificate: {error}"))
}

#[derive(Serialize, Deserialize)]
struct Stored {
    certificate: Vec<u8>,
    key: Vec<u8>,
}

/// The hub's certificate with its private key.
#[derive(Clone)]
pub struct Certificate {
    config: Arc<ServerConfig>,
    pin: Digest,
}

impl Certificate {
    /// Read the certificate from this file, or make one. Keep the file private
    /// and keep it: with another one, every worker has to join again.
    ///
    /// # Errors
    /// Fails if the file cannot be read or written.
    pub fn open(file: &Path) -> Result<Self, Error> {
        if !file.exists() {
            create(file)?;
        }
        let stored = std::fs::read(file).map_err(failed)?;
        // The parser's text could quote the key.
        let stored: Stored =
            serde_json::from_slice(&stored).map_err(|_| failed("the file cannot be read"))?;
        let pin = Digest::of(&stored.certificate);
        let config = ServerConfig::builder_with_provider(provider())
            .with_safe_default_protocol_versions()
            .map_err(failed)?
            .with_no_client_auth()
            .with_single_cert(
                vec![CertificateDer::from(stored.certificate)],
                PrivatePkcs8KeyDer::from(stored.key).into(),
            )
            .map_err(failed)?;
        Ok(Self {
            config: Arc::new(config),
            pin,
        })
    }

    /// What a worker needs to know the hub again.
    #[must_use]
    pub fn pin(&self) -> &Digest {
        &self.pin
    }
}

fn create(file: &Path) -> Result<(), Error> {
    let key = rcgen::KeyPair::generate().map_err(failed)?;
    let certificate = rcgen::CertificateParams::new(vec!["psyche-hub".to_owned()])
        .and_then(|params| params.self_signed(&key))
        .map_err(failed)?;
    let stored = serde_json::to_vec(&Stored {
        certificate: certificate.der().to_vec(),
        key: key.serialize_der(),
    })
    .map_err(|_| failed("it cannot be written"))?;
    let draft = file.with_extension(fresh_id("new")?);
    let written = (|| {
        let mut open = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&draft)?;
        open.write_all(&stored)?;
        open.sync_all()?;
        // Two commands can get here at once. The first one wins.
        match std::fs::hard_link(&draft, file) {
            Err(error) if error.kind() != io::ErrorKind::AlreadyExists => Err(error),
            _ => Ok(()),
        }
    })();
    let _ = std::fs::remove_file(&draft);
    written.map_err(failed)
}

/// Accepts the hub that was pinned. Another one needs a certificate for its
/// name from a public authority, as a proxy in front of the hub has.
#[derive(Debug)]
struct Known {
    pin: Option<Digest>,
    public: Arc<WebPkiServerVerifier>,
}

impl ServerCertVerifier for Known {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        name: &ServerName<'_>,
        ocsp: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        if self.pin.as_ref() == Some(&Digest::of(end_entity)) {
            return Ok(ServerCertVerified::assertion());
        }
        self.public
            .verify_server_cert(end_entity, intermediates, name, ocsp, now)
    }

    // The hub must also hold the key of the certificate it shows.
    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        signed: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.public.verify_tls12_signature(message, cert, signed)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        signed: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.public.verify_tls13_signature(message, cert, signed)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.public.supported_verify_schemes()
    }
}

pub(crate) fn client(pin: Option<Digest>) -> Result<ClientConfig, Error> {
    let mut roots = RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let public = WebPkiServerVerifier::builder_with_provider(Arc::new(roots), provider())
        .build()
        .map_err(failed)?;
    Ok(ClientConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()
        .map_err(failed)?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(Known { pin, public }))
        .with_no_client_auth())
}

/// The client's side of one connection, for anything that speaks over TCP.
pub(crate) struct Caller {
    tls: TlsConnector,
    name: ServerName<'static>,
}

impl Caller {
    pub(crate) fn new(host: &str, pin: Option<Digest>) -> Result<Self, Error> {
        let name = ServerName::try_from(host.to_owned()).map_err(failed)?;
        let tls = Arc::new(client(pin)?).into();
        Ok(Self { tls, name })
    }

    pub(crate) async fn greet(
        &self,
        tcp: TcpStream,
    ) -> io::Result<tokio_rustls::client::TlsStream<TcpStream>> {
        timeout(HANDSHAKE, self.tls.connect(self.name.clone(), tcp)).await?
    }
}

type Greeted = Option<(TlsStream<TcpStream>, SocketAddr)>;

/// Greets many connections at once, so that a slow one holds up nobody.
pub(crate) struct Door {
    tcp: TcpListener,
    acceptor: TlsAcceptor,
    greeting: JoinSet<Greeted>,
}

impl Door {
    pub(crate) fn new(tcp: TcpListener, certificate: &Certificate) -> Self {
        Self {
            tcp,
            acceptor: certificate.config.clone().into(),
            greeting: JoinSet::new(),
        }
    }
}

impl Listener for Door {
    type Io = TlsStream<TcpStream>;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            tokio::select! {
                Some(done) = self.greeting.join_next() => {
                    if let Ok(Some(ready)) = done {
                        return ready;
                    }
                }
                (tcp, from) = Listener::accept(&mut self.tcp),
                    if self.greeting.len() < GREETING =>
                {
                    let greet = self.acceptor.accept(tcp);
                    self.greeting.spawn(async move {
                        let tls = timeout(HANDSHAKE, greet).await.ok()?.ok()?;
                        Some((tls, from))
                    });
                }
            }
        }
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        self.tcp.local_addr()
    }
}
