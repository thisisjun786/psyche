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

impl Error {
    /// The call may have taken effect, so repeating it can do the same thing twice.
    pub fn unknown(&self) -> bool {
        matches!(self, Self::Network(cause) if *cause != UNREACHABLE)
    }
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
    #[serde(default)]
    pub first_name: String,
    #[serde(default)]
    pub last_name: String,
}

impl User {
    /// The name that chats show, or the user name where there is none.
    pub fn name(&self) -> String {
        let name = format!("{} {}", self.first_name, self.last_name);
        match name.trim() {
            "" => self.username.clone(),
            name => name.into(),
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
pub struct Chat {
    pub id: i64,
    #[serde(rename = "type")]
    pub kind: String,
    /// The name of a group or channel.
    #[serde(default)]
    pub title: String,
}

/// Where a forwarded message was first sent. A person can hide the account, and
/// then only the name is here.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct Origin {
    sender_user: Option<User>,
    sender_user_name: Option<String>,
    sender_chat: Option<Chat>,
    chat: Option<Chat>,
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
    pub forward_origin: Option<Origin>,
    /// Bot API servers before version 7.0 say the same in these three.
    pub forward_from: Option<User>,
    pub forward_from_chat: Option<Chat>,
    pub forward_sender_name: Option<String>,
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
    /// The name and the account, if it is known, of whoever first wrote a
    /// forwarded message. `None` for a message that was not forwarded.
    pub fn forwarded(&self) -> Option<(String, Option<i64>)> {
        let old = self.forward_from.is_some()
            || self.forward_from_chat.is_some()
            || self.forward_sender_name.is_some();
        if self.forward_origin.is_none() && !old {
            return None;
        }
        let origin = self.forward_origin.clone().unwrap_or_default();
        let user = origin.sender_user.or_else(|| self.forward_from.clone());
        if let Some(user) = user {
            return Some((user.name(), Some(user.id)));
        }
        let chat = origin.sender_chat.or(origin.chat);
        if let Some(chat) = chat.or_else(|| self.forward_from_chat.clone()) {
            return Some((chat.title, Some(chat.id)));
        }
        let name = origin.sender_user_name;
        let name = name.or_else(|| self.forward_sender_name.clone());
        Some((name.unwrap_or_default(), None))
    }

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
            // A timeout while connecting is both, and then nothing was sent.
            Error::Network(if error.is_connect() {
                UNREACHABLE
            } else if error.is_timeout() {
                "Telegram did not answer in time"
            } else {
                "the connection to Telegram failed"
            })
        };
        let response = request.send().await.map_err(failed)?;
        let status = response.status();
        if status.is_server_error() {
            return Err(Error::Network("Telegram is unavailable"));
        }
        let body = response.bytes().await.map_err(failed)?;
        let Ok(reply) = serde_json::from_slice::<Reply>(&body) else {
            return Err(if status.as_u16() == 429 {
                Error::Wait(Duration::from_secs(5))
            } else if status.is_client_error() {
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
            // Neither a result nor a reason.
            (..400, _) => Error::Network("Telegram sent an unreadable answer"),
            _ => Error::Refused(code, self.redact(&reply.description)),
        })
    }

    /// Call once. A sent message always comes with its number.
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
        let result = self.answer(request).await?;
        if method == "sendMessage" && !result["message_id"].is_i64() {
            return Err(Error::Network("Telegram sent no receipt"));
        }
        Ok(result)
    }

    /// Call until Telegram accepts or refuses, or until it is unclear whether
    /// something new was sent. Only edits and deletions are repeated then, because
    /// doing them twice changes nothing.
    ///
    /// # Errors
    /// A refusal, or an [unknown](Error::unknown) outcome.
    pub async fn deliver(&self, method: &str, arguments: &Value) -> Result<Value, Error> {
        let repeatable = method.starts_with("edit") || method.starts_with("delete");
        let mut pause = Backoff::default();
        loop {
            match self.call(method, arguments).await {
                Err(error @ (Error::Network(_) | Error::Wait(_)))
                    if repeatable || !error.unknown() =>
                {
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
        let sent = self.answer(request).await?;
        if !sent["message_id"].is_i64() {
            return Err(Error::Network("Telegram sent no receipt"));
        }
        Ok(())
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
        Ok(self
            .update_batch(offset)
            .await?
            .into_iter()
            .filter_map(|update| {
                let number = update["update_id"].as_i64()?;
                Some((number, serde_json::from_value(update).ok()))
            })
            .collect())
    }

    /// Keep the original updates for a gateway that journals them before dispatch.
    ///
    /// # Errors
    /// Says why there is no answer.
    pub async fn update_batch(&self, offset: Option<i64>) -> Result<Vec<Value>, Error> {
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
        Ok(updates)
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
    use std::{
        io::{BufRead, BufReader, Read, Write},
        net::TcpListener,
        sync::{Arc, Mutex},
    };

    const TOKEN: &str = "12345:test-only_KEY";
    const SENT: Act = Act::Say(200, r#"{"ok":true,"result":{"message_id":77}}"#);

    /// What the local server does after it has read a whole request.
    #[derive(Clone, Copy, Debug)]
    enum Act {
        /// Close the connection without an answer.
        Cut,
        /// Promise a longer body than arrives.
        Half,
        Say(u16, &'static str),
    }

    /// Play `acts` in turn, then confirm every further request. Also returns the
    /// methods called so far.
    fn server(acts: Vec<Act>) -> (Bot, Arc<Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let bot = Bot::new(&format!("http://{}", listener.local_addr().unwrap()), TOKEN).unwrap();
        let seen: Arc<Mutex<Vec<String>>> = Arc::default();
        let calls = seen.clone();
        std::thread::spawn(move || {
            let mut acts = acts.into_iter();
            for stream in listener.incoming() {
                let mut stream = BufReader::new(stream.unwrap());
                let (mut first, mut length) = (String::new(), 0);
                stream.read_line(&mut first).unwrap();
                loop {
                    let mut line = String::new();
                    stream.read_line(&mut line).unwrap();
                    let line = line.trim_end().to_ascii_lowercase();
                    if let Some(value) = line.strip_prefix("content-length:") {
                        length = value.trim().parse().unwrap();
                    }
                    if line.is_empty() {
                        break;
                    }
                }
                stream.read_exact(&mut vec![0; length]).unwrap();
                let path = first.split(' ').nth(1).unwrap();
                let method = path.rsplit('/').next().unwrap();
                calls.lock().unwrap().push(method.into());
                let (status, body, missing) = match acts.next().unwrap_or(SENT) {
                    Act::Cut => continue,
                    Act::Half => (200, r#"{"ok":true,"#, 9),
                    Act::Say(status, body) => (status, body, 0),
                };
                let length = body.len() + missing;
                let head = format!("HTTP/1.1 {status} X\r\nConnection: close");
                write!(
                    stream.get_mut(),
                    "{head}\r\nContent-Length: {length}\r\n\r\n{body}"
                )
                .unwrap();
            }
        });
        (bot, seen)
    }

    async fn deliver(bot: &Bot, method: &str) -> Result<Value, Error> {
        let arguments = json!({"chat_id": 5, "text": "Three jars"});
        tokio::time::timeout(Duration::from_secs(10), bot.deliver(method, &arguments))
            .await
            .expect("still trying")
    }

    #[tokio::test]
    async fn a_message_cut_off_after_its_whole_body_is_sent_once_and_unknown() {
        let (bot, seen) = server(vec![Act::Cut]);
        let result = deliver(&bot, "sendMessage").await;
        assert_eq!(*seen.lock().unwrap(), ["sendMessage"]);
        assert!(result.unwrap_err().unknown());
    }

    #[tokio::test]
    async fn a_message_without_a_clear_receipt_is_sent_once_and_unknown() {
        for act in [
            Act::Half,
            Act::Say(200, ""),
            Act::Say(200, "<html>"),
            Act::Say(200, "{}"),
            Act::Say(200, r#"{"ok":false}"#),
            Act::Say(200, r#"{"ok":true}"#),
            Act::Say(200, r#"{"ok":true,"result":true}"#),
            Act::Say(200, r#"{"ok":true,"result":{"message_id":"77"}}"#),
            Act::Say(500, r#"{"ok":false,"error_code":500}"#),
            Act::Say(502, "<html>"),
            Act::Say(503, r#"{"ok":false,"error_code":400}"#),
        ] {
            let (bot, seen) = server(vec![act]);
            let result = deliver(&bot, "sendMessage").await;
            assert_eq!(seen.lock().unwrap().len(), 1, "{act:?}");
            assert!(result.as_ref().is_err_and(Error::unknown), "{act:?}");
        }
    }

    #[tokio::test]
    async fn a_slow_answer_is_unknown() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let bot = Bot::new(&url, TOKEN).unwrap();
        let request = bot.http.post(&bot.root).timeout(Duration::from_millis(100));
        let error = bot.answer(request).await.unwrap_err();
        assert_eq!(error, Error::Network("Telegram did not answer in time"));
        assert!(error.unknown());
    }

    #[tokio::test]
    async fn crowding_and_unclear_edits_are_tried_again() {
        const BUSY: Act = Act::Say(
            429,
            r#"{"ok":false,"error_code":429,"parameters":{"retry_after":1}}"#,
        );
        for (method, act) in [
            ("sendMessage", BUSY),
            ("editMessageText", Act::Cut),
            ("deleteMessage", Act::Say(502, "<html>")),
        ] {
            let (bot, seen) = server(vec![act]);
            assert!(deliver(&bot, method).await.is_ok(), "{method}");
            assert_eq!(*seen.lock().unwrap(), [method, method]);
        }
    }

    #[tokio::test]
    async fn a_refusal_ends_the_delivery_and_is_certain() {
        let refusal = r#"{"ok":false,"error_code":400,"description":"Bad Request"}"#;
        let (bot, seen) = server(vec![Act::Say(400, refusal)]);
        let error = deliver(&bot, "sendMessage").await.unwrap_err();
        assert_eq!(error, Error::Refused(400, "Bad Request".into()));
        assert!(!error.unknown());
        assert_eq!(seen.lock().unwrap().len(), 1);
    }

    /// The request goes out only after the TLS handshake, which never ends here:
    /// first because the server is silent, then because it hangs up.
    #[tokio::test]
    async fn a_message_is_tried_again_while_there_is_no_connection() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("https://{}", listener.local_addr().unwrap());
        let mut bot = Bot::new(&url, TOKEN).unwrap();
        bot.http = reqwest::ClientBuilder::default()
            .no_proxy()
            .connect_timeout(Duration::from_millis(100))
            .build()
            .unwrap();
        let (tell, tried) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let silent = listener.accept().unwrap();
            tell.send(()).unwrap();
            for stream in listener.incoming() {
                drop(stream);
                let _ = tell.send(());
            }
            drop(silent);
        });
        let arguments = json!({"chat_id": 5, "text": "Three jars"});
        let sending = bot.deliver("sendMessage", &arguments);
        let ended = tokio::time::timeout(Duration::from_secs(5), sending).await;
        assert!(ended.is_err(), "gave up: {ended:?}");
        assert!(tried.try_iter().count() >= 3);
        assert!(!Error::Network(UNREACHABLE).unknown());
        assert!(!Error::Wait(Duration::ZERO).unknown());
    }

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
