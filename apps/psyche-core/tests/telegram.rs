// SPDX-License-Identifier: AGPL-3.0-only
//! The Telegram gateway from end to end, with a Telegram server and a model
//! server on this computer. Nothing here reaches the network.
#[allow(dead_code)]
mod support;

#[path = "telegram/files.rs"]
mod files;
#[path = "telegram/promises.rs"]
mod promises;
#[path = "telegram/voice.rs"]
mod voice;

use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    os::unix::fs::PermissionsExt,
    path::Path,
    process::{Child, Command, Stdio},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicI64, Ordering},
    },
    time::{Duration, Instant},
};

const TOKEN: &str = "12345:test-only_KEY";
const OWNER: i64 = 5;
const STRANGER: i64 = 6;
const LIMIT: Duration = Duration::from_secs(40);

/// A status, a type and a body.
type Reply = (u16, &'static str, Vec<u8>);

/// Answer each request on its own thread with a status, a type and a body.
fn http(answer: impl Fn(&str, &str) -> Reply + Send + Sync + 'static) -> String {
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", server.local_addr().unwrap());
    let answer = Arc::new(answer);
    std::thread::spawn(move || {
        for stream in server.incoming() {
            let answer = answer.clone();
            std::thread::spawn(move || {
                // A client that went away ends only its own thread.
                let _ = exchange(stream.unwrap(), &*answer);
            });
        }
    });
    url
}

fn exchange(mut stream: TcpStream, answer: &dyn Fn(&str, &str) -> Reply) -> std::io::Result<()> {
    let mut input = BufReader::new(stream.try_clone()?);
    let mut line = String::new();
    input.read_line(&mut line)?;
    let path = line.split(' ').nth(1).unwrap_or_default().to_owned();
    let mut length = 0;
    loop {
        let mut line = String::new();
        input.read_line(&mut line)?;
        if line.trim().is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
        {
            length = value.trim().parse().unwrap();
        }
    }
    let mut body = vec![0; length];
    input.read_exact(&mut body)?;
    let (status, kind, reply) = answer(&path, &String::from_utf8_lossy(&body));
    if status == CUT {
        return Ok(());
    }
    write!(
        stream,
        "HTTP/1.1 {status} X\r\nContent-Type: {kind}\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
        reply.len()
    )?;
    stream.write_all(&reply)
}

/// Close the connection without an answer.
const CUT: u16 = 0;

/// What the server does with one promised report.
#[derive(Clone, Copy, Debug)]
enum Fate {
    Cut,
    Crowded,
    Forbidden,
    /// Never answer.
    Silent,
}

#[derive(Default)]
struct Seen {
    updates: Vec<Value>,
    calls: Vec<(String, Value)>,
}

/// Telegram keeps updates until a later offset confirms them.
#[derive(Default)]
struct Shared {
    seen: Mutex<Seen>,
    changed: Condvar,
    next: AtomicI64,
    /// Whether one message was already sent back with 429.
    refused: AtomicBool,
    /// Drop one reply after reading and recording the entire request.
    cut_next: Mutex<Option<&'static str>>,
    /// What happens to the next reports. Without an entry they arrive.
    fates: Mutex<Vec<Fate>>,
    /// Runs when the next report has arrived, before its sender hears of it.
    arrived: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// The content behind each file ID.
    files: Mutex<std::collections::HashMap<String, Vec<u8>>>,
}

#[derive(Clone)]
struct Telegram {
    shared: Arc<Shared>,
    url: String,
}

impl Telegram {
    fn new() -> Self {
        let shared = Arc::new(Shared::default());
        shared.next.store(100, Ordering::SeqCst);
        let server = shared.clone();
        let url = http(move |path, body| {
            let file = path.strip_prefix(&format!("/file/bot{TOKEN}/documents/"));
            if let Some(name) = file {
                let bytes = server.files.lock().unwrap().get(name).cloned();
                let found = bytes.map(|bytes| (200, "application/octet-stream", bytes));
                return found.unwrap_or((404, "text/plain", b"Not Found".to_vec()));
            }
            let (status, reply) = server.answer(path, body);
            (status, "application/json", reply.to_string().into_bytes())
        });
        Self { shared, url }
    }

    fn update(&self, mut update: Value) {
        update["update_id"] = self.shared.next.fetch_add(1, Ordering::SeqCst).into();
        self.shared.seen.lock().unwrap().updates.push(update);
        self.shared.changed.notify_all();
    }

    fn write(&self, from: i64, chat: &Value, text: &str) {
        let mut message = json!({"message_id": 1, "from": {"id": from}, "text": text});
        place(&mut message, chat);
        self.update(json!({"message": message}));
    }

    /// Send something other than a plain text, such as a file with a caption.
    fn give(&self, chat: &Value, mut message: Value) {
        message["from"] = json!({"id": OWNER});
        place(&mut message, chat);
        self.update(json!({"message": message}));
    }

    fn press(&self, from: i64, chat: &Value, data: &str) {
        let mut message = json!({"message_id": 1});
        place(&mut message, chat);
        self.update(json!({"callback_query":
            {"id": format!("press-{from}"), "from": {"id": from}, "data": data, "message": message}}));
    }

    /// Wait for a call after the first `after` ones. Returns its position too.
    fn call(
        &self,
        after: usize,
        what: &str,
        fits: impl Fn(&str, &Value) -> bool,
    ) -> (usize, Value) {
        let deadline = Instant::now() + LIMIT;
        let mut seen = self.shared.seen.lock().unwrap();
        loop {
            let found = seen.calls.iter().enumerate().skip(after);
            if let Some((at, (_, call))) = found.into_iter().find(|(_, (m, c))| fits(m, c)) {
                return (at + 1, call.clone());
            }
            let left = deadline.saturating_duration_since(Instant::now());
            assert!(!left.is_zero(), "no {what} in {:#?}", seen.calls);
            seen = self.shared.changed.wait_timeout(seen, left).unwrap().0;
        }
    }

    /// Wait for a message or an edit with these words.
    fn text(&self, after: usize, words: &str) -> (usize, Value) {
        self.call(after, words, |method, call| {
            matches!(method, "sendMessage" | "editMessageText")
                && call["text"]
                    .as_str()
                    .is_some_and(|text| text.contains(words))
        })
    }

    fn calls(&self) -> Vec<(String, Value)> {
        self.shared.seen.lock().unwrap().calls.clone()
    }

    fn all_text(&self) -> String {
        format!("{:?}", self.calls())
    }
}

fn place(message: &mut Value, chat: &Value) {
    for (key, value) in chat.as_object().unwrap() {
        message[key] = value.clone();
    }
}

impl Shared {
    fn answer(&self, path: &str, body: &str) -> (u16, Value) {
        let Some(method) = path.strip_prefix(&format!("/bot{TOKEN}/")) else {
            let refused = json!({"ok": false, "error_code": 401, "description": "Unauthorized"});
            return (401, refused);
        };
        let ok = |result: Value| (200, json!({"ok": true, "result": result}));
        if method == "getUpdates" {
            let asked: Value = serde_json::from_str(body).unwrap();
            let offset = asked["offset"].as_i64().unwrap_or(0);
            let deadline = Instant::now() + Duration::from_millis(500);
            let mut seen = self.seen.lock().unwrap();
            loop {
                seen.updates
                    .retain(|update| update["update_id"].as_i64().unwrap() >= offset);
                let left = deadline.saturating_duration_since(Instant::now());
                if !seen.updates.is_empty() || left.is_zero() {
                    return ok(seen.updates.clone().into());
                }
                seen = self.changed.wait_timeout(seen, left).unwrap().0;
            }
        }
        let call = serde_json::from_str(body).unwrap_or_else(|_| json!({"raw": body}));
        let text = call["text"].as_str().unwrap_or_default().to_owned();
        let styled = call["parse_mode"] == "HTML";
        let kept = call.clone();
        self.seen.lock().unwrap().calls.push((method.into(), kept));
        self.changed.notify_all();
        if self
            .cut_next
            .lock()
            .unwrap()
            .take_if(|next| *next == method)
            .is_some()
        {
            return (CUT, Value::Null);
        }
        assert!(text.encode_utf16().count() <= 4096 || styled);
        if styled && text.contains("unparsable") {
            let refused = json!({"ok": false, "error_code": 400,
                "description": "Bad Request: can't parse entities"});
            return (400, refused);
        }
        if method == "sendMessage" && text.starts_with("Report from") {
            let mut fates = self.fates.lock().unwrap();
            let fate = (!fates.is_empty()).then(|| fates.remove(0));
            drop(fates);
            if let Some(arrived) = self.arrived.lock().unwrap().take() {
                arrived();
            }
            match fate {
                None => {}
                Some(Fate::Cut) => return (CUT, Value::Null),
                Some(Fate::Silent) => {
                    std::thread::sleep(LIMIT);
                    return (CUT, Value::Null);
                }
                Some(Fate::Crowded) => {
                    let busy = json!({"ok": false, "error_code": 429,
                        "description": "Too Many Requests", "parameters": {"retry_after": 1}});
                    return (429, busy);
                }
                Some(Fate::Forbidden) => {
                    let refused = json!({"ok": false, "error_code": 403,
                        "description": "Forbidden: bot was blocked by the user"});
                    return (403, refused);
                }
            }
        }
        match method {
            "getFile" => {
                let id = call["file_id"].as_str().unwrap_or_default();
                match self.files.lock().unwrap().contains_key(id) {
                    true => ok(json!({"file_id": id, "file_path": format!("documents/{id}")})),
                    false => {
                        let refused = json!({"ok": false, "error_code": 400,
                            "description": "Bad Request: invalid file_id"});
                        (400, refused)
                    }
                }
            }
            "getMe" => ok(json!({"id": 12345, "is_bot": true, "username": "plum_bot"})),
            "sendMessage"
                if text.contains("crowded") && !self.refused.swap(true, Ordering::SeqCst) =>
            {
                let busy = json!({"ok": false, "error_code": 429,
                    "description": "Too Many Requests", "parameters": {"retry_after": 1}});
                (429, busy)
            }
            "sendMessage" | "sendVoice" | "sendDocument" => {
                ok(json!({"message_id": 1000 + self.next.fetch_add(1, Ordering::SeqCst)}))
            }
            _ => ok(json!(true)),
        }
    }
}

/// Closed until someone opens it.
#[derive(Clone, Default)]
struct Gate(Arc<(Mutex<bool>, Condvar)>);

impl Gate {
    fn open(&self) {
        *self.0.0.lock().unwrap() = true;
        self.0.1.notify_all();
    }

    fn pass(&self) {
        let open = self.0.0.lock().unwrap();
        let wait = self.0.1.wait_timeout_while(open, LIMIT, |open| !*open);
        assert!(!wait.unwrap().1.timed_out());
    }
}

/// A model that answers by the last words of the request.
fn model(answer: impl Fn(&Value) -> Value + Send + Sync + 'static) -> String {
    http(move |_, body| {
        let item = answer(&serde_json::from_str(body).unwrap());
        let done = json!({"type": "response.completed", "response": {"output": [item]}});
        (
            200,
            "text/event-stream",
            format!("data: {done}\n\n").into_bytes(),
        )
    })
}

fn says(text: &str) -> Value {
    json!({"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": text}]})
}

/// The newest entry of the conversation in a model request.
fn last(request: &Value) -> String {
    request["input"]
        .as_array()
        .unwrap()
        .last()
        .unwrap()
        .to_string()
}

struct Psyche {
    child: Child,
}

impl Drop for Psyche {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn command(root: &Path, telegram: &Telegram, model: &str) -> Command {
    let work = root.join("work");
    fs::create_dir_all(&work).unwrap();
    let mut command = support::binary();
    command
        .current_dir(work)
        .env("PSYCHE_HOME", root.join("home"))
        .env("PSYCHE_ENGINES", "none")
        .env("PSYCHE_FORMAT", "openai-responses")
        .env("PSYCHE_MODEL", "fixture")
        .env("ICARUS_BASE_URL", model)
        .env("ICARUS_API_KEY", "fixture-only")
        .env("PSYCHE_TELEGRAM_TOKEN", TOKEN)
        .args(["telegram", "--base-url", &telegram.url])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
}

impl Psyche {
    fn start(root: &Path, telegram: &Telegram, model: &str) -> Self {
        Self::open_to(&OWNER.to_string(), root, telegram, model)
    }

    /// Start it for several users, separated by commas.
    fn open_to(users: &str, root: &Path, telegram: &Telegram, model: &str) -> Self {
        let mut command = command(root, telegram, model);
        let child = command.args(["--allow-user", users]).spawn().unwrap();
        Self { child }
    }

    /// Interrupt it like Ctrl+C and return what it printed.
    fn stop(mut self) -> String {
        let id = self.child.id().to_string();
        assert!(
            Command::new("kill")
                .args(["-INT", &id])
                .status()
                .unwrap()
                .success()
        );
        let deadline = Instant::now() + LIMIT;
        let status = loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                break status;
            }
            assert!(Instant::now() < deadline, "the gateway did not stop");
            std::thread::sleep(Duration::from_millis(10));
        };
        assert_eq!(status.code(), Some(130));
        let mut printed = String::new();
        let stderr = self.child.stderr.as_mut().unwrap();
        stderr.read_to_string(&mut printed).unwrap();
        printed
    }
}

fn private() -> Value {
    json!({"chat": {"id": OWNER, "type": "private"}})
}

fn topic(id: i64) -> Value {
    json!({"chat": {"id": -70, "type": "supergroup"}, "message_thread_id": id, "is_topic_message": true})
}

fn routes(root: &Path) -> Value {
    let state = fs::read(root.join("home/telegram/state.json")).unwrap();
    serde_json::from_slice::<Value>(&state).unwrap()["sessions"].take()
}

/// The session in the reply to /new.
fn session_in(call: &Value) -> String {
    let text = call["text"].as_str().unwrap();
    let id = text.split("<code>").nth(1).unwrap();
    id.split("</code>").next().unwrap().into()
}

#[test]
fn it_refuses_to_start_without_an_allowed_user_or_a_known_token() {
    let root = tempfile::tempdir().unwrap();
    let telegram = Telegram::new();
    let output = command(root.path(), &telegram, "http://127.0.0.1:9")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(3));
    let printed = String::from_utf8_lossy(&output.stderr);
    assert!(printed.contains("--allow-user"), "{printed}");
    assert!(telegram.calls().is_empty(), "Telegram was asked anyway");

    let wrong = "12345:another-test-KEY";
    let output = command(root.path(), &telegram, "http://127.0.0.1:9")
        .env("PSYCHE_TELEGRAM_TOKEN", wrong)
        .env("PSYCHE_TELEGRAM_ALLOW", "5")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(3));
    let printed = String::from_utf8_lossy(&output.stderr);
    assert!(
        printed.contains("does not know this bot token"),
        "{printed}"
    );
    assert!(!printed.contains(wrong) && !printed.contains("another-test"));
}

#[test]
fn each_chat_and_topic_keeps_its_own_session_over_a_restart() {
    let root = tempfile::tempdir().unwrap();
    let telegram = Telegram::new();
    let model = model(|request| {
        let words = last(request);
        let count = request["input"].to_string().matches("jar-").count();
        // The first message of a session has seen only itself.
        says(&if words.contains("unparsable") {
            "unparsable **text**".into()
        } else {
            format!("heard **{count}** jars")
        })
    });
    let psyche = Psyche::start(root.path(), &telegram, &model);
    telegram.call(0, "setMyCommands", |method, call| {
        method == "setMyCommands" && call["commands"][0]["command"] == "new"
    });
    let elsewhere = json!({"chat": {"id": STRANGER, "type": "private"}});
    telegram.write(STRANGER, &elsewhere, "jar-stranger");
    telegram.write(STRANGER, &private(), "jar-stranger");
    for (chat, word) in [
        (private(), "jar-a"),
        (topic(1), "jar-b"),
        (topic(2), "jar-c"),
    ] {
        let after = telegram.calls().len();
        telegram.write(OWNER, &chat, word);
        let (_, call) = telegram.text(after, "heard <b>1</b> jars");
        assert_eq!(call["chat_id"], chat["chat"]["id"]);
        assert_eq!(call["message_thread_id"], chat["message_thread_id"]);
    }
    let before = routes(root.path());
    let ids: std::collections::BTreeSet<_> = ["dm:5", "topic:-70:1", "topic:-70:2"]
        .iter()
        .map(|scope| before[scope]["session"].as_str().unwrap())
        .collect();
    assert_eq!(ids.len(), 3);
    assert_eq!(before.as_object().unwrap().len(), 3);

    let state = fs::metadata(root.path().join("home/telegram/state.json")).unwrap();
    assert_eq!(state.permissions().mode() & 0o777, 0o600);
    let printed = psyche.stop();
    assert!(printed.contains("@plum_bot is ready"), "{printed}");
    assert!(
        !printed.contains(TOKEN) && !printed.contains("test-only"),
        "{printed}"
    );

    // The sessions are ordinary ones that the command line lists.
    let listed = support::binary()
        .env("PSYCHE_HOME", root.path().join("home"))
        .arg("sessions")
        .output()
        .unwrap();
    let listed = String::from_utf8_lossy(&listed.stdout).into_owned();
    assert!(ids.iter().all(|id| listed.contains(id)), "{listed}");

    let after = telegram.calls().len();
    let psyche = Psyche::start(root.path(), &telegram, &model);
    telegram.write(OWNER, &topic(1), "jar-d");
    // Two of the owner's messages, and none was handled again.
    let (after, call) = telegram.text(after, "heard <b>2</b> jars");
    assert_eq!(call["message_thread_id"], 1);
    assert_eq!(routes(root.path()), before);
    let private_id = before["dm:5"]["session"].as_str().unwrap();
    telegram.write(OWNER, &topic(2), "/sessions");
    let (after, _) = telegram.text(after, private_id);
    // Telegram cannot format this answer, so it arrives as written.
    telegram.write(OWNER, &topic(2), "unparsable");
    let (_, call) = telegram.call(after, "plain text", |_, call| {
        call["text"] == "unparsable **text**" && call.get("parse_mode").is_none()
    });
    assert_eq!(call["message_thread_id"], 2);
    let sent = telegram.all_text();
    assert_eq!(sent.matches("heard <b>1</b> jars").count(), 3);
    let calls = telegram.calls();
    assert!(calls.iter().all(|(_, call)| call["chat_id"] != STRANGER));
    psyche.stop();
}

#[test]
fn several_people_in_one_group_never_read_as_one() {
    let root = tempfile::tempdir().unwrap();
    let telegram = Telegram::new();
    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let model = {
        let seen = seen.clone();
        model(move |request| {
            let mut seen = seen.lock().unwrap();
            seen.push(request["input"].to_string());
            says(&format!("answer-{}", seen.len()))
        })
    };
    let friend = 7;
    let users = format!("{OWNER},{friend}");
    let psyche = Psyche::open_to(&users, root.path(), &telegram, &model);
    let say = |chat: &Value, id: i64, name: [&str; 2], text: &str| {
        let mut message = json!({"message_id": 1, "text": text,
            "from": {"id": id, "first_name": name[0], "last_name": name[1]}});
        place(&mut message, chat);
        telegram.update(json!({"message": message}));
    };
    say(&topic(1), OWNER, ["Mina", "Park"], "I like pears.");
    let (after, _) = telegram.text(0, "answer-1");
    // The same name on another account is another person.
    say(&topic(1), friend, ["Mina", "Park"], "I hate pears.");
    let (after, _) = telegram.text(after, "answer-2");
    say(&private(), OWNER, ["Mina", "Park"], "Alone here.");
    telegram.text(after, "answer-3");
    psyche.stop();

    let seen = seen.lock().unwrap();
    for line in [
        "[From Mina Park (5)]\\nI like pears.",
        "[From Mina Park (7)]\\nI hate pears.",
    ] {
        assert!(seen[1].contains(line), "{}", seen[1]);
    }
    // A private chat names its person too, or one's words would pass for another's.
    assert!(
        seen[2].contains("[From Mina Park (5)]\\nAlone here."),
        "{}",
        seen[2]
    );
}

#[test]
fn a_new_session_leaves_the_old_run_and_its_late_answer_behind() {
    let root = tempfile::tempdir().unwrap();
    let telegram = Telegram::new();
    let (gate, asked) = (Gate::default(), Gate::default());
    let model = {
        let (gate, asked) = (gate.clone(), asked.clone());
        model(move |request| {
            if last(request).contains("slow") {
                asked.open();
                gate.pass();
                return says("STALE");
            }
            let fresh = !request["input"].to_string().contains("slow");
            says(if fresh { "FRESH" } else { "LEAKED" })
        })
    };
    let psyche = Psyche::start(root.path(), &telegram, &model);
    telegram.write(OWNER, &private(), "/stop");
    let (after, _) = telegram.text(0, "Nothing is running.");
    telegram.write(OWNER, &private(), "slow work");
    asked.pass();
    let old = routes(root.path())["dm:5"]["session"].clone();
    // Another message waits instead of getting lost, and the poll goes on.
    telegram.write(OWNER, &private(), "/follow then this");
    let (after, _) = telegram.text(after, "Queued.");
    telegram.write(OWNER, &private(), "/new");
    let (after, call) = telegram.text(after, "Stopped the earlier work. New session");
    let new = session_in(&call);
    assert_ne!(old, new.as_str());
    assert_eq!(routes(root.path())["dm:5"]["session"], new.as_str());
    gate.open();
    telegram.write(OWNER, &private(), "next");
    telegram.text(after, "FRESH");
    telegram.write(OWNER, &private(), "/status");
    telegram.text(after, &format!("Session: {new}"));
    let sent = telegram.all_text();
    assert!(
        !sent.contains("STALE") && !sent.contains("LEAKED"),
        "{sent}"
    );
    psyche.stop();
}

/// Nobody who writes to the bot sees the stderr of the computer it runs on.
#[test]
fn a_folder_that_stays_in_files_says_so_in_the_chat() {
    let root = tempfile::tempdir().unwrap();
    let telegram = Telegram::new();
    let model = model(|_| says("finished"));
    let child = command(root.path(), &telegram, &model)
        .env("PSYCHE_SEAT_STORAGE", "")
        .args(["--allow-user", &OWNER.to_string()])
        .spawn()
        .unwrap();
    let psyche = Psyche { child };
    telegram.write(OWNER, &private(), "hello");
    let (after, _) = telegram.text(0, "has no PostgreSQL");
    telegram.text(after, "finished");
    psyche.stop();
}

#[test]
fn without_speech_a_voice_request_opens_the_same_door_as_text() {
    let root = tempfile::tempdir().unwrap();
    let telegram = Telegram::new();
    let model = model(|_| says("finished"));
    let psyche = Psyche::start(root.path(), &telegram, &model);
    telegram.write(OWNER, &private(), "/voice FWSW slow look");
    let (after, _) = telegram.text(0, "No speech service");
    telegram.text(after, "Skill added: fwsw");
    psyche.stop();
}

#[test]
fn a_door_needs_no_slash_only_while_nothing_runs() {
    let root = tempfile::tempdir().unwrap();
    let telegram = Telegram::new();
    let (gate, asked) = (Gate::default(), Gate::default());
    let model = {
        let (gate, asked) = (gate.clone(), asked.clone());
        model(move |request| {
            let input = request["input"].to_string();
            if !input.contains("fg then this") {
                asked.open();
                gate.pass();
                return says("first");
            }
            let door = input.contains("Themis skill dw (") && input.contains("skill swarm (");
            let kept = !input.contains("Themis skill dg (");
            says(if door && kept { "RIGHT" } else { "WRONG" })
        })
    };
    let psyche = Psyche::start(root.path(), &telegram, &model);
    // A setting that is still on its way does not hold the door shut.
    telegram.write(OWNER, &private(), "/skills");
    telegram.write(OWNER, &private(), "FWSW slow look");
    let (after, _) = telegram.text(0, "Skill added: fwsw");
    asked.pass();
    // The same kind of message redirects work that is going on.
    telegram.write(OWNER, &private(), "fg then this");
    telegram.text(after, "Redirected.");
    gate.open();
    telegram.text(after, "RIGHT");
    let sent = telegram.all_text();
    assert!(!sent.contains("Skill added: fg"), "{sent}");
    psyche.stop();
}

#[test]
fn stop_ends_only_the_run_and_keeps_the_session() {
    let root = tempfile::tempdir().unwrap();
    let telegram = Telegram::new();
    let (gate, asked) = (Gate::default(), Gate::default());
    let model = {
        let (gate, asked) = (gate.clone(), asked.clone());
        model(move |request| {
            if last(request).contains("slow") {
                asked.open();
                gate.pass();
            }
            says("answered")
        })
    };
    let psyche = Psyche::start(root.path(), &telegram, &model);
    telegram.write(OWNER, &topic(4), "slow work");
    asked.pass();
    telegram.call(0, "typing", |method, _| method == "sendChatAction");
    let session = routes(root.path())["topic:-70:4"].clone();
    // The stop reaches only its own topic.
    telegram.write(OWNER, &private(), "/stop");
    let (after, _) = telegram.text(0, "Nothing is running.");
    telegram.write(OWNER, &topic(4), "/stop");
    let (after, _) = telegram.text(after, "Stopped.");
    gate.open();
    telegram.write(OWNER, &topic(4), "again");
    telegram.text(after, "answered");
    assert_eq!(routes(root.path())["topic:-70:4"], session);
    psyche.stop();
}

/// The buttons under a question.
fn buttons(call: &Value) -> [String; 2] {
    let row = &call["reply_markup"]["inline_keyboard"][0];
    assert_eq!(
        (&row[0]["text"], &row[1]["text"]),
        (&json!("Allow"), &json!("Deny"))
    );
    [0, 1].map(|at| row[at]["callback_data"].as_str().unwrap().to_owned())
}

#[test]
fn only_the_owner_answers_a_question_with_its_buttons() {
    let root = tempfile::tempdir().unwrap();
    let telegram = Telegram::new();
    let model = model(|request| {
        let words = last(request);
        let name = ["yes.txt", "no.txt", "long.txt"]
            .into_iter()
            .find(|name| words.contains(name) && words.contains("write to"));
        let Some(name) = name else {
            return says("finished");
        };
        let content = if name == "long.txt" {
            "자두 ".repeat(3000)
        } else {
            "plums".into()
        };
        let arguments = json!({"path": name, "content": content}).to_string();
        json!({"type": "function_call", "call_id": name, "name": "write", "arguments": arguments})
    });
    let psyche = Psyche::start(root.path(), &telegram, &model);
    let asks =
        |method: &str, call: &Value| method == "sendMessage" && call.get("reply_markup").is_some();
    let work = root.path().join("work");

    telegram.write(OWNER, &private(), "write to yes.txt");
    let (after, call) = telegram.call(0, "question", asks);
    assert!(call["text"].as_str().unwrap().contains("yes.txt"), "{call}");
    let [allow, deny] = buttons(&call);
    assert!(allow.len() <= 64 && !allow.contains("yes.txt"));
    telegram.press(STRANGER, &private(), &allow);
    telegram.press(STRANGER, &private(), &deny);
    telegram.write(OWNER, &private(), "/status");
    let (after, _) = telegram.text(after, "waiting for your answer");
    assert!(!work.join("yes.txt").exists());
    telegram.press(OWNER, &private(), &allow);
    telegram.call(after, "answer to the button", |method, call| {
        method == "answerCallbackQuery"
            && call["callback_query_id"] == "press-5"
            && call["text"] == "Allowed"
    });
    let (_, call) = telegram.call(after, "outcome", |method, call| {
        method == "editMessageText" && call["text"].as_str().unwrap().contains("<b>Allowed</b>")
    });
    assert!(call.get("reply_markup").is_none());
    let (after, _) = telegram.text(after, "finished");
    assert_eq!(fs::read_to_string(work.join("yes.txt")).unwrap(), "plums");
    assert!(
        !telegram.all_text().contains("press-6"),
        "a stranger got a reaction"
    );

    telegram.write(OWNER, &private(), "write to no.txt");
    let (after, call) = telegram.call(after, "question", asks);
    // The button of an answered question does nothing.
    telegram.press(OWNER, &private(), &allow);
    let (after, _) = telegram.call(after, "closed question", |_, call| {
        call["text"] == "This question is no longer open."
    });
    telegram.press(OWNER, &private(), &buttons(&call)[1]);
    telegram.text(after, "<b>Denied</b>");
    let (after, _) = telegram.text(after, "finished");
    assert!(!work.join("no.txt").exists());

    // A long action arrives whole, before the buttons.
    telegram.write(OWNER, &private(), "write to long.txt");
    let (at, file) = telegram.call(after, "file", |method, _| method == "sendDocument");
    let file = file["raw"].as_str().unwrap().to_owned();
    assert!(file.matches("자두").count() == 3000 && file.contains("name=\"chat_id\"\r\n\r\n5\r\n"));
    let (after, call) = telegram.call(at, "question", asks);
    telegram.press(OWNER, &private(), &buttons(&call)[0]);
    telegram.text(after, "finished");
    assert!(work.join("long.txt").exists());
    let printed = psyche.stop();
    assert!(!printed.contains("test-only"), "{printed}");
}

#[test]
fn stopping_the_gateway_leaves_no_process_and_frees_the_session() {
    let root = tempfile::tempdir().unwrap();
    let telegram = Telegram::new();
    let (gate, asked) = (Gate::default(), Gate::default());
    let model = {
        let (gate, asked) = (gate.clone(), asked.clone());
        model(move |request| {
            if last(request).contains("slow") {
                asked.open();
                gate.pass();
            }
            says("answered")
        })
    };
    let psyche = Psyche::start(root.path(), &telegram, &model);
    telegram.write(OWNER, &private(), "slow work");
    asked.pass();
    let session = routes(root.path())["dm:5"]["session"]
        .as_str()
        .unwrap()
        .to_owned();
    psyche.stop();
    telegram.text(0, "The gateway stopped");
    let left = Command::new("pgrep")
        .args(["-f", &session])
        .output()
        .unwrap();
    assert!(left.stdout.is_empty(), "{left:?}");
    gate.open();

    // The command line continues where the phone stopped.
    let settings = command(root.path(), &telegram, &model);
    let run = support::binary()
        .current_dir(root.path().join("work"))
        .envs(settings.get_envs().filter_map(|(k, v)| Some((k, v?))))
        .args(["run", "--session", &session, "go on"])
        .output()
        .unwrap();
    assert!(run.status.success(), "{run:?}");
    assert_eq!(String::from_utf8_lossy(&run.stdout), "answered\n");
}

#[test]
fn a_quiet_session_closes_and_resume_moves_a_chat_to_it() {
    let root = tempfile::tempdir().unwrap();
    let telegram = Telegram::new();
    let model = model(|request| {
        let count = request["input"].to_string().matches("jar-").count();
        says(&format!("heard {count}"))
    });
    let child = command(root.path(), &telegram, &model)
        .args(["--allow-user", "5", "--idle-minutes", "0"])
        .spawn()
        .unwrap();
    let psyche = Psyche { child };
    telegram.write(OWNER, &private(), "jar-a");
    let (after, _) = telegram.text(0, "heard 1");
    let session = routes(root.path())["dm:5"]["session"]
        .as_str()
        .unwrap()
        .to_owned();
    // A gateway that kept the process would hold the session.
    telegram.write(OWNER, &topic(1), &format!("/resume {session}"));
    let (after, _) = telegram.text(after, "Continuing");
    telegram.write(OWNER, &topic(1), "jar-b");
    let (after, _) = telegram.text(after, "heard 2");
    telegram.write(OWNER, &topic(1), "/resume nothing-here");
    let (after, _) = telegram.text(after, "session not found");
    telegram.write(OWNER, &topic(1), "/plan");
    let (after, _) = telegram.text(after, "Plan mode.");
    telegram.write(OWNER, &topic(1), "/skills");
    let (after, _) = telegram.text(after, "/skill tdd");
    telegram.write(OWNER, &topic(1), "/nonsense");
    let (after, _) = telegram.text(after, "Unknown command");
    telegram.write(OWNER, &topic(1), "/compact keep the count");
    telegram.text(after, "will be summarized");
    psyche.stop();
}

#[test]
fn a_quiet_session_stays_open_while_a_command_runs_in_the_background() {
    let root = tempfile::tempdir().unwrap();
    let telegram = Telegram::new();
    let model = model(|request| {
        if last(request).contains("Build it") {
            let args = json!({"command": "sleep 4; echo built > built.txt", "background": true});
            return json!({"type": "function_call", "call_id": "build", "name": "shell",
                "arguments": args.to_string()});
        }
        says("It runs.")
    });
    let child = command(root.path(), &telegram, &model)
        .env_remove("PSYCHE_PRESET")
        .env_remove("PSYCHE_APPROVALS")
        .args(["--allow-user", "5", "--idle-minutes", "0"])
        .spawn()
        .unwrap();
    let psyche = Psyche { child };
    telegram.write(OWNER, &private(), "Build it");
    let (after, _) = telegram.text(0, "It runs.");
    let (_, ended) = telegram.text(after, "Background task-");
    assert!(
        ended["text"].as_str().unwrap().contains("finished"),
        "{ended}"
    );
    let built = fs::read_to_string(root.path().join("work/built.txt"));
    assert_eq!(built.unwrap(), "built\n");
    psyche.stop();
}

#[test]
fn one_progress_message_gives_way_to_the_answer_even_when_telegram_is_busy() {
    let root = tempfile::tempdir().unwrap();
    let telegram = Telegram::new();
    let gate = Gate::default();
    let long = format!("crowded\n\n{}", "자두 세 병을 옮겼습니다.\n\n".repeat(400));
    let model = {
        let (gate, long) = (gate.clone(), long.clone());
        model(move |request| {
            if last(request).contains("look around") {
                return json!({"type": "function_call", "call_id": "c1", "name": "ls",
                    "arguments": "{\"path\":\".\"}"});
            }
            gate.pass();
            says(&long)
        })
    };
    let psyche = Psyche::start(root.path(), &telegram, &model);
    telegram.write(OWNER, &private(), "look around");
    let (after, call) = telegram.text(0, "Working\nls ✓");
    assert_eq!(call["disable_notification"], true);
    gate.open();
    let started = Instant::now();
    let (after, _) = telegram.text(after, "crowded");
    let (after, _) = telegram.text(after, "crowded");
    assert!(
        started.elapsed() >= Duration::from_secs(1),
        "ignored retry_after"
    );
    telegram.call(after, "clean-up", |method, _| method == "deleteMessage");
    let calls = telegram.calls();
    let parts = calls.iter().skip(after - 1);
    let parts: Vec<_> = parts
        .filter(|(method, _)| method == "sendMessage")
        .collect();
    assert!(parts.len() > 1);
    let count =
        |(_, call): &&(String, Value)| call["text"].as_str().unwrap().matches("자두").count();
    assert_eq!(parts.iter().map(count).sum::<usize>(), 400);
    let progress = |(_, call): &&(String, Value)| {
        call["text"]
            .as_str()
            .is_some_and(|text| text.starts_with("Working"))
    };
    let shown = calls.iter().filter(progress);
    assert_eq!(
        shown.filter(|(method, _)| method == "sendMessage").count(),
        1
    );
    psyche.stop();
}

#[test]
fn the_progress_message_carries_the_latest_note_and_names_each_step() {
    let root = tempfile::tempdir().unwrap();
    let telegram = Telegram::new();
    let gate = Gate::default();
    let model = {
        let gate = gate.clone();
        http(move |_, body| {
            let request: Value = serde_json::from_str(body).unwrap();
            let output = if last(&request).contains("look around") {
                let call = json!({"type": "function_call", "call_id": "c1", "name": "find",
                    "arguments": "{\"pattern\":\"plum\"}"});
                json!([says("Searching the jars first."), call])
            } else {
                gate.pass();
                json!([says("Three jars.")])
            };
            let done = json!({"type": "response.completed", "response": {"output": output}});
            let reply = format!("data: {done}\n\n").into_bytes();
            (200, "text/event-stream", reply)
        })
    };
    let psyche = Psyche::start(root.path(), &telegram, &model);
    telegram.write(OWNER, &private(), "look around");
    let shown = "Working\nfind plum \u{2713}\n\nSearching the jars first.";
    let (after, _) = telegram.text(0, shown);
    // A withdrawal takes the words that may quote the message.
    telegram.write(OWNER, &private(), "/forget 2");
    telegram.call(after, "a clean progress message", |_, call| {
        call["text"] == "Working\nfind \u{2713}"
    });
    let (after, _) = telegram.text(after, "Withdrawn from this journal");
    gate.open();
    // The answer is a message of its own, without the note.
    let (_, call) = telegram.text(after, "Three jars.");
    assert!(!call["text"].as_str().unwrap().contains("Searching"));
    psyche.stop();
}

#[test]
fn a_sentence_that_drops_an_idea_reaches_the_model_and_deletes_nothing() {
    let root = tempfile::tempdir().unwrap();
    let telegram = Telegram::new();
    let model = model(|request| {
        let input = request["input"].to_string();
        let plan = input.contains("Add a cache to the report");
        says(&format!("heard {:?}, plan {plan}", last(request)))
    });
    let psyche = Psyche::start(root.path(), &telegram, &model);
    telegram.write(OWNER, &private(), "Add a cache to the report.");
    let (after, _) = telegram.text(0, "plan true");
    telegram.write(OWNER, &private(), "Forget the cache.");
    let (after, call) = telegram.text(after, "plan true");
    let text = call["text"].as_str().unwrap();
    assert!(text.contains("Forget the cache."), "{text}");
    // The next message still finds the first one.
    telegram.write(OWNER, &private(), "What is left?");
    telegram.text(after, "plan true");
    psyche.stop();
    assert!(!telegram.all_text().contains("Withdrawn"));
}

#[test]
fn a_session_of_another_folder_resumes_from_a_relative_home() {
    let root = tempfile::tempdir().unwrap();
    let telegram = Telegram::new();
    let model = model(|request| {
        let count = request["input"].to_string().matches("jar-").count();
        says(&format!("heard {count}"))
    });
    // The same relative path leads somewhere else from here.
    let other = root.path().join("deep/other");
    fs::create_dir_all(&other).unwrap();
    let settings = command(root.path(), &telegram, &model);
    let run = support::binary()
        .envs(settings.get_envs().filter_map(|(k, v)| Some((k, v?))))
        .current_dir(&other)
        .args(["run", "--session", "elsewhere", "jar-a"])
        .output()
        .unwrap();
    assert!(run.status.success(), "{run:?}");
    let child = command(root.path(), &telegram, &model)
        .env("PSYCHE_HOME", "../home")
        .args(["--allow-user", "5"])
        .spawn()
        .unwrap();
    let psyche = Psyche { child };
    telegram.write(OWNER, &private(), "/resume elsewhere");
    let (after, _) = telegram.text(0, "Continuing elsewhere");
    telegram.write(OWNER, &private(), "jar-b");
    let (after, _) = telegram.text(after, "heard 2");
    telegram.write(OWNER, &private(), "/status");
    telegram.text(after, "deep/other");
    psyche.stop();
    assert!(!root.path().join("deep/home").exists());
}

#[test]
fn a_lost_reply_never_repeats_a_message_and_survives_restart() {
    let root = tempfile::tempdir().unwrap();
    let telegram = Telegram::new();
    let model = model(|request| {
        if last(request).contains("what did you say") {
            assert!(request["input"].to_string().contains("three apricots"));
            says("still in the session")
        } else {
            says("three apricots")
        }
    });
    for (input, expected) in [
        ("count", "three apricots"),
        ("/help", "Send a message to start"),
    ] {
        let after = telegram.calls().len();
        let psyche = Psyche::start(root.path(), &telegram, &model);
        *telegram.shared.cut_next.lock().unwrap() = Some("sendMessage");
        telegram.write(OWNER, &private(), input);
        let (after, _) = telegram.text(after, expected);
        // A later message in the same outbox waits for any retry.
        if input == "count" {
            telegram.write(OWNER, &private(), "/status");
            telegram.text(after, "Session:");
        }
        psyche.stop();
        let copies = telegram
            .calls()
            .iter()
            .filter(|(method, call)| {
                method == "sendMessage"
                    && call["text"].as_str().is_some_and(|s| s.contains(expected))
            })
            .count();
        assert_eq!(copies, 1);
        assert_eq!(
            telegram
                .all_text()
                .matches("could not confirm delivery")
                .count(),
            1
        );
    }
    let after = telegram.calls().len();
    let psyche = Psyche::start(root.path(), &telegram, &model);
    telegram.write(OWNER, &private(), "what did you say");
    telegram.text(after, "still in the session");
    psyche.stop();
    assert_eq!(
        telegram
            .all_text()
            .matches("could not confirm delivery")
            .count(),
        2
    );
}

#[test]
fn a_crash_after_saving_the_batch_delivers_41_to_43_once() {
    const CHILD: &str = "PSYCHE_TEST_SAVE_TELEGRAM_BATCH";
    if let Some(folder) = std::env::var_os(CHILD) {
        let mut state = psys_channel_telegram::state::State::open(Path::new(&folder)).unwrap();
        state.serve(12345);
        let batch = [(41, "/help"), (42, "/stop"), (43, "/sethome")].map(|(id, text)| {
            json!({"update_id": id, "message": {"chat": private()["chat"], "from": {"id": OWNER}, "text": text}})
        });
        state.received(batch.to_vec()).unwrap();
        // Exit before dispatch, without unwinding the gateway or releasing its lock by hand.
        std::process::exit(0);
    }
    let root = tempfile::tempdir().unwrap();
    let telegram = Telegram::new();
    let status = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "a_crash_after_saving_the_batch_delivers_41_to_43_once",
        ])
        .env(CHILD, root.path().join("home/telegram"))
        .status()
        .unwrap();
    assert!(status.success());
    let model = model(|_| panic!("commands need no model"));
    for _ in 0..2 {
        let after = telegram.calls().len();
        let psyche = Psyche::start(root.path(), &telegram, &model);
        telegram.write(OWNER, &private(), "/status");
        telegram.text(after, "Session:");
        psyche.stop();
        let replies: Vec<_> = telegram
            .calls()
            .into_iter()
            .filter(|(method, _)| method == "sendMessage")
            .map(|(_, call)| call["text"].as_str().unwrap().to_owned())
            .filter(|text| !text.starts_with("Session:"))
            .collect();
        assert_eq!(replies.len(), 3, "{replies:?}");
        for (reply, expected) in replies.iter().zip([
            "Send a message to start",
            "Nothing is running",
            "This is now the home chat",
        ]) {
            assert!(reply.contains(expected), "{reply}");
        }
    }
}
