// SPDX-License-Identifier: AGPL-3.0-only
use super::Memory;
use psys_kit::actions::wrap;
use psys_outlets::commit::Commit;
use psys_outlets::commit::RecordReader;
use psys_permission::{Answer as Approval, Decision};
use psys_session_journal::{Refused, Session, Sessions, tools::Effect};
use psys_types::*;
use std::{
    env,
    path::Path,
    process::Command,
    sync::Arc,
    time::{Duration, Instant},
};

const CHILD: &str = "PSYCHE_MEMORY_RESTART_DIR";

fn crash_after_save(dir: &Path) {
    let mut child = Command::new(env::current_exe().unwrap())
        .args(["--exact", "memory::restart::recover_committed_memory"])
        .env(CHILD, dir)
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    let saved = dir.join("saved");
    while !saved.exists() && Instant::now() < deadline {
        assert_eq!(child.try_wait().unwrap(), None, "writer exited early");
        std::thread::sleep(Duration::from_millis(10));
    }
    child.kill().unwrap();
    assert!(!child.wait().unwrap().success());
    assert!(saved.exists(), "writer timed out before committing");
}

fn words(id: u64) -> Entry {
    Entry::Words(Message {
        id: MessageId(id),
        delivery: Delivery::Boundary,
        text: "Remember Monday".into(),
        files: vec![],
        speaker: None,
    })
}

fn proposal(key: &SessionKey, call: &Call) -> Vec<Entry> {
    use psys_types::events::Event;
    vec![
        Entry::Opened(Box::new(Opening {
            affinity: key.clone(),
            format: Format::Messages,
            model: "test".into(),
            effort: "low".into(),
            thinking: None,
            max_output: 100,
            lane: Lane("test".into()),
            fixed: "test".into(),
            tail: String::new(),
            tools: crate::memory::tools().into(),
            shape: None,
            grant: ChildGrant {
                tools: vec![call.tool.clone()],
                folder: "/work".into(),
                limits: Limits {
                    turns: 2,
                    retries: 1,
                    deaths: 1,
                    all_deaths: 1,
                    ms: 1000,
                },
            },
            parent: None,
        })),
        words(1),
        Entry::Placed(MessageId(1)),
        Entry::Answer {
            request: 1,
            attempt: 1,
            answer: Answer {
                blocks: vec![Block::Call {
                    id: "save".into(),
                    item_id: None,
                    tool: call.tool.clone(),
                    args: Json(call.args.clone()),
                }],
                end: Some(Stop::Calls),
                native_stop: None,
            },
        },
        Entry::Loop(Event::Called {
            attempt: 1,
            kinds: vec![call.act.kind],
        }),
        Entry::Loop(Event::Allowed {
            id: call.act.id,
            rev: call.act.rev,
        }),
    ]
}

#[tokio::test]
async fn recover_committed_memory() {
    let temp;
    let child = env::var_os(CHILD);
    let dir = if let Some(path) = &child {
        Path::new(path)
    } else {
        temp = tempfile::tempdir().unwrap();
        crash_after_save(temp.path());
        temp.path()
    };
    let key = crate::index::key("restart");
    let sessions = Sessions::at(dir);
    let seat = Arc::new(crate::seat::alternate(dir.join("seat")));
    let store = if child.is_some() {
        seat.start("moirai").await.unwrap();
        sessions.create(&key).unwrap()
    } else {
        sessions.resume(&key).unwrap()
    };
    let gate = crate::hands::gate();
    let run = RunId(1);
    let mut session = Session::open(key.clone(), run, &gate, store).await.unwrap();
    let worker = psys_tools::Hands::new(key.clone(), dir.into(), dir.join("unused"));
    let tools = wrap(
        Arc::new(worker),
        sessions.clone(),
        key.clone(),
        Arc::new(Memory {
            seat: seat.clone(),
            enabled: true,
            rules: Arc::default(),
        }),
    );
    let call = Call {
        act: Act {
            id: 0,
            rev: 1,
            kind: Kind::Outward,
        },
        tool: "remember".into(),
        args: r#"{"quote":"Monday"}"#.into(),
    };
    let approval = Approval::new(&key, run, &call);
    let Decision::Allowed(token) = gate.decide(&key, run, call.clone(), Some(&approval)) else {
        panic!("approved memory call refused");
    };
    if child.is_some() {
        session.record_batch(proposal(&key, &call)).await.unwrap();
        let begun = session.begin(vec![token]).await.unwrap().pop().unwrap();
        let (_, mut running) = session.launch(&*tools, begun).await.unwrap();
        assert_eq!(running.finish().await, ActResult::Completed("saved".into()));
        // A later arrival contains the same quote but has a different source.
        session.record(words(2)).await.unwrap();
        std::fs::write(dir.join("saved"), []).unwrap();
        tokio::time::sleep(Duration::from_secs(30)).await;
        panic!("parent did not kill writer before tool result");
    }

    let entries = sessions.entries(&key).unwrap();
    let [launch] = entries.launches.as_slice() else {
        panic!("expected exactly one launch");
    };
    assert_eq!(entries.items.last().unwrap().event, words(2));
    assert_eq!(session.read().len() as u64, launch.seq + 1);
    let effect = session
        .recover(&*tools, launch.seq as usize - 1)
        .await
        .unwrap();
    assert_eq!(effect, Effect::Happened);
    assert!(matches!(
        session.begin(vec![token]).await,
        Err(Refused::Duplicate)
    ));
    let records = seat.read("moirai", &key.owner, 0, 2).await.unwrap();
    assert_eq!(records.len(), 1);
}
