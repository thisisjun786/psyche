// SPDX-License-Identifier: AGPL-3.0-only
use crate::{PgIngest, check_account, check_id, check_span, count, failed};
use psys_ingest::{
    Account, Arrival, Error, Kept, MessageId, Page, Query, Room, RoomNames, Sender, Span, State,
    StoredContent, StoredFile, Version,
};
use std::collections::HashMap;
use tokio_postgres::{IsolationLevel, Row, Transaction};

const VERSION: &str = "v.message,v.version,v.at_ms,v.read_ms,v.deleted,v.sender,v.sender_name,v.reply_to,v.body,v.raw";

type Files = HashMap<(i64, i32), Vec<StoredFile>>;

fn span(row: &Row) -> Span {
    Span {
        from_ms: count(row.get(0)),
        to_ms: count(row.get(1)),
    }
}

fn version(row: &Row, files: &mut Files) -> Version {
    let (message, number): (i64, i32) = (row.get(0), row.get(1));
    let state = if row.get(4) {
        State::Deleted
    } else {
        State::Present(StoredContent {
            sender: Sender {
                id: row.get(5),
                name: row.get(6),
            },
            reply_to: row.get(7),
            text: row.get(8),
            raw: row.get(9),
            files: files.remove(&(message, number)).unwrap_or_default(),
        })
    };
    Version {
        number: number.unsigned_abs(),
        at_ms: count(row.get(2)),
        read_ms: count(row.get(3)),
        state,
    }
}

/// The files of the versions in `rows`.
async fn files(tx: &Transaction<'_>, rows: &[Row]) -> Result<Files, Error> {
    let (messages, versions): (Vec<i64>, Vec<i32>) = rows
        .iter()
        .map(|row| (row.get::<_, i64>(0), row.get::<_, i32>(1)))
        .unzip();
    let sql = "SELECT f.message,f.version,f.name,f.media_type,f.sha256,f.size
        FROM unnest($1::bigint[],$2::integer[]) AS v(message,version)
        JOIN psyche_ingest.attachments f ON f.message=v.message AND f.version=v.version
        ORDER BY f.message,f.version,f.position";
    let mut files = Files::new();
    for row in tx
        .query(sql, &[&messages, &versions])
        .await
        .map_err(failed)?
    {
        let stored = row.get::<_, Option<String>>(4);
        let file = StoredFile {
            name: row.get(2),
            media_type: row.get(3),
            stored: stored.zip(row.get::<_, Option<i64>>(5).map(count)),
        };
        files
            .entry((row.get(0), row.get(1)))
            .or_default()
            .push(file);
    }
    Ok(files)
}

impl PgIngest {
    pub(crate) async fn list_rooms(&self, account: &Account) -> Result<RoomNames, Error> {
        check_account(account)?;
        let sql = "SELECT r.room,r.name FROM psyche_ingest.rooms r
            JOIN psyche_ingest.accounts a ON a.id=r.account
            WHERE a.holder=$1 AND a.connector=$2 AND a.account=$3 ORDER BY r.room COLLATE \"C\"";
        let db = self.db().await?;
        let rows = db
            .query(sql, &[&self.holder, &account.connector, &account.id])
            .await
            .map_err(failed)?;
        Ok(rows.iter().map(|row| (row.get(0), row.get(1))).collect())
    }

    pub(crate) async fn covered(&self, room: &Room) -> Result<Vec<Span>, Error> {
        check_account(&room.account)?;
        check_id(&room.id)?;
        let sql = "SELECT lower(s),upper(s) FROM psyche_ingest.rooms r
            JOIN psyche_ingest.accounts a ON a.id=r.account, unnest(r.covered) s
            WHERE a.holder=$1 AND a.connector=$2 AND a.account=$3 AND r.room=$4 ORDER BY 1";
        let Account { connector, id } = &room.account;
        let db = self.db().await?;
        let rows = db
            .query(sql, &[&self.holder, connector, id, &room.id])
            .await
            .map_err(failed)?;
        Ok(rows.iter().map(span).collect())
    }

    pub(crate) async fn page(&self, query: &Query) -> Result<Page, Error> {
        let Room { account, id } = &query.room;
        check_account(account)?;
        check_id(id)?;
        let (from, to) = check_span(query.span)?;
        if query.limit == 0 {
            return Err(Error::Invalid("a page holds at least one message"));
        }
        let mut db = self.db().await?;
        // The messages and what is unread have to belong together.
        let tx = db
            .build_transaction()
            .isolation_level(IsolationLevel::RepeatableRead)
            .read_only(true)
            .start()
            .await
            .map_err(failed)?;
        let sql = "SELECT r.id,r.excluded FROM psyche_ingest.rooms r
            JOIN psyche_ingest.accounts a ON a.id=r.account
            WHERE a.holder=$1 AND a.connector=$2 AND a.account=$3 AND r.room=$4";
        let room = tx
            .query_opt(sql, &[&self.holder, &account.connector, &account.id, id])
            .await
            .map_err(failed)?;
        let Some(room) = room else {
            let unread = (from < to).then_some(query.span).into_iter().collect();
            return Ok(Page {
                messages: Vec::new(),
                more: false,
                unread,
                excluded: false,
            });
        };
        let (room, excluded): (i64, bool) = (room.get(0), room.get(1));
        let sql = "SELECT lower(s),upper(s) FROM psyche_ingest.rooms r,
            unnest(int8multirange(int8range($2,$3))-r.covered) s WHERE r.id=$1 ORDER BY 1";
        let unread = tx.query(sql, &[&room, &from, &to]).await.map_err(failed)?;
        // Without a last message a page starts beyond every one. Dates are never negative.
        let (start, side, order) = match query.newest_first {
            true => ((i64::MAX, i64::MAX), "<", "DESC"),
            false => ((-1, 0), ">", "ASC"),
        };
        let (after, last) = match query.after {
            Some((sent, id)) => (crate::number(sent)?, id.0),
            None => start,
        };
        let sql = format!(
            "SELECT {VERSION},m.message,m.sent_ms FROM psyche_ingest.messages m
             JOIN psyche_ingest.versions v ON v.message=m.id AND v.version=m.latest
             WHERE m.room=$1 AND m.sent_ms>=$2 AND m.sent_ms<$3 AND (m.sent_ms,m.id){side}($4,$5)
             ORDER BY m.sent_ms {order},m.id {order} LIMIT $6"
        );
        let limit = i64::from(query.limit);
        let mut rows = tx
            .query(&*sql, &[&room, &from, &to, &after, &last, &(limit + 1)])
            .await
            .map_err(failed)?;
        let more = rows.len() > query.limit as usize;
        rows.truncate(query.limit as usize);
        let mut files = files(&tx, &rows).await?;
        let messages = rows.iter().map(|row| Kept {
            id: MessageId(row.get(0)),
            message: row.get(10),
            sent_ms: count(row.get(11)),
            latest: version(row, &mut files),
        });
        Ok(Page {
            messages: messages.collect(),
            more,
            unread: unread.iter().map(span).collect(),
            excluded,
        })
    }

    pub(crate) async fn news(&self, after: u64, limit: u32) -> Result<Vec<Arrival>, Error> {
        let after = crate::number(after)?;
        let mut db = self.db().await?;
        let tx = db
            .build_transaction()
            .isolation_level(IsolationLevel::RepeatableRead)
            .read_only(true)
            .start()
            .await
            .map_err(failed)?;
        let sql = format!(
            "SELECT {VERSION},m.message,m.sent_ms,v.arrived,a.connector,a.account,r.room,r.name
             FROM psyche_ingest.versions v
             JOIN psyche_ingest.messages m ON m.id=v.message AND m.latest=v.version
             JOIN psyche_ingest.rooms r ON r.id=m.room
             JOIN psyche_ingest.accounts a ON a.id=r.account
             WHERE a.holder=$1 AND v.arrived>$2 ORDER BY v.arrived LIMIT $3"
        );
        let rows = tx
            .query(&*sql, &[&self.holder, &after, &i64::from(limit)])
            .await
            .map_err(failed)?;
        let mut files = files(&tx, &rows).await?;
        let arrivals = rows.iter().map(|row| Arrival {
            number: count(row.get(12)),
            room: Room {
                account: Account {
                    connector: row.get(13),
                    id: row.get(14),
                },
                id: row.get(15),
            },
            room_name: row.get(16),
            kept: Kept {
                id: MessageId(row.get(0)),
                message: row.get(10),
                sent_ms: count(row.get(11)),
                latest: version(row, &mut files),
            },
        });
        Ok(arrivals.collect())
    }

    pub(crate) async fn versions(&self, message: MessageId) -> Result<Vec<Version>, Error> {
        let mut db = self.db().await?;
        let tx = db
            .build_transaction()
            .isolation_level(IsolationLevel::RepeatableRead)
            .read_only(true)
            .start()
            .await
            .map_err(failed)?;
        let sql = format!(
            "SELECT {VERSION} FROM psyche_ingest.versions v
             JOIN psyche_ingest.messages m ON m.id=v.message
             JOIN psyche_ingest.rooms r ON r.id=m.room
             JOIN psyche_ingest.accounts a ON a.id=r.account
             WHERE a.holder=$1 AND m.id=$2 ORDER BY v.at_ms,v.version"
        );
        let rows = tx
            .query(&*sql, &[&self.holder, &message.0])
            .await
            .map_err(failed)?;
        let mut files = files(&tx, &rows).await?;
        Ok(rows.iter().map(|row| version(row, &mut files)).collect())
    }
}
