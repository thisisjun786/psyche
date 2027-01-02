// SPDX-License-Identifier: AGPL-3.0-only
//! A watched folder from end to end, run by the real binary: a document changes, a cheap model
//! says what it is about, the exact words reach the memory with the document as their source,
//! the agent tells the news by itself, and forgetting the document takes all of it back.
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
        mpsc::{Receiver, channel},
    },
    time::{Duration, Instant, SystemTime},
};

const MONDAY: &str = "The ferry to Lemnos leaves on Monday.";
const TUESDAY: &str = "The ferry to Lemnos leaves on Tuesday.";
const PLAN: &str = "notes/ferry.md";
const FERRY: &str = "When does the ferry to Lemnos leave?";
/// Names the database of a home that keeps its records in PostgreSQL.
const DATABASE: &str = "database";
const PATIENCE: Duration = Duration::from_secs(60);

/// Every kind of request with its body.
type Seen = Arc<Mutex<Vec<(String, Value)>>>;

fn input(body: &Value) -> Value {
    // The last text of the request is the input of a background call.
    let text = body["input"].as_array().unwrap().last().unwrap()["content"][0]["text"].clone();
    serde_json::from_str(text.as_str().unwrap()).unwrap()
}

/// Reads like a person would: the sentence about the ferry is the fact, and a new day takes the
/// place of the old one.
fn grasp(body: &Value) -> Value {
    let input = input(body);
    let text = input["text"].as_str().unwrap();
    let day = [MONDAY, TUESDAY].into_iter().find(|day| text.contains(day));
    let before = input["before"].as_array().unwrap();
    let old = before.iter().find(|one| one["quote"] != json!(day));
    let facts = day.map(|day| json!({"quote":day,"replaces":old.map(|one| &one["number"])}));
    json!({"topic":"The ferry","gist":"When the ferry leaves.",
        "facts":facts.into_iter().collect::<Vec<_>>(),"research":null,
        "news":!text.contains("Draft")})
}

/// Tells the news at once and finds nothing else worth a yes.
fn judgment(body: &Value) -> Value {
    let asked = body["text"]["format"]["schema"]["properties"].as_object();
    let answer = |shape: &Value| match shape["properties"]["choice"]["enum"].as_array() {
        None => json!({"yes":0.0}),
        Some(options) => {
            let now = |option: &&Value| option == &"tell it now";
            let chosen = options.iter().find(now).or(options.last());
            json!({"choice":chosen,"confidence":0.95})
        }
    };
    let asked = asked.unwrap().iter();
    asked
        .map(|(name, shape)| (name.clone(), answer(shape)))
        .collect()
}

/// Answers the question about the ferry as a model does: from the memories beside it, each with
/// the place that the memory names. Anything else is done.
fn chat(body: &Value) -> String {
    let input = body["input"].as_array().unwrap().iter();
    let words = input.filter_map(|one| one["content"].as_array()).flatten();
    let words: Vec<_> = words.filter_map(|one| one["text"].as_str()).collect();
    if !words.contains(&FERRY) {
        return "DONE".into();
    }
    let notes = words
        .iter()
        .filter_map(|text| serde_json::from_str::<Value>(text).ok());
    let memories = notes.filter_map(|note| note["memory_data"].as_array().cloned());
    let told = memories.flatten().filter_map(|one| {
        let said = one["hearsay"].as_str().or(one["text"].as_str())?;
        let day = ["Monday", "Tuesday"]
            .into_iter()
            .find(|day| said.contains(day))?;
        Some(format!("On {day}, says {}.", one["origin"].as_str()?))
    });
    let told: Vec<_> = told.collect();
    match told.is_empty() {
        true => "Nobody told me.".into(),
        false => told.join(" "),
    }
}

fn gateway() -> (MockGateway, Seen) {
    let seen = Seen::default();
    let log = seen.clone();
    let gateway = MockGateway::answering(move |request: &Request| {
        let body = &request.body;
        let name = body["text"]["format"]["name"].as_str().unwrap_or("chat");
        let reply = match name {
            "chat" => chat(body),
            "space_grasp" => grasp(body).to_string(),
            "judgment" => judgment(body).to_string(),
            "news" => json!({"say":format!("The ferry plan moved, see {PLAN}.")}).to_string(),
            _ => "{}".into(),
        };
        log.lock().unwrap().push((name.into(), body.clone()));
        let event = json!({"type":"response.completed","response":{"output":[
            {"type":"message","role":"assistant","content":[{"type":"output_text","text":reply}]}]}});
        Reply::Raw(format!("data: {event}\n\n"))
    });
    (gateway, seen)
}

fn of(seen: &Seen, name: &str) -> Vec<String> {
    let seen = seen.lock().unwrap();
    let named = seen.iter().filter(|(kind, _)| kind == name);
    named.map(|(_, body)| body.to_string()).collect()
}

/// How many versions of documents the model was shown. One that a turn of the person cut off is
/// shown again, and that is the same reading.
fn versions_read(seen: &Seen) -> usize {
    let seen = seen.lock().unwrap();
    let inputs = seen.iter().filter(|(kind, _)| kind == "space_grasp");
    let versions = inputs.map(|(_, body)| {
        let input = input(body);
        format!("{} {}", input["id"], input["number"])
    });
    versions.collect::<std::collections::BTreeSet<_>>().len()
}

fn product(home: &Path) {
    let folder = home.join("product");
    fs::create_dir_all(folder.join("agents")).unwrap();
    let version = env!("CARGO_PKG_VERSION");
    let core = "core:
  engines: {required: [lachesis, atropos], optional: [clotho]}
  behavior: [mood_and_closeness]
  spaces:
    - {id: watch, reality: real, protocol: observe, missed_time: skip}
";
    let head = format!("format: unstable-1\nname: harbor\nmade_for: {version}\n");
    fs::write(folder.join("product.yaml"), format!("{head}{core}")).unwrap();
    let agent = "name: Mara\npersonality: Trusts tide tables\n";
    fs::write(folder.join("agents/mara.yaml"), agent).unwrap();
    fs::create_dir_all(home.join("work/notes")).unwrap();
}

/// A document that nobody has touched for a while, so nobody waits for its end.
fn write(home: &Path, text: &str, minutes_ago: u64) {
    let path = home.join("work").join(PLAN);
    fs::write(&path, text).unwrap();
    let file = fs::File::options().write(true).open(path).unwrap();
    let at = SystemTime::now() - Duration::from_secs(60 * minutes_ago);
    file.set_modified(at).unwrap();
}

fn psyche(home: &Path, gateway: &MockGateway) -> Command {
    // Nobody waits ten minutes for the first contact here.
    let policy = r#"{"cap":9,"window_ms":60000,"first_gap_ms":1}"#;
    let mut command = support::binary();
    command
        .current_dir(home.join("work"))
        .env("PSYCHE_HOME", home)
        .env("PSYCHE_PRODUCT", home.join("product"))
        .env("PSYCHE_AGENT", "mara")
        .env("PSYCHE_FORMAT", "openai-responses")
        .env("PSYCHE_CONTACTS", policy)
        .env("ICARUS_BASE_URL", gateway.base_url())
        .env("ICARUS_API_KEY", "local");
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
    fn new(home: &Path, gateway: &MockGateway, session: &str) -> Self {
        Self::start(psyche(home, gateway), session)
    }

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

    /// Reads events until one fits, and keeps what the agent said by itself.
    fn until(&mut self, what: &str, fits: impl Fn(&Value) -> bool) -> Value {
        let end = Instant::now() + PATIENCE;
        loop {
            let left = end.saturating_duration_since(Instant::now());
            let event = self.lines.recv_timeout(left);
            let event = event.unwrap_or_else(|_| panic!("waited for {what}"));
            if event["type"] == "check_in" {
                self.told.push(event["text"].as_str().unwrap().into());
            }
            if fits(&event) {
                return event;
            }
        }
    }

    /// Says it and returns the answer that the person gets.
    fn say(&mut self, text: &str) -> String {
        self.asked += 1;
        let line = json!({"type":"prompt","id":self.asked,"text":text});
        writeln!(self.stdin.as_mut().unwrap(), "{line}").unwrap();
        let done = self.until("an answer", |event| event["type"] == "done");
        done["answer"].as_str().unwrap().into()
    }

    /// The state of the engines, as `/debug` shows it.
    fn debug(&mut self) -> Value {
        self.asked += 1;
        let line = json!({"type":"debug","id":self.asked});
        writeln!(self.stdin.as_mut().unwrap(), "{line}").unwrap();
        loop {
            let event = self.lines.recv_timeout(PATIENCE).unwrap();
            if event["type"] == "debug" {
                return event;
            }
        }
    }

    /// Waits for the next thing the agent says by itself, which may come with an answer.
    fn hear(&mut self) -> String {
        if self.told.is_empty() {
            self.until("the news", |event| event["type"] == "check_in");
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

fn kept(home: &Path, gateway: &MockGateway) -> Vec<Value> {
    let output = psyche(home, gateway).args(["space", "watch"]).output();
    let output = output.unwrap();
    assert!(output.status.success(), "{output:?}");
    let text = String::from_utf8(output.stdout).unwrap();
    let lines = text.lines();
    lines.map(|l| serde_json::from_str(l).unwrap()).collect()
}

fn wait(what: &str, done: impl Fn() -> bool) {
    let end = Instant::now() + PATIENCE;
    while !done() {
        assert!(Instant::now() < end, "waited for {what}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// What the model hears when somebody asks about the ferry in a new session, and what the
/// person is then told.
fn asks(home: &Path, gateway: &MockGateway, seen: &Seen, session: &str) -> (String, String) {
    let mut open = Open::new(home, gateway, session);
    let answer = open.say(FERRY);
    open.close();
    (of(seen, "chat").pop().unwrap(), answer)
}

#[test]
fn a_changed_document_reaches_the_memory_and_the_person_until_it_is_forgotten() {
    a_changed_document(tempfile::tempdir().unwrap().path());
}

/// The first reading of the document never ends by itself. Only what the person says frees it.
#[test]
fn a_turn_of_the_person_stops_a_space_at_its_model_which_reads_again_afterwards() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    product(home);
    let seen = Seen::default();
    let log = seen.clone();
    let gateway = MockGateway::concurrent(move |request: &Request| {
        let body = &request.body;
        let name = body["text"]["format"]["name"].as_str().unwrap_or("chat");
        let mut log = log.lock().unwrap();
        log.push((name.into(), body.clone()));
        let reply = match name {
            "space_grasp" if log.iter().filter(|(kind, _)| kind == name).count() == 1 => {
                return Reply::Hold(vec![]);
            }
            "chat" => "DONE".to_owned(),
            "space_grasp" => grasp(body).to_string(),
            "judgment" => judgment(body).to_string(),
            _ => "{}".into(),
        };
        let event = json!({"type":"response.completed","response":{"output":[
            {"type":"message","role":"assistant","content":[{"type":"output_text","text":reply}]}]}});
        Reply::Raw(format!("data: {event}\n\n"))
    });
    let grasped = || {
        let kept = kept(home, &gateway);
        kept.iter()
            .filter(|one| one["kind"] == "space_grasp")
            .count()
    };
    let mut open = Open::new(home, &gateway, "first");
    open.say("Good morning.");
    wait("the first look", || {
        let kept = kept(home, &gateway);
        kept.iter().any(|one| one["kind"] == "space_baseline")
    });
    write(home, &format!("# Ferry\n{MONDAY}\n"), 20);
    open.say("I am making coffee.");
    // Either of these turns may be the one that frees it.
    wait("the first reading", || !of(&seen, "space_grasp").is_empty());
    open.say("Are you there?");
    wait("a reading that ends", || grasped() == 1);
    assert!(of(&seen, "space_grasp").len() > 1);
    assert_eq!(versions_read(&seen), 1);
    open.close();
}

/// The same with the records in PostgreSQL.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires PSYCHE_RECOVERY_TEST_URL for disposable local PostgreSQL 18 with pgvector"]
async fn postgres_a_changed_document_reaches_the_memory_and_the_person() {
    in_postgres("field_document", a_changed_document).await;
}

/// Runs a story in a home that names a fresh database.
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

fn a_changed_document(home: &Path) {
    product(home);
    let (gateway, seen) = gateway();
    let has = |kind: &str, count: usize| {
        let kept = kept(home, &gateway);
        kept.iter().filter(|one| one["kind"] == kind).count() >= count
    };

    let mut open = Open::new(home, &gateway, "first");
    open.say("Good morning.");
    wait("the first look", || has("space_baseline", 1));
    write(home, &format!("# Ferry\n{MONDAY}\n"), 20);
    open.say("I am making coffee.");
    assert_eq!(open.hear(), format!("The ferry plan moved, see {PLAN}."));
    assert!(open.close().is_empty(), "told once");
    // The voice of Mara wrote it from what the board says, with the place to look it up.
    let news = of(&seen, "news").pop().unwrap();
    assert!(
        news.contains("Trusts tide tables") && news.contains(PLAN),
        "{news}"
    );
    assert_eq!(versions_read(&seen), 1);

    // Another layout, what a build wrote and a version that says nothing new bring none.
    let told = of(&seen, "news").len();
    let plan = format!("Ferry\n=====\n\n*  {MONDAY}  \n");
    write(home, &plan, 19);
    fs::create_dir_all(home.join("work/dist")).unwrap();
    fs::write(home.join("work/dist/report.html"), "1 chunk").unwrap();
    let mut open = Open::new(home, &gateway, "quiet");
    open.say("Anything else?");
    write(home, &format!("# Ferry\n{MONDAY}\nDraft\n"), 18);
    open.say("And now?");
    wait("the draft", || has("space_grasp", 2));
    assert!(open.close().is_empty(), "nothing to tell");
    assert_eq!(of(&seen, "news").len(), told);
    assert_eq!(versions_read(&seen), 2);

    // The words of the document come back in another session, with the document as their source.
    let (heard, answer) = asks(home, &gateway, &seen, "second");
    assert!(heard.contains(MONDAY) && heard.contains(PLAN), "{heard}");
    assert!(
        !heard.contains("When the ferry leaves."),
        "nobody's digest: {heard}"
    );
    // The place reaches the person too, so they can look it up.
    assert_eq!(answer, format!("On Monday, says {PLAN}."));

    // A change is history. The new day holds and the old one is known as the old one.
    write(home, &format!("# Ferry\n{TUESDAY}\n"), 10);
    let mut open = Open::new(home, &gateway, "third");
    open.say("Good evening.");
    wait("the second look", || has("space_grasp", 3));
    open.hear();
    open.close();
    let (heard, answer) = asks(home, &gateway, &seen, "fourth");
    assert!(heard.contains(TUESDAY), "{heard}");
    assert_eq!(answer, format!("On Tuesday, says {PLAN}."));

    // Forgetting takes the board, the memory and the news along, and nothing reads it again.
    let forget = ["space", "forget", "watch", PLAN];
    let forgot = psyche(home, &gateway).args(forget).output().unwrap();
    assert!(forgot.status.success(), "{forgot:?}");
    let left = kept(home, &gateway);
    assert!(
        left.iter().all(|one| !one.to_string().contains("Lemnos")),
        "{left:?}"
    );
    let (heard, answer) = asks(home, &gateway, &seen, "fifth");
    assert_eq!(answer, "Nobody told me.");
    assert!(
        !heard.contains(MONDAY) && !heard.contains(TUESDAY),
        "{heard}"
    );
    assert_eq!(versions_read(&seen), 3);
    let unknown = ["space", "forget", "watch", "nothing.md"];
    let unknown = psyche(home, &gateway).args(unknown).output().unwrap();
    assert!(!unknown.status.success());
}

/// The coding agent follows its folder with nothing set up: no product, no `cradle.json` and no
/// named engines. Daily life in a village stays off.
#[test]
fn the_coding_agent_follows_its_folder_without_any_setting() {
    a_followed_folder(tempfile::tempdir().unwrap().path());
}

/// The same with the records in PostgreSQL.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires PSYCHE_RECOVERY_TEST_URL for disposable local PostgreSQL 18 with pgvector"]
async fn postgres_the_coding_agent_follows_its_folder() {
    in_postgres("field_folder", a_followed_folder).await;
}

fn a_followed_folder(home: &Path) {
    fs::create_dir_all(home.join("work/notes")).unwrap();
    // It lay there before, just saved, and is no news.
    write(home, "# Ferry\nNo ferry yet.\n", 0);
    let (gateway, seen) = gateway();
    let start = |switch: Option<&str>, session: &str| {
        let mut command = psyche(home, &gateway);
        command
            .env_remove("PSYCHE_PRODUCT")
            .env_remove("PSYCHE_PRESET")
            .env_remove("PSYCHE_APPROVALS")
            .env_remove("PSYCHE_AGENT");
        if let Some(switch) = switch {
            command.env("PSYCHE_SPACES", switch);
        }
        Open::start(command, session)
    };

    let mut open = start(None, "first");
    open.say("Good morning.");
    // What lies there at the first look is no news, so wait until the folder and the
    // board have both taken theirs.
    let end = Instant::now() + PATIENCE;
    loop {
        let state = open.debug();
        let field = &state["cradle"];
        if field["state"] == "idle" && field["done"].as_u64().unwrap() >= 2 {
            break;
        }
        assert!(Instant::now() < end, "waited for the first look: {state}");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(of(&seen, "space_grasp").is_empty());
    write(home, &format!("# Ferry\n{MONDAY}\n"), 20);
    open.say("I am making coffee.");
    wait("the changed document", || {
        let read = of(&seen, "space_grasp");
        read.iter().any(|one| one.contains(MONDAY))
    });
    assert!(open.close().is_empty(), "nobody asked for news");
    let kinds: Vec<_> = seen
        .lock()
        .unwrap()
        .iter()
        .map(|one| one.0.clone())
        .collect();
    let village = |kind: &String| kind.contains("scene") || kind.contains("day");
    assert!(!kinds.iter().any(village), "{kinds:?}");

    let mut open = start(Some("field=off"), "second");
    open.say("Good evening.");
    let state = open.debug();
    assert_eq!(state.get("cradle"), None, "{state}");
    open.close();
}

/// Somebody saves a new document while the conversation is open and idle.
fn a_new_file(home: &Path) {
    fs::create_dir_all(home.join("work/notes")).unwrap();
    let (gateway, seen) = gateway();
    let mut command = psyche(home, &gateway);
    for setting in [
        "PSYCHE_PRODUCT",
        "PSYCHE_PRESET",
        "PSYCHE_APPROVALS",
        "PSYCHE_AGENT",
    ] {
        command.env_remove(setting);
    }
    let mut open = Open::start(command, "first");
    open.say("Good morning.");
    // The folder is noted beside the answer, so a file saved in that same moment can
    // count as already there. The next one is then the first that is new.
    let heard = (0..5).any(|number| {
        let name = format!("notes/tide-{number}.md");
        fs::write(home.join("work").join(&name), MONDAY).unwrap();
        open.say("What is new?");
        let chat = of(&seen, "chat").pop().unwrap();
        chat.contains("Changed since your last turn") && chat.contains(&name)
    });
    open.close();
    assert!(heard, "{:?}", of(&seen, "chat").pop());
}

#[test]
fn an_open_conversation_hears_of_a_new_file_at_its_next_turn() {
    a_new_file(tempfile::tempdir().unwrap().path());
}

/// The same with the records in PostgreSQL.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires PSYCHE_RECOVERY_TEST_URL for disposable local PostgreSQL 18 with pgvector"]
async fn postgres_an_open_conversation_hears_of_a_new_file() {
    in_postgres("field_new", a_new_file).await;
}

#[test]
fn a_research_model_without_a_key_is_refused_before_any_words_are_kept() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path().canonicalize().unwrap();
    product(&home);
    let (gateway, seen) = gateway();
    for _ in 0..2 {
        let output = psyche(&home, &gateway)
            .env("PSYCHE_RESEARCH_MODEL", "deep")
            .args(["run", "--model", "fixture", "--session", "job"])
            .arg("Water the pear tree.")
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&output.stderr);
        assert!(
            !output.status.success() && said.contains("PSYCHE_RESEARCH_MODEL needs"),
            "{said}"
        );
    }
    assert!(of(&seen, "chat").is_empty());
    // With the setting gone the same conversation begins as if nothing was sent.
    let output = psyche(&home, &gateway)
        .args(["run", "--model", "fixture", "--session", "job", "Hello."])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let told = of(&seen, "chat").concat();
    assert!(
        told.contains("Hello.") && !told.contains("pear tree"),
        "{told}"
    );
}
