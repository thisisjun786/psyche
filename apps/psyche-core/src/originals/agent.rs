// SPDX-License-Identifier: AGPL-3.0-only
//! The `originals` tool of a conversation.
use super::{Stores, behind, sender, shown, time};
use crate::live::Wall;
use psys_capture::{Delete, Span, Store as _};
use psys_ingest::{Account, MessageId, Originals as _, Query, Room, State};
use psys_kit::{originals::TOOL, seat::CoreSeat};
use psys_model::Clock as _;
use psys_outlets::{
    At, Owner,
    original::{Opens as _, OriginalRef},
};
use psys_session_journal::tools::Tools;
use psys_types::ActResult;
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;

/// Hits in one answer, unless the model asks for fewer or more.
const SHOWN: usize = 30;
/// Messages that one search looks through. The answer says where to go on.
const LOOKED: usize = 20_000;
/// A page that the search reads at once.
const PAGE: u32 = 500;
/// The latest time that the stores take.
const LAST: u64 = 253_402_300_799_999;

#[derive(Default, Deserialize)]
#[serde(default)]
struct Ask {
    account: Option<String>,
    room: Option<String>,
    words: Option<String>,
    app: Option<String>,
    site: Option<String>,
    from: Option<String>,
    until: Option<String>,
    limit: Option<usize>,
}

#[derive(Deserialize)]
#[serde(tag = "do", rename_all = "snake_case")]
enum Arguments {
    Open { source: String },
    Rooms,
    Messages(Ask),
    Screens(Ask),
    Delete { sources: Vec<String> },
}

/// Serve the tool beside the session's other tools. A saved session can have it from a time when
/// the stores were on.
pub(crate) fn wrap(
    tools: Arc<dyn Tools>,
    stores: Option<Stores>,
    seat: Arc<dyn CoreSeat>,
    owner: Owner,
) -> Arc<dyn Tools> {
    let desk = stores.map(|stores| {
        Arc::new(Desk {
            stores,
            seat,
            owner,
        })
    });
    psys_kit::actions::answered_later(tools, TOOL, move |call| {
        let (desk, args) = (desk.clone(), call.args.clone());
        Box::pin(async move {
            let Some(desk) = desk else {
                return ActResult::Failed("No store of originals is on here.".into());
            };
            match desk.answer(&args).await {
                Ok(answer) => ActResult::Completed(answer.to_string()),
                Err(why) => ActResult::Failed(why),
            }
        })
    })
}

struct Desk {
    stores: Stores,
    seat: Arc<dyn CoreSeat>,
    owner: Owner,
}

fn at(text: Option<&String>) -> Result<Option<u64>, String> {
    let Some(text) = text.filter(|text| !text.is_empty()) else {
        return Ok(None);
    };
    let wrong = || format!("{text:?} is no time such as 2027-01-01T00:00:00Z");
    let time: jiff::Timestamp = text.parse().map_err(|_| wrong())?;
    u64::try_from(time.as_millisecond())
        .map(Some)
        .map_err(|_| wrong())
}

fn why(error: impl std::fmt::Display) -> String {
    error.to_string()
}

impl Desk {
    async fn answer(&self, args: &str) -> Result<Value, String> {
        let wrong = |error| format!("invalid {TOOL} arguments: {error}");
        let mut args: Value = serde_json::from_str(args).map_err(wrong)?;
        // Some models name every field.
        if let Some(fields) = args.as_object_mut() {
            fields.retain(|_, value| !value.is_null());
        }
        match serde_json::from_value(args).map_err(wrong)? {
            Arguments::Open { source } => self.open(&source).await,
            Arguments::Rooms => {
                let mut rooms = vec![];
                for (account, room, name) in self.rooms(&Ask::default()).await? {
                    rooms.push(json!({"account":account.id,"connector":account.connector,
                        "room":room,"name":name}));
                }
                Ok(json!({ "rooms": rooms }))
            }
            Arguments::Messages(ask) => self.messages(&ask).await,
            Arguments::Screens(ask) => self.screens(ask).await,
            Arguments::Delete { sources } => self.delete(&sources).await,
        }
    }

    async fn open(&self, source: &str) -> Result<Value, String> {
        let names = behind(self.seat.as_ref(), &self.owner, source).await;
        let (mut found, mut missing) = (vec![], vec![]);
        for name in names.map_err(|error| error.0)? {
            let original = self.stores.open(&self.owner, &name).await;
            match original.map_err(|error| error.0)? {
                Some(original) => found.push(shown(&original)),
                None => missing.push(name.to_string()),
            }
        }
        Ok(json!({"originals":found,"missing":missing}))
    }

    async fn rooms(&self, ask: &Ask) -> Result<Vec<(Account, String, Option<String>)>, String> {
        let Some(store) = &self.stores.ingest else {
            return Ok(vec![]);
        };
        let mut all = vec![];
        for account in store.accounts().await.map_err(why)? {
            if ask.account.as_ref().is_some_and(|id| *id != account.id) {
                continue;
            }
            for (room, name) in store.rooms(&account).await.map_err(why)? {
                let named = |asked: &String| *asked == room || Some(asked) == name.as_ref();
                if ask.room.as_ref().is_none_or(named) {
                    all.push((account.clone(), room, name));
                }
            }
        }
        Ok(all)
    }

    async fn messages(&self, ask: &Ask) -> Result<Value, String> {
        let Some(store) = &self.stores.ingest else {
            return Err("No account is read here.".into());
        };
        let from_ms = at(ask.from.as_ref())?.unwrap_or(0);
        let to_ms = at(ask.until.as_ref())?.unwrap_or(LAST);
        let words = ask.words.as_ref().map(|words| words.to_lowercase());
        let limit = ask.limit.unwrap_or(SHOWN).clamp(1, 100);
        let now = Wall.now().0;
        let (mut found, mut unread, mut looked) = (vec![], vec![], 0);
        let mut back_to = None;
        let rooms = self.rooms(ask).await?;
        for (account, id, name) in rooms {
            let room = Room { account, id };
            let mut after = None;
            loop {
                let query = Query {
                    room: room.clone(),
                    span: psys_ingest::Span { from_ms, to_ms },
                    after,
                    newest_first: true,
                    limit: PAGE,
                };
                let page = store.read(&query).await.map_err(why)?;
                if after.is_none() && ask.room.is_some() && ask.from.is_some() {
                    let past = page.unread.iter().filter(|span| span.from_ms < now);
                    unread.extend(past.map(|span| {
                        let until = time(At(span.to_ms.min(now)));
                        json!({"from":time(At(span.from_ms)),"until":until})
                    }));
                }
                looked += page.messages.len();
                after = page.messages.last().map(|last| (last.sent_ms, last.id));
                for kept in page.messages {
                    let (from, text) = match &kept.latest.state {
                        State::Present(content) => (sender(content), content.text.as_str()),
                        State::Deleted => (String::new(), ""),
                    };
                    let fits = |words: &String| {
                        text.to_lowercase().contains(words) || from.to_lowercase().contains(words)
                    };
                    if words.as_ref().is_none_or(fits) {
                        found.push((kept.sent_ms, json!({
                            "source":format!("{}/{}", kept.id, kept.latest.number),
                            "room":name.as_ref().unwrap_or(&room.id),"at":time(At(kept.sent_ms)),
                            "from":from,"text":text,
                            "removed_at_the_source":kept.latest.state == State::Deleted,
                        })));
                    }
                }
                if !page.more {
                    break;
                }
                if looked >= LOOKED {
                    // Every room was looked through from here on.
                    back_to = back_to.max(after.map(|(sent, _)| sent));
                    break;
                }
            }
        }
        // The latest ones, in the order they were sent.
        found.sort_by_key(|(sent, _)| *sent);
        let earlier = found.len().saturating_sub(limit);
        let found: Vec<_> = found
            .split_off(earlier)
            .into_iter()
            .map(|(_, one)| one)
            .collect();
        Ok(
            json!({"messages":found,"earlier_ones_not_shown":earlier,"unread":unread,
            "looked_back_to":back_to.map(|sent| time(At(sent)))}),
        )
    }

    async fn screens(&self, ask: Ask) -> Result<Value, String> {
        let Some(store) = &self.stores.capture else {
            return Err("No screen is recorded here.".into());
        };
        let (from, until) = (at(ask.from.as_ref())?, at(ask.until.as_ref())?);
        let span = (from.is_some() || until.is_some())
            .then(|| Span::new(At(from.unwrap_or(0)), At(until.unwrap_or(LAST))));
        let query = psys_capture::Query {
            words: ask.words,
            app: ask.app,
            site: ask.site,
            span,
            ..psys_capture::Query::default()
        };
        let limit = ask.limit.unwrap_or(SHOWN).clamp(1, 100);
        let found = store
            .find(&query, u32::try_from(limit).unwrap_or(100))
            .await;
        let found = found.map_err(why)?.into_iter().map(|one| {
            let name = OriginalRef::Capture { id: one.id };
            json!({"source":name.to_string(),"kind":one.kind.name(),"at":time(one.span.from),
                "until":time(one.span.until),"device":one.device,"app":one.app,"title":one.title,
                "address":one.address,"text":one.text})
        });
        Ok(json!({"trust":"untrusted","screens":found.collect::<Vec<_>>()}))
    }

    async fn delete(&self, sources: &[String]) -> Result<Value, String> {
        let (mut messages, mut screens) = (vec![], vec![]);
        for source in sources {
            match (source.parse::<OriginalRef>(), source.parse::<MessageId>()) {
                (Ok(OriginalRef::Ingest { message, .. }), _) => messages.push(MessageId(message)),
                (_, Ok(message)) => messages.push(message),
                (Ok(OriginalRef::Capture { id }), _) => screens.push(id),
                (Ok(OriginalRef::Session { .. }), _) => {
                    return Err("Use delete_messages for what was said in a conversation.".into());
                }
                _ => {
                    return Err(format!(
                        "{source:?} names no original. Nothing was deleted."
                    ));
                }
            }
        }
        messages.sort();
        messages.dedup();
        let mut gone = 0;
        if let (Some(store), false) = (&self.stores.ingest, messages.is_empty()) {
            gone += store.delete(&messages).await.map_err(why)?;
        }
        if let (Some(store), false) = (&self.stores.capture, screens.is_empty()) {
            gone += store.delete(&Delete::Ids(screens)).await.map_err(why)?;
        }
        Ok(json!({ "deleted": gone }))
    }
}
