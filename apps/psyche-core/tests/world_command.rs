// SPDX-License-Identifier: AGPL-3.0-only
//! `psyche world` against a local model that answers whatever the schema asks for.
#[allow(dead_code)]
mod support;

use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    path::Path,
    process::{Child, ChildStdin, ChildStdout, Command, Output, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

const HOUR: u64 = 3_600_000;
const DAY: u64 = 24 * HOUR;
/// Midnight UTC, 2 March 2026.
const BEGIN: u64 = 1_772_409_600_000;

/// The least that fits a schema. Every word is the same finished sentence.
fn fill(schema: &Value) -> Value {
    if let Some(any) = schema["anyOf"].as_array() {
        return match any.iter().any(|one| one["type"] == "null") {
            true => Value::Null,
            false => fill(&any[0]),
        };
    }
    if let Some(one) = schema["enum"].as_array() {
        return one[0].clone();
    }
    match schema["type"].as_str() {
        // A day needs something to do in it.
        Some("object") if schema["properties"]["at"].is_object() => json!({"at":"21:00",
            "until":"21:30","place":"pier","what":"Reads the tide board.","with":[]}),
        Some("array") if schema["items"]["properties"]["until"].is_object() => {
            json!([fill(&schema["items"])])
        }
        Some("object") => schema["properties"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(name, field)| (name.clone(), fill(field)))
            .collect(),
        Some("array") => json!([]),
        Some("boolean") => json!(false),
        Some("integer") => json!(0),
        Some("string") => json!("The tide is low."),
        _ => Value::Null,
    }
}

/// Everything the person said, word for word, as what they told about themselves.
fn drawn(request: &Value) -> Value {
    fn asked(value: &Value) -> Option<Value> {
        match value {
            Value::String(text) => serde_json::from_str::<Value>(text)
                .ok()
                .filter(|input| input["new"].is_array()),
            Value::Array(items) => items.iter().find_map(asked),
            Value::Object(fields) => fields.values().find_map(asked),
            _ => None,
        }
    }
    let input = asked(&request["input"]).unwrap();
    let claims = input["new"].as_array().unwrap().iter().map(|line| {
        json!({"line":line["line"],"text":line["text"],"holder":line["speaker"],
            "kind":"fact","personal":true})
    });
    json!({"claims":claims.collect::<Vec<_>>()})
}

/// Answers every request, or fails those of the engines as a signed-out gateway does.
struct Model {
    url: String,
    private: Arc<Mutex<Vec<Value>>>,
    /// While set, an engine's request arrives and gets no answer.
    silent: Arc<AtomicBool>,
}

impl Model {
    /// Waits for the engines' request number `count`.
    fn asked(&self, count: usize) {
        let end = Instant::now() + Duration::from_secs(60);
        while self.private.lock().unwrap().len() < count {
            assert!(Instant::now() < end, "no request arrived");
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

fn model(engines_work: bool) -> Model {
    let server = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let url = format!("http://{}/v1", server.local_addr().unwrap());
    let private = Arc::new(Mutex::new(vec![]));
    let seen = private.clone();
    let silent = Arc::new(AtomicBool::new(false));
    let mute = silent.clone();
    std::thread::spawn(move || {
        let mut unanswered = vec![];
        for stream in server.incoming() {
            let mut stream = stream.unwrap();
            let mut input = BufReader::new(&mut stream);
            let mut length = 0;
            for line in input.by_ref().lines() {
                let line = line.unwrap().to_ascii_lowercase();
                if line.is_empty() {
                    break;
                }
                if let Some(size) = line.strip_prefix("content-length:") {
                    length = size.trim().parse().unwrap();
                }
            }
            let mut bytes = vec![0; length];
            input.read_exact(&mut bytes).unwrap();
            let request: Value = serde_json::from_slice(&bytes).unwrap();
            let format = &request["text"]["format"];
            let private = format["type"] == "json_schema";
            let text = if private {
                let quiet = mute.load(Ordering::SeqCst);
                seen.lock().unwrap().push(request.clone());
                if quiet {
                    unanswered.push(stream);
                    continue;
                }
                match format["name"].as_str() {
                    Some("form_draw") => drawn(&request).to_string(),
                    _ => fill(&format["schema"]).to_string(),
                }
            } else {
                "DONE".into()
            };
            let (status, kind, body) = if private && !engines_work {
                let body = json!({"error":{"type":"authentication_error","message":"expired"}});
                ("401 Unauthorized", "application/json", body.to_string())
            } else {
                let event = json!({"type":"response.completed","response":{"output":[
                    {"type":"message","role":"assistant",
                        "content":[{"type":"output_text","text":text}]}],
                    "usage":{"input_tokens":10,"output_tokens":5}}});
                ("200 OK", "text/event-stream", format!("data: {event}\n\n"))
            };
            let _ = write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
        }
    });
    Model {
        url,
        private,
        silent,
    }
}

fn psyche(home: &Path, model: &Model) -> Command {
    let mut command = support::binary();
    command
        .current_dir(home)
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("HOME", home)
        .env("PSYCHE_HOME", home)
        .env("PSYCHE_FORMAT", "openai-responses")
        .env("PSYCHE_MODEL", "fixture")
        .env("ICARUS_BASE_URL", &model.url)
        .env("ICARUS_API_KEY", "local");
    command
}

/// Reed lives by the harbour. Wren is spoken for by another program.
fn harbour(home: &Path, begin: u64) {
    let person = |id: &str, outside: bool| {
        json!({"id":id,"name":id,"character":"Keeps tide records.","voice":"Plain.",
            "home":"pier","wakes":480,"sleeps":1320,"outside":outside,
            "wants":[format!("{id} needs a berth before the storm")],
            "secrets":[format!("{id} burned the old ledger")]})
    };
    let file = json!({"begin":begin,"utc_offset_min":0,"turns":4,
        "cast":[person("reed", false), person("wren", true)],
        "places":[{"id":"pier","name":"Pier"}]});
    fs::write(home.join("cradle.json"), file.to_string()).unwrap();
}

fn lines(output: &Output) -> Vec<Value> {
    let text = String::from_utf8(output.stdout.clone()).unwrap();
    text.lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

fn tick(home: &Path, model: &Model, at: Option<u64>) -> Output {
    let mut command = psyche(home, model);
    command.args(["world", "tick"]);
    if let Some(at) = at {
        command.args(["--at", &at.to_string()]);
    }
    command.output().unwrap()
}

fn records(home: &Path) -> String {
    fs::read_to_string(home.join("sessions/engines.json")).unwrap_or_default()
}

#[test]
fn time_passes_without_a_conversation_up_to_the_given_hour() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let model = model(true);
    harbour(home, BEGIN);
    let output = tick(home, &model, Some(BEGIN + 2 * DAY + 12 * HOUR));
    assert!(output.status.success(), "{output:?}");
    let [told] = lines(&output).try_into().unwrap();
    assert_eq!(told["now"], BEGIN + 2 * DAY + 12 * HOUR);
    assert_eq!(told["settled"], true);
    // Three mornings with something to do at nine in the evening and two nights, each at its own hour.
    assert_eq!(told["steps"], 7, "{told}");
    assert_eq!(told["next"], BEGIN + 2 * DAY + 21 * HOUR);
    assert!(!records(home).contains("life_gap"));
    // Nobody thinks for the guest, and the hour passes without a model.
    let asked = model.private.lock().unwrap().clone();
    assert_eq!(asked.len(), 5);
    assert!(asked.iter().all(|r| !r.to_string().contains("wren")));

    // Nothing is due again at the same hour, and the world never goes back.
    let output = tick(home, &model, Some(BEGIN + 2 * DAY + 12 * HOUR));
    assert_eq!(lines(&output)[0]["steps"], 0);
    // Not even to an hour before the last target in which nothing happened.
    for earlier in [BEGIN + DAY, BEGIN + 2 * DAY + 10 * HOUR] {
        let output = tick(home, &model, Some(earlier));
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        assert!(output.stdout.is_empty());
    }
}

#[test]
fn an_absence_longer_than_a_week_starts_with_a_gap() {
    let dir = tempfile::tempdir().unwrap();
    let model = model(true);
    harbour(dir.path(), BEGIN);
    let output = tick(dir.path(), &model, Some(BEGIN + 30 * DAY));
    assert!(output.status.success(), "{output:?}");
    assert_eq!(lines(&output)[0]["from"], BEGIN + 23 * DAY);
    assert!(records(dir.path()).contains("life_gap"));
    assert!(model.private.lock().unwrap().len() < 20);
}

struct Visit {
    child: Child,
    input: Option<ChildStdin>,
    output: BufReader<ChildStdout>,
}

impl Visit {
    fn open(home: &Path, model: &Model, at: u64) -> Self {
        let mut child = psyche(home, model)
            .args(["world", "meet", "wren", "reed", "--at", &at.to_string()])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        Self {
            input: child.stdin.take(),
            output: BufReader::new(child.stdout.take().unwrap()),
            child,
        }
    }
    fn hear(&mut self) -> Value {
        let mut line = String::new();
        self.output.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap_or(Value::Null)
    }
    fn say(&mut self, words: &str) {
        writeln!(self.input.as_mut().unwrap(), "{words}").unwrap();
    }
    fn end(mut self) -> Option<i32> {
        drop(self.input.take());
        self.child.wait().unwrap().code()
    }
}

#[test]
fn another_program_meets_a_resident_turn_by_turn_and_can_come_back() {
    let dir = tempfile::tempdir().unwrap();
    let model = model(true);
    harbour(dir.path(), BEGIN);
    let noon = BEGIN + 12 * HOUR;

    let mut visit = Visit::open(dir.path(), &model, noon);
    let opened = visit.hear();
    assert_eq!(
        (&opened["event"], &opened["at"]),
        (&json!("opened"), &json!(noon))
    );
    assert_eq!(opened["resumed"], false);
    let turn = visit.hear();
    assert_eq!(turn["event"], "your_turn");
    assert_eq!((&turn["n"], &turn["turns_left"]), (&json!(1), &json!(4)));
    visit.say("hello");
    assert_eq!(visit.hear()["event"], "error");
    visit.say(r#"{"say":"Hello.\nI am Wren."}"#);
    assert_eq!(visit.hear()["say"], "Hello. I am Wren.");
    let answer = visit.hear();
    assert_eq!(
        (&answer["n"], &answer["agent"]),
        (&json!(2), &json!("reed"))
    );
    assert_eq!(answer["say"], "The tide is low.");
    assert_eq!(visit.hear()["n"], 3);
    drop(visit.input.take());
    assert_eq!(visit.hear()["event"], "paused");
    assert_eq!(visit.end(), Some(5));

    // What reed keeps to themselves is not even in the request at a first meeting.
    let sent = model.private.lock().unwrap().clone();
    let turns: Vec<_> = sent
        .iter()
        .filter(|r| r["text"]["format"]["name"] == "world_turn")
        .collect();
    assert_eq!(turns.len(), 1);
    assert!(!turns[0].to_string().contains("burned the old ledger"));
    // What reed wants is, and nobody else's.
    assert!(turns[0].to_string().contains("reed needs a berth"));
    assert!(!turns[0].to_string().contains("wren needs a berth"));

    // The world waits in the meeting, however late it has become.
    let mut visit = Visit::open(dir.path(), &model, noon + 30 * DAY);
    let opened = visit.hear();
    assert_eq!(
        (&opened["resumed"], &opened["at"]),
        (&json!(true), &json!(noon))
    );
    assert_eq!(visit.hear()["say"], "Hello. I am Wren.");
    assert_eq!(visit.hear()["agent"], "reed");
    assert_eq!(visit.hear()["n"], 3);
    visit.say(r#"{"does":"Waves.","leaves":true}"#);
    assert_eq!(visit.hear()["does"], "Waves.");
    assert_eq!(visit.hear()["n"], 4);
    let closed = visit.hear();
    assert_eq!(closed["event"], "closed", "{closed}");
    assert_eq!(closed["ending"], "left");
    assert_eq!(closed["what"], "The tide is low.");
    assert_eq!(visit.end(), Some(0));

    let output = tick(dir.path(), &model, Some(BEGIN + 23 * HOUR));
    assert!(output.status.success(), "{output:?}");
}

#[test]
fn what_the_person_told_the_agent_goes_along_and_a_meeting_has_its_own_model() {
    const TOLD: &str = "I am learning to swim before the summer.";
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let model = model(true);
    let settings = r#"{"world":{"model":"light"},"world_meeting":{"model":"strong"}}"#;
    let command = |args: &[&str]| {
        let mut command = psyche(home, &model);
        command.env("PSYCHE_CALL_KINDS", settings).args(args);
        command
    };
    for (session, engines, words) in [("first", "none", TOLD), ("next", "moirai", "Hello.")] {
        let output = command(&["run", "--model", "fixture", "--session", session])
            .args(["--engines", engines, "--wait-engines", words])
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    }
    harbour(home, BEGIN);
    let file = fs::read_to_string(home.join("cradle.json")).unwrap();
    let agent = file
        .replace(r#""id":"reed""#, r#""id":"core""#)
        .replace(r#""turns":4"#, r#""turns":6"#);
    assert_ne!(agent, file);
    fs::write(home.join("cradle.json"), agent).unwrap();
    let asked = || std::mem::take(&mut *model.private.lock().unwrap());
    asked();

    let morning = (BEGIN + 8 * HOUR).to_string();
    let output = command(&["world", "tick", "--at", &morning])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let [day] = <[_; 1]>::try_from(asked()).unwrap();
    assert_eq!(day["text"]["format"]["name"], "life_day");
    assert_eq!(day["model"], "light");
    assert!(day.to_string().contains(TOLD), "{day}");

    let noon = (BEGIN + 12 * HOUR).to_string();
    let meet = |engines: Option<&str>| {
        let mut command = command(&["world", "meet", "wren", "core", "--at", &noon]);
        if let Some(engines) = engines {
            command.env("PSYCHE_ENGINES", engines);
        }
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        writeln!(child.stdin.take().unwrap(), r#"{{"say":"Hello."}}"#).unwrap();
        let output = child.wait_with_output().unwrap();
        assert_eq!(output.status.code(), Some(5), "{output:?}");
        let [turn] = <[_; 1]>::try_from(asked()).unwrap();
        assert_eq!(turn["text"]["format"]["name"], "world_turn");
        assert_eq!(turn["model"], "strong");
        turn.to_string()
    };
    assert!(meet(None).contains(TOLD));
    // Without Moirai the talk goes on, and the agent has nothing to bring along.
    assert!(!meet(Some("cradle")).contains(TOLD));
    assert!(
        !records(home)
            .split("life_")
            .skip(1)
            .any(|r| r.contains(TOLD))
    );
}

/// Ends the claim that a killed process left behind, as its twelve minutes would.
fn expire(home: &Path) {
    let path = home.join("sessions/engines.json");
    let mut seat: Value = serde_json::from_str(&records(home)).unwrap();
    let pending = seat["pending"].as_array_mut().unwrap();
    assert_eq!(pending.len(), 1, "{pending:?}");
    assert!(pending[0]["until"].as_u64().unwrap() > 0);
    pending[0]["until"] = json!(1);
    fs::write(path, seat.to_string()).unwrap();
}

#[test]
fn a_tick_killed_during_a_model_call_goes_on_after_its_claim_ends() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let model = model(true);
    harbour(home, BEGIN);
    let noon = BEGIN + 12 * HOUR;
    assert!(tick(home, &model, Some(noon)).status.success());
    let before = model.private.lock().unwrap().len();
    let lived: Value = serde_json::from_str(&records(home)).unwrap();

    // Two kills in a row, so that what the first one left is settled before the second.
    let later = noon + 2 * DAY;
    model.silent.store(true, Ordering::SeqCst);
    for kill in 1..=2 {
        let mut child = psyche(home, &model)
            .args(["world", "tick", "--at", &later.to_string()])
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        model.asked(before + kill);
        child.kill().unwrap();
        child.wait().unwrap();
        expire(home);
    }
    model.silent.store(false, Ordering::SeqCst);

    let output = tick(home, &model, Some(later));
    assert!(output.status.success(), "{output:?}");
    let [told] = lines(&output).try_into().unwrap();
    assert_eq!(
        (&told["now"], &told["settled"]),
        (&later.into(), &json!(true))
    );
    let warned = String::from_utf8(output.stderr).unwrap();
    assert!(
        warned.contains("was killed during a model call"),
        "{warned}"
    );
    // Nothing recorded before the kill changed, and each hour was lived once.
    let whole: Value = serde_json::from_str(&records(home)).unwrap();
    let old = lived["records"].as_array().unwrap();
    let new = whole["records"].as_array().unwrap();
    assert_eq!(new[..old.len()], old[..]);
    let mut keys: Vec<_> = new.iter().map(|r| r["work"].to_string()).collect();
    keys.sort();
    keys.dedup();
    assert_eq!(keys.len(), new.len());
    assert!(!records(home).contains("life_gap"));

    // A command that ends by itself leaves nothing to settle.
    let output = tick(home, &model, Some(later + DAY));
    assert!(output.status.success(), "{output:?}");
    assert!(!String::from_utf8(output.stderr).unwrap().contains("killed"));
}

#[test]
fn a_meeting_killed_during_an_answer_goes_on_with_the_turns_so_far() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let model = model(true);
    harbour(home, BEGIN);
    let noon = BEGIN + 12 * HOUR;
    let mut visit = Visit::open(home, &model, noon);
    assert_eq!(visit.hear()["event"], "opened");
    assert_eq!(visit.hear()["event"], "your_turn");
    let before = model.private.lock().unwrap().len();
    model.silent.store(true, Ordering::SeqCst);
    visit.say(r#"{"say":"Is the pier open?"}"#);
    model.asked(before + 1);
    visit.child.kill().unwrap();
    visit.child.wait().unwrap();
    expire(home);
    model.silent.store(false, Ordering::SeqCst);

    let mut visit = Visit::open(home, &model, noon + HOUR);
    let opened = visit.hear();
    assert_eq!(
        (&opened["event"], &opened["resumed"]),
        (&json!("opened"), &json!(true))
    );
    assert_eq!(visit.hear()["say"], "Is the pier open?");
    let answer = visit.hear();
    assert_eq!(
        (&answer["n"], &answer["agent"]),
        (&json!(2), &json!("reed"))
    );
    assert_eq!(answer["say"], "The tide is low.");
    assert_eq!(visit.hear()["event"], "your_turn");
    visit.say(r#"{"leaves":true}"#);
    assert_eq!(visit.hear()["n"], 3);
    assert_eq!(visit.hear()["n"], 4);
    let closed = visit.hear();
    assert_eq!(closed["event"], "closed", "{closed}");
    assert_eq!(visit.end(), Some(0));
}

#[test]
fn a_call_on_someone_asleep_or_unknown_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let model = model(true);
    harbour(dir.path(), BEGIN);
    let meet = |pair: [&str; 2], at: u64| {
        psyche(dir.path(), &model)
            .args(["world", "meet", pair[0], pair[1], "--at", &at.to_string()])
            .stdin(Stdio::null())
            .output()
            .unwrap()
    };
    for (pair, at, why) in [
        (["wren", "reed"], BEGIN + HOUR, "asleep"),
        (["wren", "ghost"], BEGIN + HOUR, "nobody of that name"),
        (["reed", "wren"], BEGIN + HOUR, "outside"),
    ] {
        let output = meet(pair, at);
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        let said = String::from_utf8(output.stderr).unwrap();
        assert!(said.contains(why), "{said}");
    }
}

#[test]
fn a_gateway_failure_beside_a_finished_answer_does_not_fail_the_run() {
    let dir = tempfile::tempdir().unwrap();
    let model = model(false);
    harbour(dir.path(), BEGIN);
    // It is half past eight there, so a morning is due that the gateway refuses.
    let at = (BEGIN + 8 * HOUR + HOUR / 2).to_string();
    let folder = dir.path().join("work");
    fs::create_dir(&folder).unwrap();
    let output = psyche(dir.path(), &model)
        .current_dir(folder)
        .args(["run", "--engines", "cradle", "--wait-engines"])
        .args(["--world-at", &at, "Say done."])
        .output()
        .unwrap();
    let warned = String::from_utf8(output.stderr).unwrap();
    assert_eq!(output.status.code(), Some(0), "{warned}");
    assert_eq!(String::from_utf8(output.stdout).unwrap().trim(), "DONE");
    assert!(warned.contains("the answer is complete"), "{warned}");
    assert!(!model.private.lock().unwrap().is_empty());
    // The clock of the world was the given one, or the morning would have been a gap.
    assert!(!records(dir.path()).contains("life_gap"));
}
