// SPDX-License-Identifier: AGPL-3.0-only
use psyche_outlets::{
    BoxFuture,
    store::{Opened, StoreError, Writer},
};
use psyche_permission::{Allowed, Answer, Decision, Gate, Rules, fingerprint};
use psyche_record::{Begun, FileStore, Refused, Session, Store};
use psyche_types::Json;
use psyche_types::{Act, Call, Kind, Owner, RunId, SessionKey};
use psyche_types::{
    Block, ChildGrant, Entry, Format, How, Lane, Limits, Opening, QuestionId, Stop, events::Event,
};
use serde_json::json;

const RUN: RunId = RunId(1);
const NEXT: RunId = RunId(2);

#[derive(Default)]
struct Memory {
    fail: bool,
}

impl Store for Memory {
    fn open(&self, key: SessionKey) -> BoxFuture<'_, Result<Opened, StoreError>> {
        Box::pin(async move {
            Ok(Opened {
                writer: Writer::issue(key, 1),
                lines: vec![],
                torn: false,
            })
        })
    }
    fn append<'a>(
        &'a self,
        _: &'a mut Writer,
        after: u64,
        lines: &'a [Json],
    ) -> BoxFuture<'a, Result<u64, StoreError>> {
        Box::pin(async move {
            if self.fail {
                return Err(StoreError::Unsure("sync failed".into()));
            }
            Ok(after + lines.len() as u64)
        })
    }
}

struct AskFirst;
impl Rules for AskFirst {
    fn may(&self, _: &SessionKey, _: &Call, yes: bool) -> Option<bool> {
        yes.then_some(true)
    }
}

struct Anything;
impl Rules for Anything {
    fn may(&self, _: &SessionKey, _: &Call, _: bool) -> Option<bool> {
        Some(true)
    }
}

fn key(person: &str, name: &str) -> SessionKey {
    SessionKey {
        owner: Owner::new("app", person, "agent").unwrap(),
        name: name.into(),
    }
}

fn call() -> Call {
    Call {
        act: Act {
            id: u64::MAX,
            rev: 700,
            kind: Kind::Outward,
        },
        tool: "send\n".into(),
        args: "a\n\"b\"".into(),
    }
}

fn take(decision: Decision) -> Allowed {
    let Decision::Allowed(token) = decision else {
        panic!("{decision:?}")
    };
    token
}

#[test]
fn answers_are_bound_to_identity_revision_and_content() {
    let gate = Gate::new(Box::new(AskFirst));
    let one = key("p", "s");
    let yes = Answer::new(&one, RUN, &call());
    let ask = |who: &SessionKey, c: Call| {
        assert!(matches!(
            gate.decide(who, RUN, c, Some(&yes)),
            Decision::Ask
        ));
    };
    ask(&key("other", "s"), call());
    ask(&key("p", "other"), call());
    ask(
        &one,
        Call {
            args: "changed".into(),
            ..call()
        },
    );
    ask(
        &one,
        Call {
            tool: "send".into(),
            args: "\na\n\"b\"".into(),
            ..call()
        },
    );
    for act in [
        Act {
            rev: 701,
            ..call().act
        },
        Act {
            id: 1,
            ..call().act
        },
        Act {
            kind: Kind::Read,
            ..call().act
        },
    ] {
        ask(&one, Call { act, ..call() });
    }
}

#[tokio::test]
async fn foreign_gate_owner_or_session_rejects_the_whole_batch() {
    let gate = Gate::new(Box::new(AskFirst));
    let foreign = Gate::new(Box::new(Anything));
    let one = key("p", "s");
    let approve = |who: &SessionKey| {
        take(gate.decide(who, RUN, call(), Some(&Answer::new(who, RUN, &call()))))
    };
    let mut s = Session::open(one.clone(), RUN, &gate, Memory::default())
        .await
        .unwrap();
    for other in [key("other", "s"), key("p", "other")] {
        assert!(matches!(
            s.begin(vec![approve(&one), approve(&other)]).await,
            Err(Refused::OtherSession)
        ));
    }
    let token = take(foreign.decide(&one, RUN, call(), None));
    assert!(matches!(
        s.begin(vec![token]).await,
        Err(Refused::OtherGate)
    ));
    assert!(s.read().is_empty());
}

#[tokio::test]
async fn one_synced_record_matches_the_entire_batch_before_dispatch() {
    fn run(begun: Begun) -> Call {
        assert_eq!(begun.run(), RUN);
        begun.call().clone()
    }
    let gate = Gate::new(Box::new(AskFirst));
    let one = key("p", "s\n");
    let mut s = Session::open(one.clone(), RUN, &gate, Memory::default())
        .await
        .unwrap();
    let calls = [
        call(),
        Call {
            act: Act {
                id: 2,
                ..call().act
            },
            ..call()
        },
    ];
    let tokens = calls
        .iter()
        .map(|c| take(gate.decide(&one, RUN, c.clone(), Some(&Answer::new(&one, RUN, c)))))
        .collect();
    let begun = s.begin(tokens).await.unwrap();
    let entries = s.read();
    assert_eq!(entries.len(), 1);
    let entry: serde_json::Value = serde_json::from_str(&entries[0].0).unwrap();
    assert_eq!(
        entry["session"],
        json!({"product":"app","person":"p","agent":"agent","name":"s\n"})
    );
    assert_eq!(entry["allowed"].as_array().unwrap().len(), 2);
    for (i, c) in calls.iter().enumerate() {
        assert_eq!(
            entry["allowed"][i],
            json!({
                "run": RUN.0, "id":c.act.id, "rev":700, "kind":"outward", "tool":c.tool, "args":c.args, "print":fingerprint(RUN, c)
            })
        );
    }
    assert_eq!(begun.into_iter().map(run).collect::<Vec<_>>(), calls);
}

#[tokio::test]
async fn failed_sync_gives_no_dispatch_token() {
    let gate = Gate::new(Box::new(Anything));
    let mut s = Session::open(key("p", "s"), RUN, &gate, Memory { fail: true })
        .await
        .unwrap();
    let token = take(gate.decide(s.key(), RUN, call(), None));
    assert!(matches!(
        s.begin(vec![token]).await,
        Err(Refused::Store(StoreError::Unsure(_)))
    ));
    assert!(s.read().is_empty());
}

#[tokio::test]
async fn previous_run_answer_must_not_authorize_next_run() {
    let gate = Gate::new(Box::new(AskFirst));
    let k = key("p", "s");
    let yes = Answer::new(&k, RUN, &call());
    let token = take(gate.decide(&k, RUN, call(), Some(&yes)));
    assert_ne!(fingerprint(RUN, &call()), fingerprint(NEXT, &call()));
    assert!(matches!(
        gate.decide(&k, NEXT, call(), Some(&yes)),
        Decision::Ask
    ));
    let mut s = Session::open(k, NEXT, &gate, Memory::default())
        .await
        .unwrap();
    assert!(matches!(s.begin(vec![token]).await, Err(Refused::OtherRun)));
    assert!(s.read().is_empty());
}

#[tokio::test]
async fn fresh_approval_cannot_begin_same_act_twice_even_after_restart() {
    let gate = Gate::new(Box::new(AskFirst));
    let k = key("p", "s");
    let path = std::env::temp_dir().join(format!("psyche-begin-{}.jsonl", std::process::id()));
    std::fs::File::create_new(&path).unwrap();
    let open = |run| Session::open(k.clone(), run, &gate, FileStore::open(&path).unwrap());
    let approve = |run, c: Call| {
        let answer = Answer::new(&k, run, &c);
        take(gate.decide(&k, run, c, Some(&answer)))
    };
    let mut s = open(RUN).await.unwrap();
    assert!(matches!(
        s.begin(vec![approve(RUN, call()), approve(RUN, call())])
            .await,
        Err(Refused::Duplicate)
    ));
    assert!(s.read().is_empty());
    s.begin(vec![approve(RUN, call())]).await.unwrap();
    assert!(matches!(
        s.begin(vec![approve(RUN, call())]).await,
        Err(Refused::Duplicate)
    ));
    drop(s);
    let mut s = open(RUN).await.unwrap();
    assert!(matches!(
        s.begin(vec![approve(RUN, call())]).await,
        Err(Refused::Duplicate)
    ));
    assert_eq!(s.read().len(), 1);
    let mut revised = call();
    revised.act.rev += 1;
    s.begin(vec![approve(RUN, revised)]).await.unwrap();
    drop(s);
    let mut s = open(NEXT).await.unwrap();
    s.begin(vec![approve(NEXT, call())]).await.unwrap();
    assert_eq!(s.read().len(), 3);
    drop(s);
    std::fs::remove_file(path).unwrap();
}

#[tokio::test]
async fn only_an_exact_unfinished_read_can_repeat_once_per_opening() {
    let gate = Gate::new(Box::new(Anything));
    let k = key("p", "s");
    let path = std::env::temp_dir().join(format!("psyche-read-{}.jsonl", std::process::id()));
    std::fs::File::create_new(&path).unwrap();
    let open = || Session::open(k.clone(), RUN, &gate, FileStore::open(&path).unwrap());
    let allow = |c| take(gate.decide(&k, RUN, c, None));
    let mut read = call();
    read.act.kind = Kind::Read;
    let mut child = call();
    child.act.id = 1;
    child.act.kind = Kind::Child;
    let mut s = open().await.unwrap();
    s.begin(vec![allow(read.clone()), allow(child.clone())])
        .await
        .unwrap();
    assert!(matches!(
        s.begin(vec![allow(read.clone())]).await,
        Err(Refused::Duplicate)
    ));
    drop(s);

    for before in 1..=2 {
        let mut s = open().await.unwrap();
        for other in [
            child.clone(),
            call(),
            Call {
                args: "changed".into(),
                ..read.clone()
            },
            Call {
                tool: "changed".into(),
                ..read.clone()
            },
        ] {
            assert!(matches!(
                s.begin(vec![allow(other)]).await,
                Err(Refused::Duplicate)
            ));
        }
        assert!(matches!(
            s.begin(vec![allow(read.clone()), allow(read.clone())])
                .await,
            Err(Refused::Duplicate)
        ));
        assert_eq!(s.read().len(), before);
        let tokens = s.begin(vec![allow(read.clone())]).await.unwrap();
        assert_eq!(tokens[0].call(), &read);
        assert!(matches!(
            s.begin(vec![allow(read.clone())]).await,
            Err(Refused::Duplicate)
        ));
        assert_eq!(s.read().len(), before + 1);
    }
    std::fs::remove_file(path).unwrap();
}

#[tokio::test]
async fn results_prevent_restarting_reads_in_their_run() {
    let gate = Gate::new(Box::new(Anything));
    let k = key("p", "s");
    let path = std::env::temp_dir().join(format!("psyche-results-{}.jsonl", std::process::id()));
    std::fs::File::create_new(&path).unwrap();
    let open = |run| Session::open(k.clone(), run, &gate, FileStore::open(&path).unwrap());
    let read = |id| Call {
        act: Act {
            id,
            rev: 0,
            kind: Kind::Read,
        },
        tool: "read".into(),
        args: "{}".into(),
    };
    let allow = |run, id| take(gate.decide(&k, run, read(id), None));
    let mut s = open(RUN).await.unwrap();
    s.record(Entry::Opened(Box::new(Opening {
        affinity: k.clone(),
        format: Format::Messages,
        model: "m".into(),
        effort: "e".into(),
        thinking: None,
        max_output: 9,
        lane: Lane("l".into()),
        fixed: "f".into(),
        tail: String::new(),
        tools: vec![],
        shape: None,
        grant: ChildGrant {
            tools: vec![],
            folder: "/work".into(),
            limits: Limits {
                turns: 9,
                retries: 1,
                deaths: 2,
                all_deaths: 3,
                ms: 1000,
            },
        },
        parent: None,
    })))
    .await
    .unwrap();
    s.record(Entry::Answer {
        request: 1,
        attempt: 1,
        answer: psyche_types::Answer {
            blocks: ["late", "normal", "loop"]
                .map(|id| Block::Call {
                    item_id: None,
                    id: id.into(),
                    tool: "read".into(),
                    args: Json("{}".into()),
                })
                .into(),
            end: Some(Stop::Calls),
            native_stop: None,
        },
    })
    .await
    .unwrap();
    s.record(Entry::Question {
        why: psyche_types::QuestionWhy::Unknown,
        id: QuestionId(1),
        call_id: "late".into(),
        call: read(0),
    })
    .await
    .unwrap();
    s.begin((0..3).map(|id| allow(RUN, id)).collect())
        .await
        .unwrap();
    drop(s);
    let mut s = open(RUN).await.unwrap();
    assert_eq!(s.proposed(RUN, 0), Some(2));
    assert_eq!(s.proposed(RUN, 2), Some(2));
    assert_eq!(s.proposed(NEXT, 0), None);
    assert!(matches!(
        s.items().unwrap()[2].event,
        Entry::Question {
            why: psyche_types::QuestionWhy::Unknown,
            ..
        }
    ));
    let result = |id: &str| Entry::ToolResult {
        id: id.into(),
        text: String::new(),
        how: How::Done,
        view: 0..0,
    };
    s.record(result("normal")).await.unwrap();
    assert!(matches!(
        s.begin(vec![allow(RUN, 1)]).await,
        Err(Refused::Duplicate)
    ));
    s.record(Entry::QuestionClosed {
        id: QuestionId(1),
        yes: true,
    })
    .await
    .unwrap();
    assert!(matches!(
        s.record(result("late")).await.unwrap().event,
        Entry::LateTool { .. }
    ));
    s.record(Entry::Loop(Event::Result { id: 2 }))
        .await
        .unwrap();
    for id in [0, 2] {
        assert!(matches!(
            s.begin(vec![allow(RUN, id)]).await,
            Err(Refused::Duplicate)
        ));
    }
    drop(s);
    let mut s = open(RUN).await.unwrap();
    for id in 0..3 {
        assert!(matches!(
            s.begin(vec![allow(RUN, id)]).await,
            Err(Refused::Duplicate)
        ));
    }
    drop(s);
    for _ in 0..2 {
        let mut s = open(NEXT).await.unwrap();
        s.begin((0..3).map(|id| allow(NEXT, id)).collect())
            .await
            .unwrap();
    }
    std::fs::remove_file(path).unwrap();
}

#[tokio::test]
async fn notes_mask_recognized_and_configured_values_before_recording() {
    let gate = Gate::new(Box::new(Anything));
    let mut s = Session::open(key("p", "s"), RUN, &gate, Memory::default())
        .await
        .unwrap()
        .with_hidden(vec!["hidden phrase".into()]);
    s.note("visible hidden phrase\nPASSWORD=\"hunter2\"")
        .await
        .unwrap();
    let note: serde_json::Value = serde_json::from_str(&s.read()[0].0).unwrap();
    let mask = psyche_masking::SECRET;
    assert_eq!(note["note"], format!("visible {mask}\nPASSWORD=\"{mask}\""));
}

#[tokio::test]
async fn enter_run_checks_key_gate_and_failed_state_without_reopening() {
    let gate = Gate::new(Box::new(Anything));
    let other_gate = Gate::new(Box::new(Anything));
    let k = key("p", "s");
    let other_owner = SessionKey {
        owner: Owner::new("app", "other", "agent").unwrap(),
        name: "s".into(),
    };
    let other_name = key("p", "other");
    let mut s = Session::open(k.clone(), RUN, &gate, Memory::default())
        .await
        .unwrap();

    assert_eq!(
        s.enter_run(&other_owner, NEXT, &gate),
        Err(StoreError::Taken)
    );
    assert_eq!(
        s.enter_run(&other_name, NEXT, &gate),
        Err(StoreError::Taken)
    );
    assert_eq!(s.enter_run(&k, NEXT, &other_gate), Err(StoreError::Taken));
    assert_eq!(s.run(), RUN);

    s.enter_run(&k, NEXT, &gate).unwrap();
    assert_eq!(s.run(), NEXT);

    let old_token = take(gate.decide(&k, RUN, call(), None));
    assert!(matches!(
        s.begin(vec![old_token]).await,
        Err(Refused::OtherRun)
    ));
    let new_token = take(gate.decide(&k, NEXT, call(), None));
    s.begin(vec![new_token]).await.unwrap();

    let mut failed = Session::open(k.clone(), RUN, &gate, Memory { fail: true })
        .await
        .unwrap();
    assert!(matches!(
        failed.note("boom").await,
        Err(StoreError::Unsure(_))
    ));
    assert!(matches!(
        failed.enter_run(&k, NEXT, &gate),
        Err(StoreError::Unsure(_))
    ));
    assert_eq!(failed.run(), RUN);
}

#[test]
fn a_file_or_stale_draft_cannot_approve_a_personal_delivery() {
    struct Delivery;
    impl Rules for Delivery {
        fn may(&self, _: &SessionKey, _: &Call, _: bool) -> Option<bool> {
            Some(true)
        }
        fn in_persons_name(&self, _: &SessionKey, call: &Call) -> bool {
            call.tool == "deliver"
        }
    }
    let gate = Gate::new(Box::new(Delivery));
    let who = key("p", "s");
    let draft = json!({
        "recipient": "printer", "body": "Print 10", "attachment": "plan-v1", "amount": 25
    });
    let send = Call {
        tool: "deliver".into(),
        args: draft.to_string(),
        ..call()
    };
    let file = Call {
        tool: "write".into(),
        ..send.clone()
    };
    let file_approval = Answer::new(&who, RUN, &file);
    let approved = Answer::new(&who, RUN, &send);
    let ask = |call, answer| {
        assert!(matches!(
            gate.decide(&who, RUN, call, answer),
            Decision::Ask
        ));
    };
    ask(send.clone(), None);
    ask(send.clone(), Some(&file_approval));
    for (field, value) in [
        ("recipient", json!("venue")),
        ("body", json!("Print 20")),
        ("attachment", json!("plan-v2")),
        ("amount", json!(50)),
    ] {
        let mut changed = draft.clone();
        changed[field] = value;
        ask(
            Call {
                args: changed.to_string(),
                ..send.clone()
            },
            Some(&approved),
        );
    }
    take(gate.decide(&who, RUN, send, Some(&approved)));
}

#[test]
fn a_resume_grant_can_expire_between_delegation_and_release() {
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
    struct Renew(std::sync::Arc<AtomicBool>);
    impl Rules for Renew {
        fn may(&self, _: &SessionKey, _: &Call, _: bool) -> Option<bool> {
            Some(true)
        }
        fn may_resume(&self, _: &SessionKey, _: &Call) -> bool {
            self.0.load(SeqCst)
        }
    }
    let active = std::sync::Arc::new(AtomicBool::new(true));
    let gate = Gate::new(Box::new(Renew(active.clone())));
    let parent = key("p", "parent");
    let child = key("p", "child");
    let token = take(gate.resume_child(&parent, &child, RUN, call()));
    let check = gate.recheck(&token, Some(&parent));
    assert!(check(Some(&call())));
    active.store(false, SeqCst);
    assert!(!check(Some(&call())));
    assert!(matches!(
        gate.resume_child(&parent, &child, RUN, call()),
        Decision::Denied
    ));
}
