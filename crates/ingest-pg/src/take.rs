// SPDX-License-Identifier: AGPL-3.0-only
//! Writing one round.
use crate::{PgIngest, check_account, check_id, check_span, failed, number};
use futures_util::Stream;
use psys_ingest::{Account, Ask, Error, Event, Message, Read, Span, Taken};
use psys_storage::large_files::{Bucket, CHUNK, TakeError};
use std::{
    borrow::Cow,
    collections::{HashMap, HashSet},
    path::PathBuf,
};
use tokio::{fs::File, io::AsyncReadExt};
use tokio_postgres::Transaction;

type Stored = HashMap<PathBuf, (String, i64)>;

/// A version that is already there, as the new state sees it.
struct Known {
    number: i32,
    at: i64,
    deleted: bool,
    same: bool,
}

#[derive(Debug, PartialEq)]
enum Place {
    /// It says what this version says.
    Same(i32),
    /// It has stood like this since then.
    At(i64),
}

/// Where a state belongs among `known`, which is in the order of the source.
/// `sent` is `None` for a deletion.
fn place(known: &[Known], dated: Option<i64>, sent: Option<i64>, now: i64) -> Place {
    let Some(latest) = known.last() else {
        return Place::At(dated.or(sent).unwrap_or(now));
    };
    let Some(at) = dated else {
        if latest.same {
            return Place::Same(latest.number);
        }
        // The message itself came after the news of its deletion.
        return match sent {
            Some(sent) if known.iter().all(|k| k.deleted) => Place::At(sent),
            _ => Place::At(now.max(latest.at)),
        };
    };
    // Several changes can carry the same date. The same words at another date are a
    // change of their own, since an edit between the two can still arrive.
    match known.iter().find(|k| k.at == at && k.same) {
        Some(same) => Place::Same(same.number),
        None => Place::At(at),
    }
}

/// PostgreSQL's text holds no zero character.
fn text(text: &str) -> Cow<'_, str> {
    if text.contains('\0') {
        Cow::Owned(text.replace('\0', "\u{fffd}"))
    } else {
        Cow::Borrowed(text)
    }
}

/// The bytes of a file, piece by piece.
fn pieces(file: File) -> impl Stream<Item = std::io::Result<Vec<u8>>> {
    futures_util::stream::try_unfold(file, |mut file| async {
        let mut piece = vec![0; CHUNK];
        let read = file.read(&mut piece).await?;
        piece.truncate(read);
        Ok((read > 0).then_some((piece, file)))
    })
}

fn check(event: &Event) -> Result<(), Error> {
    match event {
        Event::Room { room, .. } => check_id(room),
        Event::Message(message) => {
            check_id(&message.room)?;
            check_id(&message.id)?;
            number(message.sent_ms)?;
            message.revised_ms.map(number).transpose()?;
            Ok(())
        }
        Event::Deleted { room, id, at_ms } => {
            check_id(room)?;
            check_id(id)?;
            at_ms.map(number).transpose()?;
            Ok(())
        }
        Event::Covered {
            room,
            from_ms,
            to_ms,
        } => {
            check_id(room)?;
            check_span(Span {
                from_ms: *from_ms,
                to_ms: *to_ms,
            })?;
            Ok(())
        }
    }
}

impl PgIngest {
    pub(crate) async fn keep(
        &self,
        account: &Account,
        ask: &Ask,
        read: &Read,
        now_ms: u64,
    ) -> Result<Taken, Error> {
        check_account(account)?;
        let now = number(now_ms)?;
        read.events.iter().try_for_each(check)?;
        if read.cursor.as_ref().is_some_and(|c| c.contains('\0')) {
            return Err(Error::Invalid("a cursor holds no zero character"));
        }
        let (stored, skipped) = self.store_files(account, read).await?;
        let mut db = self.db().await?;
        let tx = db.transaction().await.map_err(failed)?;
        if !stored.is_empty() {
            // A concurrent browser withdrawal may have removed identical bytes
            // during the upload. Hold its file sweep off until our rows commit.
            tx.batch_execute("LOCK TABLE psyche_ingest.attachments IN ROW EXCLUSIVE MODE")
                .await
                .map_err(failed)?;
            for (hash, size) in stored.values() {
                let missing = || Error::File("the attachment is no longer in the store".into());
                let hash = hash.parse().map_err(|_| missing())?;
                if !self
                    .files
                    .holds(Bucket::Files, &hash, size.cast_unsigned())
                    .await
                    .map_err(|_| missing())?
                {
                    return Err(missing());
                }
            }
        }
        let (id, cursor) = self.lock(&tx, account).await?;
        if cursor != ask.cursor {
            return Err(Error::Moved);
        }
        if !skipped.is_empty() {
            // A room that is let back in meanwhile would lose the files left behind.
            let excluded = self.excluded_rooms(&*tx, account).await?;
            if skipped.iter().any(|room| !excluded.contains(room)) {
                return Err(Error::Moved);
            }
        }
        // Two accounts can take a round at once. Without turns a reader could pass the
        // number of the slower one.
        let turn = "SELECT pg_advisory_xact_lock(1768842611, hashtext($1))";
        tx.execute(turn, &[&self.holder]).await.map_err(failed)?;
        let account = id;
        let mut round = Round {
            tx: &tx,
            account,
            now,
            stored,
            rooms: HashMap::new(),
            taken: Taken::default(),
        };
        for event in &read.events {
            round.event(event).await?;
        }
        let taken = round.taken;
        let sql = "UPDATE psyche_ingest.accounts SET cursor=$2 WHERE id=$1";
        tx.execute(sql, &[&account, &read.cursor])
            .await
            .map_err(failed)?;
        tx.commit().await.map_err(failed)?;
        Ok(taken)
    }

    /// Also the excluded rooms whose files it left behind.
    async fn store_files(
        &self,
        account: &Account,
        read: &Read,
    ) -> Result<(Stored, HashSet<String>), Error> {
        let messages = read.events.iter().filter_map(|event| match event {
            Event::Message(message) if message.files.iter().any(|f| f.path.is_some()) => {
                Some(message)
            }
            _ => None,
        });
        let messages: Vec<&Message> = messages.collect();
        if messages.is_empty() {
            return Ok((Stored::new(), HashSet::new()));
        }
        let excluded = {
            let db = self.db().await?;
            self.excluded_rooms(&**db, account).await?
        };
        let mut skipped = HashSet::new();
        let mut paths: HashSet<&PathBuf> = HashSet::new();
        for message in messages {
            if excluded.contains(&message.room) {
                skipped.insert(message.room.clone());
            } else {
                paths.extend(message.files.iter().filter_map(|f| f.path.as_ref()));
            }
        }
        let mut stored = Stored::new();
        for path in paths {
            let file = File::open(path).await;
            let file = file.map_err(|error| Error::File(error.kind().to_string()))?;
            // Written again even if the store has it. What arrived within the last week is
            // safe from a clean-up, and the row comes right after.
            let bytes = &mut Box::pin(pieces(file));
            let added = self.files.add(Bucket::Files, bytes).await;
            let (hash, size) = added.map_err(|error| {
                Error::File(match error {
                    TakeError::Interrupted => "it could not be read to the end".into(),
                    TakeError::TooLarge => error.to_string(),
                    _ => "the store did not take it".into(),
                })
            })?;
            stored.insert(path.clone(), (hash.to_string(), number(size)?));
        }
        Ok((stored, skipped))
    }
}

struct Round<'a> {
    tx: &'a Transaction<'a>,
    account: i64,
    now: i64,
    stored: Stored,
    /// The number of a room and whether it is left out.
    rooms: HashMap<String, (i64, bool)>,
    taken: Taken,
}

impl Round<'_> {
    async fn event(&mut self, event: &Event) -> Result<(), Error> {
        match event {
            Event::Room { room, name } => {
                let (room, _) = self.room(room).await?;
                let sql = "UPDATE psyche_ingest.rooms SET name=$2 WHERE id=$1";
                self.tx
                    .execute(sql, &[&room, &text(name)])
                    .await
                    .map_err(failed)?;
            }
            Event::Covered {
                room,
                from_ms,
                to_ms,
            } => {
                let (room, excluded) = self.room(room).await?;
                if !excluded {
                    let sql = "UPDATE psyche_ingest.rooms
                        SET covered=covered+int8multirange(int8range($2,$3)) WHERE id=$1";
                    self.tx
                        .execute(sql, &[&room, &number(*from_ms)?, &number(*to_ms)?])
                        .await
                        .map_err(failed)?;
                }
            }
            Event::Message(message) => {
                let dated = message.revised_ms.map(number).transpose()?;
                self.state(&message.room, &message.id, dated, Some(message))
                    .await?;
            }
            Event::Deleted { room, id, at_ms } => {
                let dated = at_ms.map(number).transpose()?;
                self.state(room, id, dated, None).await?;
            }
        }
        Ok(())
    }

    async fn room(&mut self, name: &str) -> Result<(i64, bool), Error> {
        if let Some(room) = self.rooms.get(name) {
            return Ok(*room);
        }
        // The lock on the account keeps others from adding it meanwhile.
        let sql = "SELECT id,excluded FROM psyche_ingest.rooms WHERE account=$1 AND room=$2";
        let values: [&(dyn tokio_postgres::types::ToSql + Sync); 2] = [&self.account, &name];
        let row = match self.tx.query_opt(sql, &values).await.map_err(failed)? {
            Some(row) => row,
            None => {
                let sql = "INSERT INTO psyche_ingest.rooms(account,room) VALUES ($1,$2)
                    RETURNING id,excluded";
                self.tx.query_one(sql, &values).await.map_err(failed)?
            }
        };
        let room = (row.get(0), row.get(1));
        self.rooms.insert(name.into(), room);
        Ok(room)
    }

    /// Add what the source says about a message now, unless it is known. Without
    /// `content` it is gone.
    async fn state(
        &mut self,
        room: &str,
        id: &str,
        dated: Option<i64>,
        content: Option<&Message>,
    ) -> Result<(), Error> {
        let (room, excluded) = self.room(room).await?;
        if excluded {
            self.taken.excluded += 1;
            return Ok(());
        }
        let sent = content.map(|message| number(message.sent_ms)).transpose()?;
        let sql = "SELECT id FROM psyche_ingest.messages WHERE room=$1 AND message=$2";
        let found = self.tx.query_opt(sql, &[&room, &id]).await;
        let found: Option<i64> = found.map_err(failed)?.map(|row| row.get(0));
        let known = match found {
            Some(message) => self.known(message, content).await?,
            None => Vec::new(),
        };
        let at = match place(&known, dated, sent, self.now) {
            Place::Same(version) => {
                self.taken.same += 1;
                if let (Some(message), Some(content)) = (found, content) {
                    self.add_bytes(message, version, content).await?;
                }
                return Ok(());
            }
            Place::At(at) => at,
        };
        self.taken.added += 1;
        let version = known.iter().map(|k| k.number).max().unwrap_or(0) + 1;
        // An equal date leaves the one that was learned last on top.
        let latest = match known.last() {
            Some(last) if last.at > at => last.number,
            _ => version,
        };
        let message: i64 = match found {
            Some(message) => {
                let sql = "UPDATE psyche_ingest.messages
                    SET latest=$2, sent_ms=coalesce($3,sent_ms) WHERE id=$1";
                self.tx
                    .execute(sql, &[&message, &latest, &sent])
                    .await
                    .map_err(failed)?;
                message
            }
            None => {
                let sql = "INSERT INTO psyche_ingest.messages(room,message,sent_ms,latest)
                    VALUES ($1,$2,$3,$4) RETURNING id";
                let row = self
                    .tx
                    .query_one(sql, &[&room, &id, &sent.unwrap_or(at), &latest])
                    .await;
                row.map_err(failed)?.get(0)
            }
        };
        let sql = "INSERT INTO psyche_ingest.versions
            (message,version,at_ms,read_ms,deleted,sender,sender_name,reply_to,body,raw)
            VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)";
        let words = |value: Option<&'_ String>| value.map(|value| text(value).into_owned());
        let deleted = content.is_none();
        let sender = words(content.map(|c| &c.sender.id));
        let name = words(content.and_then(|c| c.sender.name.as_ref()));
        let reply = words(content.and_then(|c| c.reply_to.as_ref()));
        let body = words(content.map(|c| &c.text));
        let raw = words(content.and_then(|c| c.raw.as_ref()));
        self.tx
            .execute(
                sql,
                &[
                    &message, &version, &at, &self.now, &deleted, &sender, &name, &reply, &body,
                    &raw,
                ],
            )
            .await
            .map_err(failed)?;
        let files = content.map_or(&[][..], |content| &content.files);
        for (position, file) in (0_i32..).zip(files) {
            let sql = "INSERT INTO psyche_ingest.attachments
                (message,version,position,name,media_type,sha256,size)
                VALUES ($1,$2,$3,$4,$5,$6,$7)";
            let (hash, size) = self.bytes(file);
            self.tx
                .execute(
                    sql,
                    &[
                        &message,
                        &version,
                        &position,
                        &text(&file.name),
                        &text(&file.media_type),
                        &hash,
                        &size,
                    ],
                )
                .await
                .map_err(failed)?;
        }
        Ok(())
    }

    fn bytes(&self, file: &psys_ingest::File) -> (Option<&str>, Option<i64>) {
        let stored = file.path.as_ref().and_then(|path| self.stored.get(path));
        (stored.map(|s| s.0.as_str()), stored.map(|s| s.1))
    }

    async fn known(&self, message: i64, content: Option<&Message>) -> Result<Vec<Known>, Error> {
        // A name that changed does not change what was said.
        let sql = "SELECT version,at_ms,deleted,
                NOT deleted AND body=$2 AND sender=$3 AND reply_to IS NOT DISTINCT FROM $4
            FROM psyche_ingest.versions WHERE message=$1 ORDER BY at_ms,version";
        let body = content.map(|c| text(&c.text));
        let sender = content.map(|c| text(&c.sender.id));
        let reply = content.and_then(|c| c.reply_to.as_deref()).map(text);
        let rows = self
            .tx
            .query(sql, &[&message, &body, &sender, &reply])
            .await
            .map_err(failed)?;
        let sql = "SELECT version,name,media_type,sha256 FROM psyche_ingest.attachments
            WHERE message=$1 ORDER BY version,position";
        let mut files: HashMap<i32, Vec<(String, String, Option<String>)>> = HashMap::new();
        for row in self.tx.query(sql, &[&message]).await.map_err(failed)? {
            let file = (row.get(1), row.get(2), row.get(3));
            files.entry(row.get(0)).or_default().push(file);
        }
        let same_files = |version: i32| {
            let old = files.get(&version).map_or(&[][..], Vec::as_slice);
            let new = content.map_or(&[][..], |c| &c.files);
            old.len() == new.len()
                && old.iter().zip(new).all(|((name, media_type, hash), new)| {
                    // Bytes that one of the two rounds did not bring tell nothing.
                    let differs =
                        matches!((hash, self.bytes(new).0), (Some(old), Some(new)) if old != new);
                    *name == text(&new.name) && *media_type == text(&new.media_type) && !differs
                })
        };
        Ok(rows
            .iter()
            .map(|row| {
                let (number, deleted): (i32, bool) = (row.get(0), row.get(2));
                let same = match content {
                    Some(_) => row.get::<_, Option<bool>>(3).unwrap_or(false) && same_files(number),
                    None => deleted,
                };
                Known {
                    number,
                    at: row.get(1),
                    deleted,
                    same,
                }
            })
            .collect())
    }

    /// A later round can bring the bytes that an earlier one could not.
    async fn add_bytes(&self, message: i64, version: i32, content: &Message) -> Result<(), Error> {
        for (position, file) in (0_i32..).zip(&content.files) {
            if let (Some(hash), Some(size)) = self.bytes(file) {
                let sql = "UPDATE psyche_ingest.attachments SET sha256=$4,size=$5
                    WHERE message=$1 AND version=$2 AND position=$3 AND sha256 IS NULL";
                self.tx
                    .execute(sql, &[&message, &version, &position, &hash, &size])
                    .await
                    .map_err(failed)?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn known(states: &[(i32, i64, bool, bool)]) -> Vec<Known> {
        let known = states.iter().map(|&(number, at, deleted, same)| Known {
            number,
            at,
            deleted,
            same,
        });
        known.collect()
    }

    #[test]
    fn a_state_takes_its_place_in_the_order_of_the_source() {
        let (sent, now) = (Some(1), 50);
        // Number, date, deleted, and whether the new state says the same.
        let edited = [(1, 1, false, false), (2, 9, false, false)];
        let back = [(1, 1, false, true), (2, 9, false, false)];
        let gone = [(1, 1, false, true), (2, 9, true, false)];
        let only_gone = [(1, 9, true, false)];
        for (states, dated, sent, expected) in [
            (&[][..], None, sent, Place::At(1)),
            (&[], Some(7), sent, Place::At(7)),
            (&[], None, None, Place::At(50)),
            (&edited, None, sent, Place::At(50)),
            (&edited, Some(5), sent, Place::At(5)),
            (&edited, Some(9), sent, Place::At(9)),
            // An old page that arrives late says nothing new if it has a date.
            (&back, Some(1), sent, Place::Same(1)),
            (&back, Some(4), sent, Place::At(4)),
            (&back, None, sent, Place::At(50)),
            (&gone, None, sent, Place::At(50)),
            (&only_gone, None, sent, Place::At(1)),
        ] {
            assert_eq!(
                place(&known(states), dated, sent, now),
                expected,
                "{dated:?}"
            );
        }
        // A source with a clock ahead of ours does not hide an undated change.
        let ahead = known(&[(1, 90, false, false)]);
        assert_eq!(place(&ahead, None, sent, now), Place::At(90));
    }
}
