// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use std::{
    fs,
    time::{SystemTime, UNIX_EPOCH},
};

const HOUR: u64 = 3_600_000;

fn now() -> u64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    since.as_millis() as u64
}

struct Desk {
    root: tempfile::TempDir,
    writer: Gateway,
    policy: Value,
}

impl Desk {
    fn new(cap: u64, first_gap_ms: u64) -> Self {
        let root = tempfile::tempdir().unwrap();
        let agents = root.path().join("product/agents");
        fs::create_dir_all(&agents).unwrap();
        let version = env!("CARGO_PKG_VERSION");
        fs::write(
            root.path().join("product/product.yaml"),
            format!("format: unstable-1\nname: Desk\nmade_for: {version}\n"),
        )
        .unwrap();
        for name in ["ada", "ben"] {
            fs::write(
                agents.join(format!("{name}.yaml")),
                format!("name: {name}\n"),
            )
            .unwrap();
        }
        Self {
            root,
            writer: writer(),
            policy: json!({
                "cap":cap,"window_ms":HOUR,"first_gap_ms":first_gap_ms,
                "utc_offset_min":0,"check_ins":true,"decision":"host"
            }),
        }
    }

    fn command(&self, agent: &str) -> Command {
        let mut command = command(self.root.path(), &self.writer);
        command
            .env("PSYCHE_PRODUCT", self.root.path().join("product"))
            .env("PSYCHE_AGENT", agent)
            .env("PSYCHE_CONTACTS", self.policy.to_string());
        command
    }

    fn open(&self, agent: &str) -> Rpc {
        Rpc::open(self.command(agent), agent)
    }
}

fn check_in(rpc: &mut Rpc, text: &str) -> Value {
    rpc.ask(json!({"type":"check_in","text":text}))
}

fn room(rpc: &mut Rpc) -> Value {
    rpc.ask(json!({"type":"contacts"}))
}

fn offer(rpc: &mut Rpc, path: &str) -> Value {
    rpc.ask(json!({"type":"offer","path":path,"before":"Friday","after":"Monday"}))
}

/// Every file below a folder that contains the text.
fn holding(folder: &Path, text: &str) -> Vec<std::path::PathBuf> {
    let mut found = vec![];
    for entry in fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            found.extend(holding(&path, text));
        } else if String::from_utf8_lossy(&fs::read(&path).unwrap()).contains(text) {
            found.push(path);
        }
    }
    found
}

#[test]
fn agents_share_one_allowance_and_a_promise_still_arrives_once() {
    let desk = Desk::new(1, 1);
    let (mut ada, mut ben) = (desk.open("ada"), desk.open("ben"));
    assert_eq!(check_in(&mut ada, "Hello from ada")["type"], "contacts");
    assert_eq!(check_in(&mut ben, "Hello from ben")["type"], "contacts");
    // Either process may present it, but the agent keeps its own words.
    let mut shown = vec![];
    let end = Instant::now() + Duration::from_secs(20);
    while shown.is_empty() && Instant::now() < end {
        for rpc in [&mut ada, &mut ben] {
            shown.extend(rpc.until(|e| e["type"] == "check_in", Duration::from_millis(100)));
        }
    }
    assert!(ada.silent("check_in") && ben.silent("check_in"));
    let [event] = shown.as_slice() else {
        panic!("{shown:?}")
    };
    let agent = event["agent"].as_str().unwrap();
    assert_eq!(event["text"], format!("Hello from {agent}"));
    assert_eq!(room(&mut ada)["waiting"], 1);

    ada.ask(json!({"type":"contacts","preference":"notifications_off"}));
    let due = now() + 500;
    let promise = json!({"type":"promise","promise":"p1","due_ms":due,"text":"Backup done"});
    for _ in 0..2 {
        assert_eq!(ada.ask(promise.clone())["type"], "contacts");
    }
    let mut other = promise.clone();
    other["text"] = "Something else".into();
    assert_eq!(ada.ask(other)["type"], "error");
    ben.close();
    let report = ada.wait("report");
    assert!(now() >= due);
    // No preference mutes a promise. Silence belongs to the device.
    assert_eq!(
        (&report["text"], &report["notify"]),
        (&"Backup done".into(), &true.into())
    );
    assert!(ada.silent("report"));
    ada.close();
    let mut ben = desk.open("ben");
    assert!(ben.silent("report"));
    let room = room(&mut ben);
    assert_eq!(room["reports"][0]["text"], "Backup done", "{room}");
    assert_eq!(room["promised"], 0);
}

#[test]
fn silence_backs_off_and_a_request_to_stop_cancels_what_waits() {
    let desk = Desk::new(9, HOUR / 2);
    let mut rpc = desk.open("ada");
    check_in(&mut rpc, "First");
    assert_eq!(rpc.wait("check_in")["text"], "First");
    check_in(&mut rpc, "Second");
    assert!(rpc.silent("check_in"));
    // An unclear remark is no reply. An ordinary one is.
    rpc.say("Did the contact form stop working?");
    assert!(rpc.silent("check_in"));
    rpc.say("Thanks, the invoice is paid.");
    assert_eq!(check_in(&mut rpc, "Third")["type"], "contacts");
    assert_eq!(rpc.wait("check_in")["text"], "Second");
    assert_eq!(room(&mut rpc)["waiting"], 1);

    rpc.say("Please stop checking in on me.");
    let state = room(&mut rpc);
    assert_eq!(
        (&state["preference"], &state["waiting"]),
        (&"stopped".into(), &0.into())
    );
    assert_eq!(check_in(&mut rpc, "Fourth")["reason"], "contact_closed");
    rpc.say("Thanks, that is all.");
    rpc.close();
    assert!(holding(&desk.root.path().join("sessions"), "Third").is_empty());
    let mut rpc = desk.open("ada");
    assert_eq!(room(&mut rpc)["preference"], "stopped");
    rpc.ask(json!({"type":"contacts","preference":"open"}));
    rpc.say("Good morning.");
    assert!(rpc.silent("check_in"));
}

#[test]
fn a_quick_cancel_reaches_a_promise_that_is_not_booked_yet() {
    for (words, promised) in [("Cancel that", 0), ("Thanks, that is all.", 1)] {
        let mut desk = Desk::new(9, HOUR);
        let text = "Sure! I'll remind you in 20 minutes.";
        let promise = message(&json!({
            "type":"message","role":"assistant","content":[{"type":"output_text","text":text}]
        }));
        desk.writer = Gateway::new([vec![promise], vec![answer(); 5]].concat());
        let mut rpc = desk.open("ada");
        rpc.say("Remind me about the tea");
        rpc.say(words);
        // The review of either turn can end after the words were read.
        assert!(rpc.silent("report"));
        assert_eq!(room(&mut rpc)["promised"], promised, "{words}");
        rpc.close();
    }
}

/// However quickly the next words come, each turn ends with its promise kept or called off,
/// and no later turn or start changes that.
#[test]
fn every_order_of_promises_and_quick_cancels_keeps_exactly_what_was_not_called_off() {
    const CANCELS: [&str; 8] = [
        "Cancel that",
        "cancel it",
        "Never mind",
        "nevermind",
        "취소",
        "취소해",
        "취소해줘",
        "취소해주세요",
    ];
    const OTHERS: [&str; 3] = ["Thanks, that is all.", "고마워요", "The kettle is on."];
    let cases = (0..8_usize).map(|case| {
        std::thread::spawn(move || {
            let mut desk = Desk::new(9, HOUR);
            let replies = (0..3).flat_map(|turn| {
                let text = format!("Sure! I'll remind you in {} minutes.", 20 + turn);
                let promise = json!({"type":"message","role":"assistant",
                    "content":[{"type":"output_text","text":text}]});
                [message(&promise), answer()]
            });
            desk.writer = Gateway::new(replies.collect());
            let mut rpc = desk.open("ada");
            let mut kept = 0;
            for turn in 0..3 {
                rpc.say("Remind me about the tea");
                let cancels = case >> turn & 1 == 1;
                let words = match cancels {
                    true => CANCELS[(case + turn) % CANCELS.len()],
                    false => OTHERS[(case + turn) % OTHERS.len()],
                };
                rpc.say(words);
                kept += u64::from(!cancels);
                // The review of the turn can still be booking what it promised.
                let end = Instant::now() + Duration::from_secs(10);
                while room(&mut rpc)["promised"] != kept && Instant::now() < end {
                    std::thread::sleep(Duration::from_millis(20));
                }
                assert_eq!(room(&mut rpc)["promised"], kept, "case {case}: {words}");
            }
            rpc.close();
            let mut rpc = desk.open("ada");
            assert_eq!(
                room(&mut rpc)["promised"],
                kept,
                "case {case} after a restart"
            );
            rpc.close();
        })
    });
    for case in cases.collect::<Vec<_>>() {
        case.join().unwrap();
    }
}

#[test]
fn a_spoken_promise_is_kept_without_a_setting_and_no_agent_speaks_first() {
    let mut desk = Desk::new(9, HOUR);
    let text = "Sure! I'll remind you in 20 minutes.";
    let promise = message(&json!({
        "type":"message","role":"assistant","content":[{"type":"output_text","text":text}]
    }));
    desk.writer = Gateway::new([vec![promise], vec![answer(); 5]].concat());
    let mut command = desk.command("ada");
    command.env_remove("PSYCHE_CONTACTS");
    let mut rpc = Rpc::open(command, "ada");
    rpc.say("Remind me about the tea");
    let booked = rpc.wait("promise_booked");
    let text = booked["text"].as_str().unwrap();
    assert!(text.starts_with("I'll remind you in 20 minutes"), "{text}");
    assert_eq!(booked["arrives"], "conversation");
    assert_eq!(room(&mut rpc)["promised"], 1);
    assert_eq!(check_in(&mut rpc, "Hello")["type"], "held");
    assert!(rpc.silent("check_in"));
    rpc.close();
}

#[test]
fn a_request_for_quiet_never_loosens_a_stop_sent_at_the_same_time() {
    let desk = Desk::new(9, 1);
    let (mut ada, mut ben) = (desk.open("ada"), desk.open("ben"));
    for _ in 0..12 {
        std::thread::scope(|both| {
            both.spawn(|| ada.say("당분간 연락하지 말아줘"));
            both.spawn(|| ben.say("조용히 해줘"));
        });
        assert_eq!(room(&mut ada)["preference"], "stopped");
        ada.ask(json!({"type":"contacts","preference":"open"}));
    }
}

#[test]
fn a_korean_request_for_quiet_closes_the_room_until_the_person_opens_it() {
    let desk = Desk::new(9, 1);
    for (words, preference) in [
        ("지금 바빠, 방해하지 마", "quiet"),
        ("당분간 연락하지 말아줘", "stopped"),
        // Asking for quiet does not loosen that.
        ("조용히 해줘", "stopped"),
    ] {
        let mut rpc = desk.open("ada");
        rpc.say(words);
        assert_eq!(room(&mut rpc)["preference"], preference, "{words}");
        assert_eq!(
            check_in(&mut rpc, "Lunch?")["reason"],
            "contact_closed",
            "{words}"
        );
        assert!(rpc.silent("check_in"));
        rpc.close();
    }
}

#[test]
fn a_cancelled_check_in_is_reported() {
    let desk = Desk::new(1, 1);
    let mut rpc = desk.open("ada");
    check_in(&mut rpc, "First");
    rpc.wait("check_in");
    assert_eq!(check_in(&mut rpc, "Second")["waiting"], 1);
    rpc.say("방해하지 말아 주세요");
    let dropped = rpc.wait("check_in_dropped");
    assert_eq!(
        (&dropped["reason"], &dropped["text"]),
        (&"contact_closed".into(), &"Second".into())
    );
}

/// One conversation, one check-in and what became of it.
fn judged(yes: f64, action: &'static str, words: &str) -> (Value, Vec<Value>) {
    judged_with(yes, action, words, |_| ())
}

fn judged_with(
    yes: f64,
    action: &'static str,
    words: &str,
    setup: impl Fn(&mut Command),
) -> (Value, Vec<Value>) {
    let mut desk = Desk::new(9, 1);
    desk.policy.as_object_mut().unwrap().remove("decision");
    let writer = judging(move |kind, _| match kind {
        "yes" => json!({ "yes": yes }),
        _ => json!({"choice":action,"confidence":0.95}),
    });
    let mut command = desk.command("ada");
    command.env("ICARUS_BASE_URL", writer.base_url());
    setup(&mut command);
    let mut rpc = Rpc::open(command, "ada");
    rpc.say(words);
    check_in(&mut rpc, "Shall we plan the trip?");
    let event = rpc
        .until(
            |e| e["type"] == "check_in" || e["type"] == "check_in_dropped",
            Duration::from_secs(20),
        )
        .expect("a check-in is sent or reported");
    (event, private(&writer))
}

#[test]
fn forgetting_a_message_voids_a_judgment_that_is_reading_it() {
    let mut desk = Desk::new(9, 1);
    desk.policy.as_object_mut().unwrap().remove("decision");
    let (asked, waiting) = std::sync::mpsc::channel();
    let (release, held) = std::sync::mpsc::channel::<()>();
    let held = std::sync::Mutex::new(held);
    let writer = judging(move |kind, _| {
        if kind == "yes" {
            let _ = asked.send(());
            let _ = held.lock().unwrap().recv_timeout(Duration::from_secs(20));
        }
        match kind {
            "yes" => json!({"yes":0.95}),
            _ => json!({"choice":"send it now","confidence":0.95}),
        }
    });
    let mut command = desk.command("ada");
    command.env("ICARUS_BASE_URL", writer.base_url());
    let mut rpc = Rpc::open(command, "ada");
    let seq = rpc.say("I have an exam in ten minutes.");
    rpc.say("The invoice is paid.");
    check_in(&mut rpc, "Shall we plan the trip?");
    waiting.recv_timeout(Duration::from_secs(20)).unwrap();
    let forgotten = rpc.ask(json!({"type":"forget","seq":seq}));
    assert_ne!(forgotten["type"], "error", "{forgotten}");
    drop(release);
    let event = rpc
        .until(
            |e| e["type"] == "check_in" || e["type"] == "check_in_dropped",
            Duration::from_secs(20),
        )
        .expect("a check-in is sent or reported");
    assert_eq!(event["type"], "check_in_dropped", "{event}");

    // Only that judgment is void. The next one no longer reads the message.
    check_in(&mut rpc, "Shall we book the hotel?");
    let event = rpc
        .until(
            |e| e["type"] == "check_in" || e["type"] == "check_in_dropped",
            Duration::from_secs(20),
        )
        .expect("a check-in is sent or reported");
    assert_eq!(event["type"], "check_in", "{event}");
    let asked = private(&writer).pop().unwrap()["input"].to_string();
    assert!(asked.contains("The invoice is paid."), "{asked}");
    assert!(
        !asked.contains("exam") && !asked.contains("withdrawn"),
        "{asked}"
    );
}

#[test]
fn without_a_dedicated_judge_the_model_weighs_the_conversation_and_the_time() {
    let words = "I have an exam in ten minutes.";
    let (event, asked) = judged(0.95, "send it now", words);
    assert_eq!(event["type"], "check_in", "{event}");
    assert_eq!(asked.len(), 1);
    let input = asked[0]["input"].to_string();
    for part in [
        words,
        "Shall we plan the trip?",
        "Local time: ",
        "in the person's time zone",
        "0 minutes ago",
    ] {
        assert!(input.contains(part), "{part}: {input}");
    }

    for (yes, action) in [(0.05, "send it now"), (0.95, "remain silent")] {
        let (event, _) = judged(yes, action, words);
        assert_eq!(event["type"], "check_in_dropped", "{event}");
        assert_eq!(event["text"], "Shall we plan the trip?");
    }
}

/// A model that reasons first can spend a few thousand tokens before the
/// short answer. A lower limit of its own cut the judgment off.
#[test]
fn a_judgment_by_the_model_has_the_output_limit_of_the_session() {
    let limit = |settings: &[(&str, &str)]| {
        let (event, asked) = judged_with(0.95, "send it now", "Good morning.", |command| {
            command.envs(settings.iter().copied());
        });
        assert_eq!(event["type"], "check_in", "{event}");
        assert_eq!(asked.len(), 1);
        asked[0]["max_output_tokens"].clone()
    };
    assert_eq!(limit(&[]), 32_768);
    let session = ("PSYCHE_MAX_OUTPUT", "64000");
    assert_eq!(limit(&[session]), 64_000);
    // A limit for the background model still comes first.
    let table = r#"{"background":{"max_output_tokens":9000}}"#;
    assert_eq!(limit(&[session, ("PSYCHE_CALL_KINDS", table)]), 9000);
}

#[test]
fn a_judgment_by_the_model_thinks_as_the_background_says() {
    for (table, effort) in [
        ("{}", "low"),
        (r#"{"background":{"thinking":"high"}}"#, "high"),
    ] {
        let (_, asked) = judged_with(0.95, "send it now", "Good morning.", |command| {
            command.env("PSYCHE_CALL_KINDS", table);
        });
        assert_eq!(asked[0]["reasoning"]["effort"], effort, "{}", asked[0]);
    }
}

/// Offered a skill or a question, a judge that welcomed the message still
/// silenced it. It may only send the message or stay silent, and has to read
/// both options, because a schema alone is invisible while it reasons.
#[test]
fn a_follow_up_the_person_asked_for_is_sent() {
    let words = "I have an interview in an hour. Ask me first how it went.";
    let (event, asked) = judged(0.9, "send it now", words);
    assert_eq!(event["type"], "check_in", "{event}");
    let questions = asked[0]["text"]["format"]["schema"]["properties"]
        .as_object()
        .unwrap();
    assert_eq!(questions.len(), 2);
    assert_eq!(
        questions["q0"]["properties"]["choice"]["enum"],
        json!(["send it now", "remain silent"])
    );
    let input = asked[0]["input"][0]["content"].to_string();
    assert!(input.contains("one of ["), "{input}");
    assert!(
        input.contains("The person asked for this message"),
        "{input}"
    );
    assert!(!input.contains("skill") && !input.contains("Nobody has asked"));
}

/// A host can put what it sees the person doing before the real gate, and read
/// from the events whether the agent spoke and, if not, why.
#[test]
fn the_judge_reads_what_the_host_sees_the_person_doing() {
    let activity = "Typing a search for headphones.";
    let mut desk = Desk::new(9, 1);
    desk.policy.as_object_mut().unwrap().remove("decision");
    let writer = judging(|kind, input| match kind {
        "yes" => json!({"yes":0.05}),
        _ if input.contains("Typing a search") => {
            json!({"choice":"remain silent","confidence":0.95})
        }
        _ => json!({"choice":"send it now","confidence":0.95}),
    });
    let mut command = desk.command("ada");
    command.env("ICARUS_BASE_URL", writer.base_url());
    let mut rpc = Rpc::open(command, "ada");
    let text = "Want headphone tips?";
    rpc.ask(json!({"type":"check_in","text":text,"activity":activity}));
    let dropped = rpc.wait("check_in_dropped");
    assert_eq!(dropped["reason"], "intentional", "{dropped}");
    assert_eq!(dropped["text"], text);
    let input = private(&writer)[0]["input"].to_string();
    assert!(input.contains("What the person was doing 0 minutes ago"));
    // A judge that would send it but doubts the welcome also stays silent.
    check_in(&mut rpc, text);
    assert_eq!(rpc.wait("check_in_dropped")["reason"], "abstained");
    assert!(
        !private(&writer)[1]["input"]
            .to_string()
            .contains("was doing")
    );
}

#[test]
fn a_slow_judge_never_delays_a_promise_or_outlives_a_request_to_stop() {
    let mut desk = Desk::new(9, 1);
    desk.policy.as_object_mut().unwrap().remove("decision");
    let writer = judging(|kind, _| {
        if kind == "yes" {
            std::thread::sleep(Duration::from_secs(4));
        }
        match kind {
            "yes" => json!({"yes":0.95}),
            _ => json!({"choice":"send it now","confidence":0.95}),
        }
    });
    let mut command = desk.command("ada");
    command.env("ICARUS_BASE_URL", writer.base_url());
    let mut rpc = Rpc::open(command, "ada");
    let due = now() + 1_000;
    rpc.ask(json!({"type":"promise","promise":"p1","due_ms":due,"text":"Backup done"}));
    check_in(&mut rpc, "Lunch?");
    rpc.wait("report");
    assert!(now() < due + 2_500, "the report waited for the judge");
    rpc.ask(json!({"type":"contacts","preference":"stopped"}));
    assert_eq!(rpc.wait("check_in_dropped")["reason"], "contact_closed");
    let late = rpc.until(|e| e["type"] == "check_in", Duration::from_secs(5));
    assert_eq!(late, None);
}

#[test]
fn nothing_is_said_unprompted_if_nobody_can_judge_it() {
    // This gateway refuses every private question.
    let mut desk = Desk::new(9, 1);
    desk.policy.as_object_mut().unwrap().remove("decision");
    let mut rpc = desk.open("ada");
    rpc.say("Good morning.");
    check_in(&mut rpc, "Lunch?");
    let dropped = rpc.wait("check_in_dropped");
    assert_eq!(dropped["reason"], "judgment_unavailable", "{dropped}");
    assert!(rpc.silent("check_in"));
    // The conversation goes on.
    rpc.say("Anything new?");
}

/// A judgment of the background model has the slot of judgments. Failures of
/// one outage must not keep the agent quiet for the rest of the day.
#[test]
fn check_ins_return_as_soon_as_the_model_can_judge_again() {
    let mut desk = Desk::new(9, 1);
    desk.policy.as_object_mut().unwrap().remove("decision");
    let alive = Arc::new(AtomicBool::new(false));
    let writer = judging_while(alive.clone(), |kind, _| match kind {
        "yes" => json!({"yes":0.95}),
        _ => json!({"choice":"send it now","confidence":0.95}),
    });
    let mut command = desk.command("ada");
    command.env("ICARUS_BASE_URL", writer.base_url());
    let mut rpc = Rpc::open(command, "ada");
    for _ in 0..2 {
        check_in(&mut rpc, "Lunch?");
        let dropped = rpc.wait("check_in_dropped");
        assert_eq!(dropped["reason"], "judgment_unavailable", "{dropped}");
    }
    alive.store(true, Ordering::Relaxed);
    check_in(&mut rpc, "Lunch?");
    assert_eq!(rpc.wait("check_in")["text"], "Lunch?");
    rpc.close();
    // Three sends for each lost check-in, then one for the judgment. A check-in
    // that is already being judged does not restart it by announcing itself.
    let rows = receipts(&desk);
    let sends: Vec<_> = rows
        .iter()
        .map(|row| (row["claim_attempt"].as_u64(), row["http_status"].as_u64()))
        .collect();
    let lost = [1, 2, 3].map(|send| (Some(send), Some(503)));
    let judged = [(Some(1), None)];
    assert_eq!(sends, [&lost[..], &lost, &judged].concat());
    // The same bytes again are another attempt at the same request.
    assert!(rows.iter().all(|row| row["request"] == 1));
}

/// A wake that changes nothing, here a preference that is already set, does
/// not send a question that is still being answered again.
#[test]
fn a_wake_without_a_change_does_not_restart_a_judgment() {
    let mut desk = Desk::new(9, 1);
    desk.policy.as_object_mut().unwrap().remove("decision");
    let writer = judging(|kind, _| {
        if kind == "yes" {
            std::thread::sleep(Duration::from_secs(2));
            return json!({"yes":0.95});
        }
        json!({"choice":"send it now","confidence":0.95})
    });
    let mut command = desk.command("ada");
    command.env("ICARUS_BASE_URL", writer.base_url());
    let mut rpc = Rpc::open(command, "ada");
    check_in(&mut rpc, "Lunch?");
    let started = Instant::now();
    while private(&writer).is_empty() {
        assert!(started.elapsed() < Duration::from_secs(20), "never asked");
        std::thread::sleep(Duration::from_millis(5));
    }
    rpc.ask(json!({"type":"contacts","preference":"open"}));
    assert_eq!(rpc.wait("check_in")["text"], "Lunch?");
    rpc.close();
    assert_eq!(private(&writer).len(), 1);
    assert_eq!(receipts(&desk).len(), 1);
}

/// What the `cache` command lists for judgments.
fn receipts(desk: &Desk) -> Vec<Value> {
    let output = desk
        .command("ada")
        .args(["cache", "--jsonl"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|row| row["engine"] == "pieria")
        .collect()
}

/// It is the receipt that any other call leaves, without the question or the answer.
#[test]
fn each_judgment_leaves_a_detailed_receipt() {
    let mut desk = Desk::new(9, 1);
    desk.policy.as_object_mut().unwrap().remove("decision");
    let writer = judging(|kind, _| match kind {
        "yes" => json!({"yes":0.95}),
        _ => json!({"choice":"send it now","confidence":0.95}),
    });
    let mut command = desk.command("ada");
    command.env("ICARUS_BASE_URL", writer.base_url());
    let mut rpc = Rpc::open(command, "ada");
    let texts = ["The oven is hot now.", "The tram leaves in ten minutes."];
    for text in texts {
        check_in(&mut rpc, text);
        assert_eq!(rpc.wait("check_in")["text"], text);
    }
    rpc.close();

    let rows = receipts(&desk);
    let counted: Vec<_> = rows
        .iter()
        .map(|row| {
            ["plain", "read", "written", "output"]
                .iter()
                .filter_map(|name| row[name].as_u64())
                .sum::<u64>()
        })
        .collect();
    // A restarted judgment can add a receipt that was cut off before its counts.
    let complete = counted.iter().filter(|tokens| **tokens == 34).count();
    assert!(complete >= texts.len(), "{counted:?}");
    let steps: std::collections::BTreeSet<_> =
        rows.iter().map(|row| row["step"].as_str()).collect();
    assert_eq!(steps.len(), rows.len());
    for row in &rows {
        assert_eq!((&row["request"], &row["attempt"]), (&json!(1), &json!(1)));
        assert_eq!(row["rejected"], false);
        assert!(row["sent_ms"].is_u64() && row["ended_ms"].is_u64());
        assert!(row["model"].is_string() && row["front"].is_string());
        assert!(!texts.iter().any(|text| row.to_string().contains(text)));
    }
}

/// The person's situation reaches the judge below the rule that the product
/// chose. A balanced one welcomes help with a difficulty.
#[test]
fn help_with_a_difficulty_is_sent_and_an_interruption_is_not() {
    let mut desk = Desk::new(9, 1);
    desk.policy.as_object_mut().unwrap().remove("decision");
    desk.policy["proactivity"] = "balanced".into();
    let writer = judging(|kind, input| {
        let helps = input.contains("The person is asking for help or is stuck")
            && input.contains("The total is wrong again")
            && !input.contains("Do Not Disturb until");
        match kind {
            "yes" => json!({"yes":if helps { 0.9 } else { 0.1 }}),
            _ if helps => json!({"choice":"send it now","confidence":0.9}),
            _ => json!({"choice":"remain silent","confidence":0.9}),
        }
    });
    let mut command = desk.command("ada");
    command.env("ICARUS_BASE_URL", writer.base_url());
    let mut rpc = Rpc::open(command, "ada");
    let text = "I can add the totals. Shall I?";
    for (activity, kind) in [
        ("Editing a budget. The total is wrong again.", "check_in"),
        (
            "Editing a budget. The total is wrong again. Do Not Disturb until 16:00.",
            "check_in_dropped",
        ),
        ("Editing a budget.", "check_in_dropped"),
        ("Watching a film.", "check_in_dropped"),
    ] {
        rpc.ask(json!({"type":"check_in","text":text,"activity":activity}));
        let event = rpc
            .until(
                |e| e["type"] == "check_in" || e["type"] == "check_in_dropped",
                Duration::from_secs(20),
            )
            .expect("a check-in is sent or reported");
        assert_eq!(event["type"], kind, "{activity}: {event}");
    }
    // Working is no reason for silence in the evidence either.
    let input = private(&writer)[0]["input"].to_string();
    assert!(!input.contains("if they are busy"), "{input}");
}

/// Without a choice only a request, a promise, a deadline or a clear mistake
/// is a reason to speak first.
#[test]
fn a_product_that_chooses_nothing_gets_the_conservative_rule() {
    let mut desk = Desk::new(9, 1);
    desk.policy.as_object_mut().unwrap().remove("decision");
    let writer = judging(|kind, _| match kind {
        "yes" => json!({"yes":0.1}),
        _ => json!({"choice":"remain silent","confidence":0.9}),
    });
    let mut command = desk.command("ada");
    command.env("ICARUS_BASE_URL", writer.base_url());
    let mut rpc = Rpc::open(command, "ada");
    rpc.ask(json!({"type":"check_in","text":"Shall I add the totals?"}));
    rpc.wait("check_in_dropped");
    let input = private(&writer)[0]["input"].to_string();
    assert!(
        input.contains("only if one of these clearly holds"),
        "{input}"
    );
    assert!(!input.contains("The person is asking for help or is stuck"));
}

#[test]
fn quiet_hours_hold_everything_but_a_promised_report() {
    let mut desk = Desk::new(9, 1);
    let hour = now() / HOUR % 24;
    let clock = |hour: u64| format!("{:02}:00", hour % 24);
    desk.policy["quiet"] = json!([clock(hour + 23), clock(hour + 2)]);
    desk.policy["draft_bytes"] = 1000.into();
    let mut rpc = desk.open("ada");
    assert_eq!(check_in(&mut rpc, "Hello")["waiting"], 1);
    assert_eq!(offer(&mut rpc, "plan.txt")["reason"], "quiet_hours");
    rpc.ask(json!({"type":"promise","promise":"p1","due_ms":now(),"text":"Backup done"}));
    assert_eq!(rpc.wait("report")["notify"], true);
    assert!(rpc.silent("check_in"));
}

#[test]
fn a_draft_needs_an_allowance_and_leaves_no_trace() {
    let mut desk = Desk::new(9, 1);
    let file = desk.root.path().join("work/plan.txt");
    let mut rpc = desk.open("ada");
    // Without an allowance not even a missing file is noticed.
    assert_eq!(offer(&mut rpc, "missing.txt")["reason"], "not_allowed");
    rpc.close();

    desk.policy["draft_bytes"] = 1000.into();
    let mut rpc = desk.open("ada");
    fs::write(&file, "Meet on Friday").unwrap();
    fs::write(desk.root.path().join("outside.txt"), "Meet on Friday").unwrap();
    for bad in ["missing.txt", "../outside.txt"] {
        assert_eq!(offer(&mut rpc, bad)["type"], "error");
    }
    let shown = offer(&mut rpc, "plan.txt");
    assert_eq!(shown["original"], "Meet on Friday", "{shown}");
    assert_eq!(shown["draft"], "Meet on Monday");
    assert_eq!(fs::read_to_string(&file).unwrap(), "Meet on Friday");
    // The same version is offered once, also after the conversation goes on.
    std::thread::sleep(Duration::from_millis(20));
    assert_eq!(offer(&mut rpc, "plan.txt")["type"], "held");
    rpc.say("Good morning.");
    rpc.close();
    let mut rpc = desk.open("ada");
    rpc.say("Anything new?");
    assert_eq!(offer(&mut rpc, "plan.txt")["type"], "held");
    rpc.close();
    assert_eq!(
        holding(desk.root.path(), "Meet on Monday"),
        Vec::<std::path::PathBuf>::new()
    );
    for request in desk.writer.requests() {
        assert!(!request.to_string().contains("Monday"));
    }
}

#[test]
fn a_damaged_policy_never_opens_the_session() {
    let mut desk = Desk::new(1, 1);
    desk.policy["cap"] = 0.into();
    let output = desk
        .command("ada")
        .args(["run", "--model", "fixture", "Hello"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("PSYCHE_CONTACTS"));
    assert!(desk.writer.requests().is_empty());
}

#[test]
fn a_report_leaves_out_what_the_person_excluded_later() {
    let desk = Desk::new(1, 1);
    let mut rpc = desk.open("ada");
    let text = "Your locker number is 4417. The backup is done.";
    rpc.ask(json!({"type":"promise","promise":"p1","due_ms":now(),"text":text}));
    assert_eq!(rpc.wait("report")["text"], text);
    rpc.ask(json!({"type":"prompt","text":"Do not keep my locker number."}));
    rpc.wait("done");
    let room = room(&mut rpc);
    let kept = room["reports"][0]["text"].as_str().unwrap();
    assert!(
        !kept.contains("4417") && kept.contains("backup is done"),
        "{room}"
    );
    assert_eq!(room["reports"][0]["promise"], "p1");
}

#[test]
fn turning_check_ins_off_holds_the_queued_ones() {
    let mut desk = Desk::new(1, 1);
    let mut rpc = desk.open("ada");
    check_in(&mut rpc, "First");
    rpc.wait("check_in");
    assert_eq!(check_in(&mut rpc, "Second")["waiting"], 1);
    rpc.close();

    desk.policy["cap"] = 9.into();
    desk.policy["check_ins"] = false.into();
    let mut rpc = desk.open("ada");
    assert!(rpc.silent("check_in"));
    assert_eq!(room(&mut rpc)["waiting"], 1);
    rpc.close();

    desk.policy["check_ins"] = true.into();
    let mut rpc = desk.open("ada");
    assert_eq!(rpc.wait("check_in")["text"], "Second");
}
