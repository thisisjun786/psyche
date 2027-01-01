// SPDX-License-Identifier: AGPL-3.0-only
//! A watched folder from end to end, run by the real binary: a document changes, a cheap model
//! says what it is about, the exact words reach the memory with the document as their source,
//! the agent tells the news by itself, and forgetting the document takes all of it back.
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
        "facts":facts.into_iter().collect::<Vec<_>>(),"research":null})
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

fn gateway() -> (MockGateway, Seen) {
    let seen = Seen::default();
    let log = seen.clone();
    let gateway = MockGateway::answering(move |request: &Request| {
        let body = &request.body;
        let name = body["text"]["format"]["name"].as_str().unwrap_or("chat");
        let reply = match name {
            "chat" => "DONE".to_owned(),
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
        let mut child = psyche(home, gateway)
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
    fn until(&mut self, what: &str, fits: impl Fn(&Value) -> bool) {
        let end = Instant::now() + PATIENCE;
        loop {
            let left = end.saturating_duration_since(Instant::now());
            let event = self.lines.recv_timeout(left);
            let event = event.unwrap_or_else(|_| panic!("waited for {what}"));
            if event["type"] == "check_in" {
                self.told.push(event["text"].as_str().unwrap().into());
            }
            if fits(&event) {
                return;
            }
        }
    }

    fn say(&mut self, text: &str) {
        self.asked += 1;
        let line = json!({"type":"prompt","id":self.asked,"text":text});
        writeln!(self.stdin.as_mut().unwrap(), "{line}").unwrap();
        self.until("an answer", |event| event["type"] == "done");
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

/// What the model hears when somebody asks about the ferry in a new session.
fn asks(home: &Path, gateway: &MockGateway, seen: &Seen, session: &str) -> String {
    let mut open = Open::new(home, gateway, session);
    open.say("When does the ferry to Lemnos leave?");
    open.close();
    of(seen, "chat").pop().unwrap()
}

#[test]
fn a_changed_document_reaches_the_memory_and_the_person_until_it_is_forgotten() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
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
    assert_eq!(of(&seen, "space_grasp").len(), 1);

    // The words of the document come back in another session, with the document as their source.
    let heard = asks(home, &gateway, &seen, "second");
    assert!(heard.contains(MONDAY) && heard.contains(PLAN), "{heard}");
    assert!(
        !heard.contains("When the ferry leaves."),
        "nobody's digest: {heard}"
    );

    // A change is history. The new day holds and the old one is known as the old one.
    write(home, &format!("# Ferry\n{TUESDAY}\n"), 10);
    let mut open = Open::new(home, &gateway, "third");
    open.say("Good evening.");
    wait("the second look", || has("space_grasp", 2));
    open.hear();
    open.close();
    let heard = asks(home, &gateway, &seen, "fourth");
    assert!(heard.contains(TUESDAY), "{heard}");

    // Forgetting takes the board, the memory and the news along, and nothing reads it again.
    let forget = ["space", "forget", "watch", PLAN];
    let forgot = psyche(home, &gateway).args(forget).output().unwrap();
    assert!(forgot.status.success(), "{forgot:?}");
    let left = kept(home, &gateway);
    assert!(
        left.iter().all(|one| !one.to_string().contains("Lemnos")),
        "{left:?}"
    );
    let heard = asks(home, &gateway, &seen, "fifth");
    assert!(
        !heard.contains(MONDAY) && !heard.contains(TUESDAY),
        "{heard}"
    );
    assert_eq!(of(&seen, "space_grasp").len(), 2);
    let unknown = ["space", "forget", "watch", "nothing.md"];
    let unknown = psyche(home, &gateway).args(unknown).output().unwrap();
    assert!(!unknown.status.success());
}
