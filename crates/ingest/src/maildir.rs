// SPDX-License-Identifier: AGPL-3.0-only
//! Reads the mail that a program such as mbsync, offlineimap or a mail server keeps in a
//! Maildir on this computer. It opens files for reading, signs in nowhere and sends nothing.
use crate::{Account, Ask, BoxFuture, Error, Event, File, MAX_ID, Message, Read, Reader, Sender};
use mail_parser::MessageParser;
use std::{
    collections::BTreeSet,
    fs, io,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

/// Messages in one round.
const ROUND: usize = 50;
/// A longer message is kept as its text and its files alone.
const RAW: usize = 1024 * 1024;
/// How deep folders may stand in one another.
const DEPTH: usize = 16;

/// A folder of mail as the reader of one account.
pub struct Maildir {
    account: Account,
    folder: PathBuf,
}

/// When a file came into its folder or changed its flags, and its path. A file that is moved in
/// with an older date still counts as new.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Place(i64, String);

impl Place {
    fn parse(cursor: &str) -> Option<Self> {
        let (at, path) = cursor.split_once('/')?;
        Some(Self(at.parse().ok()?, path.into()))
    }
}

struct Found {
    place: Place,
    room: String,
    path: PathBuf,
}

fn broken(error: io::Error) -> Error {
    Error::File(error.kind().to_string())
}

/// A mail program moves files while they are listed.
fn gone<T>(result: io::Result<T>) -> Result<Option<T>, Error> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(broken(error)),
    }
}

impl Maildir {
    /// `folder` holds `cur` and `new`, or folders that do. It is `INBOX`, and each other one
    /// is a room by its path without the leading dot.
    #[must_use]
    pub fn new(account: Account, folder: impl Into<PathBuf>) -> Self {
        let folder = folder.into();
        Self { account, folder }
    }

    /// The folders of mail, each with its name.
    fn rooms(&self) -> Result<Vec<(String, PathBuf)>, Error> {
        let (mut rooms, mut ahead) = (vec![], vec![(self.folder.clone(), 0)]);
        while let Some((folder, depth)) = ahead.pop() {
            if folder.join("cur").is_dir() {
                let name = folder.strip_prefix(&self.folder).unwrap_or(&folder);
                let name = name.to_string_lossy();
                // Most servers hide the folders beside the inbox: `.Work` is Work.
                let name = name.strip_prefix('.').unwrap_or(&name).to_owned();
                let name = if name.is_empty() {
                    "INBOX".into()
                } else {
                    name
                };
                rooms.push((name, folder.clone()));
            }
            // A folder that is not there is a wrong setting and no empty mailbox.
            let entries = fs::read_dir(&folder).map_err(broken)?;
            for entry in entries {
                let entry = entry.map_err(broken)?;
                let inner = ["cur", "new", "tmp"]
                    .iter()
                    .any(|name| entry.file_name() == *name);
                let Some(kind) = gone(entry.file_type())? else {
                    continue;
                };
                if kind.is_dir() && !inner && depth < DEPTH {
                    ahead.push((entry.path(), depth + 1));
                }
            }
        }
        rooms.sort();
        Ok(rooms)
    }

    /// What came after the cursor, oldest first.
    fn list(&self, ask: &Ask, now_ns: i64) -> Result<Vec<Found>, Error> {
        let after = match &ask.cursor {
            Some(cursor) => Some(Place::parse(cursor).ok_or(Error::Invalid("a wrong cursor"))?),
            None => None,
        };
        let mut all = vec![];
        for (room, folder) in self.rooms()? {
            if ask.excluded.contains(&room) {
                continue;
            }
            for part in ["new", "cur"] {
                let Some(entries) = gone(fs::read_dir(folder.join(part)))? else {
                    continue;
                };
                for entry in entries {
                    let entry = entry.map_err(broken)?;
                    let Some(data) = gone(entry.metadata())?.filter(fs::Metadata::is_file) else {
                        continue;
                    };
                    let name = entry.file_name().to_string_lossy().into_owned();
                    let at = data.ctime().saturating_mul(1_000_000_000) + data.ctime_nsec();
                    let place = Place(at, format!("{room}/{name}"));
                    // Another file can still get the time of this moment.
                    let settled = at < now_ns - 1_000_000_000;
                    if settled && after.as_ref().is_none_or(|after| place > *after) {
                        let (room, path) = (room.clone(), entry.path());
                        all.push(Found { place, room, path });
                    }
                }
            }
        }
        all.sort_by(|a, b| a.place.cmp(&b.place));
        Ok(all)
    }

    fn round(&self, ask: &Ask) -> Result<Read, Error> {
        let now = SystemTime::now().duration_since(UNIX_EPOCH);
        let now = now.map_or(0, |now| i64::try_from(now.as_nanos()).unwrap_or(i64::MAX));
        let all = self.list(ask, now)?;
        let scratch = tempfile::Builder::new().prefix("maildir-").tempdir();
        let scratch = scratch.map_err(broken)?;
        let (mut events, mut named) = (vec![], BTreeSet::new());
        let mut cursor = ask.cursor.clone();
        for (at, found) in all.iter().take(ROUND).enumerate() {
            cursor = Some(format!("{}/{}", found.place.0, found.place.1));
            let Some(bytes) = gone(fs::read(&found.path))? else {
                continue;
            };
            if named.insert(&found.room) {
                events.push(Event::Room {
                    room: found.room.clone(),
                    name: found.room.clone(),
                });
            }
            let prefix = scratch.path().join(at.to_string());
            if let Some(message) = message(found, &bytes, &prefix)? {
                events.push(Event::Message(message));
            }
        }
        Ok(Read {
            events,
            cursor,
            more: all.len() > ROUND,
            scratch: Some(scratch),
        })
    }
}

fn message(found: &Found, bytes: &[u8], prefix: &Path) -> Result<Option<Message>, Error> {
    let Some(mail) = MessageParser::default().parse(bytes) else {
        return Ok(None);
    };
    let file = found.place.1.rsplit('/').next().unwrap_or_default();
    // The flags after the colon change.
    let file = file.split(':').next().unwrap_or(file);
    let fits = |id: &&str| !id.is_empty() && id.len() <= MAX_ID;
    let id = mail.message_id().filter(fits).unwrap_or(file);
    let came = u64::try_from(found.place.0 / 1_000_000).unwrap_or(0);
    let sent = mail.date().map(|date| date.to_timestamp());
    let sent = sent.and_then(|at| u64::try_from(at).ok()?.checked_mul(1000));
    // A date in the future is a mistake of the sender.
    let sent = sent.filter(|at| *at > 0 && *at <= came + 86_400_000);
    let from = mail.from().and_then(|from| from.first());
    let address = from.and_then(|from| from.address()).unwrap_or_default();
    let mut text = String::new();
    if let Some(subject) = mail.subject() {
        text = format!("Subject: {subject}\n\n");
    }
    for part in 0..mail.text_body().len() {
        text.push_str(mail.body_text(part).as_deref().unwrap_or_default());
    }
    let mut files = vec![];
    for (number, part) in mail.attachments().enumerate() {
        let kind = part.content_type().map_or_else(
            || "application/octet-stream".into(),
            |kind| match kind.subtype() {
                Some(sub) => format!("{}/{sub}", kind.ctype()),
                None => kind.ctype().to_owned(),
            },
        );
        let path = prefix.with_extension(number.to_string());
        fs::write(&path, part.decoded()).map_err(broken)?;
        files.push(File {
            name: part.attachment_name().unwrap_or("attachment").into(),
            media_type: kind,
            path: Some(path),
        });
    }
    let raw = (bytes.len() <= RAW).then(|| String::from_utf8_lossy(bytes).into_owned());
    Ok(Some(Message {
        room: found.room.clone(),
        id: id.into(),
        sent_ms: sent.unwrap_or(came),
        revised_ms: None,
        sender: Sender {
            id: address.into(),
            name: from.and_then(|from| from.name()).map(str::to_owned),
        },
        text,
        reply_to: mail
            .in_reply_to()
            .and_then(|ids| Some(ids.first()?.to_owned())),
        files,
        raw,
    }))
}

impl Reader for Maildir {
    fn account(&self) -> &Account {
        &self.account
    }

    fn read<'a>(&'a self, ask: &'a Ask) -> BoxFuture<'a, Result<Read, Error>> {
        Box::pin(async move { self.round(ask) })
    }
}
