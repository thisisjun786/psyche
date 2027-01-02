// SPDX-License-Identifier: AGPL-3.0-only
//! The shared clock, delivery ledger and approval relay in a product that is
//! not Psyche Core, and beside it in one with other routines and messengers.
mod routine;

use psys_backend::{
    Error,
    approval::{Decision, Ending, Event, Question, Relay, SurfaceKeys, Vote},
    channel::{Channels, Outbound, Place, Sends},
    clock::{Clock, Misfire, Plan, When},
    delivery::{Deliveries, Found, Receipt, Sent, State},
    store::FileStore,
};
use psys_kit::hands;
use psys_outlets::BoxFuture;
use psys_types::{Act, At, Call, Kind, Owner, RunId, SessionKey};
use std::sync::{Arc, Mutex};

use routine::{declare, tick};

const HOUR: u64 = 3_600_000;
/// 2027-03-13T00:00:00Z. The report is due at 05:00 UTC.
const START: u64 = 1_804_896_000_000;

/// Any provider: it accepts a message and can lose its own reply.
struct Provider {
    name: &'static str,
    arrived: Mutex<Vec<(String, String)>>,
    lose_reply: Mutex<bool>,
    /// The program ends while the provider answers.
    hang: Mutex<bool>,
}

impl Provider {
    fn new(name: &'static str) -> Arc<Self> {
        Arc::new(Self {
            name,
            arrived: Mutex::default(),
            lose_reply: Mutex::new(false),
            hang: Mutex::new(false),
        })
    }
    fn receipt(id: &str) -> Receipt {
        Receipt {
            message: id.into(),
            at_ms: 1,
        }
    }
}

impl Sends for Provider {
    fn name(&self) -> &str {
        self.name
    }
    fn send<'a>(&'a self, id: &'a str, message: &'a Outbound) -> BoxFuture<'a, Sent> {
        Box::pin(async move {
            let item = (id.to_owned(), message.text.clone());
            self.arrived.lock().unwrap().push(item);
            if std::mem::take(&mut *self.hang.lock().unwrap()) {
                std::future::pending::<()>().await;
            }
            if std::mem::take(&mut *self.lose_reply.lock().unwrap()) {
                return Sent::Unknown {
                    reason: "cut".into(),
                };
            }
            Sent::Delivered(Self::receipt(id))
        })
    }
    fn look_up<'a>(&'a self, id: &'a str, _: &'a Outbound) -> BoxFuture<'a, Found> {
        Box::pin(async move {
            let arrived = self.arrived.lock().unwrap();
            if arrived.iter().any(|(sent, _)| sent == id) {
                Found::Delivered(Self::receipt(id))
            } else {
                Found::Absent
            }
        })
    }
}

fn place(channel: &str) -> Place {
    Place {
        channel: channel.into(),
        room: "keeper".into(),
        topic: None,
    }
}

#[tokio::test]
async fn the_morning_report_arrives_once_through_crashes_and_a_lost_reply() {
    let dir = tempfile::tempdir().unwrap();
    let radio = Provider::new("radio");
    let mut channels = Channels::default();
    channels.add_sender(radio.clone()).unwrap();
    let keeper = place("radio");
    let write = |fire: &psys_backend::clock::Fire| format!("Tide at {}", fire.scheduled_ms);
    let due = START + 5 * HOUR;
    {
        let store = FileStore::open(dir.path()).unwrap();
        declare(&store, At(START)).await.unwrap();
        // The hub wakes, records the fire and ends before the report is written.
        let woken = Clock::new(&store).poll(At(due)).await.unwrap();
        assert_eq!(woken.fires.len(), 1);
    }
    *radio.lose_reply.lock().unwrap() = true;
    let mut arrived = Vec::new();
    for minute in 1..4 {
        let store = FileStore::open(dir.path()).unwrap();
        declare(&store, At(due + minute)).await.unwrap();
        let sent = tick(&store, &channels, &keeper, write, At(due + minute));
        arrived.extend(sent.await.unwrap());
    }
    // The next morning the program ends in the middle of sending.
    let next = due + 24 * HOUR;
    *radio.hang.lock().unwrap() = true;
    for minute in 0..3 {
        let store = FileStore::open(dir.path()).unwrap();
        declare(&store, At(next + minute)).await.unwrap();
        let sent = tick(&store, &channels, &keeper, write, At(next + minute));
        let cut = std::time::Duration::from_millis(50);
        if let Ok(sent) = tokio::time::timeout(cut, sent).await {
            arrived.extend(sent.unwrap());
        }
    }
    let ids = [due, next].map(|slot| format!("tide-report@{slot}"));
    assert_eq!(arrived, ids);
    let texts = [due, next].map(|slot| format!("Tide at {slot}"));
    let wanted: Vec<_> = ids.into_iter().zip(texts).collect();
    assert_eq!(*radio.arrived.lock().unwrap(), wanted);
}

#[tokio::test]
async fn another_product_brings_its_own_routine_and_channel() {
    let dir = tempfile::tempdir().unwrap();
    let store = FileStore::open(dir.path()).unwrap();
    let letters = Provider::new("letters");
    let mut channels = Channels::default();
    channels.add_sender(letters.clone()).unwrap();
    // A bakery counts its flour every six hours and catches up on each count.
    let when = When::Every {
        every_ms: 6 * HOUR,
        from_ms: START,
    };
    let plan = Plan::new(when, Misfire::CatchUp { most: 10 });
    let (clock, ledger) = (Clock::new(&store), Deliveries::new(&store));
    clock.put("flour", plan, At(START)).await.unwrap();
    for fire in clock.poll(At(START + 13 * HOUR)).await.unwrap().fires {
        let count = Outbound::text(place("letters"), "Count the flour");
        ledger.enqueue(&fire.id, &count, At(1)).await.unwrap();
        let done = channels.deliver(&store, &fire.id, &|| At(1)).await.unwrap();
        assert!(matches!(done.state, State::Delivered(_)));
        clock.finish(&fire.id).await.unwrap();
    }
    assert_eq!(letters.arrived.lock().unwrap().len(), 3);
}

#[tokio::test]
async fn one_answer_settles_two_screens_and_file_reads_ask_nobody() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(FileStore::open(dir.path()).unwrap());
    let (desk_key, phone_key) = ([1; 32], [2; 32]);
    let mut keys = SurfaceKeys::default();
    keys.add("desk", "keeper", desk_key.into()).unwrap();
    keys.add("phone", "keeper", phone_key.into()).unwrap();
    let relay = Relay::new(store, Box::new(keys));
    let mut phone = relay.subscribe("harbour", "keeper").await.unwrap();

    let who = SessionKey {
        owner: Owner::new("harbour", "keeper", "log").unwrap(),
        name: "main".into(),
    };
    let gate = hands::gate();
    let call = |id, kind, tool: &str| Call {
        act: Act { id, rev: 1, kind },
        tool: tool.into(),
        args: r#"{"path":"log.txt","content":"High water"}"#.into(),
    };
    let ask = async |call: &Call| match gate.decide(&who, RunId(1), call.clone(), None) {
        Decision::Ask => {
            let expires = At(START + HOUR);
            let question = Question::new(&who, RunId(1), call, "Write the log", true, expires);
            Some(relay.ask(&question, At(START)).await.unwrap())
        }
        _ => None,
    };
    let read = call(1, Kind::Read, "read");
    assert_eq!(ask(&read).await, None, "ordinary work asks nobody");
    let write = call(2, Kind::Outward, "write");
    let card = ask(&write).await.unwrap();

    let yes = Vote::new(&card, true, "desk", "keeper").signed(&desk_key);
    relay.decide(&yes, At(START)).await.unwrap();
    let no = Vote::new(&card, false, "phone", "keeper").signed(&phone_key);
    let late = relay.decide(&no, At(START)).await;
    assert_eq!(late, Err(Error::AlreadyResolved(Ending::Allowed)));
    assert!(matches!(phone.next().await, Ok(Some(Event::Asked(_)))));
    assert!(matches!(
        phone.next().await,
        Ok(Some(Event::Resolved {
            ending: Ending::Allowed,
            ..
        }))
    ));
    let answer = relay.answer(&card.id).await.unwrap();
    let decision = gate.decide(&who, RunId(1), write, answer.as_ref());
    assert!(matches!(decision, Decision::Allowed(_)));
}
