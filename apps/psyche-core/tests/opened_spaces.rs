// SPDX-License-Identifier: AGPL-3.0-only
//! Spaces that open by talking, run by the real binary of the coding agent: the judge finds an
//! issue beside the conversation, the person asks for a room, a folder is caught up with, and
//! all of it can be listed, stopped and forgotten. Every model and the judge are local mocks.
#[allow(dead_code)]
#[path = "support/database.rs"]
mod database;
#[allow(dead_code)]
mod support;

use psys_mock_gateway::{MockGateway, Reply, Request};
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, Write},
    path::Path,
    process::{Child, ChildStdin, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, Sender, channel},
    },
    time::{Duration, Instant, SystemTime},
};
use support::Gateway;

const PATIENCE: Duration = Duration::from_secs(60);
/// What the judge of these tests takes for an issue.
const ISSUE: &str = "The contract says the 30th.\nThe landlord wrote the 15th.\nDo we give notice?";
const MONDAY: &str = "The ferry to Lemnos leaves on Monday.";
const DATABASE: &str = "database";

type Seen = Arc<Mutex<Vec<(String, Value)>>>;

fn said(items: &[Value]) -> Reply {
    let event = json!({"type":"response.completed","response":{"output":items}});
    Reply::Raw(format!("data: {event}\n\n"))
}

fn text(text: &str) -> Value {
    json!({"type":"message","role":"assistant","content":[{"type":"output_text","text":text}]})
}

/// Calls the tool if the person's words say so, and repeats what it gave.
fn chat(body: &Value) -> Value {
    let input = body["input"].as_array().unwrap();
    let last = input.iter().rfind(|item| {
        let output = item["type"] == "function_call_output";
        let words = item["role"] == "user" && item.to_string().contains("CALL ");
        output || words
    });
    let Some(last) = last else {
        return text("DONE");
    };
    if last["type"] == "function_call_output" {
        // Later words that call nothing get a plain answer.
        let at = input.iter().rposition(|item| item == last).unwrap();
        let plain = |item: &Value| item.to_string().contains("PLAIN");
        if input[at..].iter().any(plain) {
            return text("DONE");
        }
        let output = last["output"].as_str().map(str::to_owned);
        let output = output.unwrap_or_else(|| last["output"].to_string());
        let inner = output
            .lines()
            .filter(|line| !line.contains("TOOL_OUTPUT_DATA_ONLY"));
        return text(&inner.collect::<Vec<_>>().join("\n"));
    }
    let words = last["content"].as_array().unwrap().iter();
    let mut call = words.filter_map(|part| part["text"].as_str()?.strip_prefix("CALL "));
    let args = call.next_back().unwrap();
    json!({"type":"function_call","call_id":format!("call-{}", input.len()),"name":"space",
        "arguments":args})
}

/// An answer with exactly the fields that the schema names.
fn advice(body: &Value) -> Value {
    let fields = body["text"]["format"]["schema"]["properties"].as_object();
    let fields = fields.unwrap().iter().map(|(name, schema)| {
        let value = match schema["type"].as_str() {
            Some("array") => json!([]),
            Some("boolean") => json!(false),
            _ if name == "say" => json!("I agree with the 15th."),
            _ => json!("Give notice on the 15th."),
        };
        (name.clone(), value)
    });
    text(&Value::Object(fields.collect()).to_string())
}

fn writer() -> (MockGateway, Seen) {
    let seen = Seen::default();
    let log = seen.clone();
    let gateway = MockGateway::answering(move |request: &Request| {
        let body = &request.body;
        let name = body["text"]["format"]["name"].as_str().unwrap_or("chat");
        log.lock().unwrap().push((name.into(), body.clone()));
        said(&[match name {
            "chat" => chat(body),
            "space_grasp" => text(
                &json!({"topic":"The ferry","gist":"The ferry leaves on Monday.",
                    "facts":[{"quote":MONDAY,"replaces":null}],"research":null,"news":true})
                .to_string(),
            ),
            "news" => {
                // Only what Lachesis lets through is written, with its address.
                let all = body.to_string();
                let at = all.find("psyche space ").unwrap_or(0);
                let address: String = (all[at..].chars())
                    .take_while(|c| c.is_ascii_alphanumeric() || " -".contains(*c))
                    .collect();
                text(&json!({"say":format!("The room is done: {address}")}).to_string())
            }
            name if name.starts_with("space_") => advice(body),
            _ => text("{}"),
        }])
    });
    (gateway, seen)
}

/// What an issue is about, without what was said around it.
fn about(prompt: &str) -> String {
    let (_, data) = prompt.split_once("\nData: ").unwrap();
    let data: Value = serde_json::from_str(data).unwrap();
    data["about"].as_str().unwrap().into()
}

/// Sure of everything: the issue above is worth a room, every piece of it counts, everybody
/// agrees, and news is told at once. Anything else is small talk.
fn judgment(request: &[u8]) -> String {
    let request: Value = serde_json::from_slice(request).unwrap();
    let answer = |question: &Value| {
        let prompt = question["instructions"].as_str().unwrap_or_default();
        if question["type"] == "noul" {
            let yes = [
                "worse without this item",
                "Do they all agree",
                "could change what they do",
            ];
            let yes = yes.iter().any(|part| prompt.contains(part));
            return json!({"type":"noul","noul": if yes { 0.95 } else { 0.05 }});
        }
        let options: Vec<_> = question["criteria"].as_object().unwrap().iter().collect();
        let wanted = match prompt.contains("if advisers looked into it") {
            true if about(prompt).contains("The landlord wrote") => "several views",
            // What a followed folder brings.
            true if about(prompt).starts_with("conflict ") => "several views",
            true => "neither",
            false => "tell it now",
        };
        let chosen = options
            .iter()
            .position(|(name, option)| format!("{name} {option}").contains(wanted));
        let chosen = chosen.unwrap_or(options.len() - 1);
        let rest = 0.05 / (options.len() - 1) as f64;
        let shares = options.iter().enumerate();
        let shares: serde_json::Map<_, _> = shares
            .map(|(i, (name, _))| {
                (
                    (*name).clone(),
                    json!(if i == chosen { 0.95 } else { rest }),
                )
            })
            .collect();
        json!({"type":"choice","choice":options[chosen].0,"confidence":0.95,"probabilities":shares})
    };
    let questions = request["questions"].as_object().unwrap().iter();
    let answers: serde_json::Map<_, _> = questions
        .map(|(name, question)| (name.clone(), answer(question)))
        .collect();
    let n = answers.len();
    json!({"model":"Clef","answers":answers,
        "usage":{"input_tokens":2*n,"output_tokens":n,"cost":0.000_001}})
    .to_string()
}

fn judge() -> Gateway {
    Gateway::routed(1000, |request| Some(judgment(request)))
}

fn psyche(home: &Path, writer: &MockGateway, judge: Option<&Gateway>) -> Command {
    fs::create_dir_all(home.join("work/notes")).unwrap();
    // Nobody waits ten minutes for the first contact here.
    let policy = r#"{"cap":9,"window_ms":60000,"first_gap_ms":1}"#;
    let mut command = support::binary();
    command
        .env_remove("PSYCHE_PRESET")
        .env_remove("PSYCHE_APPROVALS")
        .current_dir(home.join("work"))
        .env("PSYCHE_HOME", home)
        .env("PSYCHE_FORMAT", "openai-responses")
        .env("PSYCHE_CONTACTS", policy)
        .env("ICARUS_BASE_URL", writer.base_url())
        .env("ICARUS_API_KEY", "local");
    if let Some(judge) = judge {
        command
            .env("PSYCHE_JUDGMENT_URL", judge.base_url())
            .env("PSYCHE_JUDGMENT_MODEL", "Clef");
    }
    if let Ok(url) = fs::read_to_string(home.join(DATABASE)) {
        command
            .env("PSYCHE_SEAT_STORAGE", "")
            .env("PSYCHE_SEAT_POSTGRES", url);
    }
    command
}

/// One open conversation.
struct Open {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<Value>,
    asked: u64,
    told: Vec<String>,
}

impl Open {
    fn start(mut command: Command, session: &str) -> Self {
        let mut child = command
            .args(["rpc", "--model", "fixture", "--session", session])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let out = std::io::BufReader::new(child.stdout.take().unwrap());
        let (send, lines) = channel();
        std::thread::spawn(move || {
            for line in out.lines().map_while(Result::ok) {
                let _ = send.send(serde_json::from_str(&line).unwrap());
            }
        });
        Self {
            stdin: child.stdin.take(),
            child,
            lines,
            asked: 0,
            told: vec![],
        }
    }

    fn until(&mut self, what: &str) -> Value {
        let end = Instant::now() + PATIENCE;
        loop {
            let left = end.saturating_duration_since(Instant::now());
            let event = self.lines.recv_timeout(left);
            let event = event.unwrap_or_else(|_| panic!("waited for {what}"));
            if event["type"] == "check_in" {
                self.told.push(event["text"].as_str().unwrap().into());
            }
            assert_ne!(event["type"], "question", "{event}");
            if event["type"] == what {
                return event;
            }
        }
    }

    fn send(&mut self, mut request: Value) {
        self.asked += 1;
        request["id"] = json!(self.asked);
        writeln!(self.stdin.as_mut().unwrap(), "{request}").unwrap();
    }

    fn say(&mut self, text: &str) -> String {
        self.send(json!({"type":"prompt","text":text}));
        self.until("done")["answer"].as_str().unwrap().into()
    }

    /// What the tool gives back.
    fn space(&mut self, args: Value) -> Value {
        let answer = self.say(&format!("CALL {args}"));
        serde_json::from_str(&answer).unwrap_or(json!(answer))
    }

    /// What `/spaces` shows.
    fn spaces(&mut self) -> Vec<Value> {
        self.send(json!({"type":"spaces"}));
        self.until("spaces")["spaces"].as_array().unwrap().clone()
    }

    /// Those that somebody or the judge opened.
    fn opened(&mut self) -> Vec<Value> {
        let all = self.spaces().into_iter();
        all.filter(|one| one["opened_by"] != "product").collect()
    }

    fn wait(&mut self, what: &str, done: impl Fn(&[Value]) -> bool) -> Vec<Value> {
        let end = Instant::now() + PATIENCE;
        loop {
            let all = self.opened();
            if done(&all) {
                return all;
            }
            assert!(Instant::now() < end, "waited for {what}: {all:?}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn hear(&mut self) -> String {
        if self.told.is_empty() {
            self.until("check_in");
        }
        self.told.remove(0)
    }

    fn close(mut self) -> Vec<String> {
        drop(self.stdin.take());
        self.child.wait().unwrap();
        while let Ok(event) = self.lines.recv_timeout(Duration::from_secs(5)) {
            if event["type"] == "check_in" {
                self.told.push(event["text"].as_str().unwrap().into());
            }
        }
        std::mem::take(&mut self.told)
    }
}

fn count(seen: &Seen, kind: &str) -> usize {
    let seen = seen.lock().unwrap();
    seen.iter().filter(|(name, _)| name == kind).count()
}

fn rooms(seen: &Seen) -> usize {
    let seen = seen.lock().unwrap();
    let room = |name: &str| name.starts_with("space_") && name != "space_grasp";
    seen.iter().filter(|(name, _)| room(name)).count()
}

fn finished(all: &[Value]) -> bool {
    !all.is_empty() && all.iter().all(|one| one["state"] == "finished")
}

fn review() -> Value {
    json!({"do":"open","kind":"review","title":"The notice","question":"Do we give notice now?",
        "evidence":[{"text":"The contract says the 30th."},{"text":"The landlord wrote the 15th."}]})
}

#[test]
fn an_issue_opens_one_room_beside_the_answer_and_small_talk_opens_none() {
    an_issue(tempfile::tempdir().unwrap().path());
}

/// The same with the records in PostgreSQL.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires PSYCHE_RECOVERY_TEST_URL for disposable local PostgreSQL 18 with pgvector"]
async fn postgres_an_issue_opens_one_room() {
    in_postgres("opened_issue", an_issue).await;
}

async fn in_postgres(name: &str, story: fn(&Path)) {
    database::database(name, move |url| async move {
        let told = tokio::task::spawn_blocking(move || {
            let dir = tempfile::tempdir().unwrap();
            fs::write(dir.path().join(DATABASE), url).unwrap();
            story(dir.path());
        });
        told.await.unwrap();
    })
    .await;
}

fn an_issue(home: &Path) {
    let (writer, seen) = writer();
    // The judge holds the issue back until the person has their answer.
    let free = Arc::new(AtomicBool::new(false));
    let held = free.clone();
    let judge = Gateway::routed(1000, move |request| {
        let issue = String::from_utf8_lossy(request).contains("if advisers looked into it");
        // No longer than whoever asks next can wait.
        let end = Instant::now() + Duration::from_secs(3);
        while issue && !held.load(Ordering::Relaxed) && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(10));
        }
        Some(judgment(request))
    });
    let mut open = Open::start(psyche(home, &writer, Some(&judge)), "first");
    assert_eq!(open.say(ISSUE), "DONE");
    assert_eq!(rooms(&seen), 0, "the answer waited for nobody");
    assert!(open.opened().is_empty());
    free.store(true, Ordering::Relaxed);
    let all = open.wait("the room", finished);
    assert_eq!(all.len(), 1, "{all:?}");
    let room = &all[0];
    assert_eq!(room["reality"], "hypothetical");
    assert_eq!(room["opened_by"], "judge");
    assert!(
        room["latest"].as_str().unwrap().contains("only supposed"),
        "{room}"
    );
    // Lachesis tells it once, with the place to read all of it.
    let id = room["id"].as_str().unwrap().to_owned();
    let told = open.hear();
    assert!(told.contains(&id));
    // The model that worded it said nothing of that.
    assert!(told.contains("(Hypothetical)"), "{told}");

    // Small talk and a plain question cost no writing model beside their answers.
    let before = rooms(&seen);
    for small in ["Good morning.", "What does ls do?"] {
        open.say(small);
    }
    // The judge has read both.
    let end = Instant::now() + PATIENCE;
    while !judge.requests().iter().any(|one| {
        let one = one.to_string();
        one.contains("if advisers looked into it") && one.contains("What does ls do?")
    }) {
        assert!(Instant::now() < end, "waited for the judge");
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(open.opened().len(), 1);
    assert_eq!(rooms(&seen), before);
    assert!(open.close().is_empty(), "told once");

    // Nothing of it comes up again in the next conversation.
    let mut open = Open::start(psyche(home, &writer, Some(&judge)), "second");
    open.say("Good evening.");
    assert_eq!(open.opened().len(), 1);
    assert!(open.close().is_empty());
    assert_eq!(rooms(&seen), before);
}

#[test]
fn without_a_judge_nothing_opens_by_itself_and_a_requested_room_still_does() {
    let broken = Gateway::routed(1000, |_| Some("unavailable".into()));
    for judge in [None, Some(&broken)] {
        let dir = tempfile::tempdir().unwrap();
        let (writer, seen) = writer();
        let mut open = Open::start(psyche(dir.path(), &writer, judge), "first");
        assert_eq!(open.say(ISSUE), "DONE");
        assert!(open.opened().is_empty());
        assert_eq!(rooms(&seen), 0);
        let opened = open.space(review());
        assert_eq!(opened["opened"], true, "{opened}");
        let all = open.wait("the review", finished);
        assert_eq!(all.len(), 1);
        assert_eq!(all[0]["reality"], "real");
        assert_eq!(all[0]["opened_by"], "person");
        // The person waits for it, so no judge has to agree that it is told.
        assert!(open.hear().contains(opened["id"].as_str().unwrap()));
        assert!(open.close().is_empty(), "told once");
    }
}

#[test]
fn a_talk_ends_once_all_agree() {
    let dir = tempfile::tempdir().unwrap();
    let ((writer, seen), judge) = (writer(), judge());
    let mut open = Open::start(psyche(dir.path(), &writer, Some(&judge)), "first");
    let mut asked = review();
    asked["kind"] = json!("what_if");
    open.space(asked);
    open.wait("the talk", finished);
    // Each of the two spoke once. Nobody took the other eighteen turns.
    assert_eq!(count(&seen, "space_turn"), 2);
    open.hear();
    assert!(open.close().is_empty(), "told once");
}

#[test]
fn spaces_are_opened_shown_stopped_and_forgotten_by_talking() {
    by_talking(tempfile::tempdir().unwrap().path());
}

/// The same with the records in PostgreSQL.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires PSYCHE_RECOVERY_TEST_URL for disposable local PostgreSQL 18 with pgvector"]
async fn postgres_spaces_are_opened_and_forgotten_by_talking() {
    in_postgres("opened_talking", by_talking).await;
}

fn by_talking(home: &Path) {
    let (writer, _) = writer();
    let mut open = Open::start(psyche(home, &writer, None), "first");
    // A mistake comes back to the model, which can correct it.
    let mut thin = review();
    thin["evidence"] = json!([{"text":"The contract says the 30th."}]);
    let refused = open.space(thin).to_string();
    assert!(refused.contains("two different pieces"), "{refused}");
    let id = open.space(review())["id"].as_str().unwrap().to_owned();
    let again = open.space(json!({"do":"open","id":id}));
    assert_eq!(again["already_open"], true, "{again}");
    open.wait("the review", finished);
    let shown = open.space(json!({"do":"show","id":id}));
    assert_eq!(shown["question"], "Do we give notice now?");
    assert!(
        shown["found"][0]["text"].as_str().unwrap().contains("15th"),
        "{shown}"
    );
    let listed = open.space(json!({"do":"list"}));
    let listed = listed["spaces"].as_array().unwrap();
    // The folder is followed without being asked.
    assert!(
        listed
            .iter()
            .any(|one| one["kind"] == "watch" && one["opened_by"] == "product")
    );
    assert!(listed.iter().any(|one| one["id"] == json!(id)));

    let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
    let begin = now.unwrap().as_millis() as u64 - 3 * 86_400_000;
    let life = json!({"do":"open","kind":"life","title":"The harbor","people":{"begin":begin,
        "cast":[{"id":"ada","character":"Curious","home":"house"}],
        "places":[{"id":"house","name":"The house"}]}});
    let harbor = open.space(life)["id"].as_str().unwrap().to_owned();
    let all = open.wait("the story", |all| all.len() == 2);
    assert!(all.iter().any(|one| one["reality"] == "fiction"), "{all:?}");

    // What the people there lived through stands on record until it is forgotten.
    let records = |id: &str| {
        let output = psyche(home, &writer, None).args(["space", id]).output();
        String::from_utf8(output.unwrap().stdout).unwrap()
    };
    let end = Instant::now() + PATIENCE;
    while !records(&harbor).contains("life_") {
        assert!(Instant::now() < end, "waited for the first day");
        std::thread::sleep(Duration::from_millis(100));
    }

    // A stopped space keeps what it found. A forgotten one is gone.
    assert_eq!(open.space(json!({"do":"stop","id":id}))["stopped"], true);
    let all = open.opened();
    let stopped = all.iter().find(|one| one["id"] == json!(id)).unwrap();
    assert_eq!(stopped["state"], "stopped");
    assert!(stopped["latest"].as_str().unwrap().contains("15th"));
    assert_eq!(open.space(json!({"do":"open","id":id}))["started"], true);
    for id in [&id, &harbor] {
        let gone = open.space(json!({"do":"forget","id":id}));
        assert_eq!(gone["forgotten"], true, "{gone}");
    }
    assert!(open.opened().is_empty());
    let missing = open.space(json!({"do":"show","id":id})).to_string();
    assert!(missing.contains("there is no space"), "{missing}");
    open.close();
    assert!(!records(&id).contains("15th"), "{}", records(&id));
    assert!(!records(&harbor).contains("life_"), "{}", records(&harbor));
}

/// A document that nobody has touched for a while, so nobody waits for its end.
fn write(home: &Path, name: &str, text: &str) {
    let path = home.join("work/notes").join(name);
    fs::write(&path, text).unwrap();
    let file = fs::File::options().write(true).open(path).unwrap();
    file.set_modified(SystemTime::now() - Duration::from_secs(20 * 60))
        .unwrap();
}

#[test]
fn a_folder_is_caught_up_with_once_and_never_speaks_first_during_work() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let (writer, seen) = writer();
    let start = |session: &str| Open::start(psyche(home, &writer, None), session);
    let idle = |open: &mut Open| {
        let end = Instant::now() + PATIENCE;
        loop {
            open.send(json!({"type":"debug"}));
            let state = open.until("debug");
            let clotho = &state["cradle"];
            if clotho["state"] == "idle" && clotho["done"].as_u64().unwrap() >= 2 {
                return clotho.clone();
            }
            assert!(Instant::now() < end, "waited for the first look: {state}");
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    let mut open = start("first");
    open.say("Good morning.");
    let board = idle(&mut open);
    assert!(
        board["folder"].as_str().unwrap().ends_with("work"),
        "{board}"
    );
    assert_eq!(board["active"], 1);
    // What changes during the work is read and waits quietly.
    write(home, "tide.md", "High tide at noon.");
    open.say("I am making coffee.");
    let end = Instant::now() + PATIENCE;
    while count(&seen, "space_grasp") == 0 {
        assert!(Instant::now() < end, "waited for the document");
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(open.close().is_empty(), "nobody asked for news");

    // Two documents change while nobody is here.
    write(home, "ferry.md", MONDAY);
    write(home, "pier.md", "The pier is closed.");
    let mut open = start("second");
    let line = open.hear();
    assert!(line.starts_with("Since you were last here: "), "{line}");
    assert!(line.contains("One more document changed."), "{line}");
    assert!(!line.contains('\n'));
    open.say("Thank you.");
    assert!(open.close().is_empty(), "one line");

    // It is not said again.
    let mut open = start("third");
    open.say("Good evening.");
    assert!(open.close().is_empty());
}

/// Holds back every answer for a room until it is opened.
#[derive(Clone, Default)]
struct Gate(Arc<Mutex<(bool, Vec<Sender<()>>)>>);

impl Gate {
    fn open(&self) {
        let mut gate = self.0.lock().unwrap();
        gate.0 = true;
        for held in gate.1.drain(..) {
            // Who asked may be gone already.
            let _ = held.send(());
        }
    }
}

fn patient(gate: &Gate) -> (MockGateway, Seen) {
    let (gate, seen) = (gate.clone(), Seen::default());
    let log = seen.clone();
    let gateway = MockGateway::concurrent(move |request: &Request| {
        let body = &request.body;
        let name = body["text"]["format"]["name"].as_str().unwrap_or("chat");
        log.lock().unwrap().push((name.into(), body.clone()));
        if name == "chat" {
            return said(&[chat(body)]);
        }
        let answer = match name {
            "life_day" => text(
                &json!({"tries":[],"comments":[],"reworded":[],"plans":[
                {"move":"new","purpose":"Learn to row","next":
                    {"days":1,"at":"10:00","place":"house","what":"Mend the oars"}}]})
                .to_string(),
            ),
            _ => advice(body),
        };
        let mut gate = gate.0.lock().unwrap();
        let (Reply::Raw(raw), false) = (said(std::slice::from_ref(&answer)), gate.0) else {
            return said(&[answer]);
        };
        let (send, held) = channel();
        gate.1.push(send);
        Reply::GatedRaw(": wait\n\n".into(), held, raw)
    });
    (gateway, seen)
}

fn concluded(command: impl Fn() -> Command, id: &str) {
    let end = Instant::now() + PATIENCE;
    loop {
        let output = command().args(["space", id]).output();
        let output = String::from_utf8(output.unwrap().stdout).unwrap();
        if output.contains("space_advice") {
            return;
        }
        assert!(Instant::now() < end, "waited for the advice: {output}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn rooms_go_on_with_the_windows_closed() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let gate = Gate::default();
    let (writer, _) = patient(&gate);
    // The second window closes while a process goes on with what the first one left.
    let mut ids = vec![];
    for (session, question) in [("first", "Do we give notice?"), ("second", "Do we stay?")] {
        let mut open = Open::start(psyche(home, &writer, None), session);
        let mut asked = review();
        asked["question"] = json!(question);
        ids.push(open.space(asked)["id"].as_str().unwrap().to_owned());
        open.close();
    }
    gate.open();
    for id in &ids {
        concluded(|| psyche(home, &writer, None), id);
    }
    // Nothing is left, so there is nothing to run.
    let left = psyche(home, &writer, None)
        .env("PSYCHE_MODEL", "fixture")
        .args(["space", "run", "--opened"])
        .output()
        .unwrap();
    assert!(left.status.success(), "{left:?}");
}

#[test]
fn a_talk_also_ends_early_with_the_window_closed() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let gate = Gate::default();
    let ((writer, seen), judge) = (patient(&gate), judge());
    let mut open = Open::start(psyche(home, &writer, Some(&judge)), "first");
    let mut asked = review();
    asked["kind"] = json!("what_if");
    let id = open.space(asked)["id"].as_str().unwrap().to_owned();
    open.close();
    gate.open();
    concluded(|| psyche(home, &writer, None), &id);
    // One of them may have been cut off by the end of the window.
    assert!(count(&seen, "space_turn") <= 3);
}

#[test]
fn what_one_command_asked_for_goes_on_after_it() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let gate = Gate::default();
    gate.open();
    let (writer, _) = patient(&gate);
    let output = psyche(home, &writer, None)
        .args(["run", "--model", "fixture", "--session", "one"])
        .arg(format!("CALL {}", review()))
        .output()
        .unwrap();
    let answer = String::from_utf8(output.stdout).unwrap();
    let at = answer.find("review-").unwrap_or_else(|| panic!("{answer}"));
    concluded(
        || psyche(home, &writer, None),
        &answer[at..at + "review-".len() + 8],
    );
}

#[test]
fn an_issue_between_two_greetings_is_not_missed_and_goes_with_its_message() {
    let dir = tempfile::tempdir().unwrap();
    let (writer, _) = writer();
    let free = Arc::new(AtomicBool::new(false));
    let held = free.clone();
    let judge = Gateway::routed(1000, move |request| {
        let issue = String::from_utf8_lossy(request).contains("if advisers looked into it");
        // No longer than whoever asks next can wait.
        let end = Instant::now() + Duration::from_secs(3);
        while issue && !held.load(Ordering::Relaxed) && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(10));
        }
        Some(judgment(request))
    });
    let mut command = psyche(dir.path(), &writer, Some(&judge));
    command.env("PSYCHE_SPACES", "field=off");
    let mut open = Open::start(command, "first");
    for words in ["Good morning.", ISSUE, "Thank you."] {
        open.say(words);
    }
    free.store(true, Ordering::Relaxed);
    let all = open.wait("the room", finished);
    assert_eq!(all.len(), 1, "{all:?}");
    // The side panel shows it although no folder is followed.
    open.send(json!({"type":"debug"}));
    let state = open.until("debug");
    let latest = state["cradle"]["recent"].as_str().unwrap_or_default();
    assert!(latest.contains("only supposed"), "{state}");
    // The question goes, and the room with it.
    open.send(json!({"type":"history"}));
    let history = open.until("history");
    let messages = history["messages"].as_array().unwrap().iter();
    let asked = messages
        .filter(|one| one["text"].as_str().unwrap().contains("The landlord wrote"))
        .find(|one| one["role"] == "user")
        .unwrap();
    open.send(json!({"type":"forget","seq":asked["seq"]}));
    open.until("forgotten");
    assert!(open.opened().is_empty());
    open.close();
}

/// An agent of another product that may open spaces.
fn second_agent(home: &Path, writer: &MockGateway) -> Command {
    of_product(home, writer, "mara")
}

/// One of the two agents of that product.
fn of_product(home: &Path, writer: &MockGateway, agent: &str) -> Command {
    let product = home.join("product");
    fs::create_dir_all(product.join("agents")).unwrap();
    let head = "format: unstable-1\nname: harbor\nmade_for: 0.0.1-alpha.1\n";
    fs::write(product.join("product.yaml"), head).unwrap();
    for (id, name) in [("mara", "Mara"), ("noor", "Noor")] {
        let text = format!("name: {name}\ntools: [read, space]\n");
        fs::write(product.join(format!("agents/{id}.yaml")), text).unwrap();
    }
    let mut command = psyche(home, writer, None);
    command
        .env("PSYCHE_PRODUCT", product)
        .env("PSYCHE_AGENT", agent)
        .env("PSYCHE_ENGINES", "pieria,clotho");
    command
}

#[test]
fn each_agent_has_its_own_rooms_gone_on_with() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let gate = Gate::default();
    let (writer, _) = patient(&gate);
    // The second window closes while a process goes on with the room of the other agent.
    let first = || psyche(home, &writer, None);
    let second = || second_agent(home, &writer);
    let leave = |command, session| {
        let mut open = Open::start(command, session);
        let id = open.space(review())["id"].as_str().unwrap().to_owned();
        open.close();
        id
    };
    let ids = [leave(first(), "first"), leave(second(), "second")];
    assert_ne!(ids[0], ids[1]);
    gate.open();
    concluded(first, &ids[0]);
    concluded(second, &ids[1]);
}

#[test]
fn a_story_that_was_forgotten_in_the_middle_of_a_step_leaves_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let gate = Gate::default();
    let (writer, seen) = patient(&gate);
    let mut command = of_product(home, &writer, "mara");
    command.env("PSYCHE_SPACES", "field=off");
    let mut open = Open::start(command, "first");
    let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
    let begin = now.unwrap().as_millis() as u64 - 3 * 86_400_000;
    let life = json!({"do":"open","kind":"life","title":"The harbor","people":{"begin":begin,
        "cast":[{"id":"ada","character":"Curious","home":"house"}],
        "places":[{"id":"house","name":"The house"}]}});
    let id = open.space(life)["id"].as_str().unwrap().to_owned();
    let end = Instant::now() + PATIENCE;
    while seen.lock().unwrap().iter().all(|(name, _)| name == "chat") {
        assert!(Instant::now() < end, "waited for the first step");
        std::thread::sleep(Duration::from_millis(20));
    }
    // Another agent of the product forgets it, so the window does not know of it before its step is through.
    let gone = of_product(home, &writer, "noor")
        .args(["space", "forget", &id])
        .output()
        .unwrap();
    assert!(gone.status.success(), "{gone:?}");
    gate.open();
    std::thread::sleep(Duration::from_secs(1));
    open.close();
    let left = of_product(home, &writer, "mara")
        .args(["space", &id])
        .output();
    let left = String::from_utf8(left.unwrap().stdout).unwrap();
    assert_eq!(left, "");
}

#[test]
fn a_finished_room_that_is_started_again_is_told() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let (writer, _) = writer();
    let mut command = psyche(home, &writer, None);
    command.env("PSYCHE_CONTACTS", "off");
    let mut open = Open::start(command, "first");
    let id = open.space(review())["id"].as_str().unwrap().to_owned();
    open.wait("the review", finished);
    assert_eq!(open.space(json!({"do":"stop","id":id}))["stopped"], true);
    open.close();
    let mut open = Open::start(psyche(home, &writer, None), "second");
    open.say("Good morning.");
    assert_eq!(open.opened()[0]["state"], "stopped");
    std::thread::sleep(Duration::from_millis(500));
    assert!(open.told.is_empty());
    assert_eq!(open.space(json!({"do":"open","id":id}))["started"], true);
    assert!(open.hear().contains(&id));
    open.close();
}

#[test]
fn a_folder_is_followed_again_after_it_was_forgotten_and_rests_elsewhere() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let (writer, _) = writer();
    let mut open = Open::start(psyche(home, &writer, None), "first");
    let watch = || json!({"do":"open","kind":"watch","title":"The harbor papers"});
    let first = open.space(watch());
    assert_eq!(first["opened"], true, "{first}");
    assert_eq!(open.space(watch())["already_open"], true);
    let gone = open.space(json!({"do":"forget","id":first["id"]}));
    assert_eq!(gone["forgotten"], true, "{gone}");
    let second = open.space(watch());
    assert_eq!(second["opened"], true, "{second}");
    assert_ne!(first["id"], second["id"]);
    let again = open.space(watch());
    assert_eq!(
        (&again["already_open"], &again["id"]),
        (&json!(true), &second["id"])
    );
    let all = open.opened();
    assert_eq!((all.len(), &all[0]["state"]), (1, &json!("watching")));
    open.close();

    // Somewhere else it rests, and the side panel names the folder that is open.
    let other = home.join("elsewhere");
    fs::create_dir(&other).unwrap();
    let mut command = psyche(home, &writer, None);
    command.current_dir(&other);
    let mut open = Open::start(command, "second");
    open.say("Good morning.");
    let all = open.opened();
    assert_eq!(all[0]["state"], "resting");
    assert!(all[0]["folder"].as_str().unwrap().ends_with("work"));
    open.send(json!({"type":"debug"}));
    let clotho = open.until("debug")["cradle"].clone();
    assert_eq!(clotho["active"], 1, "{clotho}");
    assert!(
        clotho["folder"].as_str().unwrap().ends_with("elsewhere"),
        "{clotho}"
    );
    open.close();
}

#[test]
fn a_room_that_could_not_be_opened_on_request_keeps_no_issue_away() {
    let dir = tempfile::tempdir().unwrap();
    let ((writer, _), judge) = (writer(), judge());
    let mut open = Open::start(psyche(dir.path(), &writer, Some(&judge)), "first");
    let mut asked = review();
    asked["question"] = json!("The contract says the 30th. The landlord wrote the 15th. And now?");
    let thin = json!([{"text":"The contract says the 30th."}]);
    let evidence = std::mem::replace(&mut asked["evidence"], thin);
    let refused = open.space(asked.clone()).to_string();
    assert!(refused.contains("two different pieces"), "{refused}");
    let all = open.wait("the room of the judge", finished);
    assert_eq!((all.len(), &all[0]["opened_by"]), (1, &json!("judge")));
    // One that did open stands alone.
    asked["evidence"] = evidence;
    assert_eq!(open.space(asked)["opened"], true);
    open.say("PLAIN Thank you.");
    std::thread::sleep(Duration::from_secs(1));
    let all = open.wait("both", finished);
    assert_eq!(all.len(), 2, "{all:?}");
    open.close();
}

#[test]
fn a_folder_is_followed_again_after_another_agent_forgot_its_watch() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let (writer, _) = writer();
    let mut open = Open::start(of_product(home, &writer, "mara"), "first");
    let watch = || json!({"do":"open","kind":"watch"});
    let first = open.space(watch())["id"].as_str().unwrap().to_owned();
    let gone = of_product(home, &writer, "noor")
        .args(["space", "forget", &first])
        .output()
        .unwrap();
    assert!(gone.status.success(), "{gone:?}");
    let second = open.space(watch());
    assert_eq!(second["opened"], true, "{second}");
    assert_ne!(second["id"], json!(first));
    assert_eq!(open.opened().len(), 1);
    open.close();
}

#[test]
fn engines_named_at_the_start_are_enough_to_open_spaces() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let (writer, _) = writer();
    let mut command = second_agent(home, &writer);
    let core = "core: {engines: {required: [lachesis, clotho]}}\n";
    let file = home.join("product/product.yaml");
    let head = fs::read_to_string(&file).unwrap();
    fs::write(file, head + core).unwrap();
    let output = command
        .env("PSYCHE_ENGINES", "lachesis")
        .env_remove("PSYCHE_CONTACTS")
        .args(["run", "--model", "fixture", "--session", "one"])
        .args(["--engines", "lachesis,clotho", "Hello."])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
}

#[test]
fn a_change_in_a_folder_that_was_asked_to_be_followed_opens_one_room() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let ((writer, _), judge) = (writer(), judge());
    let mut command = psyche(home, &writer, Some(&judge));
    command.env("PSYCHE_SPACES", "field=off");
    let mut open = Open::start(command, "first");
    // Two that follow the same folder find the same change.
    for always_on in [false, true] {
        let watch = json!({"do":"open","kind":"watch","always_on":always_on});
        assert_eq!(open.space(watch)["opened"], true);
    }
    // What lies there before the first look is no change.
    let end = Instant::now() + PATIENCE;
    for one in open.opened() {
        let id = one["id"].as_str().unwrap();
        loop {
            let output = psyche(home, &writer, None).args(["space", id]).output();
            let output = String::from_utf8(output.unwrap().stdout).unwrap();
            if output.contains("space_baseline") {
                break;
            }
            assert!(Instant::now() < end, "waited for the first look");
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    write(home, "conflict.md", MONDAY);
    open.say("Good morning.");
    let judged = |all: &[Value]| {
        let mut rooms = all.iter().filter(|one| one["opened_by"] == "judge");
        rooms.next().is_some_and(|one| one["state"] == "finished")
    };
    open.wait("the room", judged);
    open.say("PLAIN Thank you.");
    std::thread::sleep(Duration::from_secs(1));
    let all = open.opened();
    assert_eq!(all.len(), 3, "{all:?}");
    open.close();
}
