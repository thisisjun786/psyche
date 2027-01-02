// SPDX-License-Identifier: AGPL-3.0-only
//! A direct question goes straight to the writing model with everything that
//! applies to it. The dedicated judge decides only about speaking first.
use super::*;
use std::{
    fs,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};

pub const FACT: &str = "Lengths go in centimetres";
const CONTACTS: &str = r#"{"cap":1,"window_ms":3600000,"first_gap_ms":1,"check_ins":true}"#;

pub fn ruling(request: &[u8], send: bool) -> String {
    let request: Value = serde_json::from_slice(request).unwrap();
    let questions = request["questions"].as_object().unwrap();
    let yes = if send { 0.95 } else { 0.05 };
    let answers: serde_json::Map<_, _> = questions
        .iter()
        .map(|(name, question)| {
            let answer = if question["type"] == "noul" {
                json!({"type":"noul","noul":yes})
            } else {
                // Options keep the order they were sent in.
                let options = question["criteria"].as_object().unwrap().keys();
                let shares: serde_json::Map<_, _> = options
                    .zip([yes, 1.0 - yes])
                    .map(|(option, share)| (option.clone(), json!(share)))
                    .collect();
                json!({"type":"choice","probabilities":shares})
            };
            (name.clone(), answer)
        })
        .collect();
    let n = answers.len();
    let usage = json!({"input_tokens":n,"output_tokens":n,"cost":0.000_001 * n as f64});
    json!({"model":"Clef","answers":answers,"usage":usage}).to_string()
}

pub fn judged(root: &Path, writer: &Gateway, judge: &Gateway) -> Command {
    let mut command = command(root, writer);
    command
        .env("PSYCHE_JUDGMENT_URL", judge.base_url())
        .env("PSYCHE_JUDGMENT_MODEL", "Clef")
        .env("PSYCHE_CONTACTS", CONTACTS);
    command
}

/// What the writing model was sent, without any background work.
pub fn chats(writer: &Gateway) -> Vec<Value> {
    let mut requests = writer.requests();
    requests.retain(|body| body["text"]["format"]["type"] != "json_schema");
    requests
}

/// Everything from the person's latest words on.
pub fn latest(writer: &Gateway, words: &str) -> String {
    let input = chats(writer).pop().unwrap()["input"].to_string();
    input[input.rfind(words).unwrap()..].to_owned()
}

/// One remembered fact, as Moirai would have saved it.
pub async fn remember(path: &Path) {
    use psys_outlets::{
        At, Json, Owner,
        commit::{Claimed, Commit, Committed, Proposal, Step, StepKey},
        outlets::SourceRef,
    };
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let seat = psys_runtime::drive::seat::FileSeat::open(path).unwrap();
    seat.start("moirai").await.unwrap();
    let source = SourceRef {
        id: "line".into(),
        revision: 1,
    };
    let step = Step {
        engine: "moirai".into(),
        owner: Owner::new("Stage", "local", "persona").unwrap(),
        key: StepKey("seed".into()),
        basis: vec![source.clone()],
        seen: None,
    };
    let Claimed::Yours(claim) = seat.claim(step, At(1), 100, 3).await.unwrap() else {
        panic!("missing step");
    };
    let fact = json!({"date":"2026-12-27","message":"line","text":FACT,"quote":FACT,
        "standing":false,"start":0,"end":FACT.len()});
    let memory = Proposal {
        kind: "memory".into(),
        at: At(1),
        body: Json(json!({"facts":[fact],"layer":"personal"}).to_string()),
        made_from: vec![source],
    };
    let written = seat.commit(claim, vec![memory]).await.unwrap();
    assert!(matches!(written, Committed::Written(_)));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_direct_question_asks_no_judge_and_carries_what_applies_in_order() {
    let root = tempfile::tempdir().unwrap();
    remember(&root.path().join("sessions/engines.json")).await;
    let (writer, judge) = (
        writer(),
        Gateway::routed(100, |request| Some(ruling(request, true))),
    );
    let mut command = judged(root.path(), &writer, &judge);
    let persona = "name: Mara\nvoice: Tease gently.\n";
    command
        .env("PSYCHE_PRODUCT", extras::product(root.path(), persona))
        .env("PSYCHE_ENGINES", "pieria,moirai")
        .env("PSYCHE_MIND", "off")
        .env("PSYCHE_ADAPTATION", "2");
    let mut rpc = Rpc::open(command, "direct");
    rpc.say("From now on, put commas in every total.");
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    let due = now.as_millis() as u64 + 3_600_000;
    for (promise, due, text) in [
        ("audit", due, "Audit report ready."),
        ("past", 1, "Backup report ready."),
    ] {
        rpc.ask(json!({"type":"promise","promise":promise,"due_ms":due,"text":text}));
    }
    // A kept promise is no longer owed.
    assert_eq!(rpc.wait("report")["promise"], "past");
    // The report is shown before the room records that it arrived.
    let end = Instant::now() + Duration::from_secs(20);
    while rpc.ask(json!({"type":"contacts"}))["promised"] != 1 {
        assert!(Instant::now() < end, "the report was never recorded");
        std::thread::sleep(Duration::from_millis(10));
    }
    let question = "Which centimetres?";
    rpc.say(question);

    let sent = chats(&writer);
    assert_eq!(sent.len(), 2, "one call for each message");
    let instructions = sent[1]["instructions"].as_str().unwrap();
    assert!(instructions.contains("You are Mara.") && instructions.contains("Tease gently."));
    let turn = latest(&writer, question);
    let at = [
        "put commas in every total",
        "was posted to the person in this conversation by itself",
        "Audit report ready.",
        FACT,
    ]
    .map(|text| {
        turn.find(text)
            .unwrap_or_else(|| panic!("no {text} in {turn}"))
    });
    assert!(at.is_sorted(), "{turn}");
    let (_, owed) = turn.split_once("that is still open").unwrap();
    assert!(!owed.contains("Backup report"), "{turn}");
    rpc.close();
    // Once a turn has ended, a judge reads the answer and what the message meant.
    assert!(judge.requests().iter().all(reading));
}

#[test]
fn a_request_to_stop_closes_the_room_without_any_model() {
    for (words, preference) in [("연락하지 마", "stopped"), ("Don't bother me", "quiet")] {
        let root = tempfile::tempdir().unwrap();
        // Neither model ever answers this message.
        let (writer, judge) = (writer(), Gateway::routed(100, |_| None));
        let mut command = judged(root.path(), &writer, &judge);
        // The mood of an agent with feelings does ask a judge after a turn.
        command.env("PSYCHE_FEELINGS", "off");
        let mut rpc = Rpc::open(command, "stop");
        rpc.say(words);
        let held = rpc.ask(json!({"type":"check_in","text":"Hello"}));
        assert_eq!(held["reason"], "contact_closed", "{held}");
        let room = rpc.ask(json!({"type":"contacts"}));
        assert_eq!(room["preference"], preference, "{room}");
        assert!(judge.requests().iter().all(reviewing));
        rpc.close();
    }
}

#[test]
fn judgments_go_on_however_often_a_conversation_is_reopened() {
    let root = tempfile::tempdir().unwrap();
    let judge = Gateway::routed(100, |request| Some(ruling(request, false)));
    for _ in 0..3 {
        let writer = writer();
        let mut command = judged(root.path(), &writer, &judge);
        command.env("PSYCHE_JUDGMENT_BATCH_CAP", "1");
        let mut rpc = Rpc::open(command, "metered");
        let before = judge.requests().len();
        rpc.ask(json!({"type":"check_in","text":"Hello"}));
        assert_eq!(rpc.wait("check_in_dropped")["reason"], "intentional");
        assert!(judge.requests().len() > before);
        rpc.say("Go on.");
        rpc.close();
    }
}

#[test]
fn an_outage_of_the_judge_never_stops_the_conversation() {
    let root = tempfile::tempdir().unwrap();
    let log = root.path().join("log");
    let alive = Arc::new(AtomicBool::new(false));
    let judge = Gateway::routed(100, {
        let alive = alive.clone();
        move |request| {
            Some(if alive.load(Ordering::Relaxed) {
                ruling(request, true)
            } else {
                "unavailable".into()
            })
        }
    });
    let writer = writer();
    let mut command = judged(root.path(), &writer, &judge);
    command
        .env("PSYCHE_BACKGROUND_RETRIES", "0")
        .stderr(fs::File::create(&log).unwrap());
    let mut rpc = Rpc::open(command, "outage");
    for turn in 0..5 {
        rpc.ask(json!({"type":"check_in","text":"Hello"}));
        let dropped = rpc.wait("check_in_dropped");
        assert_eq!(dropped["reason"], "judgment_unavailable");
        rpc.say(&format!("Turn {turn}"));
    }
    assert!(judge.requests().len() > 3);
    // Speaking first returns with the judge, in the session that saw it fail.
    alive.store(true, Ordering::Relaxed);
    rpc.ask(json!({"type":"check_in","text":"Hello"}));
    rpc.wait("check_in");
    // The board names the judge, not the model that writes, and its last call.
    let board = rpc.ask(json!({"type":"debug"}))["pieria"].clone();
    assert_eq!(board["model"], "Clef", "{board}");
    assert_eq!(board["latest"]["model"], "Clef", "{board}");
    assert_eq!(board["latest"]["step"], "judgment", "{board}");
    assert!(board["latest"]["input"].as_u64() > Some(0), "{board}");
    rpc.close();
    let log = fs::read_to_string(log).unwrap();
    // The person learns once what is missing, and nothing blames the model.
    assert_eq!(log.matches("PSYCHE_JUDGMENT_URL").count(), 1, "{log}");
}

#[test]
fn a_check_in_waits_for_another_judgment_that_is_on_its_way() {
    let root = tempfile::tempdir().unwrap();
    // The judge thinks about the mood after a turn until somebody wants to speak first.
    let (asked, thinking) = channel();
    let (go, wait) = channel::<()>();
    let judge = Gateway::routed(100, move |request| {
        let questions = serde_json::from_slice::<Value>(request).unwrap();
        if questions["questions"].as_object().unwrap().len() > 2 {
            asked.send(()).unwrap();
            // Within the time that one judgment may take.
            let _ = wait.recv_timeout(Duration::from_millis(900));
        }
        Some(ruling(request, true))
    });
    let writer = writer();
    let mut command = judged(root.path(), &writer, &judge);
    command.env("PSYCHE_JUDGMENT_WAIT_MS", "5000");
    let mut rpc = Rpc::open(command, "taken");
    rpc.say("Go on.");
    thinking.recv_timeout(Duration::from_secs(20)).unwrap();
    rpc.ask(json!({"type":"check_in","text":"Hello"}));
    // Long enough to find the slot taken.
    let dropped = rpc.until(
        |e| e["type"] == "check_in_dropped",
        Duration::from_millis(300),
    );
    assert_eq!(dropped, None);
    go.send(()).unwrap();
    rpc.wait("check_in");
    rpc.close();
}

#[test]
fn a_summary_that_loses_a_message_still_lets_the_next_one_through() {
    let root = tempfile::tempdir().unwrap();
    let writer = writer();
    let mut command = command(root.path(), &writer);
    command.env("PSYCHE_ADAPTATION", "2");
    let mut rpc = Rpc::open(command, "forgotten");
    let seq = rpc.say("My locker number is 4471.");
    rpc.say("From now on, put commas in every total.");
    rpc.shorten();
    let forgotten = rpc.ask(json!({"type":"forget","seq":seq}));
    assert_eq!(forgotten["type"], "forgotten", "{forgotten}");
    rpc.say("Go on.");
    let request = chats(&writer).pop().unwrap()["input"].to_string();
    assert!(!request.contains("4471"), "{request}");
    assert!(latest(&writer, "Go on.").contains("put commas in every total"));
    rpc.close();
}
