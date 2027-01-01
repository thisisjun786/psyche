// SPDX-License-Identifier: AGPL-3.0-only
#![forbid(unsafe_code)]
#![doc = include_str!("../README.md")]

mod imap;
mod smtp;

use imap::Session;
use lettre::{
    Message,
    message::{Mailbox, header::ContentType},
};
use psys_channel::{Found, Outbound, Receipt, Sends, Sent};
use psys_outlets::{BoxFuture, rows::sha256};
use std::{
    fmt,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

/// How long the Sent folder may take.
const LOOKS_WITHIN: Duration = Duration::from_secs(30);

/// How a connection is protected.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Security {
    /// TLS from the first byte, usually port 465 for SMTP and 993 for IMAP.
    Tls,
    /// A plain start that turns into TLS before the sign-in, usually port 587 or 143.
    StartTls,
    /// No encryption, for a server on this computer or an own network.
    Plain,
}

#[derive(Clone)]
pub struct Login {
    pub user: String,
    /// Many providers want an app password here.
    pub password: String,
}

impl fmt::Debug for Login {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Login").finish_non_exhaustive()
    }
}

#[derive(Clone, Debug)]
pub struct Server {
    pub host: String,
    pub port: u16,
    pub security: Security,
    /// `None` for a server that asks for none, such as a relay in an own network.
    pub login: Option<Login>,
}

/// Where the sent messages are, over IMAP.
#[derive(Clone, Debug)]
pub struct SentFolder {
    pub server: Server,
    /// The name as the server spells it. `None` takes the folder that the server
    /// marks as the one for sent mail.
    pub name: Option<String>,
    /// Save a copy of each message that went out. Turn this off where the server
    /// does so itself, as Gmail does, or there will be two.
    pub copy: bool,
}

#[derive(Clone, Debug)]
pub struct Settings {
    /// The name of this channel in a [`Place`](psys_channel::Place), such as `mail`.
    pub name: String,
    /// The sender: `ann@example.com` or `Ann <ann@example.com>`.
    pub from: String,
    pub smtp: Server,
    /// Without it nobody can find out what came of a broken attempt.
    pub sent: Option<SentFolder>,
}

/// One mail account that sends. The room of a message is the address it goes to.
#[derive(Debug)]
pub struct Mail {
    settings: Settings,
    from: Mailbox,
}

fn never(reason: impl Into<String>) -> Sent {
    Sent::Refused {
        reason: reason.into(),
        retry_after_ms: None,
    }
}

/// An ID of a message, as a header carries it.
fn message_id(text: &str) -> bool {
    text.len() > 2
        && text.starts_with('<')
        && text.ends_with('>')
        && text.bytes().all(|b| b.is_ascii_graphic())
}

impl Mail {
    /// # Errors
    /// Names the setting that cannot be used.
    pub fn new(settings: Settings) -> Result<Self, &'static str> {
        let from = settings.from.parse();
        let from = from.map_err(|_| "the sender is no mail address")?;
        let folder = settings.sent.as_ref().and_then(|sent| sent.name.as_ref());
        if folder.is_some_and(|name| !name.bytes().all(|b| matches!(b, b' '..=b'~'))) {
            return Err("write the Sent folder as the server spells it, in ASCII");
        }
        Ok(Self { settings, from })
    }

    /// The Message-ID of a delivery. Every attempt has the same, and it can be told
    /// without the words, so that a message is found after they were withdrawn.
    #[must_use]
    pub fn message_id(&self, id: &str, message: &Outbound) -> String {
        let words = match &message.payload {
            Some(payload) => payload.sha256.clone(),
            None => sha256(message.text.as_bytes()),
        };
        let place = &message.place;
        let all = serde_json::json!([
            self.from.email.to_string(),
            id,
            place.room,
            place.topic,
            message.reply_to,
            message.subject,
            words
        ]);
        let hash = sha256(all.to_string().as_bytes());
        format!("<{hash}@{}>", self.from.email.domain())
    }

    /// The whole mail, or why there can be none.
    fn compose(&self, id: &str, message: &Outbound) -> Result<Message, String> {
        if !message.attachments.is_empty() {
            return Err("this channel sends text only".into());
        }
        let to = message.place.room.parse::<Mailbox>();
        let to = to.map_err(|_| "this is no mail address")?;
        let mut mail = Message::builder()
            .from(self.from.clone())
            .to(to)
            .message_id(Some(self.message_id(id, message)));
        if let Some(subject) = &message.subject {
            mail = mail.subject(subject);
        }
        // The first message of the conversation, then the one that is answered.
        let (topic, earlier) = (&message.place.topic, &message.reply_to);
        let mut thread: Vec<&str> = [topic, earlier]
            .into_iter()
            .flatten()
            .map(|id| &**id)
            .collect();
        thread.dedup();
        if !thread.iter().all(|id| message_id(id)) {
            return Err("this is no ID of a mail".into());
        }
        if let Some(earlier) = earlier {
            mail = mail.in_reply_to(earlier.clone());
        }
        if !thread.is_empty() {
            mail = mail.references(thread.join(" "));
        }
        mail.header(ContentType::TEXT_PLAIN)
            .body(message.text.clone())
            .map_err(|error| error.to_string())
    }

    /// Sign in to both servers and find the Sent folder, without sending anything.
    /// For the moment when a person enters the settings.
    ///
    /// # Errors
    /// Says what does not work.
    pub async fn check(&self) -> Result<(), String> {
        smtp::check(&self.settings.smtp).await?;
        let Some(sent) = &self.settings.sent else {
            return Ok(());
        };
        in_time(async {
            let mut session = Session::open(&sent.server).await?;
            let folder = session.sent_folder(sent.name.as_deref()).await?;
            session.find(&folder, "<nothing@localhost>").await.map(drop)
        })
        .await
    }

    async fn save(&self, sent: &SentFolder, mail: &[u8]) -> Result<(), String> {
        in_time(async {
            let mut session = Session::open(&sent.server).await?;
            let folder = session.sent_folder(sent.name.as_deref()).await?;
            session.append(&folder, mail).await
        })
        .await
    }

    async fn find(&self, sent: &SentFolder, message_id: &str) -> Result<bool, String> {
        in_time(async {
            let mut session = Session::open(&sent.server).await?;
            let folder = session.sent_folder(sent.name.as_deref()).await?;
            session.find(&folder, message_id).await
        })
        .await
    }
}

async fn in_time<T>(work: impl Future<Output = Result<T, String>>) -> Result<T, String> {
    let done = tokio::time::timeout(LOOKS_WITHIN, work).await;
    done.unwrap_or_else(|_| Err("the mail server did not answer in time".into()))
}

fn receipt(message: String) -> Receipt {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    Receipt {
        message,
        at_ms: now.map_or(0, |now| now.as_millis() as u64),
    }
}

impl Sends for Mail {
    fn name(&self) -> &str {
        &self.settings.name
    }

    /// Delivered means that the server took the message over. A mail that bounces
    /// later comes back as another message.
    fn send<'a>(&'a self, id: &'a str, message: &'a Outbound) -> BoxFuture<'a, Sent> {
        Box::pin(async move {
            let mail = match self.compose(id, message) {
                Ok(mail) => mail,
                Err(reason) => return never(reason),
            };
            let bytes = mail.formatted();
            if let Err(sent) = smtp::send(&self.settings.smtp, mail.envelope(), &bytes).await {
                return sent;
            }
            if let Some(sent) = self.settings.sent.as_ref().filter(|sent| sent.copy) {
                // The message is out. A missing copy changes nothing about that.
                let _ = self.save(sent, &bytes).await;
            }
            Sent::Delivered(receipt(self.message_id(id, message)))
        })
    }

    /// A message in the Sent folder went out. One that is missing proves nothing:
    /// the server can file it late, or the program ended before it saved the copy.
    fn look_up<'a>(&'a self, id: &'a str, message: &'a Outbound) -> BoxFuture<'a, Found> {
        Box::pin(async move {
            let Some(sent) = &self.settings.sent else {
                return Found::Unknown;
            };
            let message_id = self.message_id(id, message);
            match self.find(sent, &message_id).await {
                Ok(true) => Found::Delivered(receipt(message_id)),
                Ok(false) | Err(_) => Found::Unknown,
            }
        })
    }
}
