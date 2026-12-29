// SPDX-License-Identifier: AGPL-3.0-only
//! Browser PKCE, device code and refresh requests.
use super::{AuthError, CLIENT_ID, Endpoints, ORIGINATOR, body, callback::Listener, store};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use reqwest::{Client, StatusCode, Url, header::CONTENT_TYPE};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{path::PathBuf, time::Duration};

const PORTS: [u16; 2] = [1455, 1457];
const PATIENCE: Duration = Duration::from_secs(15 * 60);
// Enough to renew a slot. Connector access is not requested.
const SCOPE: &str = "openid profile email offline_access";

fn random<const N: usize>() -> Result<String, AuthError> {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes).map_err(|_| AuthError::Temporary)?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

pub(super) fn challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier))
}

/// Unverified claims, used only to address requests and to notice expiry.
/// The provider verifies the token itself.
#[derive(Default)]
pub(super) struct Claims {
    pub expires: Option<u64>,
    pub account: Option<String>,
    pub user: Option<String>,
    pub fedramp: bool,
}

pub(super) fn claims(token: &str) -> Claims {
    let parse = || {
        let payload = token.split('.').nth(1)?;
        let bytes = URL_SAFE_NO_PAD.decode(payload.trim_end_matches('=')).ok()?;
        serde_json::from_slice::<Value>(&bytes).ok()
    };
    let Some(value) = parse() else {
        return Claims::default();
    };
    let auth = &value["https://api.openai.com/auth"];
    let id = |name: &str| {
        let id = auth[name].as_str().filter(|id| !id.is_empty());
        id.map(String::from)
    };
    Claims {
        expires: value["exp"].as_u64(),
        account: id("chatgpt_account_id"),
        user: id("chatgpt_user_id").or_else(|| id("user_id")),
        fedramp: auth["chatgpt_account_is_fedramp"] == true,
    }
}

/// No `Debug`: these are live credentials.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct Tokens {
    pub access: String,
    pub refresh: String,
    pub account: String,
    pub fedramp: bool,
}

#[derive(Deserialize)]
struct TokenReply {
    access_token: Option<String>,
    refresh_token: Option<String>,
    id_token: Option<String>,
}

/// Starts a sign-in for one slot of this computer.
pub struct Login {
    file: PathBuf,
    endpoints: Endpoints,
    client: Client,
    ports: Vec<u16>,
}

impl Login {
    pub(super) fn new(endpoints: Endpoints, file: PathBuf) -> Result<Self, AuthError> {
        Ok(Self {
            file,
            client: endpoints.client(&endpoints.issuer)?,
            endpoints,
            ports: PORTS.into(),
        })
    }

    #[cfg(test)]
    pub(super) fn on_ports(mut self, ports: &[u16]) -> Self {
        self.ports = ports.into();
        self
    }

    /// Start listening on this computer, then show `BrowserLogin::url`.
    pub async fn browser(self) -> Result<BrowserLogin, AuthError> {
        let listener = Listener::bind(&self.ports).await?;
        let (state, verifier) = (random::<32>()?, random::<64>()?);
        let redirect = format!("http://127.0.0.1:{}/auth/callback", listener.port);
        let mut url = Url::parse(&format!("{}/oauth/authorize", self.endpoints.issuer))
            .map_err(|_| AuthError::Temporary)?;
        url.query_pairs_mut().extend_pairs([
            ("response_type", "code"),
            ("client_id", CLIENT_ID),
            ("redirect_uri", &redirect),
            ("scope", SCOPE),
            ("code_challenge", &challenge(&verifier)),
            ("code_challenge_method", "S256"),
            ("state", &state),
            ("id_token_add_organizations", "true"),
            ("codex_cli_simplified_flow", "true"),
            ("originator", ORIGINATOR),
        ]);
        Ok(BrowserLogin {
            url: url.into(),
            login: self,
            listener,
            state,
            verifier,
            redirect,
        })
    }

    /// Ask for a code the user can enter in a browser on any computer.
    pub async fn device(self) -> Result<DeviceLogin, AuthError> {
        #[derive(Deserialize)]
        struct Reply {
            device_auth_id: String,
            #[serde(alias = "usercode")]
            user_code: String,
            #[serde(default)]
            interval: Value,
        }
        let (status, bytes) = self
            .post("deviceauth/usercode", &json!({"client_id": CLIENT_ID}))
            .await?;
        if status == StatusCode::NOT_FOUND {
            return Err(AuthError::DeviceCodeUnavailable);
        }
        if !status.is_success() {
            return Err(AuthError::Temporary);
        }
        let reply: Reply = serde_json::from_slice(&bytes).map_err(|_| AuthError::Temporary)?;
        // The service sends seconds as text.
        let interval = match &reply.interval {
            Value::String(text) => text.trim().parse().ok(),
            other => other.as_u64(),
        };
        // This is shown in a terminal. Refuse anything that is not a plain code.
        if reply.user_code.is_empty()
            || !reply
                .user_code
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return Err(AuthError::Temporary);
        }
        Ok(DeviceLogin {
            verification_url: format!("{}/codex/device", self.endpoints.issuer),
            user_code: reply.user_code,
            id: reply.device_auth_id,
            pace: Pace {
                interval: Duration::from_secs(interval.unwrap_or(5).clamp(1, 60)),
                slower: Duration::from_secs(5),
                patience: PATIENCE,
            },
            login: self,
        })
    }

    async fn post(&self, path: &str, value: &Value) -> Result<(StatusCode, Vec<u8>), AuthError> {
        let response = self
            .client
            .post(format!("{}/api/accounts/{path}", self.endpoints.issuer))
            .header(CONTENT_TYPE, "application/json")
            .header("originator", ORIGINATOR)
            .body(value.to_string())
            .send()
            .await
            .map_err(|_| AuthError::Temporary)?;
        Ok((response.status(), body(response).await?))
    }

    async fn exchange(&self, code: &str, verifier: &str, redirect: &str) -> Result<(), AuthError> {
        // The URL type also encodes forms. This one is never requested.
        let mut form = Url::parse("http://localhost").map_err(|_| AuthError::Temporary)?;
        form.query_pairs_mut().extend_pairs([
            ("grant_type", "authorization_code"),
            ("code", code),
            ("redirect_uri", redirect),
            ("client_id", CLIENT_ID),
            ("code_verifier", verifier),
        ]);
        let response = self
            .client
            .post(format!("{}/oauth/token", self.endpoints.issuer))
            .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(form.query().unwrap_or_default().to_owned())
            .send()
            .await
            .map_err(|_| AuthError::Temporary)?;
        let status = response.status();
        if status.is_client_error() && status != StatusCode::TOO_MANY_REQUESTS {
            return Err(AuthError::Denied);
        }
        if !status.is_success() {
            return Err(AuthError::Temporary);
        }
        let reply: TokenReply =
            serde_json::from_slice(&body(response).await?).map_err(|_| AuthError::Temporary)?;
        let access = reply.access_token.filter(|token| usable(token));
        let refresh = reply.refresh_token.filter(|token| usable(token));
        let (Some(access), Some(refresh)) = (access, refresh) else {
            return Err(AuthError::Temporary);
        };
        let (own, identity) = (
            claims(&access),
            claims(reply.id_token.as_deref().unwrap_or_default()),
        );
        // Without a workspace the subscription cannot be selected.
        let account = own
            .account
            .or(identity.account)
            .filter(|id| usable(id))
            .ok_or(AuthError::NotSubscription)?;
        let tokens = Tokens {
            access,
            refresh,
            account,
            fedramp: own.fedramp || identity.fedramp,
        };
        let _lock = store::lock(&self.file).await?;
        store::write(&self.file, &tokens)
    }
}

/// Safe to send in a header.
pub(super) fn usable(token: &str) -> bool {
    !token.is_empty() && token.bytes().all(|b| b.is_ascii_graphic())
}

/// Dropping this stops the local listener.
pub struct BrowserLogin {
    /// Open this in a browser on this computer.
    pub url: String,
    login: Login,
    listener: Listener,
    state: String,
    verifier: String,
    redirect: String,
}

impl BrowserLogin {
    /// Wait up to 15 minutes, then store the sign-in for its owner only.
    pub async fn finish(self) -> Result<(), AuthError> {
        let code = tokio::time::timeout(PATIENCE, self.listener.code(&self.state))
            .await
            .map_err(|_| AuthError::TimedOut)??;
        self.login
            .exchange(&code, &self.verifier, &self.redirect)
            .await
    }
}

pub struct DeviceLogin {
    pub verification_url: String,
    pub user_code: String,
    id: String,
    pub(super) pace: Pace,
    login: Login,
}

/// How the device sign-in polls. Tests shorten it.
pub(super) struct Pace {
    pub interval: Duration,
    pub slower: Duration,
    pub patience: Duration,
}

impl DeviceLogin {
    /// Wait up to 15 minutes for the code, then store the sign-in for its
    /// owner only.
    pub async fn finish(mut self) -> Result<(), AuthError> {
        #[derive(Deserialize)]
        struct Granted {
            authorization_code: String,
            code_verifier: String,
        }
        let deadline = tokio::time::Instant::now() + self.pace.patience;
        let request = json!({"device_auth_id": self.id, "user_code": self.user_code});
        let granted: Granted = loop {
            if let Ok((status, bytes)) = self.login.post("deviceauth/token", &request).await {
                if status.is_success() {
                    break serde_json::from_slice(&bytes).map_err(|_| AuthError::Temporary)?;
                }
                let reply: Value = serde_json::from_slice(&bytes).unwrap_or_default();
                let error = &reply["error"];
                let slower = error == "slow_down" || error["code"] == "slow_down";
                if slower || status == StatusCode::TOO_MANY_REQUESTS {
                    self.pace.interval += self.pace.slower;
                } else if !matches!(status, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND)
                    && !status.is_server_error()
                {
                    return Err(AuthError::Denied);
                }
            }
            // A lost poll is harmless, so keep the user's code alive.
            if tokio::time::Instant::now() + self.pace.interval >= deadline {
                return Err(AuthError::TimedOut);
            }
            tokio::time::sleep(self.pace.interval).await;
        };
        let redirect = format!("{}/deviceauth/callback", self.login.endpoints.issuer);
        self.login
            .exchange(
                &granted.authorization_code,
                &granted.code_verifier,
                &redirect,
            )
            .await
    }
}

/// Exchange a refresh token once. The caller must hold the slot lock and
/// store the reply, because the old token may already be spent.
pub(super) async fn refresh(
    client: &Client,
    endpoints: &Endpoints,
    old: &Tokens,
) -> Result<Tokens, AuthError> {
    let request = json!({
        "client_id": CLIENT_ID,
        "grant_type": "refresh_token",
        "refresh_token": old.refresh,
    });
    let response = client
        .post(format!("{}/oauth/token", endpoints.issuer))
        .header(CONTENT_TYPE, "application/json")
        .body(request.to_string())
        .send()
        .await
        .map_err(|_| AuthError::Temporary)?;
    let status = response.status();
    let bytes = body(response).await?;
    if !status.is_success() {
        let reply: Value = serde_json::from_slice(&bytes).unwrap_or_default();
        let code = reply["error"]["code"]
            .as_str()
            .or_else(|| reply["error"].as_str())
            .or_else(|| reply["code"].as_str())
            .unwrap_or_default();
        let ended = matches!(
            code,
            "invalid_grant"
                | "refresh_token_expired"
                | "refresh_token_reused"
                | "refresh_token_invalidated"
        );
        return Err(if ended || status == StatusCode::UNAUTHORIZED {
            AuthError::SignInRequired
        } else {
            AuthError::Temporary
        });
    }
    let reply: TokenReply = serde_json::from_slice(&bytes).map_err(|_| AuthError::Temporary)?;
    let access = reply
        .access_token
        .filter(|token| usable(token))
        .ok_or(AuthError::Temporary)?;
    let own = claims(&access);
    if own.account.is_some_and(|account| account != old.account) {
        return Err(AuthError::SignInRequired);
    }
    Ok(Tokens {
        access,
        refresh: reply
            .refresh_token
            .filter(|token| usable(token))
            .unwrap_or_else(|| old.refresh.clone()),
        account: old.account.clone(),
        fedramp: old.fedramp,
    })
}
