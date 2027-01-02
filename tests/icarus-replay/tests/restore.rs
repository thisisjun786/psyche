// SPDX-License-Identifier: AGPL-3.0-only
use psys_loop::{Do, Event, Found, Limits, Mark, Run, State};
use psys_outlets::seat_test::block;
use psys_permission::{Gate, Rules};
use psys_session_journal::{FileStore, Session};
use psys_types::{
    Call, ChildGrant, Delivery, Entry, Format, Kind, Lane, Message, MessageId, Opening, Owner,
    RunId, SessionKey,
};
use std::{fs, path::PathBuf};

struct Deny;
impl Rules for Deny {
    fn may(&self, _: &SessionKey, _: &Call, _: bool) -> Option<bool> {
        Some(false)
    }
}

struct Journal(PathBuf);
impl Drop for Journal {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

#[test]
fn reopened_run_checks_an_interrupted_outward_action_before_retrying() {
    let path = std::env::temp_dir().join(format!("icarus-{}-restore.jsonl", std::process::id()));
    fs::File::create_new(&path).unwrap();
    let file = Journal(path);
    let key = SessionKey {
        owner: Owner::new("desk", "reader", "scribe").unwrap(),
        name: "review".into(),
    };
    let gate = Gate::new(Box::new(Deny));
    let open = |run| {
        block(Session::open(
            key.clone(),
            run,
            &gate,
            FileStore::open(&file.0).unwrap(),
        ))
        .unwrap()
    };
    let limits = Limits {
        turns: 4,
        retries: 1,
        deaths: 1,
        all_deaths: 2,
    };
    let mut earlier = open(RunId(1));
    let opening = Opening {
        affinity: key.clone(),
        format: Format::Messages,
        model: "model-a".into(),
        effort: "high".into(),
        thinking: None,
        max_output: 1024,
        lane: Lane("review".into()),
        fixed: String::new(),
        tail: String::new(),
        tools: vec![],
        shape: None,
        grant: ChildGrant {
            tools: vec![],
            folder: "/work".into(),
            limits: psys_types::Limits {
                turns: limits.turns,
                retries: limits.retries,
                deaths: limits.deaths,
                all_deaths: limits.all_deaths,
                ms: 5000,
            },
        },
        parent: None,
    };
    block(earlier.record(Entry::Opened(Box::new(opening)))).unwrap();
    block(earlier.record(Entry::Loop(Event::Stop))).unwrap();
    drop(earlier);

    let run = RunId(2);
    let mut session = open(run);
    let message = Message {
        id: MessageId(42),
        delivery: Delivery::Boundary,
        text: "Send the review.".into(),
        files: vec![],
        speaker: None,
    };
    block(session.record(Entry::Words(message.clone()))).unwrap();
    drop(session);
    let mut session = open(run);
    let arrived = session.items().unwrap();
    assert_eq!(arrived.last().unwrap().event, Entry::Words(message.clone()));
    let (queued, _) = Run::restore(limits, psys_types::events::for_run(run, arrived));
    assert_eq!(queued.unread, [(message.id, message.delivery)]);
    let mut live = Run::new(limits);
    let mut last = vec![];
    for event in [
        Event::Said {
            id: message.id,
            delivery: message.delivery,
        },
        Event::Go,
        Event::Ready { attempt: 1 },
        Event::Called {
            attempt: 1,
            kinds: vec![Kind::Outward],
        },
        Event::Ask { id: 0, rev: 0 },
        Event::Yes { id: 0, rev: 0 },
        Event::Allowed { id: 0, rev: 0 },
    ] {
        last = live.on(event.clone());
        block(session.record(Entry::Loop(event))).unwrap();
    }
    let act = live.acts[0].0;
    assert_eq!(last, [Do::Write, Do::Run(act)]);
    drop(session);

    let reopened = open(run);
    let items = reopened.items().unwrap().to_vec();
    drop(reopened);
    let (mut restored, decisions) = Run::restore(limits, psys_types::events::for_run(run, &items));
    assert_eq!(restored, live);
    assert_eq!(decisions, last);
    assert_eq!(restored.consumed, [message.id]);
    assert_eq!(restored.on(Event::PowerOn), [Do::Write, Do::Cut(1)]);
    assert_eq!(restored.state, State::Reviving);
    assert_eq!(
        restored.on(Event::Gone { cut: 1, sure: true }),
        [Do::Write, Do::Check(act)]
    );
    assert_eq!(
        restored.on(Event::Checked {
            id: act.id,
            found: Found::CannotTell,
        }),
        [Do::Write, Do::Prepare { attempt: 2 }]
    );
    assert_eq!(restored.acts, [(act, Mark::Unknown)]);
    let mut session = open(run);
    for event in [
        Event::PowerOn,
        Event::Gone { cut: 1, sure: true },
        Event::Checked {
            id: act.id,
            found: Found::CannotTell,
        },
        Event::Stop,
    ] {
        block(session.record(Entry::Loop(event))).unwrap();
    }
    drop(session);
    let items = open(run).items().unwrap().to_vec();
    let (mut again, stop) = Run::restore(limits, psys_types::events::for_run(run, &items));
    assert_eq!(stop, [Do::Cut(2), Do::Write]);
    assert_eq!(restored.on(Event::Stop), stop);
    assert_eq!(again, restored);
    assert!(again.on(Event::Gone { cut: 1, sure: true }).is_empty());
    assert!(
        again
            .on(Event::Gone { cut: 2, sure: true })
            .contains(&Do::TellStopped)
    );
}
