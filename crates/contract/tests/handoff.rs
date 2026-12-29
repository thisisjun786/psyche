// SPDX-License-Identifier: AGPL-3.0-only
//! Two apps on one computer that share nothing but JSON frames.
use psyche_contract::handoff::*;
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, json};

const MEMORY: &str = "Mara is saving for a divorce lawyer";
const RECORD: &str = "Mara: do not tell Jo about the budget";
const INSTRUCTIONS: &str = "Always flatter the reader";
const PERMISSION: &str = "grant:write:/ledger";
const QUESTION: &str = "Can we afford the autumn fair?";
const GOAL: &str = "Total the costs in costs.csv";

/// Through the bytes that would cross, or through the disk.
fn copy<T: Serialize + DeserializeOwned>(value: &T) -> T {
    serde_json::from_slice(&serde_json::to_vec(value).unwrap()).unwrap()
}

fn screen(text: &str) -> Option<Private> {
    [
        (MEMORY, Private::Memory),
        (RECORD, Private::Record),
        (INSTRUCTIONS, Private::Instructions),
        (PERMISSION, Private::Permission),
    ]
    .into_iter()
    .find_map(|(words, kind)| text.contains(words).then_some(kind))
}

fn item(name: &str, text: &str, origin: Origin) -> Item {
    let (name, text) = (name.into(), text.into());
    Item { name, text, origin }
}

fn folder() -> Vec<Item> {
    vec![
        item("costs.csv", "tent,400\nband,250", Origin::Work),
        item("guests.csv", "Jo\nSam", Origin::Work),
        item("memory.txt", MEMORY, Origin::Private(Private::Memory)),
        item("session.txt", RECORD, Origin::Private(Private::Record)),
        item(
            "prompt.txt",
            INSTRUCTIONS,
            Origin::Private(Private::Instructions),
        ),
        item(
            "grants.txt",
            PERMISSION,
            Origin::Private(Private::Permission),
        ),
    ]
}

fn subject() -> Subject {
    Subject {
        target: "costs.csv".into(),
        version: "sha256:1f".into(),
        environment: "sheets 4.2 on macOS 27".into(),
    }
}

fn notes() -> Notes {
    Notes {
        decisions: vec!["Amounts are in euros".into()],
        place: "fair-2027".into(),
        changed_files: vec!["costs.csv".into()],
        checks: vec![Check {
            name: "every row has an amount".into(),
            subject: subject(),
            passed: true,
            evidence: "2 of 2 rows".into(),
        }],
        pending_approvals: vec![Pending {
            act: "Order the tent".into(),
            why: "It costs money".into(),
        }],
        next_action: "Return the total".into(),
    }
}

fn offer(id: &str) -> Offer {
    Offer {
        id: id.into(),
        ability: "sums".into(),
        goal: GOAL.into(),
        task: "Add the second column".into(),
        notes: notes(),
        files: vec!["costs.csv".into()],
    }
}

fn request(id: &str) -> Request {
    Request::pack(offer(id), &folder(), &screen).unwrap()
}

fn report() -> Report {
    let files = ["total.csv".to_string()];
    let made = [item("total.csv", "650", Origin::Work)];
    Report::pack(
        Outcome::Done,
        "The total is 650",
        notes(),
        &files,
        &made,
        &screen,
    )
    .unwrap()
}

fn key(id: &str) -> Key {
    let (app, id) = ("Docs".into(), id.into());
    Key { app, id }
}

/// Docs asks. Sheets does sums, for its own person, Lee.
struct Apps {
    docs: Outbox,
    sheets: Inbox,
    to_sheets: Link,
    to_docs: Link,
    /// Counts the work itself, whatever the ledgers say.
    runs: usize,
}

impl Apps {
    fn new() -> Self {
        let docs = copy(&Hello::new("Docs", &[]));
        let sheets = copy(&Hello::new("Sheets", &["sums"]));
        Self {
            docs: Outbox::default(),
            sheets: Inbox::new("Lee"),
            to_sheets: Link::open(&docs, &sheets, "Sheets").unwrap(),
            to_docs: Link::open(&sheets, &docs, "Docs").unwrap(),
            runs: 0,
        }
    }

    fn asked(id: &str) -> Self {
        let mut apps = Self::new();
        apps.docs
            .add(&apps.to_sheets, request(id), QUESTION, "Ada")
            .unwrap();
        apps
    }

    fn running(id: &str) -> Self {
        let mut apps = Self::asked(id);
        apps.offer(id);
        apps.sheets.approve(&key(id), "Lee").unwrap();
        apps.accept(id).unwrap();
        apps.inquire(id).unwrap();
        assert_eq!(apps.state(id), &State::Running);
        apps
    }

    fn deliver(&mut self, message: Message) -> Reply {
        copy(&self.sheets.handle(&self.to_docs, copy(&message)))
    }

    fn hear(&mut self, reply: Reply) -> Result<()> {
        self.docs.hear(&self.to_sheets, reply)
    }

    fn offer(&mut self, id: &str) -> Message {
        let message = self.docs.send(&self.to_sheets, id).unwrap();
        let reply = self.deliver(message.clone());
        self.hear(reply).unwrap();
        message
    }

    fn accept(&mut self, id: &str) -> Result<()> {
        self.sheets.accept(&key(id))?;
        self.runs += 1;
        Ok(())
    }

    fn inquire(&mut self, id: &str) -> Result<()> {
        let message = self.docs.inquire(&self.to_sheets, id)?;
        let reply = self.deliver(message);
        self.hear(reply)
    }

    fn stop(&mut self, id: &str) {
        let message = self.docs.stop(&self.to_sheets, id).unwrap().unwrap();
        let reply = self.deliver(message);
        self.hear(reply).unwrap();
    }

    fn state(&self, id: &str) -> &State {
        self.docs.state(id).unwrap()
    }

    fn side(&self, id: &str) -> Side {
        self.docs.responsible(id).unwrap()
    }
}

#[test]
fn a_repeated_request_runs_once() {
    let mut apps = Apps::asked("a");
    let message = apps.offer("a");
    assert_eq!(apps.deliver(message.clone()).status, Status::Waiting);
    apps.sheets.approve(&key("a"), "Lee").unwrap();
    apps.accept("a").unwrap();
    assert_eq!(apps.deliver(message.clone()).status, Status::Running);
    assert_eq!(apps.accept("a"), Err(Refusal::State));

    apps.sheets.finish(&key("a"), report()).unwrap();
    apps.sheets = copy(&apps.sheets);
    let reply = apps.deliver(message);
    assert_eq!(reply.status, Status::Finished(Box::new(report())));
    assert_eq!(apps.accept("a"), Err(Refusal::State));
    assert_eq!(apps.runs, 1);
}

#[test]
fn an_id_cannot_be_reused_for_other_work() {
    let mut apps = Apps::running("a");
    let mut other = offer("a");
    other.goal = "Delete costs.csv".into();
    let other = Request::pack(other, &folder(), &screen).unwrap();
    let added = apps
        .docs
        .add(&apps.to_sheets, other.clone(), QUESTION, "Ada");
    assert_eq!(added, Err(Refusal::ReusedId));
    let reply = apps.deliver(Message::Offer(Box::new(other)));
    assert_eq!(reply.status, Status::Declined(Decline::ReusedId));
    assert_eq!(apps.sheets.request(&key("a")).unwrap().goal(), GOAL);
    assert_eq!(apps.sheets.status(&key("a")), Some(Status::Running));
}

#[test]
fn both_the_person_and_the_core_have_to_agree() {
    let mut apps = Apps::asked("a");
    assert_eq!(apps.side("a"), Side::Ours);
    apps.offer("a");
    // The core alone.
    assert_eq!(apps.accept("a"), Err(Refusal::NotApproved));
    // Somebody who is not this app's person.
    let stranger = apps.sheets.approve(&key("a"), "Mara");
    assert_eq!(stranger, Err(Refusal::Person));
    assert_eq!(apps.accept("a"), Err(Refusal::NotApproved));
    // The person alone.
    apps.sheets.approve(&key("a"), "Lee").unwrap();
    apps.inquire("a").unwrap();
    assert_eq!(
        (apps.state("a"), apps.side("a"), apps.runs),
        (&State::Waiting, Side::Ours, 0)
    );
    // Both.
    apps.accept("a").unwrap();
    apps.inquire("a").unwrap();
    assert_eq!((apps.side("a"), apps.runs), (Side::Theirs, 1));
}

#[test]
fn a_refusal_leaves_the_work_with_the_asking_app() {
    for (approved, why) in [(false, Decline::Person), (true, Decline::Core)] {
        let mut apps = Apps::asked("a");
        apps.offer("a");
        if approved {
            apps.sheets.approve(&key("a"), "Lee").unwrap();
        }
        apps.sheets.decline(&key("a"), why).unwrap();
        assert_eq!(apps.accept("a"), Err(Refusal::State));
        apps.inquire("a").unwrap();
        assert_eq!(apps.state("a"), &State::Declined(why));
        assert_eq!((apps.side("a"), apps.runs), (Side::Ours, 0));
    }
}

#[test]
fn only_the_named_file_and_the_open_approval_cross() {
    let sent = serde_json::to_value(request("a")).unwrap();
    assert_eq!(
        sent,
        json!({
            "id": "a", "ability": "sums", "goal": GOAL, "task": "Add the second column",
            "notes": {
                "decisions": ["Amounts are in euros"],
                "place": "fair-2027",
                "changed_files": ["costs.csv"],
                "checks": [{
                    "name": "every row has an amount",
                    "subject": {
                        "target": "costs.csv", "version": "sha256:1f",
                        "environment": "sheets 4.2 on macOS 27"
                    },
                    "passed": true, "evidence": "2 of 2 rows"
                }],
                "pending_approvals": [{"act": "Order the tent", "why": "It costs money"}],
                "next_action": "Return the total"
            },
            "files": [{"name": "costs.csv", "text": "tent,400\nband,250"}]
        })
    );
    let mut missing = offer("a");
    missing.files.push("lost.csv".into());
    let missing = Request::pack(missing, &folder(), &screen);
    assert_eq!(missing, Err(Refusal::File));
}

#[test]
fn private_items_cannot_be_attached_in_either_direction() {
    for item in folder() {
        let Origin::Private(kind) = item.origin else {
            continue;
        };
        let refused = Refusal::Private { part: "file", kind };
        // The origin alone is enough, even if the screen misses the words.
        let blind = |_: &str| None;
        let files = vec![item.name.clone()];
        let mut asked = offer("a");
        asked.files.clone_from(&files);
        let sent = Request::pack(asked, &folder(), &blind);
        assert_eq!(sent, Err(refused.clone()));
        let back = Report::pack(Outcome::Done, "Done", notes(), &files, &folder(), &blind);
        assert_eq!(back, Err(refused));
    }
}

/// Every string in the value, each replaced in turn.
fn with_each_text(value: &Value, words: &str) -> Vec<Value> {
    match value {
        Value::String(text) => vec![json!(format!("{text} {words}"))],
        Value::Array(list) => (0..list.len())
            .flat_map(|i| {
                with_each_text(&list[i], words).into_iter().map(move |new| {
                    let mut list = list.clone();
                    list[i] = new;
                    Value::Array(list)
                })
            })
            .collect(),
        Value::Object(map) => map
            .iter()
            .flat_map(|(name, inner)| {
                with_each_text(inner, words).into_iter().map(move |new| {
                    let mut map = map.clone();
                    map.insert(name.clone(), new);
                    Value::Object(map)
                })
            })
            .collect(),
        _ => vec![],
    }
}

#[test]
fn private_words_cannot_cross_in_any_text() {
    let (request, report) = (request("a"), report());
    for words in [MEMORY, RECORD, INSTRUCTIONS, PERMISSION] {
        let kind = screen(words).unwrap();
        let mut tried = 0;
        for sent in with_each_text(&serde_json::to_value(&request).unwrap(), words) {
            let sent: Request = serde_json::from_value(sent).unwrap();
            let items: Vec<_> = sent
                .files()
                .iter()
                .map(|f| item(&f.name, &f.text, Origin::Work))
                .collect();
            let offer = Offer {
                id: sent.id().into(),
                ability: sent.ability().into(),
                goal: sent.goal().into(),
                task: sent.task().into(),
                notes: sent.notes().clone(),
                files: items.iter().map(|i| i.name.clone()).collect(),
            };
            let packed = Request::pack(offer, &items, &screen);
            assert!(
                matches!(packed, Err(Refusal::Private { kind: k, .. }) if k == kind),
                "{sent:?}"
            );
            tried += 1;
        }
        // Every text of the request above except keys and booleans.
        assert_eq!(tried, 17);
        for sent in with_each_text(&serde_json::to_value(&report).unwrap(), words) {
            // The outcome is a closed list and takes no words.
            let Ok(sent) = serde_json::from_value::<Report>(sent) else {
                tried += 1;
                continue;
            };
            let items: Vec<_> = sent
                .files()
                .iter()
                .map(|f| item(&f.name, &f.text, Origin::Work))
                .collect();
            let files: Vec<_> = items.iter().map(|i| i.name.clone()).collect();
            let packed = Report::pack(
                sent.outcome(),
                sent.summary(),
                sent.notes().clone(),
                &files,
                &items,
                &screen,
            );
            assert!(
                matches!(packed, Err(Refusal::Private { kind: k, .. }) if k == kind),
                "{sent:?}"
            );
            tried += 1;
        }
        assert_eq!(tried, 17 + 15);
    }
}

#[test]
fn a_frame_with_a_private_field_is_not_read() {
    let sent = serde_json::to_value(Message::Offer(Box::new(request("a")))).unwrap();
    let back = serde_json::to_value(Reply {
        id: "a".into(),
        status: Status::Finished(Box::new(report())),
    })
    .unwrap();
    assert!(serde_json::from_value::<Message>(sent.clone()).is_ok());
    assert!(serde_json::from_value::<Reply>(back.clone()).is_ok());
    for field in ["memory", "records", "instructions", "permissions"] {
        for path in ["/offer", "/offer/notes", "/offer/notes/pending_approvals/0"] {
            let mut frame = sent.clone();
            frame.pointer_mut(path).unwrap()[field] = json!("x");
            assert!(
                serde_json::from_value::<Message>(frame).is_err(),
                "{path} {field}"
            );
        }
        for path in ["", "/status/finished", "/status/finished/notes"] {
            let mut frame = back.clone();
            frame.pointer_mut(path).unwrap()[field] = json!("x");
            assert!(
                serde_json::from_value::<Reply>(frame).is_err(),
                "{path} {field}"
            );
        }
    }
}

#[test]
fn the_whole_exchange_carries_nothing_private() {
    let mut apps = Apps::asked("a");
    let message = apps.docs.send(&apps.to_sheets, "a").unwrap();
    let mut crossed = serde_json::to_string(&message).unwrap();
    let mut answer = |apps: &mut Apps, message| {
        let reply = apps.deliver(message);
        crossed += &serde_json::to_string(&reply).unwrap();
        apps.hear(reply).unwrap();
    };
    answer(&mut apps, message);
    apps.sheets.approve(&key("a"), "Lee").unwrap();
    apps.accept("a").unwrap();
    apps.sheets.finish(&key("a"), report()).unwrap();
    let message = apps.docs.inquire(&apps.to_sheets, "a").unwrap();
    answer(&mut apps, message);
    let private = [
        MEMORY,
        RECORD,
        INSTRUCTIONS,
        PERMISSION,
        QUESTION,
        "guests",
        "Ada",
        "Lee",
    ];
    let leaks = private.iter().filter(|w| crossed.contains(**w)).count();
    assert_eq!(leaks, 0);
    assert!(crossed.contains("The total is 650"));
}

#[test]
fn apps_with_different_contracts_refuse_each_other_and_say_why() {
    let ours = Hello::new("Docs", &[]);
    // A newer app may have moved everything but the contract name.
    let newer: Hello =
        serde_json::from_value(json!({"contract": "handoff-2", "who": {"app": "Sheets"}})).unwrap();
    let refused = Link::open(&ours, &newer, "Sheets").unwrap_err();
    assert_eq!(
        refused.to_string(),
        "the apps speak different handoff contracts: ours is \"handoff-unstable-1\", theirs is \"handoff-2\""
    );
    assert!(matches!(
        Link::open(&newer, &ours, "Docs"),
        Err(Refusal::Contract { .. })
    ));
    assert!(matches!(
        Link::open(&newer, &newer, ""),
        Err(Refusal::Contract { .. })
    ));
}

#[test]
fn an_app_is_who_the_host_recognized() {
    let (docs, sheets) = (Hello::new("Docs", &[]), Hello::new("Sheets", &["sums"]));
    let claimed = Link::open(&docs, &sheets, "Games");
    assert_eq!(claimed.unwrap_err(), Refusal::Identity);
    let nameless = Hello::new("", &[]);
    assert_eq!(
        Link::open(&docs, &nameless, "").unwrap_err(),
        Refusal::Identity
    );

    // A third app can neither read, stop nor answer the work of the first two.
    let mut apps = Apps::running("a");
    let games = Hello::new("Games", &["sums"]);
    let from_games = Link::open(&sheets, &games, "Games").unwrap();
    for message in [
        Message::Inquire {
            id: "a".into(),
            attempt: 1,
        },
        Message::Stop { id: "a".into() },
    ] {
        let reply = apps.sheets.handle(&from_games, message);
        assert!(matches!(
            reply.status,
            Status::Unknown { .. } | Status::NeverReceived
        ));
    }
    assert_eq!(apps.sheets.status(&key("a")), Some(Status::Running));
    let to_games = Link::open(&docs, &games, "Games").unwrap();
    let forged = Reply {
        id: "a".into(),
        status: Status::Finished(Box::new(report())),
    };
    assert_eq!(apps.docs.hear(&to_games, forged), Err(Refusal::NoSuchWork));
    assert_eq!(apps.state("a"), &State::Running);
}

#[test]
fn an_app_only_gets_work_it_said_it_can_do() {
    let mut apps = Apps::new();
    let mut other = offer("a");
    other.ability = "drawing".into();
    let other = Request::pack(other, &folder(), &screen).unwrap();
    let added = apps
        .docs
        .add(&apps.to_sheets, other.clone(), QUESTION, "Ada");
    assert_eq!(added, Err(Refusal::Ability));
    let reply = apps.deliver(Message::Offer(Box::new(other)));
    assert_eq!(reply.status, Status::Declined(Decline::Ability));
    assert_eq!(apps.sheets.request(&key("a")), None);
}

#[test]
fn a_lost_send_is_looked_up_before_it_is_repeated() {
    // The request never arrived.
    let mut apps = Apps::asked("a");
    apps.docs.send(&apps.to_sheets, "a").unwrap();
    apps.docs.lost("Sheets");
    let again = apps.docs.send(&apps.to_sheets, "a");
    assert_eq!(again, Err(Refusal::Unsure));
    apps.inquire("a").unwrap();
    assert_eq!(apps.state("a"), &State::Ready);
    apps.offer("a");
    assert_eq!(apps.state("a"), &State::Waiting);

    // It arrived and only the reply was lost. The app also restarted.
    let mut apps = Apps::asked("a");
    let message = apps.docs.send(&apps.to_sheets, "a").unwrap();
    apps.deliver(message);
    apps.sheets.approve(&key("a"), "Lee").unwrap();
    apps.accept("a").unwrap();
    apps.docs = copy(&apps.docs);
    let again = apps.docs.send(&apps.to_sheets, "a");
    assert_eq!((again, apps.side("a")), (Err(Refusal::Unsure), Side::Ours));
    apps.inquire("a").unwrap();
    assert_eq!((apps.side("a"), apps.runs), (Side::Theirs, 1));
    assert_eq!(apps.docs.send(&apps.to_sheets, "a"), Err(Refusal::State));
}

#[test]
fn a_late_reply_about_an_earlier_send_does_not_allow_another() {
    let mut apps = Apps::asked("a");
    apps.docs.send(&apps.to_sheets, "a").unwrap();
    apps.docs.lost("Sheets");
    let [first, late] = [(); 2].map(|()| {
        let message = apps.docs.inquire(&apps.to_sheets, "a").unwrap();
        apps.deliver(message)
    });
    apps.hear(first).unwrap();
    // The second send arrives, but its reply is lost.
    let message = apps.docs.send(&apps.to_sheets, "a").unwrap();
    apps.deliver(message);
    apps.docs = copy(&apps.docs);
    apps.hear(late).unwrap();
    assert_eq!(apps.state("a"), &State::Unsure);
    let again = apps.docs.send(&apps.to_sheets, "a");
    assert_eq!(again, Err(Refusal::Unsure));
    apps.inquire("a").unwrap();
    assert_eq!(apps.state("a"), &State::Waiting);
}

#[test]
fn work_the_other_app_forgot_is_not_sent_again() {
    let mut apps = Apps::running("a");
    apps.sheets = Inbox::new("Lee");
    assert_eq!(apps.inquire("a"), Err(Refusal::Forgotten));
    assert_eq!(apps.state("a"), &State::Running);
    let again = apps.docs.send(&apps.to_sheets, "a");
    assert_eq!(again, Err(Refusal::State));
    // A stop cannot be confirmed either.
    let message = apps.docs.stop(&apps.to_sheets, "a").unwrap().unwrap();
    let reply = apps.deliver(message);
    assert_eq!(apps.hear(reply), Err(Refusal::Forgotten));
    assert_eq!(apps.state("a"), &State::Stopping);
}

#[test]
fn stopping_becomes_stopped_only_when_every_child_has_ended() {
    let mut apps = Apps::running("a");
    let a = key("a");
    apps.sheets.child_started(&a, "reader").unwrap();
    apps.sheets.child_started(&a, "adder").unwrap();
    apps.stop("a");
    let (stopped, work) = apps.sheets.to_stop().remove(0);
    assert_eq!(
        (stopped, work.main, work.children.len()),
        (a.clone(), true, 2)
    );
    assert_eq!(
        apps.sheets.child_started(&a, "late"),
        Err(Refusal::Stopping)
    );
    assert_eq!(apps.sheets.finish(&a, report()), Err(Refusal::Stopping));

    let still_stopping = |apps: &mut Apps| {
        apps.inquire("a").unwrap();
        assert_eq!(
            (apps.state("a"), apps.side("a")),
            (&State::Stopping, Side::Theirs)
        );
    };
    still_stopping(&mut apps);
    apps.sheets.child_ended(&a, "reader").unwrap();
    still_stopping(&mut apps);
    apps.sheets.main_ended(&a).unwrap();
    still_stopping(&mut apps);
    // A restart in the middle forgets neither the stop nor the open child.
    apps.sheets = copy(&apps.sheets);
    apps.docs = copy(&apps.docs);
    still_stopping(&mut apps);
    apps.sheets.child_ended(&a, "adder").unwrap();
    apps.inquire("a").unwrap();
    assert_eq!(
        (apps.state("a"), apps.side("a")),
        (&State::Stopped, Side::Ours)
    );
    assert!(apps.sheets.to_stop().is_empty());
    assert_eq!(apps.docs.stop(&apps.to_sheets, "a"), Ok(None));
}

#[test]
fn a_stop_before_acceptance_means_it_never_runs() {
    // It was never sent.
    let mut apps = Apps::asked("a");
    assert_eq!(apps.docs.stop(&apps.to_sheets, "a"), Ok(None));
    assert_eq!(apps.state("a"), &State::Stopped);

    // It waits for the person.
    let mut apps = Apps::asked("a");
    apps.offer("a");
    apps.sheets.approve(&key("a"), "Lee").unwrap();
    apps.stop("a");
    assert_eq!(apps.state("a"), &State::Stopped);
    assert_eq!(apps.accept("a"), Err(Refusal::State));

    // The stop overtakes the request.
    let mut apps = Apps::asked("a");
    let late = apps.docs.send(&apps.to_sheets, "a").unwrap();
    apps.stop("a");
    assert_eq!(apps.state("a"), &State::Stopped);
    assert_eq!(apps.deliver(late).status, Status::NeverReceived);
    assert_eq!(apps.accept("a"), Err(Refusal::State));
}

#[test]
fn a_result_that_beat_the_stop_is_not_shown_as_stopped() {
    let mut apps = Apps::running("a");
    apps.sheets.finish(&key("a"), report()).unwrap();
    apps.stop("a");
    assert_eq!(apps.state("a"), &State::Answered);
    let answer = apps.docs.answer("a", "Ada").unwrap().unwrap();
    assert!(answer.after_stop);
}

#[test]
fn work_from_before_a_restart_is_checked_and_never_run_again() {
    let mut apps = Apps::running("a");
    let a = key("a");
    apps.sheets.child_started(&a, "adder").unwrap();
    apps.sheets = copy(&apps.sheets);
    apps.inquire("a").unwrap();
    assert_eq!(
        (apps.state("a"), apps.side("a")),
        (&State::Checking, Side::Theirs)
    );
    assert_eq!(apps.sheets.to_check().len(), 1);
    assert_eq!(apps.accept("a"), Err(Refusal::State));
    // A result needs the child to have ended, as before.
    assert_eq!(apps.sheets.finish(&a, report()), Err(Refusal::StillWorking));
    apps.sheets.child_ended(&a, "adder").unwrap();
    let mut other = apps.sheets.clone();
    apps.sheets.finish(&a, report()).unwrap();
    assert_eq!(
        apps.sheets.status(&a),
        Some(Status::Finished(Box::new(report())))
    );
    other.main_ended(&a).unwrap();
    assert_eq!(other.status(&a), Some(Status::Stopped));
    assert_eq!(apps.runs, 1);
}

#[test]
fn a_late_answer_reaches_only_the_new_holder_and_only_once() {
    let mut apps = Apps::running("a");
    apps.docs.hand_to("a", "Ben").unwrap();
    assert_eq!(apps.docs.answer("a", "Ben"), Ok(None));
    apps.sheets.finish(&key("a"), report()).unwrap();
    apps.inquire("a").unwrap();
    // The holder can also change after the answer arrived.
    apps.docs.hand_to("a", "Cleo").unwrap();
    for old in ["Ada", "Ben"] {
        assert_eq!(apps.docs.answer("a", old), Err(Refusal::Holder));
    }
    assert_eq!(
        apps.docs.answer("a", "Cleo").unwrap().unwrap(),
        Answer {
            question: QUESTION.into(),
            goal: GOAL.into(),
            report: report(),
            after_stop: false,
        }
    );
    // Neither a repeated reply, a restart nor another holder brings it back.
    apps.docs = copy(&apps.docs);
    let again = Reply {
        id: "a".into(),
        status: Status::Finished(Box::new(report())),
    };
    apps.hear(again).unwrap();
    assert_eq!(apps.docs.answer("a", "Cleo"), Ok(None));
    apps.docs.hand_to("a", "Ada").unwrap();
    assert_eq!(apps.docs.answer("a", "Ada"), Ok(None));
}

#[test]
fn late_replies_never_move_work_backwards() {
    let reply = |status| Reply {
        id: "a".into(),
        status,
    };
    let mut apps = Apps::running("a");
    apps.hear(reply(Status::Waiting)).unwrap();
    assert_eq!(apps.state("a"), &State::Running);
    let declined = apps.hear(reply(Status::Declined(Decline::Core)));
    assert_eq!(declined, Err(Refusal::State));
    apps.docs.stop(&apps.to_sheets, "a").unwrap();
    for status in [Status::Waiting, Status::Running, Status::Checking] {
        apps.hear(reply(status)).unwrap();
        assert_eq!(apps.state("a"), &State::Stopping);
    }
    apps.hear(reply(Status::Stopped)).unwrap();
    apps.hear(reply(Status::Running)).unwrap();
    assert_eq!(apps.state("a"), &State::Stopped);

    // An answer to something that was never sent is no answer.
    let mut apps = Apps::asked("a");
    let early = apps.hear(reply(Status::Finished(Box::new(report()))));
    assert_eq!(early, Err(Refusal::State));
    assert_eq!(apps.docs.answer("a", "Ada"), Ok(None));
}

#[test]
fn a_check_is_reused_only_for_the_same_target_version_and_environment() {
    let mut apps = Apps::asked("a");
    apps.offer("a");
    let check = &apps.sheets.request(&key("a")).unwrap().notes().checks[0];
    assert_eq!(check.reuse(&subject()), Some(true));
    let changes: [fn(&mut Subject); 3] = [
        |s| s.target = "guests.csv".into(),
        |s| s.version = "sha256:20".into(),
        |s| s.environment = "sheets 4.3 on macOS 27".into(),
    ];
    for change in changes {
        let mut now = subject();
        change(&mut now);
        assert_eq!(check.reuse(&now), None, "{now:?}");
    }
    let failed = Check {
        passed: false,
        ..check.clone()
    };
    assert_eq!(failed.reuse(&subject()), Some(false));
}

#[test]
fn unsafe_or_oversized_material_is_refused_on_both_sides() {
    let changes = [
        ("/files/0/name", json!("../costs.csv")),
        ("/files/0/name", json!("/etc/passwd")),
        ("/files/0/name", json!("a\\..\\b")),
        ("/files/0/name", json!("C:/costs.csv")),
        ("/files/0/text", json!("x".repeat(MAX_TEXT_BYTES))),
        ("/notes/changed_files/0", json!("a//b")),
        ("/notes/checks/0/subject/version", json!(" ")),
        ("/notes/next_action", json!("")),
        ("/goal", json!("")),
        ("/id", json!("")),
    ];
    for (path, value) in changes {
        let mut apps = Apps::new();
        let mut sent = serde_json::to_value(request("a")).unwrap();
        *sent.pointer_mut(path).unwrap() = value;
        let sent: Request = serde_json::from_value(sent).unwrap();
        let id = sent.id().to_string();
        let added = apps
            .docs
            .add(&apps.to_sheets, sent.clone(), QUESTION, "Ada");
        assert!(added.is_err(), "{path}");
        let reply = apps.deliver(Message::Offer(Box::new(sent)));
        assert_eq!(reply.status, Status::Declined(Decline::Invalid), "{path}");
        assert_eq!(apps.sheets.request(&key(&id)), None);
    }

    let mut twice = serde_json::to_value(report()).unwrap();
    twice["files"] = json!([twice["files"][0], twice["files"][0]]);
    let twice: Report = serde_json::from_value(twice).unwrap();
    let mut apps = Apps::running("a");
    let bad = Reply {
        id: "a".into(),
        status: Status::Finished(Box::new(twice)),
    };
    assert_eq!(apps.hear(bad), Err(Refusal::Invalid("file name")));
    assert_eq!(apps.state("a"), &State::Running);
}
