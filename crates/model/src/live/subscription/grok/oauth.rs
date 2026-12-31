// SPDX-License-Identifier: AGPL-3.0-only
//! Sign in to xAI with the product's own registered OAuth client.
//! Psyche ships no client ID and refuses the one that belongs to the official CLI.
use crate::live::{
    failure::later,
    subscription::{
        clock, fatal,
        slots::Halt,
        unfinished::{SETTLES_WITHIN, Unfinished},
    },
    transport::{http_client, loopback},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use psys_types::{Cancel, ModelError};
use reqwest::Url;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};

const ISSUER: &str = "https://auth.x.ai";
const API: &str = "https://api.x.ai/v1";
const SCOPES: &str = "offline_access api:access";
/// SHA-256 of the official Grok CLI's client ID, kept only to refuse it.
const CLI_CLIENT: &str = "61a78c7973731798b0a57ea32dfdf330dc5f2274df5a85e6798f0c38d66f24ee";
const BROWSER_WAIT: Duration = Duration::from_secs(600);
const REPLY: usize = 65536;
/// Renew before expiry so that a request does not start with a dying token.
const RENEW_BEFORE_MS: u64 = 5 * 60 * 1000;

fn random(bytes: &mut [u8]) -> Result<(), ModelError> {
    getrandom::fill(bytes).map_err(|_| fatal("Secure randomness is unavailable"))
}

pub(in crate::live::subscription) fn random_name() -> Result<String, ModelError> {
    let mut bytes = [0; 16];
    random(&mut bytes)?;
    Ok(base16ct::lower::encode_string(&bytes))
}

/// The product's registration with xAI.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct OAuthClient {
    id: String,
    issuer: Url,
    api: Url,
    scopes: String,
    port: u16,
    /// Accounts that the person said cannot be charged.
    unpaid: Vec<String>,
}

impl OAuthClient {
    /// `id` is the client ID that xAI issued to this product.
    pub fn new(id: &str) -> Result<Self, ModelError> {
        Self::with_servers(id, ISSUER, API)
    }

    /// Use other xAI hosts, or a loopback server in a test.
    pub fn with_servers(id: &str, issuer: &str, api: &str) -> Result<Self, ModelError> {
        if id.is_empty() || id.len() > 256 || !id.bytes().all(|b| b.is_ascii_graphic()) {
            return Err(fatal(
                "Direct Grok sign-in needs a client ID that xAI issued to this product. Use the official `grok` CLI route until then.",
            ));
        }
        let digest = Sha256::digest(id.to_ascii_lowercase());
        if base16ct::lower::encode_string(&digest) == CLI_CLIENT {
            return Err(fatal(
                "This client ID belongs to the official Grok CLI. Use the CLI route or your own registration.",
            ));
        }
        let (issuer, api) = (server(issuer)?, server(api)?);
        // A real sign-in must not reach a local listener, nor the reverse.
        if loopback(&issuer) != loopback(&api) {
            return Err(fatal("Invalid xAI server address"));
        }
        Ok(Self {
            id: id.into(),
            issuer,
            api,
            scopes: SCOPES.into(),
            port: 0,
            unpaid: Vec::new(),
        })
    }

    /// Replace the requested scopes with the ones granted to the registration.
    pub fn scopes(mut self, scopes: &str) -> Self {
        self.scopes = scopes.into();
        self
    }

    /// Fix the loopback callback port if the registration names one.
    pub fn callback_port(mut self, port: u16) -> Self {
        self.port = port;
        self
    }

    /// State that pay-as-you-go and prepaid credits are off for these
    /// accounts, by their public labels. xAI documents no way to check this with
    /// a partner's token. No connection opens while a configured one is missing.
    pub fn paid_usage_is_off(mut self, accounts: &[&str]) -> Self {
        self.unpaid = accounts.iter().map(|name| (*name).into()).collect();
        self
    }

    /// Whether the person said that this account cannot be charged.
    #[must_use]
    pub fn stays_free(&self, account: &str) -> bool {
        self.unpaid.iter().any(|name| name == account)
    }

    pub(super) fn api(&self) -> &str {
        self.api.as_str()
    }

    fn endpoint(&self, path: &str) -> Result<Url, ModelError> {
        server(&format!(
            "{}{path}",
            self.issuer.as_str().trim_end_matches('/')
        ))
    }
}

/// Credentials may only travel to xAI over TLS, or to this computer.
fn server(url: &str) -> Result<Url, ModelError> {
    let invalid = || fatal("Invalid xAI server address");
    let url = Url::parse(url).map_err(|_| invalid())?;
    let xai = url.scheme() == "https"
        && url.port().is_none()
        && url
            .host_str()
            .is_some_and(|host| host == "x.ai" || host.ends_with(".x.ai"));
    if !(xai || (url.scheme() == "http" && loopback(&url)))
        || url.query().is_some()
        || url.fragment().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(invalid());
    }
    Ok(url)
}

/// One account's tokens. It has no `Debug`, because it holds secrets.
#[derive(Clone, Serialize, Deserialize)]
struct Tokens {
    client: String,
    issuer: String,
    /// Where xAI said to renew it. `None` means the usual address.
    token_url: Option<String>,
    access: String,
    refresh: Option<String>,
    expires_ms: u64,
}

#[derive(Deserialize)]
struct Grant {
    access_token: String,
    refresh_token: Option<String>,
    token_type: Option<String>,
    expires_in: Option<u64>,
}

/// What a person needs to approve a sign-in from another device.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DevicePrompt {
    pub code: String,
    pub url: String,
    /// The same address with the code filled in, if xAI supplied one.
    pub complete_url: Option<String>,
    pub expires_in: Duration,
}

/// One Grok account signed in with [`OAuthClient`]. Tokens stay in one private
/// file on this computer, and nothing here can read another app's sign-in.
#[derive(Clone)]
pub struct GrokSession(Arc<Session>);

struct Session {
    client: OAuthClient,
    file: PathBuf,
    http: reqwest::Client,
}

enum Reply {
    Granted(Grant),
    /// An OAuth error code from a definite answer.
    Denied(String),
    /// No definite answer.
    Unclear,
}

impl GrokSession {
    /// `file` is this account's token file inside a directory that only
    /// Psyche uses. Each account needs its own file.
    pub fn new(client: OAuthClient, file: PathBuf) -> Result<Self, ModelError> {
        if !file.is_absolute() || file.file_name().is_none() {
            return Err(fatal("The Grok token file needs an absolute path"));
        }
        let invalid = || fatal("Invalid model configuration");
        let http = http_client(&client.issuer)
            .ok_or_else(invalid)?
            // Leave time to save the reply before the program may exit.
            .timeout(SETTLES_WITHIN - Duration::from_secs(5))
            .build()
            .map_err(|_| invalid())?;
        Ok(Self(Arc::new(Session { client, file, http })))
    }

    /// Whether a sign-in for this client is stored. It may still have expired.
    pub fn signed_in(&self) -> bool {
        self.0.load().is_ok()
    }

    /// Forget this account's tokens on this computer.
    pub async fn sign_out(&self) -> Result<(), ModelError> {
        let _lock = self.0.lock().await?;
        match fs::remove_file(&self.0.file) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                Err(fatal("Could not remove the Grok sign-in"))
            }
            _ => Ok(()),
        }
    }

    /// Sign in through a browser on this computer. `open` receives the address.
    pub async fn login_browser(
        &self,
        open: impl FnOnce(&str),
        cancel: &Cancel,
    ) -> Result<(), ModelError> {
        stoppable(cancel, self.browser(open)).await
    }

    async fn browser(&self, open: impl FnOnce(&str)) -> Result<(), ModelError> {
        let session = &self.0;
        let (authorize, token) = session.discover().await?;
        let port = session.client.port;
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, port))
            .await
            .map_err(|_| fatal("Could not listen for the browser sign-in"))?;
        let port = listener.local_addr().map_err(|_| later())?.port();
        let redirect = format!("http://127.0.0.1:{port}/callback");
        let mut bytes = [0; 32];
        random(&mut bytes)?;
        let verifier = URL_SAFE_NO_PAD.encode(bytes);
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(&verifier));
        let state = random_name()?;
        let mut address = authorize;
        address.query_pairs_mut().extend_pairs([
            ("response_type", "code"),
            ("client_id", &session.client.id),
            ("redirect_uri", &redirect),
            ("scope", &session.client.scopes),
            ("code_challenge", &challenge),
            ("code_challenge_method", "S256"),
            ("state", &state),
        ]);
        open(address.as_str());
        let code = tokio::time::timeout(BROWSER_WAIT, callback(&listener, &state))
            .await
            .map_err(|_| fatal("The Grok browser sign-in timed out"))??;
        let reply = session
            .grant(
                token.clone(),
                &[
                    ("grant_type", "authorization_code"),
                    ("code", &code),
                    ("redirect_uri", &redirect),
                    ("client_id", &session.client.id),
                    ("code_verifier", &verifier),
                ],
            )
            .await;
        self.finish(reply, Some(token)).await
    }

    /// Sign in from another device. `show` receives the short code.
    pub async fn login_device(
        &self,
        show: impl FnOnce(&DevicePrompt),
        cancel: &Cancel,
    ) -> Result<(), ModelError> {
        stoppable(cancel, self.device(show)).await
    }

    async fn device(&self, show: impl FnOnce(&DevicePrompt)) -> Result<(), ModelError> {
        #[derive(Deserialize)]
        struct Started {
            device_code: String,
            user_code: String,
            verification_uri: String,
            verification_uri_complete: Option<String>,
            expires_in: u64,
            interval: Option<u64>,
        }
        let session = &self.0;
        let id = session.client.id.as_str();
        let form = [("client_id", id), ("scope", &session.client.scopes)];
        let request = session
            .http
            .post(session.client.endpoint("/oauth2/device/code")?)
            .form(&form);
        let (status, body) = fetch(request).await?;
        if status == 404 {
            return Err(fatal("xAI has not enabled device sign-in for this client"));
        }
        let started: Started = (status == 200)
            .then(|| serde_json::from_value(body).ok())
            .flatten()
            .ok_or_else(|| fatal("xAI did not start the device sign-in"))?;
        // A person will type or open these, so refuse anything that is not xAI's.
        let page = |url: &str| {
            let mut bare = Url::parse(url).map_err(|_| fatal("Invalid xAI server address"))?;
            bare.set_query(None);
            server(bare.as_str())
        };
        page(&started.verification_uri)?;
        if let Some(url) = &started.verification_uri_complete {
            page(url)?;
        }
        if started.user_code.is_empty()
            || started.user_code.len() > 32
            || !started
                .user_code
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return Err(fatal("xAI returned an invalid device code"));
        }
        let expires_in = Duration::from_secs(started.expires_in.clamp(1, 3600));
        let deadline = tokio::time::Instant::now() + expires_in;
        show(&DevicePrompt {
            code: started.user_code,
            url: started.verification_uri,
            complete_url: started.verification_uri_complete,
            expires_in,
        });
        let mut wait = Duration::from_secs(started.interval.unwrap_or(5).clamp(1, 3600));
        loop {
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            tokio::time::sleep(wait.min(left)).await;
            if tokio::time::Instant::now() >= deadline {
                return Err(fatal("The Grok device sign-in expired"));
            }
            let reply = session
                .grant(
                    session.client.endpoint("/oauth2/token")?,
                    &[
                        ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
                        ("device_code", &started.device_code),
                        ("client_id", id),
                    ],
                )
                .await;
            match reply {
                Reply::Denied(code) if code == "authorization_pending" => {}
                Reply::Denied(code) if code == "slow_down" => wait += Duration::from_secs(5),
                // No answer in time. Ask less and less often.
                Reply::Unclear => wait *= 2,
                reply => return self.finish(reply, None).await,
            }
        }
    }

    async fn finish(&self, reply: Reply, token_url: Option<Url>) -> Result<(), ModelError> {
        match reply {
            Reply::Granted(grant) => {
                let _lock = self.0.lock().await?;
                let token_url = token_url.map(String::from);
                self.0.save(&self.0.tokens(grant, None, token_url)?)
            }
            Reply::Denied(code) if code == "expired_token" => {
                Err(fatal("The Grok device sign-in expired"))
            }
            Reply::Denied(_) => Err(fatal("The Grok sign-in was not approved")),
            Reply::Unclear => Err(fatal("The Grok sign-in did not finish. Start again.")),
        }
    }

    /// A bearer for one request. Pass the token xAI just rejected as `stale`.
    pub(in crate::live) async fn bearer(
        &self,
        stale: Option<&str>,
        cancel: &Cancel,
    ) -> Result<String, Halt> {
        let tokens = self.0.load()?;
        if usable(&tokens, stale, RENEW_BEFORE_MS) {
            return Ok(tokens.access);
        }
        // xAI replaces the refresh token on use. A caller that goes away must
        // not leave the replacement unsaved, so the renewal runs on its own
        // thread. Its connections cannot outlive that thread's runtime.
        let session = Self::new(self.0.client.clone(), self.0.file.clone())?;
        let (stale, unfinished) = (stale.map(String::from), Unfinished::new());
        let (mut send, renewed) = tokio::sync::oneshot::channel();
        let renewal = move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build();
            let result = match runtime {
                Ok(runtime) => runtime.block_on(session.0.renew(stale.as_deref(), &mut send)),
                Err(_) => Err(later().into()),
            };
            drop(unfinished);
            let _ = send.send(result);
        };
        std::thread::Builder::new()
            .name("subscription-renewal".into())
            .spawn(renewal)
            .map_err(|_| Halt::from(later()))?;
        tokio::select! {
            biased;
            () = cancel.cancelled() => Err(ModelError::Cancelled.into()),
            renewed = renewed => renewed.map_err(|_| Halt::from(later()))?,
        }
    }
}

/// Whether a token was not rejected and lasts longer than `margin`.
fn usable(tokens: &Tokens, stale: Option<&str>, margin: u64) -> bool {
    Some(tokens.access.as_str()) != stale && tokens.expires_ms > clock::now() + margin
}

impl Session {
    async fn renew(
        &self,
        stale: Option<&str>,
        caller: &mut tokio::sync::oneshot::Sender<Result<String, Halt>>,
    ) -> Result<String, Halt> {
        // Until a request is sent there is nothing to save, so a renewal that
        // nobody waits for ends here instead of holding up the program.
        let _lock = tokio::select! {
            biased;
            () = caller.closed() => return Err(ModelError::Cancelled.into()),
            lock = self.lock() => lock?,
        };
        // Another process may have renewed while this one waited.
        let tokens = self.load()?;
        if usable(&tokens, stale, RENEW_BEFORE_MS) {
            return Ok(tokens.access);
        }
        let Some(refresh) = tokens.refresh.as_deref() else {
            // Nothing can renew it, so it serves until it ends or is rejected.
            return if usable(&tokens, stale, 0) {
                Ok(tokens.access)
            } else {
                Err(Halt::SignedOut)
            };
        };
        let token_url = match &tokens.token_url {
            Some(url) => self.advertised(url)?,
            None => self.client.endpoint("/oauth2/token")?,
        };
        let reply = self
            .grant(
                token_url,
                &[
                    ("grant_type", "refresh_token"),
                    ("refresh_token", refresh),
                    ("client_id", &self.client.id),
                ],
            )
            .await;
        match reply {
            Reply::Granted(grant) => {
                let renewed = self.tokens(grant, tokens.refresh, tokens.token_url)?;
                self.save(&renewed)?;
                Ok(renewed.access)
            }
            Reply::Denied(_) => Err(Halt::SignedOut),
            Reply::Unclear if usable(&tokens, stale, 0) => Ok(tokens.access),
            Reply::Unclear => Err(later().into()),
        }
    }

    /// Check an address that the issuer named.
    fn advertised(&self, url: &str) -> Result<Url, ModelError> {
        let url = server(url)?;
        // A real issuer must not send the sign-in to a local listener.
        if loopback(&url) != loopback(&self.client.issuer) {
            return Err(fatal("Invalid xAI server address"));
        }
        Ok(url)
    }

    async fn discover(&self) -> Result<(Url, Url), ModelError> {
        let request = self
            .http
            .get(self.client.endpoint("/.well-known/openid-configuration")?);
        let (status, body) = fetch(request).await?;
        let find = |name: &str| self.advertised(body[name].as_str().unwrap_or_default());
        if status != 200 {
            return Err(fatal("xAI sign-in is unavailable"));
        }
        Ok((find("authorization_endpoint")?, find("token_endpoint")?))
    }

    async fn grant(&self, url: Url, form: &[(&str, &str)]) -> Reply {
        match fetch(self.http.post(url).form(form)).await {
            Ok((200, body)) => match serde_json::from_value(body) {
                Ok(grant) => Reply::Granted(grant),
                Err(_) => Reply::Unclear,
            },
            Ok((400..=403, body)) if body["error"].is_string() => {
                Reply::Denied(body["error"].as_str().unwrap_or_default().into())
            }
            _ => Reply::Unclear,
        }
    }

    fn tokens(
        &self,
        grant: Grant,
        old_refresh: Option<String>,
        token_url: Option<String>,
    ) -> Result<Tokens, ModelError> {
        let bearer = grant
            .token_type
            .as_deref()
            .is_none_or(|kind| kind.eq_ignore_ascii_case("bearer"));
        let safe = |token: &str| {
            (16..=REPLY).contains(&token.len()) && token.bytes().all(|b| b.is_ascii_graphic())
        };
        if !bearer || !safe(&grant.access_token) || !grant.refresh_token.as_deref().is_none_or(safe)
        {
            return Err(fatal("xAI returned an unusable sign-in"));
        }
        Ok(Tokens {
            client: self.client.id.clone(),
            issuer: self.client.issuer.to_string(),
            token_url,
            access: grant.access_token,
            refresh: grant.refresh_token.or(old_refresh),
            expires_ms: clock::now()
                .saturating_add(grant.expires_in.unwrap_or(3600).saturating_mul(1000)),
        })
    }

    /// A token is bound to the client and issuer that it was granted to.
    fn load(&self) -> Result<Tokens, Halt> {
        let missing = || Halt::SignedOut;
        let kind = fs::symlink_metadata(&self.file).map_err(|_| missing())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if kind.permissions().mode() & 0o077 != 0 {
                return Err(fatal(
                    "Other users can read the Grok token file. Restrict it and sign in again.",
                )
                .into());
            }
        }
        if !kind.is_file() {
            return Err(missing());
        }
        let mut raw = Vec::new();
        fs::File::open(&self.file)
            .and_then(|file| file.take(4 * REPLY as u64).read_to_end(&mut raw))
            .map_err(|_| missing())?;
        serde_json::from_slice(&raw)
            .ok()
            .filter(|tokens: &Tokens| {
                tokens.client == self.client.id && tokens.issuer == self.client.issuer.as_str()
            })
            .ok_or_else(missing)
    }

    /// Replace the file in one step, so a crash leaves the old or the new tokens.
    fn save(&self, tokens: &Tokens) -> Result<(), ModelError> {
        let failed = |_| fatal("Could not save the Grok sign-in. Sign in again.");
        let raw = serde_json::to_vec(tokens)
            .map_err(|_| fatal("Could not save the Grok sign-in. Sign in again."))?;
        let folder = self.folder()?;
        let draft = folder.join(format!(".{}.tmp", random_name()?));
        let result = private_file(&draft).and_then(|mut file| {
            file.write_all(&raw)?;
            file.sync_all()?;
            fs::rename(&draft, &self.file)?;
            // The rename itself also has to survive a crash.
            #[cfg(unix)]
            fs::File::open(folder)?.sync_all()?;
            Ok(())
        });
        if result.is_err() {
            let _ = fs::remove_file(&draft);
        }
        result.map_err(failed)
    }

    fn folder(&self) -> Result<&Path, ModelError> {
        let folder = self.file.parent().unwrap_or(Path::new("/"));
        private_folder(folder).map_err(|_| fatal("Could not open the Grok sign-in folder"))?;
        Ok(folder)
    }

    /// Only one process or task may spend a refresh token.
    async fn lock(&self) -> Result<fs::File, ModelError> {
        self.folder()?;
        let mut path = self.file.clone().into_os_string();
        path.push(".lock");
        let mut options = fs::File::options();
        options.create(true).truncate(false).write(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let file = options
            .open(path)
            .map_err(|_| fatal("Could not lock the Grok sign-in"))?;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(45);
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(file),
                Err(fs::TryLockError::WouldBlock) if tokio::time::Instant::now() < deadline => {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                Err(fs::TryLockError::WouldBlock) => return Err(later()),
                Err(_) => return Err(fatal("Could not lock the Grok sign-in")),
            }
        }
    }
}

fn private_file(path: &Path) -> std::io::Result<fs::File> {
    let mut options = fs::File::options();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)
}

fn private_folder(path: &Path) -> std::io::Result<()> {
    let mut folder = fs::DirBuilder::new();
    folder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut folder, 0o700);
    folder.create(path)
}

async fn stoppable<T>(
    cancel: &Cancel,
    work: impl Future<Output = Result<T, ModelError>>,
) -> Result<T, ModelError> {
    tokio::select! {
        biased;
        () = cancel.cancelled() => Err(ModelError::Cancelled),
        result = work => result,
    }
}

async fn fetch(request: reqwest::RequestBuilder) -> Result<(u16, Value), ModelError> {
    let mut response = request
        .header("accept", "application/json")
        .send()
        .await
        .map_err(|_| later())?;
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| later())? {
        if bytes.len() + chunk.len() > REPLY {
            return Err(later());
        }
        bytes.extend_from_slice(&chunk);
    }
    let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    Ok((response.status().as_u16(), body))
}

/// Wait for the browser. Other local requests get an error and change nothing.
async fn callback(listener: &TcpListener, state: &str) -> Result<String, ModelError> {
    loop {
        let (mut stream, _) = listener.accept().await.map_err(|_| later())?;
        let line = tokio::time::timeout(Duration::from_secs(5), request_line(&mut stream)).await;
        let target = line.ok().flatten().unwrap_or_default();
        let url = Url::parse("http://127.0.0.1")
            .and_then(|base| base.join(&target))
            .ok()
            .filter(|url| url.path() == "/callback");
        let value = |name: &str| {
            let mut found = url
                .iter()
                .flat_map(Url::query_pairs)
                .filter(|(key, _)| key == name);
            let first = found.next()?;
            found.next().is_none().then(|| first.1.into_owned())
        };
        let outcome = if value("state").as_deref() != Some(state) {
            None
        } else if let Some(code) = value("code").filter(|code| !code.is_empty()) {
            Some(Ok(code))
        } else {
            value("error").map(|_| Err(fatal("The Grok sign-in was not approved")))
        };
        let (status, text) = match &outcome {
            Some(Ok(_)) => ("200 OK", "Signed in. You can close this page."),
            Some(Err(_)) => (
                "200 OK",
                "Sign-in was not approved. You can close this page.",
            ),
            None => ("400 Bad Request", "This is not the expected sign-in."),
        };
        let page = format!(
            "HTTP/1.1 {status}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{text}",
            text.len()
        );
        let _ = tokio::time::timeout(Duration::from_secs(5), async {
            stream.write_all(page.as_bytes()).await?;
            stream.shutdown().await
        })
        .await;
        if let Some(outcome) = outcome {
            return outcome;
        }
    }
}

async fn request_line(stream: &mut TcpStream) -> Option<String> {
    let mut bytes = Vec::new();
    // Read the whole head. Closing with unread data can reset the reply.
    while !bytes.windows(4).any(|end| end == b"\r\n\r\n") {
        if bytes.len() > 16384 || stream.read_buf(&mut bytes).await.ok()? == 0 {
            return None;
        }
    }
    let head = std::str::from_utf8(&bytes).ok()?;
    let mut words = head.lines().next()?.split(' ');
    (words.next()? == "GET").then(|| words.next().map(String::from))?
}
