// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use serde_json::{Value, json};

#[test]
fn interpret_the_shared_host_examples() {
    let cases: Vec<(String, Value, String)> =
        serde_json::from_str(include_str!("../../../../contracts/host/cases.json")).unwrap();
    for (direction, frame, expected) in cases {
        let direction = match direction.as_str() {
            "request" => Direction::Request,
            "event" => Direction::Event,
            _ => panic!("unknown direction"),
        };
        assert_eq!(decode(direction, &frame), expected, "{frame}");
    }
}

fn open() -> Slot<Mailbox> {
    Slot::new(Owner::new("Harbor", "keeper", "mara").unwrap(), "pier").unwrap()
}

#[derive(Default)]
struct Mailbox {
    received: Vec<(Delivery, String)>,
    stops: usize,
    closed: bool,
}

impl Work for Mailbox {
    fn words(&mut self, when: Delivery, text: &str) -> bool {
        if self.closed {
            return false;
        }
        self.received.push((when, text.to_owned()));
        true
    }

    fn stop(&mut self) -> bool {
        self.stops += 1;
        !self.closed && self.stops == 1
    }
}

fn line(frame: Value) -> Vec<u8> {
    format!("{frame}\n").into_bytes()
}

fn send(slot: &mut Slot<Mailbox>, frame: Value) -> Option<Value> {
    slot.request(&line(frame), |key, _, text| {
        assert_eq!(key.owner.product(), "Harbor");
        assert_eq!(key.name, "pier");
        let mut task = Mailbox::default();
        task.words(Delivery::Immediate, text);
        Some(task)
    })
}

#[test]
fn only_the_named_live_run_can_receive_words_or_stop() {
    let mut slot = open();
    let first = send(&mut slot, json!({"type":"prompt","id":1,"text":"tide"})).unwrap();
    let old = &first["run"];
    let words = |id, run: &Value, when| json!({"type":"words","id":id,"run":run,"when":when,"text":"berth"});
    assert_eq!(
        send(&mut slot, words(2, old, "follow")).unwrap()["run"],
        *old
    );
    assert_eq!(slot.work().unwrap().received[1].0, Delivery::FollowUp);
    assert!(slot.finish(&json!({"type":"done","run":old,"seq":3,"answer":"high"})));
    let rejected =
        |event: Option<Value>| assert_eq!(decode(Direction::Event, &event.unwrap()), "rejected");
    rejected(send(&mut slot, words(3, old, "interrupt")));
    rejected(send(
        &mut slot,
        json!({"type":"prompt","id":1,"text":"retry"}),
    ));
    let second = send(&mut slot, json!({"type":"prompt","id":4,"text":"chart"})).unwrap();
    let current = &second["run"];
    assert_ne!(current, old);
    rejected(send(&mut slot, words(5, old, "follow")));
    rejected(send(&mut slot, json!({"type":"stop","id":6,"run":old})));
    assert!(!slot.finish(&json!({"type":"stopped","seq":4,"run":old})));
    assert_eq!(
        send(&mut slot, words(7, current, "interrupt")).unwrap()["run"],
        *current
    );
    assert_eq!(
        slot.work().unwrap().received,
        [
            (Delivery::Immediate, "chart".into()),
            (Delivery::Immediate, "berth".into())
        ]
    );
    assert_eq!(slot.work().unwrap().stops, 0);
    assert!(send(&mut slot, json!({"type":"stop","id":8,"run":current})).is_none());
    assert_eq!(slot.work().unwrap().stops, 1);
    rejected(send(&mut slot, json!({"type":"stop","id":11,"run":old})));
    assert!(send(&mut slot, json!({"type":"stop","id":12,"run":current})).is_none());
    assert_eq!(slot.work().unwrap().stops, 2);
    rejected(send(&mut slot, words(9, current, "follow")));
    rejected(send(
        &mut slot,
        json!({"type":"prompt","id":10,"text":"too early"}),
    ));
    assert!(!slot.finish(&json!({"type":"done","seq":5,"run":current,"answer":"late"})));
    assert!(slot.finish(&json!({"type":"stopped","seq":6,"run":current})));
    assert!(slot.work().is_none());
}

fn ending() -> (Slot<Mailbox>, Value) {
    let mut slot = open();
    let accepted = slot
        .request(
            &line(json!({"type":"prompt","id":1,"text":"tide"})),
            |_, _, _| {
                Some(Mailbox {
                    closed: true,
                    ..Mailbox::default()
                })
            },
        )
        .unwrap();
    (slot, accepted["run"].clone())
}

#[test]
fn a_closed_recipient_cannot_turn_words_into_a_new_prompt() {
    let (mut slot, run) = ending();
    let late = json!({"type":"words","id":2,"run":run,"when":"follow","text":"late"});
    let response = slot
        .request(&line(late), |_, _, _| panic!("started another run"))
        .unwrap();
    assert_eq!(decode(Direction::Event, &response), "rejected");
    assert!(slot.work().unwrap().received.is_empty());
    let end = json!({"type":"error","run":run,"id":null,"code":"runtime","cause":"Closed."});
    assert!(slot.finish(&end));
    assert!(!slot.finish(&end));
}

#[test]
fn a_stop_that_loses_to_completion_does_not_swallow_the_only_terminal_event() {
    let (mut slot, run) = ending();
    assert!(send(&mut slot, json!({"type":"stop","id":2,"run":run})).is_none());
    let repeated = send(&mut slot, json!({"type":"stop","id":4,"run":run})).unwrap();
    assert_eq!(decode(Direction::Event, &repeated), "rejected");
    assert!(slot.finish(&json!({"type":"done","seq":1,"run":run,"answer":"high"})));
    let next = send(&mut slot, json!({"type":"prompt","id":3,"text":"berth"})).unwrap();
    assert_eq!(decode(Direction::Event, &next), "running");
}

#[test]
fn refuse_ambiguous_or_incomplete_input_before_dispatch() {
    let mut slot = open();
    for line in [
        r#"{"type":"status","id":1.0}"#.to_owned() + "\n",
        r#"{"type":"prompt","id":1,"text":"a","te\u0078t":"b"}"#.to_owned() + "\n",
        "{\"type\":\"status\",\"id\":1}".into(),
        "{}\n{}\n".into(),
        format!("{}\n", " ".repeat(max_request_bytes() as usize)),
    ] {
        let reply = slot
            .request(line.as_bytes(), |_, _, _| {
                panic!("invalid input reached start")
            })
            .unwrap();
        assert_eq!(decode(Direction::Event, &reply), "rejected");
    }
    assert!(slot.work().is_none());
}
