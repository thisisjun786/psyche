// SPDX-License-Identifier: AGPL-3.0-only
//! The few Bot API calls the gateway needs. The token is part of every
//! address, so no error here carries an address or a cause from the HTTP client.
use serde::{Deserialize, de::IgnoredAny};
use serde_json::{Value, json};
use std::{fmt, time::Duration};

pub const HOST: &str = "https://api.telegram.org";
/// How long Telegram may hold a request for updates open.
const POLL: u64 = 50;
/// The request never left, so it cannot have taken effect.
pub const UNREACHABLE: &str = "cannot connect to Telegram";
const SLOWEST: Duration = Duration::from_secs(30);

pub struct Bot {
    http: reqwest::Client,
    root: String,
    token: String,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    /// No usable answer. The call may still have taken effect.
    Network(&'static str),
    /// Too many requests.
    Wait(Duration),
    Refused(u16, String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Network(cause) => f.write_str(cause),
            Self::Wait(time) => write!(f, "Telegram asks to wait {} s", time.as_secs()),
            Self::Refused(code, cause) => write!(f, "Telegram refused with {code}: {cause}"),
        }
    }
}

#[derive(Deserialize)]
struct Reply {
    ok: bool,
    #[serde(default)]
    result: Value,
    #[serde(default)]
    error_code: u16,
    #[serde(default)]
    description: String,
    #[serde(default)]
    parameters: Parameters,
}

#[derive(Default, Deserialize)]
struct Parameters {
    retry_after: Option<u64>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct User {
    pub id: i64,
    #[serde(default)]
    pub username: String,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Chat {
    pub id: i64,
    #[serde(rename = "type")]
    pub kind: String,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Message {
    pub chat: Chat,
    pub from: Option<User>,
    pub message_thread_id: Option<i64>,
    /// Replies in ordinary groups have a thread too, but no topic.
    #[serde(default)]
    pub is_topic_message: bool,
    pub text: Option<String>,
    pub reply_to_message: Option<Box<Message>>,
    /// The first message of a topic counts as replied to by all others in it.
    pub forum_topic_created: Option<IgnoredAny>,
    pub photo: Option<IgnoredAny>,
    pub document: Option<IgnoredAny>,
    pub audio: Option<IgnoredAny>,
    pub voice: Option<IgnoredAny>,
    pub video: Option<IgnoredAny>,
    pub video_note: Option<IgnoredAny>,
    pub sticker: Option<IgnoredAny>,
}

impl Message {
    pub fn has_media(&self) -> bool {
        [
            &self.photo,
            &self.document,
            &self.audio,
            &self.voice,
            &self.video,
            &self.video_note,
            &self.sticker,
        ]
        .iter()
        .any(|media| media.is_some())
    }
}

#[derive(Clone, Debug, Deserialize)]
pub struct Press {
    pub id: String,
    pub from: User,
    pub message: Option<Message>,
    pub data: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct Update {
    pub message: Option<Message>,
    pub callback_query: Option<Press>,
}

/// A token names the bot and its key. Anything else could change the address.
pub fn valid_token(token: &str) -> bool {
    token.split_once(':').is_some_and(|(bot, key)| {
        !bot.is_empty()
            && bot.bytes().all(|b| b.is_ascii_digit())
            && key.len() >= 8
            && key
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    })
}

/// Use HTTPS, or plain HTTP on this computer only: the token is in the address.
///
/// # Errors
/// Names the rule and never the address.
pub fn root(base: &str) -> Result<(String, bool), &'static str> {
    const WRONG: &str = "--base-url must be an https address, or http on this computer";
    let url = reqwest::Url::parse(base).map_err(|_| WRONG)?;
    let host = url.host_str().ok_or(WRONG)?;
    let host = host.trim_matches(['[', ']']);
    let local = host == "localhost"
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback());
    let plain = url.query().is_none() && url.fragment().is_none() && url.username().is_empty();
    if !plain || !(url.scheme() == "https" || (url.scheme() == "http" && local)) {
        return Err(WRONG);
    }
    Ok((base.trim_end_matches('/').to_owned(), local))
}

impl Bot {
    /// # Errors
    /// Names a wrong setting without repeating it.
    pub fn new(base: &str, token: &str) -> Result<Self, &'static str> {
        if !valid_token(token) {
            return Err("the Telegram token does not look like NUMBER:KEY from @BotFather");
        }
        let (root, local) = root(base)?;
        // reqwest is built without a TLS provider. Another part may have installed one.
        if rustls::crypto::CryptoProvider::get_default().is_none() {
            let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        }
        let mut http = reqwest::ClientBuilder::default()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(10));
        if local {
            http = http.no_proxy();
        }
        Ok(Self {
            http: http.build().map_err(|_| "cannot start an HTTP client")?,
            root: format!("{root}/bot{token}"),
            token: token.into(),
        })
    }

    /// Remove the token from text that someone may read.
    pub fn redact(&self, text: &str) -> String {
        text.replace(&self.token, "[token]")
    }

    /// Write one line to the operator.
    pub fn log(&self, text: &str) {
        eprintln!(
            "psyche: {}",
            self.redact(text).replace(char::is_control, " ")
        );
    }

    async fn answer(&self, request: reqwest::RequestBuilder) -> Result<Value, Error> {
        let failed = |error: reqwest::Error| {
            Error::Network(if error.is_timeout() {
                "Telegram did not answer in time"
            } else if error.is_connect() {
                UNREACHABLE
            } else {
                "the connection to Telegram failed"
            })
        };
        let response = request.send().await.map_err(failed)?;
        let status = response.status();
        let body = response.bytes().await.map_err(failed)?;
        let Ok(reply) = serde_json::from_slice::<Reply>(&body) else {
            return Err(if status.is_client_error() {
                Error::Refused(status.as_u16(), "no reason given".into())
            } else {
                Error::Network("Telegram sent an unreadable answer")
            });
        };
        if reply.ok {
            return Ok(reply.result);
        }
        let code = if reply.error_code == 0 {
            status.as_u16()
        } else {
            reply.error_code
        };
        Err(match (code, reply.parameters.retry_after) {
            (429, wait) => Error::Wait(Duration::from_secs(wait.unwrap_or(5).max(1))),
            (500.., _) => Error::Network("Telegram is unavailable"),
            _ => Error::Refused(code, self.redact(&reply.description)),
        })
    }

    /// Call once.
    ///
    /// # Errors
    /// Says why there is no result.
    pub async fn call(&self, method: &str, arguments: &Value) -> Result<Value, Error> {
        let request = self
            .http
            .post(format!("{}/{method}", self.root))
            .header("content-type", "application/json")
            .body(arguments.to_string())
            .timeout(SLOWEST);
        self.answer(request).await
    }

    /// Call until Telegram accepts or refuses. After an unclear failure a
    /// message can appear twice, which is better than a lost answer.
    ///
    /// # Errors
    /// Only a refusal, with its code and reason.
    pub async fn deliver(&self, method: &str, arguments: &Value) -> Result<Value, Error> {
        let mut pause = Backoff::default();
        loop {
            match self.call(method, arguments).await {
                Err(error @ (Error::Network(_) | Error::Wait(_))) => {
                    tokio::time::sleep(pause.after(&error)).await;
                }
                done => return done,
            }
        }
    }

    /// Send text as a file. Not repeated after an unclear failure.
    ///
    /// # Errors
    /// Says why the file may not have arrived.
    pub async fn upload(&self, place: &Value, name: &str, text: &str) -> Result<(), Error> {
        use base16ct::lower::encode_string;
        use sha2::{Digest, Sha256};
        // The boundary depends on the text, so the text cannot hold it.
        let boundary = encode_string(&Sha256::digest(text.as_bytes()));
        let mut body = String::new();
        for (field, value) in place.as_object().into_iter().flatten() {
            body += &format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"{field}\"\r\n\r\n{value}\r\n"
            );
        }
        body += &format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"document\"; filename=\"{name}\"\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n{text}\r\n--{boundary}--\r\n"
        );
        let request = self
            .http
            .post(format!("{}/sendDocument", self.root))
            .header(
                "content-type",
                format!("multipart/form-data; boundary={boundary}"),
            )
            .body(body)
            .timeout(SLOWEST);
        self.answer(request).await.map(|_| ())
    }

    /// Wait for updates after `offset`, each with its number. An update of an
    /// unknown shape is `None`.
    ///
    /// # Errors
    /// Says why there is no answer.
    pub async fn updates(&self, offset: Option<i64>) -> Result<Vec<(i64, Option<Update>)>, Error> {
        let mut arguments = json!({
            "timeout": POLL, "allowed_updates": ["message", "callback_query"],
        });
        if let Some(offset) = offset {
            arguments["offset"] = offset.into();
        }
        let request = self
            .http
            .post(format!("{}/getUpdates", self.root))
            .header("content-type", "application/json")
            .body(arguments.to_string())
            .timeout(Duration::from_secs(POLL + 15));
        let Value::Array(updates) = self.answer(request).await? else {
            return Err(Error::Network("Telegram sent an unreadable answer"));
        };
        Ok(updates
            .into_iter()
            .filter_map(|update| {
                let number = update["update_id"].as_i64()?;
                Some((number, serde_json::from_value(update).ok()))
            })
            .collect())
    }
}

/// Wait longer after each failure, or as long as Telegram asks.
#[derive(Default)]
pub struct Backoff(u32);

impl Backoff {
    pub fn after(&mut self, error: &Error) -> Duration {
        if let Error::Wait(time) = error {
            return *time;
        }
        self.longer()
    }

    pub fn longer(&mut self) -> Duration {
        self.0 = (self.0 + 1).min(6);
        Duration::from_millis(500 << self.0).min(Duration::from_secs(30))
    }

    pub fn reset(&mut self) {
        self.0 = 0;
    }

    pub fn failing(&self) -> bool {
        self.0 > 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOKEN: &str = "12345:test-only_KEY";

    #[tokio::test]
    async fn no_error_or_log_line_shows_the_token() {
        // Nothing listens on this port.
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let bot = Bot::new(&format!("http://127.0.0.1:{port}"), TOKEN).unwrap();
        let error = bot.call("getMe", &json!({})).await.unwrap_err();
        assert_eq!(error, Error::Network(UNREACHABLE));
        assert!(!format!("{error} {error:?}").contains("test-only"));
        let shown = bot.redact(&format!("bad address /bot{TOKEN}/getMe"));
        assert_eq!(shown, "bad address /bot[token]/getMe");
    }

    #[test]
    fn a_token_travels_only_over_https_or_within_this_computer() {
        for base in [
            HOST,
            "http://127.0.0.1:8081/",
            "http://localhost:1",
            "http://[::1]:1",
        ] {
            assert!(root(base).is_ok(), "{base}");
        }
        for base in [
            "http://example.com",
            "http://10.0.0.2",
            "ftp://a",
            "x",
            "https://a/?b",
        ] {
            assert!(root(base).is_err(), "{base}");
        }
        assert!(valid_token(TOKEN));
        for token in ["", "12345", "a:testonlykey", "1:short", "1:key/../../other"] {
            assert!(!valid_token(token));
            assert!(Bot::new(HOST, token).is_err());
        }
    }

    #[test]
    fn waits_grow_to_a_limit_and_follow_telegram() {
        let mut pause = Backoff::default();
        let down = Error::Network("x");
        let waits: Vec<_> = (0..8).map(|_| pause.after(&down).as_secs()).collect();
        assert_eq!(waits, [1, 2, 4, 8, 16, 30, 30, 30]);
        assert_eq!(
            pause.after(&Error::Wait(Duration::from_secs(77))).as_secs(),
            77
        );
        pause.reset();
        assert_eq!(pause.after(&down).as_secs(), 1);
    }
}
