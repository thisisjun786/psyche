// SPDX-License-Identifier: AGPL-3.0-only
//! Promised reports that arrive with no conversation open. They go back to the
//! chat they were promised in, or to the home channel.
use super::*;
use std::{
    process::ChildStdin,
    sync::mpsc::{Receiver, channel},
    time::{SystemTime, UNIX_EPOCH},
};

const ENGINES: &str = "lachesis";

fn start(root: &Path, telegram: &Telegram, model: &str) -> Psyche {
    let child = command(root, telegram, model)
        .env("PSYCHE_ENGINES", ENGINES)
        .args(["--allow-user", &OWNER.to_string()])
        .spawn()
        .unwrap();
    Psyche { child }
}

/// An agent that promises a report on request, and otherwise says which reports
/// it has read about.
fn agent() -> String {
    model(|request| {
        // The note about a report quotes the request behind it.
        let words = last(request);
        if words.contains("Remind me") && !words.contains("was posted to the person") {
            return says("I'll remind you about the tea in 1 minute.");
        }
        let input = request["input"].to_string();
        let count = |words: &str| input.matches(words).count();
        says(&format!(
            "arrived {}, unsure {}, failed {}",
            count("was posted to the person in this conversation"),
            count("nobody can tell whether it arrived"),
            count("could not be delivered"),
        ))
    })
}

/// A conversation in a terminal.
struct Terminal {
    child: Child,
    input: Option<ChildStdin>,
    events: Receiver<Value>,
}

impl Terminal {
    fn open(root: &Path, model: &str, session: &str, origin: Option<&str>) -> Self {
        let work = root.join("work");
        fs::create_dir_all(&work).unwrap();
        let mut command = support::binary();
        command
            .current_dir(work)
            .env("PSYCHE_HOME", root.join("home"))
            .env("PSYCHE_ENGINES", ENGINES)
            .env("PSYCHE_FORMAT", "openai-responses")
            .env("ICARUS_BASE_URL", model)
            .env("ICARUS_API_KEY", "fixture-only")
            .args(["rpc", "--model", "fixture", "--session", session])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped());
        if let Some(origin) = origin {
            command.env("PSYCHE_ORIGIN", origin);
        }
        let mut child = command.spawn().unwrap();
        let output = BufReader::new(child.stdout.take().unwrap());
        let (sent, events) = channel();
        std::thread::spawn(move || {
            for line in output.lines() {
                let _ = sent.send(serde_json::from_str(&line.unwrap()).unwrap());
            }
        });
        let input = child.stdin.take();
        let this = Self {
            child,
            input,
            events,
        };
        this.event("ready", LIMIT).expect("a session");
        this
    }

    fn event(&self, kind: &str, limit: Duration) -> Option<Value> {
        let deadline = Instant::now() + limit;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let event = self.events.recv_timeout(left).ok()?;
            if event["type"] == kind {
                return Some(event);
            }
        }
    }

    fn promise(&mut self, name: &str, after: Duration) {
        let due = SystemTime::now().duration_since(UNIX_EPOCH).unwrap() + after;
        let request = json!({"type": "promise", "id": 1, "promise": name,
            "due_ms": due.as_millis() as u64, "text": format!("The {name} is done")});
        writeln!(self.input.as_mut().unwrap(), "{request}").unwrap();
        self.event("contacts", LIMIT).expect("a booked promise");
    }

    fn close(mut self) {
        self.input = None;
        assert!(self.child.wait().unwrap().success());
    }
}

/// Promise something from `origin`, and end that conversation.
fn promise(root: &Path, model: &str, name: &str, origin: Option<&str>, after: Duration) {
    let mut terminal = Terminal::open(root, model, "desk", origin);
    terminal.promise(name, after);
    terminal.close();
}

const SOON: Duration = Duration::from_secs(2);

fn reports(telegram: &Telegram, name: &str) -> Vec<Value> {
    let calls = telegram.calls().into_iter();
    let wanted = format!("Report from companion: The {name} is done");
    calls
        .filter(|(method, call)| method == "sendMessage" && call["text"] == wanted.as_str())
        .map(|(_, call)| call)
        .collect()
}

/// Wait until the clock on disk has this many reports.
fn booked(root: &Path, count: usize) {
    let deadline = Instant::now() + LIMIT;
    loop {
        let folders = fs::read_dir(root.join("home/sessions")).unwrap();
        let text: String = folders
            .map(|folder| folder.unwrap().path())
            .filter(|path| {
                path.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with("reports-")
            })
            .flat_map(|path| fs::read_dir(path).unwrap())
            .map(|file| fs::read(file.unwrap().path()).unwrap_or_default())
            .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
            .collect();
        let found: std::collections::BTreeSet<_> = text
            .split("report-")
            .skip(1)
            .map(|rest| rest.chars().take(64).collect::<String>())
            .collect();
        if found.len() == count {
            return;
        }
        assert!(Instant::now() < deadline, "no promise was booked");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn a_spoken_promise_comes_back_to_its_topic_after_a_restart_and_can_be_answered() {
    let root = tempfile::tempdir().unwrap();
    let telegram = Telegram::new();
    let model = agent();
    // Nothing is set for contacts, and another chat is the home channel.
    let psyche = start(root.path(), &telegram, &model);
    telegram.write(OWNER, &private(), "/sethome");
    let (after, _) = telegram.text(0, "This chat is now the home channel");
    telegram.write(OWNER, &topic(3), "Remind me about the tea");
    telegram.text(after, "remind you about the tea in 1 minute");
    booked(root.path(), 1);
    psyche.stop();

    let after = telegram.calls().len();
    let psyche = start(root.path(), &telegram, &model);
    let wanted = "Report from companion: I'll remind you about the tea";
    let deadline = Instant::now() + Duration::from_secs(90);
    while !telegram.all_text().contains(wanted) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(100));
    }
    let (after, call) = telegram.text(after, wanted);
    assert_eq!(call["chat_id"], -70);
    assert_eq!(call["message_thread_id"], 3);
    // The answer can come at once, and the agent reads about the report once.
    telegram.write(OWNER, &topic(3), "Done already");
    let (after, call) = telegram.text(after, "arrived 1, unsure 0, failed 0");
    assert_eq!(call["message_thread_id"], 3);
    telegram.write(OWNER, &topic(3), "Anything else?");
    telegram.text(after, "arrived 1, unsure 0, failed 0");
    assert_eq!(telegram.all_text().matches(wanted).count(), 1);
    psyche.stop();
}

#[test]
fn a_promise_from_the_terminal_goes_to_the_home_channel_once_there_is_one() {
    let root = tempfile::tempdir().unwrap();
    let telegram = Telegram::new();
    let model = agent();
    let psyche = start(root.path(), &telegram, &model);
    promise(root.path(), &model, "backup", None, SOON);
    std::thread::sleep(SOON + Duration::from_secs(2));
    assert!(reports(&telegram, "backup").is_empty());

    telegram.write(OWNER, &topic(4), "/sethome");
    let (after, _) = telegram.text(0, "This chat is now the home channel");
    let (after, call) = telegram.text(after, "The backup is done");
    assert_eq!(call["chat_id"], -70);
    assert_eq!(call["message_thread_id"], 4);
    telegram.write(OWNER, &topic(4), "Good");
    telegram.text(after, "arrived 1, unsure 0, failed 0");

    // The home channel outlasts a restart, and an open terminal leaves it the
    // report.
    psyche.stop();
    let psyche = start(root.path(), &telegram, &model);
    let mut terminal = Terminal::open(root.path(), &model, "desk", None);
    terminal.promise("index", Duration::from_secs(1));
    telegram.text(after, "The index is done");
    assert!(terminal.event("report", Duration::from_secs(2)).is_none());
    terminal.close();
    assert_eq!(reports(&telegram, "index").len(), 1);
    assert_eq!(reports(&telegram, "index")[0]["message_thread_id"], 4);
    psyche.stop();
}

#[test]
fn without_a_home_channel_the_next_conversation_shows_the_report() {
    let root = tempfile::tempdir().unwrap();
    let model = agent();
    promise(root.path(), &model, "backup", None, Duration::from_secs(1));
    std::thread::sleep(Duration::from_secs(1));
    let terminal = Terminal::open(root.path(), &model, "later", None);
    let report = terminal.event("report", LIMIT).expect("the report");
    assert_eq!(report["text"], "The backup is done");
    terminal.close();
    let terminal = Terminal::open(root.path(), &model, "last", None);
    assert!(terminal.event("report", Duration::from_secs(2)).is_none());
    terminal.close();
}

#[test]
fn a_busy_telegram_gets_the_report_later_and_a_blocked_chat_passes_it_home() {
    let root = tempfile::tempdir().unwrap();
    let telegram = Telegram::new();
    let model = agent();
    // It fell due while no gateway ran.
    promise(root.path(), &model, "backup", Some("dm:5"), Duration::ZERO);
    *telegram.shared.fates.lock().unwrap() = vec![Fate::Crowded, Fate::Crowded];
    let psyche = start(root.path(), &telegram, &model);
    let deadline = Instant::now() + LIMIT;
    while reports(&telegram, "backup").len() < 3 {
        assert!(Instant::now() < deadline, "{}", telegram.all_text());
        std::thread::sleep(Duration::from_millis(50));
    }
    telegram.write(OWNER, &private(), "Good");
    telegram.text(0, "arrived 1, unsure 0, failed 0");
    assert_eq!(reports(&telegram, "backup").len(), 3);

    // Nobody can get it in this chat, and there is no home channel yet.
    *telegram.shared.fates.lock().unwrap() = vec![Fate::Forbidden];
    promise(
        root.path(),
        &model,
        "index",
        Some("topic:-70:1"),
        Duration::ZERO,
    );
    telegram.text(0, "The index is done");
    telegram.write(OWNER, &topic(1), "Any news?");
    telegram.text(0, "arrived 0, unsure 0, failed 1");

    telegram.write(OWNER, &topic(2), "/sethome");
    telegram.text(0, "This chat is now the home channel");
    *telegram.shared.fates.lock().unwrap() = vec![Fate::Forbidden];
    promise(
        root.path(),
        &model,
        "draft",
        Some("topic:-70:1"),
        Duration::ZERO,
    );
    let deadline = Instant::now() + LIMIT;
    while reports(&telegram, "draft").len() < 2 {
        assert!(Instant::now() < deadline, "{}", telegram.all_text());
        std::thread::sleep(Duration::from_millis(50));
    }
    let sent = reports(&telegram, "draft");
    assert_eq!(sent[0]["message_thread_id"], 1);
    assert_eq!(sent[1]["message_thread_id"], 2);
    psyche.stop();
}

#[test]
fn an_attempt_with_an_unclear_end_is_not_repeated_but_mentioned() {
    let root = tempfile::tempdir().unwrap();
    let telegram = Telegram::new();
    let model = agent();
    *telegram.shared.fates.lock().unwrap() = vec![Fate::Cut, Fate::Silent];
    let psyche = start(root.path(), &telegram, &model);
    promise(root.path(), &model, "backup", Some("dm:5"), Duration::ZERO);
    telegram.text(0, "The backup is done");
    telegram.write(OWNER, &private(), "Any news?");
    telegram.text(0, "arrived 0, unsure 1, failed 0");

    // The gateway is killed while it waits for an answer.
    promise(
        root.path(),
        &model,
        "index",
        Some("topic:-70:1"),
        Duration::ZERO,
    );
    telegram.text(0, "The index is done");
    drop(psyche);
    telegram.write(OWNER, &topic(1), "Any news?");
    let after = telegram.calls().len();
    let psyche = start(root.path(), &telegram, &model);
    let (_, call) = telegram.text(after, "arrived 0, unsure 1, failed 0");
    assert_eq!(call["message_thread_id"], 1);
    std::thread::sleep(Duration::from_secs(2));
    for name in ["backup", "index"] {
        assert_eq!(reports(&telegram, name).len(), 1, "{name}");
    }
    psyche.stop();
}

#[test]
fn contacts_that_are_off_book_nothing() {
    let root = tempfile::tempdir().unwrap();
    let telegram = Telegram::new();
    let model = agent();
    let child = command(root.path(), &telegram, &model)
        .env("PSYCHE_ENGINES", ENGINES)
        .env("PSYCHE_CONTACTS", "off")
        .args(["--allow-user", &OWNER.to_string()])
        .spawn()
        .unwrap();
    let psyche = Psyche { child };
    telegram.write(OWNER, &private(), "Remind me about the tea");
    telegram.text(0, "remind you about the tea in 1 minute");
    psyche.stop();
    booked(root.path(), 0);
}
