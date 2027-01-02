// SPDX-License-Identifier: AGPL-3.0-only
//! The channel with the real ledger, against small servers that keep one mailbox.
use psys_backend::{
    channel::{Channels, Outbound, Payload, Payloads, Place},
    delivery::{Deliveries, State},
    store::FileStore,
};
use psys_channel_mail::{Login, Mail, Security, SentFolder, Server, Settings};
use psys_outlets::BoxFuture;
use psys_types::At;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::TcpListener,
};

/// How the SMTP server treats a message.
#[derive(Clone, Copy, PartialEq)]
enum Takes {
    Well,
    /// It takes the message and files it, and the answer is lost.
    Silently,
    /// The line breaks and nobody has the message.
    Nothing,
    /// An answer to the recipient, or to the sign-in.
    Refuses(&'static str),
    NoLogin,
}

struct World {
    takes: Mutex<Takes>,
    /// The server files what it takes.
    files: bool,
    /// An IMAP4rev2 server: marks only when asked, and the newer search answer.
    newer: AtomicBool,
    /// Every message that reached the SMTP server whole.
    came: Mutex<Vec<String>>,
    sent: Mutex<Vec<String>>,
    /// The commands the IMAP server heard.
    asked: Mutex<Vec<String>>,
}

async fn smtp(world: Arc<World>) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let _ = smtp_session(&world, BufReader::new(stream)).await;
        }
    });
    port
}

async fn smtp_session(
    world: &World,
    mut stream: BufReader<tokio::net::TcpStream>,
) -> std::io::Result<()> {
    stream.write_all(b"220 test\r\n").await?;
    let takes = *world.takes.lock().unwrap();
    loop {
        let mut line = String::new();
        if stream.read_line(&mut line).await? == 0 {
            return Ok(());
        }
        let word = line.split_whitespace().next().unwrap_or_default();
        let answer = match (word, takes) {
            ("EHLO", _) => "250-test\r\n250 AUTH PLAIN",
            ("AUTH", Takes::NoLogin) => "535 5.7.8 wrong password",
            ("AUTH", _) => "235 welcome",
            ("RCPT", Takes::Refuses(answer)) => answer,
            ("DATA", _) => "354 go on",
            ("QUIT", _) => "221 bye",
            _ => "250 fine",
        };
        stream.write_all(format!("{answer}\r\n").as_bytes()).await?;
        if word != "DATA" {
            continue;
        }
        let mut mail = String::new();
        while !mail.ends_with("\r\n.\r\n") {
            if stream.read_line(&mut mail).await? == 0 {
                return Ok(());
            }
        }
        world.came.lock().unwrap().push(mail.clone());
        if takes == Takes::Nothing {
            return Ok(());
        }
        if world.files {
            world.sent.lock().unwrap().push(mail);
        }
        if takes == Takes::Silently {
            return Ok(());
        }
        stream.write_all(b"250 taken\r\n").await?;
    }
}

async fn imap(world: Arc<World>) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let _ = imap_session(&world, BufReader::new(stream)).await;
        }
    });
    port
}

async fn imap_session(
    world: &World,
    mut stream: BufReader<tokio::net::TcpStream>,
) -> std::io::Result<()> {
    stream.write_all(b"* OK ready\r\n").await?;
    loop {
        let mut line = String::new();
        if stream.read_line(&mut line).await? == 0 {
            return Ok(());
        }
        // Strings come with their length after the server asks for them.
        while let Some(length) = line.trim_end().strip_suffix('}') {
            let length = length.rsplit_once('{').unwrap().1.parse().unwrap();
            stream.write_all(b"+ go on\r\n").await?;
            let mut bytes = vec![0; length];
            stream.read_exact(&mut bytes).await?;
            line += &String::from_utf8(bytes).unwrap();
            stream.read_line(&mut line).await?;
        }
        let (tag, command) = line.split_once(' ').unwrap();
        world.asked.lock().unwrap().push(command.trim_end().into());
        let mut answer = String::new();
        let newer = world.newer.load(Ordering::Relaxed);
        if newer && command.trim_end() == "LIST \"\" \"*\"" {
            answer = "* LIST () \"/\" Sent\r\n".into();
        } else if command.starts_with("LIST") {
            answer = "* LIST (\\HasNoChildren) \"/\" INBOX\r\n\
                * LIST (\\Sent) \"/\" {11}\r\n&vPSwuA- \"x\r\n"
                .into();
        } else if command.starts_with("UID SEARCH") {
            let id = command.split('"').nth(1).unwrap();
            let sent = world.sent.lock().unwrap();
            let found = sent.iter().position(|mail| mail.contains(id));
            let found = found.map_or_else(String::new, |at| format!(" {}", at + 1));
            answer = match (newer, &*found) {
                (true, "") => format!("* ESEARCH (TAG \"{tag}\") UID\r\n"),
                (true, _) => format!("* ESEARCH (TAG \"{tag}\") UID ALL{found}\r\n"),
                (false, _) => format!("* SEARCH{found}\r\n"),
            };
        } else if command.starts_with("APPEND") {
            world.sent.lock().unwrap().push(command.into());
        }
        answer += &format!("{tag} OK done\r\n");
        stream.write_all(answer.as_bytes()).await?;
    }
}

const PASSWORD: &str = "pässword \"1\"\\";

/// An account on servers that file what they take, or leave that to the channel.
async fn account(takes: Takes, files: bool) -> (Arc<World>, Settings) {
    let world = Arc::new(World {
        takes: Mutex::new(takes),
        files,
        newer: AtomicBool::new(false),
        came: Mutex::default(),
        sent: Mutex::default(),
        asked: Mutex::default(),
    });
    let server = |port| Server {
        host: "127.0.0.1".into(),
        port,
        security: Security::Plain,
        login: Some(Login {
            user: "ann".into(),
            password: PASSWORD.into(),
        }),
    };
    let settings = Settings {
        name: "mail".into(),
        from: "Ann <ann@example.com>".into(),
        smtp: server(smtp(world.clone()).await),
        sent: Some(SentFolder {
            server: server(imap(world.clone()).await),
            name: None,
            copy: !files,
        }),
    };
    (world, settings)
}

fn letter(text: &str) -> Outbound {
    let place = Place {
        channel: "mail".into(),
        room: "Bo <bo@example.org>".into(),
        topic: None,
    };
    Outbound::text(place, text).with_subject("자두 세 병")
}

struct Ledger {
    channels: Channels,
    store: FileStore,
    _folder: tempfile::TempDir,
}

impl Ledger {
    async fn with(settings: Settings, message: &Outbound) -> Self {
        let folder = tempfile::tempdir().unwrap();
        let store = FileStore::open(folder.path()).unwrap();
        let mut channels = Channels::default();
        let mail = Mail::new(settings).unwrap();
        channels.add_sender(Arc::new(mail)).unwrap();
        let ledger = Deliveries::new(&store);
        ledger.enqueue("a", message, At(1)).await.unwrap();
        Self {
            channels,
            store,
            _folder: folder,
        }
    }

    async fn deliver(&self, now: u64) -> State {
        let done = self.channels.deliver(&self.store, "a", &|| At(now)).await;
        done.unwrap().state
    }
}

#[tokio::test]
async fn a_mail_goes_out_once_with_a_receipt_and_a_copy() {
    let (world, settings) = account(Takes::Well, false).await;
    let mut message = letter("Three jars\n.\nof plums");
    message.reply_to = Some("<earlier@example.org>".into());
    message.place.topic = Some("<first@example.org>".into());
    let ledger = Ledger::with(settings, &message).await;
    let State::Delivered(receipt) = ledger.deliver(1).await else {
        panic!("not confirmed");
    };
    assert!(matches!(ledger.deliver(2).await, State::Delivered(_)));
    let came = world.came.lock().unwrap();
    assert_eq!(came.len(), 1);
    for part in [
        format!("Message-ID: {}", receipt.message),
        "In-Reply-To: <earlier@example.org>".into(),
        "References: <first@example.org> <earlier@example.org>".into(),
        "Three jars\r\n..\r\nof plums".into(),
        "To: Bo <bo@example.org>".into(),
        "Subject: =?utf-8?b?".into(),
    ] {
        assert!(came[0].contains(&part), "{part} is missing in {}", came[0]);
    }
    let sent = world.sent.lock().unwrap();
    assert_eq!(sent.len(), 1, "one copy");
    assert!(sent[0].contains(&receipt.message));
    // The marked folder, as the server spells it, and a password with any letters.
    let asked = world.asked.lock().unwrap();
    assert!(
        asked
            .iter()
            .any(|line| line.starts_with("APPEND \"&vPSwuA- \\\"x\""))
    );
    assert!(asked.iter().any(|line| line.contains(PASSWORD)));
}

#[tokio::test]
async fn a_lost_answer_is_looked_up_and_never_sent_again() {
    let (world, settings) = account(Takes::Silently, true).await;
    let ledger = Ledger::with(settings, &letter("Three jars")).await;
    let state = ledger.deliver(1).await;
    assert!(matches!(state, State::Uncertain { .. }), "{state:?}");
    let state = ledger.deliver(2).await;
    assert!(matches!(state, State::Delivered(_)), "{state:?}");
    assert_eq!(world.came.lock().unwrap().len(), 1, "sent twice");
}

#[tokio::test]
async fn a_newer_server_is_understood_too() {
    for (takes, arrived) in [(Takes::Silently, true), (Takes::Nothing, false)] {
        let (world, settings) = account(takes, true).await;
        world.newer.store(true, Ordering::Relaxed);
        let ledger = Ledger::with(settings, &letter("Three jars")).await;
        ledger.deliver(1).await;
        let state = ledger.deliver(2).await;
        assert_eq!(matches!(state, State::Delivered(_)), arrived, "{state:?}");
        assert_eq!(world.came.lock().unwrap().len(), 1);
    }
}

#[tokio::test]
async fn a_message_that_is_not_in_the_folder_stays_unknown() {
    let (world, settings) = account(Takes::Nothing, true).await;
    let ledger = Ledger::with(settings, &letter("Three jars")).await;
    for now in 1..4 {
        let state = ledger.deliver(now).await;
        assert!(matches!(state, State::Uncertain { .. }), "{state:?}");
    }
    assert_eq!(world.came.lock().unwrap().len(), 1, "sent without proof");

    // Nobody can look without the folder.
    let (world, mut settings) = account(Takes::Silently, true).await;
    settings.sent = None;
    let ledger = Ledger::with(settings, &letter("Three jars")).await;
    for now in 1..3 {
        let state = ledger.deliver(now).await;
        assert!(matches!(state, State::Uncertain { .. }), "{state:?}");
    }
    assert_eq!(world.came.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn a_refusal_is_certain_and_says_whether_to_try_again() {
    for (takes, after) in [
        (Takes::Refuses("550 5.1.1 no such person"), None),
        (Takes::Refuses("451 4.7.1 come back later"), Some(300_000)),
        (Takes::NoLogin, Some(60_000)),
    ] {
        let (world, settings) = account(takes, true).await;
        let ledger = Ledger::with(settings, &letter("Three jars")).await;
        let State::Failed { reason, retry_ms } = ledger.deliver(1).await else {
            panic!("not refused");
        };
        assert_eq!(retry_ms, after.map(|after| after + 1), "{reason}");
        assert!(!reason.contains(PASSWORD));
        if let Some(retry) = retry_ms {
            *world.takes.lock().unwrap() = Takes::Well;
            let state = ledger.deliver(retry).await;
            assert!(matches!(state, State::Delivered(_)), "{state:?}");
            assert_eq!(world.came.lock().unwrap().len(), 1);
        }
    }

    let (_, mut settings) = account(Takes::Well, true).await;
    let closed = TcpListener::bind("127.0.0.1:0").await.unwrap();
    settings.smtp.port = closed.local_addr().unwrap().port();
    drop(closed);
    let ledger = Ledger::with(settings, &letter("Three jars")).await;
    let state = ledger.deliver(1).await;
    let retries = matches!(
        state,
        State::Failed {
            retry_ms: Some(_),
            ..
        }
    );
    assert!(retries, "{state:?}");
}

#[tokio::test]
async fn what_is_no_mail_never_leaves() {
    let (world, settings) = account(Takes::Well, true).await;
    let mut nobody = letter("x");
    nobody.place.room = "bo".into();
    let mut two_lines = letter("x");
    two_lines.reply_to = Some("<a@b>\r\nBcc: <eve@example.net>".into());
    let mut file = letter("x");
    file.attachments = vec![psys_backend::channel::Attachment {
        name: "a.txt".into(),
        media_type: "text/plain".into(),
        handle: "1".into(),
    }];
    for message in [nobody, two_lines, file] {
        let ledger = Ledger::with(settings.clone(), &message).await;
        let state = ledger.deliver(1).await;
        let ended = matches!(state, State::Failed { retry_ms: None, .. });
        assert!(ended, "{state:?}");
    }
    assert!(world.came.lock().unwrap().is_empty());
}

/// Words that a person can take back.
struct Words(Mutex<Option<String>>);

impl Payloads for Words {
    fn open<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<Option<String>, String>> {
        Box::pin(async { Ok(self.0.lock().unwrap().clone()) })
    }
}

#[tokio::test]
async fn a_mail_is_found_after_its_words_were_withdrawn() {
    let (world, settings) = account(Takes::Silently, true).await;
    let payload = Payload::of("note/1", "Three jars");
    let message = Outbound::referring(letter("").place, payload);
    let mut ledger = Ledger::with(settings, &message).await;
    let words = Arc::new(Words(Mutex::new(Some("Three jars".into()))));
    ledger.channels.set_payloads(words.clone());
    assert!(matches!(ledger.deliver(1).await, State::Uncertain { .. }));
    *words.0.lock().unwrap() = None;
    let state = ledger.deliver(2).await;
    assert!(matches!(state, State::Delivered(_)), "{state:?}");
    assert_eq!(world.came.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn settings_are_checked_without_sending() {
    let (world, settings) = account(Takes::Well, true).await;
    Mail::new(settings.clone()).unwrap().check().await.unwrap();
    let mail = Mail::new(Settings {
        smtp: Server {
            port: 1,
            ..settings.smtp.clone()
        },
        ..settings.clone()
    });
    assert!(mail.unwrap().check().await.is_err());
    *world.takes.lock().unwrap() = Takes::NoLogin;
    let wrong = Mail::new(settings.clone()).unwrap().check().await;
    assert!(wrong.unwrap_err().contains("wrong password"));
    assert!(world.came.lock().unwrap().is_empty());

    assert!(!format!("{settings:?}").contains("pässword"));
    let from = |from: &str| Settings {
        from: from.into(),
        ..settings.clone()
    };
    assert!(Mail::new(from("ann")).is_err());
    let mut folder = settings.clone();
    folder.sent.as_mut().unwrap().name = Some("보낸편지함".into());
    assert!(Mail::new(folder).is_err());
}
