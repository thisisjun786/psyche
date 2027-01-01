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
/// A file of the largest size on a slow line.
const LOADS_WITHIN: Duration = Duration::from_secs(300);

pub struct Bot {
    http: reqwest::Client,
    root: String,
    /// Where files are, which is another address than that of the calls.
    files: String,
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
    #[serde(default)]
    pub message_id: i64,
    pub text: Option<String>,
    /// The words below a picture or another file.
    pub caption: Option<String>,
    /// The same for every picture that was sent together.
    pub media_group_id: Option<String>,
    pub reply_to_message: Option<Box<Message>>,
    /// The first message of a topic counts as replied to by all others in it.
    pub forum_topic_created: Option<IgnoredAny>,
    /// The same picture in several sizes.
    #[serde(default)]
    pub photo: Vec<File>,
    pub document: Option<File>,
    pub audio: Option<File>,
    pub voice: Option<File>,
    pub video: Option<File>,
    pub video_note: Option<File>,
    pub sticker: Option<IgnoredAny>,
}

/// A file on Telegram's servers. All but its ID can be missing.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct File {
    pub file_id: String,
    pub file_size: Option<u64>,
    pub file_name: Option<String>,
}

impl Message {
    /// The file of this message, under the name that the sender or else its kind
    /// gives it.
    pub fn file(&self) -> Option<File> {
        let photo = self.photo.iter().max_by_key(|size| size.file_size);
        let (file, kind, end) = [
            (photo, "photo", "jpg"),
            // An animation is a document too, in its plain form.
            (self.document.as_ref(), "document", ""),
            (self.audio.as_ref(), "audio", "mp3"),
            (self.voice.as_ref(), "voice", "ogg"),
            (self.video.as_ref(), "video", "mp4"),
            (self.video_note.as_ref(), "video", "mp4"),
        ]
        .into_iter()
        .find_map(|(file, kind, end)| Some((file?, kind, end)))?;
        let mut file = file.clone();
        file.file_name.get_or_insert_with(|| {
            let dot = if end.is_empty() { "" } else { "." };
            format!("{kind}-{}{dot}{end}", self.message_id)
        });
        Some(file)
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
            files: format!("{root}/file/bot{token}"),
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
        let kind = ("document", name, "text/plain; charset=utf-8");
        self.send_file("sendDocument", place, kind, text.as_bytes())
            .await
    }

    /// Send Opus in Ogg as a voice message. Not repeated after an unclear failure.
    ///
    /// # Errors
    /// Says why it may not have arrived.
    pub async fn speak(&self, place: &Value, recording: &[u8]) -> Result<(), Error> {
        let kind = ("voice", "answer.ogg", "audio/ogg");
        self.send_file("sendVoice", place, kind, recording).await
    }

    async fn send_file(
        &self,
        method: &str,
        place: &Value,
        (field, name, mime): (&str, &str, &str),
        bytes: &[u8],
    ) -> Result<(), Error> {
        use base16ct::lower::encode_string;
        use sha2::{Digest, Sha256};
        // The boundary depends on the content, so the content cannot hold it.
        let boundary = encode_string(&Sha256::digest(bytes));
        let mut head = String::new();
        for (field, value) in place.as_object().into_iter().flatten() {
            head += &format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"{field}\"\r\n\r\n{value}\r\n"
            );
        }
        head += &format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"{field}\"; filename=\"{name}\"\r\nContent-Type: {mime}\r\n\r\n"
        );
        let end = format!("\r\n--{boundary}--\r\n");
        let request = self
            .http
            .post(format!("{}/{method}", self.root))
            .header(
                "content-type",
                format!("multipart/form-data; boundary={boundary}"),
            )
            .body([head.as_bytes(), bytes, end.as_bytes()].concat())
            .timeout(SLOWEST);
        self.answer(request).await.map(|_| ())
    }

    /// Load a file of at most `limit` bytes.
    ///
    /// # Errors
    /// Says why there is none, for the person who sent it.
    pub async fn load(&self, file: &File, limit: u64) -> Result<Vec<u8>, String> {
        let large = || format!("it is larger than {} MiB", limit >> 20);
        if file.file_size.is_some_and(|size| size > limit) {
            return Err(large());
        }
        let mut pause = Backoff::default();
        for last in [false, false, true] {
            match self.load_once(file, limit).await {
                Ok(Some(bytes)) => return Ok(bytes),
                Ok(None) => return Err(large()),
                // A cloud server hands bots no file above 20 MB.
                Err(Error::Refused(_, cause)) if cause.contains("too big") => {
                    return Err("Telegram gives bots no file of this size (at most 20 MB)".into());
                }
                Err(error @ Error::Refused(..)) => return Err(error.to_string()),
                Err(error) if last => return Err(error.to_string()),
                Err(error) => tokio::time::sleep(pause.after(&error)).await,
            }
        }
        unreachable!("the last attempt returns")
    }

    /// `None` if the file is larger than `limit`, whatever Telegram said before.
    async fn load_once(&self, file: &File, limit: u64) -> Result<Option<Vec<u8>>, Error> {
        const CUT: Error = Error::Network("the file did not arrive whole");
        let found = self
            .call("getFile", &json!({"file_id": file.file_id}))
            .await?;
        let path = found["file_path"].as_str().unwrap_or_default();
        let plain = |part: &str| {
            !matches!(part, "" | "." | "..")
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        };
        // The path becomes part of an address that holds the token.
        if !path.split('/').all(plain) {
            return Err(Error::Refused(
                404,
                "there is no address for this file".into(),
            ));
        }
        let request = self.http.get(format!("{}/{path}", self.files));
        let sent = request.timeout(LOADS_WITHIN).send().await;
        let mut response = sent.map_err(|_| Error::Network("the file could not be loaded"))?;
        let status = response.status();
        if status.is_server_error() {
            return Err(Error::Network("Telegram is unavailable"));
        }
        if !status.is_success() {
            let cause = "the file could not be loaded";
            return Err(Error::Refused(status.as_u16(), cause.into()));
        }
        let mut bytes = Vec::new();
        while let Some(part) = response.chunk().await.map_err(|_| CUT)? {
            if (bytes.len() + part.len()) as u64 > limit {
                return Ok(None);
            }
            bytes.extend_from_slice(&part);
        }
        Ok(Some(bytes))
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
