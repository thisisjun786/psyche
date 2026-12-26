// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use psyche_outlets::{
    BoxFuture,
    store::{Opened, StoreError, Writer},
};
use psyche_permission::{Allowed, Answer, Decision, Gate, Rules, fingerprint};
use psyche_record::{Begun, FileStore, Refused, Session, Store};
use psyche_types::Json;
use psyche_types::{Act, Call, Kind, Owner, RunId, SessionKey};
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
