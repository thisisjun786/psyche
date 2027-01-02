// SPDX-License-Identifier: AGPL-3.0-only
//! Telegram as a channel of the shared contract. Buttons, formatting and
//! progress messages are Telegram's own and stay in the outbox.
use crate::api::{Bot, Error, UNREACHABLE};
use psys_channel::{Found, Outbound, Place, Receipt, Sends, Sent};
use psys_outlets::BoxFuture;
use serde_json::{Value, json};
use std::sync::Arc;

pub const NAME: &str = "telegram";
/// How long to wait after an attempt that never reached Telegram.
const RECONNECT_MS: u64 = 1_000;

pub struct Channel(pub Arc<Bot>);

/// The arguments that send something to this place.
fn target(place: &Place) -> Option<Value> {
    let room: i64 = place.room.parse().ok()?;
    let mut target = json!({"chat_id": room});
    if let Some(topic) = &place.topic {
        target["message_thread_id"] = topic.parse::<i64>().ok()?.into();
    }
    Some(target)
}

fn never(reason: &str) -> Sent {
    Sent::Refused {
        reason: reason.into(),
        retry_after_ms: None,
    }
}

impl Sends for Channel {
    fn name(&self) -> &str {
        NAME
    }

    fn send<'a>(&'a self, _: &'a str, message: &'a Outbound) -> BoxFuture<'a, Sent> {
        Box::pin(async move {
            let Some(mut arguments) = target(&message.place) else {
                return never("this is no Telegram chat");
            };
            if !message.attachments.is_empty() {
                return never("this channel sends text only");
            }
            arguments["text"] = message.text.as_str().into();
            arguments["link_preview_options"] = json!({"is_disabled": true});
            if message.silent {
                arguments["disable_notification"] = true.into();
            }
            if let Some(earlier) = &message.reply_to {
                let Ok(earlier) = earlier.parse::<i64>() else {
                    return never("this is no Telegram message");
                };
                arguments["reply_parameters"] = json!({"message_id": earlier});
            }
            match self.0.call("sendMessage", &arguments).await {
                Ok(sent) => Sent::Delivered(Receipt {
                    message: sent["message_id"].to_string(),
                    at_ms: crate::state::now_ms(),
                }),
                Err(Error::Wait(time)) => Sent::Refused {
                    reason: "too many messages".into(),
                    retry_after_ms: Some(time.as_millis() as u64),
                },
                Err(Error::Network(UNREACHABLE)) => Sent::Refused {
                    reason: UNREACHABLE.into(),
                    retry_after_ms: Some(RECONNECT_MS),
                },
                // The bot was refused, not the message. Its token can come back.
                Err(error @ Error::Refused(401, _)) => Sent::Refused {
                    reason: error.to_string(),
                    retry_after_ms: Some(60_000),
                },
                Err(Error::Network(cause)) => Sent::Unknown {
                    reason: cause.into(),
                },
                Err(error @ Error::Refused(..)) => never(&error.to_string()),
            }
        })
    }

    /// The Bot API takes no key against duplicates and shows no sent messages.
    fn look_up<'a>(&'a self, _: &'a str, _: &'a Outbound) -> BoxFuture<'a, Found> {
        Box::pin(async { Found::Unknown })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::route::Scope;
    use psys_backend::{
        channel::Channels,
        delivery::{Deliveries, State},
        store::FileStore,
    };
    use psys_types::At;
    use std::{
        io::{Read, Write},
        net::TcpListener,
        sync::Mutex,
    };

    /// Answer every request with `reply`, or cut the line if there is none.
    fn server(reply: Option<&'static str>) -> (Arc<Bot>, Arc<Mutex<Vec<Value>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let seen: Arc<Mutex<Vec<Value>>> = Arc::default();
        let calls = seen.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let (mut stream, mut text) = (stream.unwrap(), Vec::new());
                let body = loop {
                    let mut part = [0; 1024];
                    let read = stream.read(&mut part).unwrap();
                    text.extend(&part[..read]);
                    let whole = String::from_utf8_lossy(&text);
                    if let Some((_, body)) = whole.split_once("\r\n\r\n")
                        && let Ok(body) = serde_json::from_str::<Value>(body)
                    {
                        break body;
                    }
                };
                calls.lock().unwrap().push(body);
                if let Some(reply) = reply {
                    let head = "HTTP/1.1 200 X\r\nConnection: close\r\nContent-Length";
                    write!(stream, "{head}: {}\r\n\r\n{reply}", reply.len()).unwrap();
                }
            }
        });
        let bot = Bot::new(&url, "12345:test-only_KEY").unwrap();
        (Arc::new(bot), seen)
    }

    async fn deliver(bot: &Arc<Bot>, message: &Outbound, times: usize) -> State {
        let dir = tempfile::tempdir().unwrap();
        let store = FileStore::open(dir.path()).unwrap();
        let mut channels = Channels::default();
        channels.add_sender(Arc::new(Channel(bot.clone()))).unwrap();
        let ledger = Deliveries::new(&store);
        let mut state = ledger.enqueue("a", message, At(1)).await.unwrap().state;
        for _ in 0..times {
            state = channels
                .deliver(&store, "a", &|| At(1))
                .await
                .unwrap()
                .state;
        }
        state
    }

    #[tokio::test]
    async fn a_message_reaches_its_topic_and_brings_a_receipt() {
        let (bot, seen) = server(Some(r#"{"ok":true,"result":{"message_id":77}}"#));
        let mut message = Outbound::text(Scope::Topic(-7, 3).address(), "Three jars");
        message.silent = true;
        let State::Delivered(receipt) = deliver(&bot, &message, 2).await else {
            panic!("not confirmed");
        };
        assert_eq!(receipt.message, "77");
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0]["chat_id"], -7);
        assert_eq!(seen[0]["message_thread_id"], 3);
        assert_eq!(seen[0]["disable_notification"], true);
    }

    #[tokio::test]
    async fn an_answer_without_a_receipt_is_unknown_and_not_a_delivery() {
        let message = Outbound::text(Scope::Private(5).address(), "Three jars");
        for reply in [
            r#"{"ok":true,"result":{}}"#,
            r#"{"ok":true,"result":true}"#,
            r#"{"ok":false}"#,
            r#"{"ok":false,"error_code":502}"#,
            "<html>",
        ] {
            let (bot, seen) = server(Some(reply));
            let state = deliver(&bot, &message, 3).await;
            assert!(
                matches!(state, State::Uncertain { .. }),
                "{reply}: {state:?}"
            );
            assert_eq!(seen.lock().unwrap().len(), 1, "{reply}");
        }
    }

    #[tokio::test]
    async fn a_cut_line_is_unknown_and_no_line_is_a_plain_failure() {
        let message = Outbound::text(Scope::Private(5).address(), "Three jars");
        let (bot, seen) = server(None);
        let state = deliver(&bot, &message, 3).await;
        assert!(matches!(state, State::Uncertain { .. }), "{state:?}");
        assert_eq!(seen.lock().unwrap().len(), 1, "sent again without a look");

        let closed = TcpListener::bind("127.0.0.1:0").unwrap().local_addr();
        let url = format!("http://{}", closed.unwrap());
        let bot = Arc::new(Bot::new(&url, "12345:test-only_KEY").unwrap());
        let state = deliver(&bot, &message, 1).await;
        let State::Failed { retry_ms, .. } = state else {
            panic!("{state:?}");
        };
        assert_eq!(retry_ms, Some(1 + RECONNECT_MS));
    }
}
