// SPDX-License-Identifier: AGPL-3.0-only
//! The few IMAP commands that the Sent folder needs (RFC 9051): sign in, find
//! the folder, search it for one message and add one. Nothing here reads mail.
use crate::{Security, Server};
use std::{fmt::Write as _, sync::Arc};
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader},
    net::TcpStream,
};
use tokio_rustls::{
    TlsConnector,
    rustls::{ClientConfig, RootCertStore, crypto::aws_lc_rs, pki_types::ServerName},
};

/// The longest answer to one command. A list of folders is far shorter.
const LONGEST: usize = 4 << 20;

trait Stream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Stream for T {}

enum Part<'a> {
    Text(&'a str),
    /// Any bytes, sent with their length once the server is ready for them.
    Bytes(&'a [u8]),
}

pub struct Session {
    stream: BufReader<Box<dyn Stream>>,
    tags: u32,
}

fn broken(_: std::io::Error) -> String {
    "the connection to the mail server broke".into()
}

fn quoted(text: &str) -> String {
    format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""))
}

/// The first word or quoted string, and what follows it.
fn token(text: &str) -> Option<(String, &str)> {
    let text = text.trim_start();
    let Some(inner) = text.strip_prefix('"') else {
        let end = text.find(' ').unwrap_or(text.len());
        return (end > 0).then(|| (text[..end].to_owned(), &text[end..]));
    };
    let (mut word, mut escaped) = (String::new(), false);
    for (at, c) in inner.char_indices() {
        match c {
            _ if escaped => {
                word.push(c);
                escaped = false;
            }
            '\\' => escaped = true,
            '"' => return Some((word, &inner[at + 1..])),
            _ => word.push(c),
        }
    }
    None
}

/// The folder of a `LIST` answer that is marked as the one for sent mail (RFC 6154).
fn marked_as_sent(line: &str) -> Option<String> {
    let (flags, rest) = line.strip_prefix("* LIST (")?.split_once(')')?;
    let marked = flags
        .split(' ')
        .any(|flag| flag.eq_ignore_ascii_case("\\Sent"));
    let (_separator, rest) = token(rest)?;
    marked.then(|| token(rest)).flatten().map(|(name, _)| name)
}

/// Whether a line of a search names a message. IMAP4rev2 answers with `ESEARCH`,
/// which also repeats the tag and leaves `ALL` out when there is nothing.
fn found_any(line: &str) -> bool {
    if let Some(found) = line.strip_prefix("* ESEARCH") {
        return found.split(' ').any(|word| word == "ALL");
    }
    let found = line.strip_prefix("* SEARCH");
    found.is_some_and(|found| found.bytes().any(|b| b.is_ascii_digit()))
}

async fn encrypt(stream: Box<dyn Stream>, host: &str) -> Result<Box<dyn Stream>, String> {
    let roots = RootCertStore {
        roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
    };
    let config = ClientConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
        .with_safe_default_protocol_versions()
        .map_err(|error| error.to_string())?
        .with_root_certificates(roots)
        .with_no_client_auth();
    let name = ServerName::try_from(host.to_owned());
    let name = name.map_err(|_| "the mail server has no usable name")?;
    let connected = TlsConnector::from(Arc::new(config)).connect(name, stream);
    // The reason is about the certificate and tells a person what to fix.
    Ok(Box::new(
        connected.await.map_err(|error| error.to_string())?,
    ))
}

impl Session {
    pub async fn open(server: &Server) -> Result<Self, String> {
        let connected = TcpStream::connect((server.host.as_str(), server.port)).await;
        let mut stream: Box<dyn Stream> =
            Box::new(connected.map_err(|_| "cannot connect to the mail server")?);
        if server.security == Security::Tls {
            stream = encrypt(stream, &server.host).await?;
        }
        let mut session = Self {
            stream: BufReader::new(stream),
            tags: 0,
        };
        let greeting = session.line().await?;
        let signed_in = greeting.starts_with("* PREAUTH");
        if !signed_in && !greeting.starts_with("* OK") {
            return Err("the mail server turned the connection away".into());
        }
        if server.security == Security::StartTls {
            session.command("STARTTLS", &[]).await?;
            // Whatever came before the encryption is not from a known server.
            if !session.stream.buffer().is_empty() {
                return Err("the mail server spoke before the encryption".into());
            }
            let stream = encrypt(session.stream.into_inner(), &server.host).await?;
            session.stream = BufReader::new(stream);
        }
        if let Some(login) = server.login.as_ref().filter(|_| !signed_in) {
            let (user, password) = (login.user.as_bytes(), login.password.as_bytes());
            let parts = [Part::Bytes(user), Part::Text(" "), Part::Bytes(password)];
            session.command("LOGIN ", &parts).await?;
        }
        Ok(session)
    }

    /// One answer. A string that came with its length becomes a quoted one.
    async fn line(&mut self) -> Result<String, String> {
        let mut whole = String::new();
        loop {
            let mut line = Vec::new();
            let mut limited = (&mut self.stream).take(LONGEST as u64);
            limited.read_until(b'\n', &mut line).await.map_err(broken)?;
            if line.pop() != Some(b'\n') {
                return Err("the mail server ended the connection".into());
            }
            whole += String::from_utf8_lossy(&line).trim_end_matches('\r');
            let length = whole.strip_suffix('}').and_then(|text| {
                let (_, length) = text.rsplit_once('{')?;
                length.parse::<usize>().ok()
            });
            let Some(length) = length else {
                return Ok(whole);
            };
            if length.saturating_add(whole.len()) > LONGEST {
                return Err("the mail server sent too much".into());
            }
            let mut bytes = vec![0; length];
            self.stream.read_exact(&mut bytes).await.map_err(broken)?;
            whole.truncate(whole.rfind('{').unwrap_or_default());
            whole += &quoted(&String::from_utf8_lossy(&bytes));
        }
    }

    async fn write(&mut self, bytes: &[u8]) -> Result<(), String> {
        self.stream.write_all(bytes).await.map_err(broken)?;
        self.stream.flush().await.map_err(broken)
    }

    /// Run one command and return what the server told before it agreed.
    async fn command(&mut self, name: &str, parts: &[Part<'_>]) -> Result<Vec<String>, String> {
        self.tags += 1;
        let tag = format!("p{} ", self.tags);
        let refused = |text: &str| format!("the mail server refused {}: {text}", name.trim_end());
        let mut text = format!("{tag}{name}");
        let (mut told, mut size) = (Vec::new(), 0);
        for part in parts {
            match part {
                Part::Text(more) => text += more,
                Part::Bytes(bytes) => {
                    let _ = write!(text, "{{{}}}\r\n", bytes.len());
                    self.write(text.as_bytes()).await?;
                    text.clear();
                    loop {
                        let line = self.line().await?;
                        if line.starts_with('+') {
                            break;
                        }
                        if let Some(end) = line.strip_prefix(&tag) {
                            return Err(refused(end));
                        }
                    }
                    self.write(bytes).await?;
                }
            }
        }
        text += "\r\n";
        self.write(text.as_bytes()).await?;
        loop {
            let line = self.line().await?;
            if let Some(end) = line.strip_prefix(&tag) {
                let agreed = end.get(..2).is_some_and(|ok| ok.eq_ignore_ascii_case("OK"));
                return if agreed { Ok(told) } else { Err(refused(end)) };
            }
            size += line.len();
            if size > LONGEST {
                return Err("the mail server sent too much".into());
            }
            told.push(line);
        }
    }

    /// The folder for sent mail, by the name the product gave or the server's mark.
    pub async fn sent_folder(&mut self, name: Option<&str>) -> Result<String, String> {
        if let Some(name) = name {
            return Ok(name.to_owned());
        }
        let folders = self.command("LIST \"\" \"*\"", &[]).await?;
        let mut found = folders.iter().find_map(|line| marked_as_sent(line));
        if found.is_none() {
            // Some servers tell the marks only when asked, and others refuse the question.
            let asked = self.command("LIST \"\" \"*\" RETURN (SPECIAL-USE)", &[]);
            let folders = asked.await.unwrap_or_default();
            found = folders.iter().find_map(|line| marked_as_sent(line));
        }
        found.ok_or_else(|| "the mail server marks no Sent folder, so it has to be named".into())
    }

    /// Whether the folder holds the message with this Message-ID.
    pub async fn find(&mut self, folder: &str, message_id: &str) -> Result<bool, String> {
        // `EXAMINE` opens the folder for reading only.
        let folder = quoted(folder);
        self.command("EXAMINE ", &[Part::Text(&folder)]).await?;
        let wanted = quoted(message_id);
        let parts = [Part::Text(&wanted)];
        let told = self.command("UID SEARCH HEADER Message-ID ", &parts);
        Ok(told.await?.iter().any(|line| found_any(line)))
    }

    pub async fn append(&mut self, folder: &str, mail: &[u8]) -> Result<(), String> {
        let folder = format!("{} (\\Seen) ", quoted(folder));
        let parts = [Part::Text(&folder), Part::Bytes(mail)];
        self.command("APPEND ", &parts).await.map(drop)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn an_absurd_length_is_an_error() {
        let (near, mut far) = tokio::io::duplex(256);
        let mut session = Session {
            stream: BufReader::new(Box::new(near)),
            tags: 0,
        };
        let line = format!("* LIST (\\Sent) \"/\" {{{}}}\r\n", usize::MAX);
        far.write_all(line.as_bytes()).await.unwrap();
        assert!(session.line().await.unwrap_err().contains("too much"));
    }

    #[test]
    fn both_kinds_of_search_answers_are_read() {
        for line in ["* SEARCH 42", r#"* ESEARCH (TAG "p3") UID ALL 42"#] {
            assert!(found_any(line), "{line}");
        }
        for line in ["* SEARCH", r#"* ESEARCH (TAG "p3") UID"#, "* 42 EXISTS"] {
            assert!(!found_any(line), "{line}");
        }
    }

    #[test]
    fn the_folder_with_the_mark_is_found_however_it_is_written() {
        for (line, name) in [
            (
                r#"* LIST (\HasNoChildren \Sent) "/" "[Gmail]/Sent Mail""#,
                "[Gmail]/Sent Mail",
            ),
            (
                r#"* LIST (\Sent) "/" "[Gmail]/&vPSwuNO4ycDVaA-""#,
                "[Gmail]/&vPSwuNO4ycDVaA-",
            ),
            (r#"* LIST (\sent) "\\" Sent"#, "Sent"),
            (r"* LIST (\Sent) NIL Sent", "Sent"),
            (r#"* LIST (\Sent) "." "a \"b\"""#, r#"a "b""#),
        ] {
            assert_eq!(marked_as_sent(line).as_deref(), Some(name), "{line}");
        }
        for line in [
            r#"* LIST (\HasNoChildren) "/" Sent"#,
            r#"* LIST (\Sent) "/"#,
            "* OK",
        ] {
            assert_eq!(marked_as_sent(line), None, "{line}");
        }
    }
}
