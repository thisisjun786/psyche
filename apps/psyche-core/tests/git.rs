// SPDX-License-Identifier: AGPL-3.0-only
//! The installed program as the only Git host: a person, an agent, a worker on
//! another computer, a backup and an optional counterpart elsewhere.
#[path = "git/large.rs"]
mod large;
#[path = "stop_work/rpc.rs"]
#[expect(dead_code)]
mod rpc;
#[expect(dead_code)]
mod support;

use psys_mock_gateway::{MockGateway, Reply, Request};
use psys_types::Format;
use rpc::Rpc;
use serde_json::{Value, json};
use std::{
    cell::Cell,
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    path::{Path, PathBuf},
    process::{Child, Command, Output, Stdio},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use support::Gateway;
use tokio_postgres::NoTls;

const REASON: &str = "requires a disposable local PostgreSQL with database creation rights and Git";

fn sql(text: &str) {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let url = std::env::var("PSYCHE_RECOVERY_TEST_URL").expect(REASON);
        let (client, driver) = tokio_postgres::connect(&url, NoTls).await.unwrap();
        tokio::spawn(driver);
        client.batch_execute(text).await.unwrap();
    });
}

/// One computer with a database, a home and a Git of its own.
struct Computer {
    root: tempfile::TempDir,
    databases: Vec<String>,
    settings: Vec<(String, String)>,
    made: Cell<u32>,
}

impl Drop for Computer {
    fn drop(&mut self) {
        for name in &self.databases {
            sql(&format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)"));
        }
    }
}

impl Computer {
    fn new(name: &str) -> Self {
        let mut computer = Self {
            root: tempfile::tempdir().unwrap(),
            databases: Vec::new(),
            settings: Vec::new(),
            made: Cell::new(0),
        };
        fs::write(
            computer.at("gitconfig"),
            "[user]\n\tname = Jo\n\temail = jo@example.org\n[init]\n\tdefaultBranch = main\n",
        )
        .unwrap();
        let address = computer.database(name);
        computer.set("PSYCHE_SEAT_POSTGRES", address);
        computer
    }

    fn database(&mut self, name: &str) -> String {
        let name = format!("git_{}_{name}", std::process::id());
        sql(&format!("CREATE DATABASE {name}"));
        let url = std::env::var("PSYCHE_RECOVERY_TEST_URL").unwrap();
        self.databases.push(name.clone());
        match url.starts_with("postgres") {
            true => format!("{}/{name}", url.rsplit_once('/').unwrap().0),
            false => format!("{url} dbname={name}"),
        }
    }

    fn set(&mut self, name: &str, value: impl Into<String>) {
        self.settings.push((name.into(), value.into()));
    }

    fn at(&self, name: &str) -> PathBuf {
        self.root.path().join(name)
    }

    fn ready(&self, command: &mut Command) {
        command
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("HOME", self.root.path())
            .env("PSYCHE_HOME", self.at("home"))
            .env("GIT_CONFIG_GLOBAL", self.at("gitconfig"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .envs(self.settings.iter().map(|(name, value)| (name, value)))
            .current_dir(self.root.path());
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_psyche"));
        self.ready(&mut command);
        command.args(args);
        command
    }

    fn psyche(&self, args: &[&str]) -> String {
        success(self.command(args).output().unwrap(), args)
    }

    /// `psyche git`, which has to work.
    fn git(&self, args: &[&str]) -> String {
        self.psyche(&[&["git"], args].concat())
    }

    fn ask(&self, ask: Value) -> Value {
        serde_json::from_str(&self.git(&["ask", &ask.to_string()])).unwrap()
    }

    fn refused(&self, args: &[&str]) -> String {
        let out = self.command(&[&["git"], args].concat()).output().unwrap();
        assert!(!out.status.success(), "{args:?} went through");
        String::from_utf8(out.stderr).unwrap()
    }

    /// The ordinary git program in a folder.
    fn plain(&self, folder: &str, args: &[&str]) -> String {
        let mut command = Command::new("git");
        self.ready(&mut command);
        command.current_dir(self.at(folder)).args(args);
        success(command.output().unwrap(), args)
    }

    /// Change files of a working folder and commit them.
    fn commit(&self, folder: &str, name: &str, text: impl AsRef<[u8]>) -> String {
        let made = self.made.get() + 1;
        self.made.set(made);
        fs::write(self.at(folder).join(name), text).unwrap();
        self.plain(folder, &["add", "-A"]);
        self.plain(folder, &["commit", "-qm", &format!("change {made}")]);
        self.plain(folder, &["rev-parse", "HEAD"])
    }

    fn head(&self, repo: &str, number: i64) -> String {
        let pull = self.ask(json!({"do":"pull","repo":repo,"number":number}));
        pull["head"].as_str().unwrap().to_owned()
    }

    fn start(&self, args: &[&str]) -> Running {
        Running::start(&mut self.command(args))
    }
}

fn success(out: Output, args: &[&str]) -> String {
    let why = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{args:?}: {why}");
    String::from_utf8(out.stdout).unwrap().trim_end().to_owned()
}

/// A program that goes on until the test ends it.
struct Running(Child, String);

impl Running {
    /// Wait for its first line, which ends with its address.
    fn start(command: &mut Command) -> Self {
        let mut child = command.stdout(Stdio::piped()).spawn().unwrap();
        let mut line = String::new();
        let mut output = BufReader::new(child.stdout.take().unwrap());
        output.read_line(&mut line).unwrap();
        let last = line.split_whitespace().last().unwrap_or_default();
        Self(child, last.to_owned())
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let pid = rustix::process::Pid::from_child(&self.0);
        let _ = rustix::process::kill_process(pid, rustix::process::Signal::TERM);
        let _ = self.0.wait();
    }
}

#[test]
#[ignore = "requires a disposable local PostgreSQL with database creation rights and Git"]
fn an_issue_becomes_a_checked_merge_on_this_computer_alone() {
    let here = Computer::new("alone");
    here.git(&["create", "app"]);
    here.git(&["require", "app", "tests"]);
    let opened = here.git(&[
        "issue",
        "open",
        "app",
        "Say hello",
        "--body",
        "To everyone.",
    ]);
    assert_eq!(opened, "number: 1");
    here.git(&["clone", "app", "work"]);
    here.plain("work", &["switch", "-qc", "hello"]);
    here.commit("work", "hello", "Hello\n");
    here.git(&["push", "work"]);
    let pull = here.git(&["pull", "open", "app", "hello", "Hello", "--closes", "1"]);
    assert!(pull.contains("cannot merge"), "{pull}");

    // The check runs on a clean copy of the commit, not in the working folder.
    fs::write(here.at("work/hello"), "not committed").unwrap();
    let test = [
        "pull", "check", "app", "2", "tests", "--", "grep", "-qx", "Hello", "hello",
    ];
    here.git(&test);
    let first = here.head("app", 2);
    here.git(&[
        "pull",
        "review",
        "app",
        "2",
        &first,
        "--approve",
        "--note",
        "Good.",
    ]);
    assert!(
        !here
            .git(&["pull", "show", "app", "2"])
            .contains("cannot merge")
    );

    // What came after the check counts for nothing until it is checked too.
    here.plain("work", &["restore", "hello"]);
    here.commit("work", "hello", "Goodbye\n");
    here.git(&["push", "work"]);
    let second = here.head("app", 2);
    for commit in [&first, &second] {
        here.refused(&["pull", "merge", "app", "2", commit]);
    }
    let failing = here
        .command(&[&["git"], &test[..]].concat())
        .output()
        .unwrap();
    assert_eq!(failing.status.code(), Some(1));
    here.commit("work", "hello", "Hello\n");
    here.git(&["push", "work"]);
    here.git(&test);
    // A run that never came to an end leaves no old result behind.
    here.refused(&["pull", "check", "app", "2", "tests", "--", "./missing"]);
    let pull = here.git(&["pull", "show", "app", "2"]);
    assert!(
        pull.contains("cannot merge") && !pull.contains("check tests"),
        "{pull}"
    );
    here.git(&test);
    let third = here.head("app", 2);
    here.git(&["pull", "review", "app", "2", &third, "--approve"]);
    let merged = here.git(&["pull", "merge", "app", "2", &third]);
    assert!(merged.contains(&third), "{merged}");
    // An answer that was lost is asked for again and stays the same.
    assert_eq!(here.git(&["pull", "merge", "app", "2", &third]), merged);
    assert!(
        here.git(&["issue", "show", "app", "1"])
            .contains("(closed)")
    );
    assert_eq!(here.git(&["show", "app", "hello"]), "Hello");

    // The same folder learns of the merge and goes on from there.
    here.git(&["clone", "app", "work"]);
    here.plain("work", &["switch", "-q", "main"]);
    here.plain("work", &["merge", "-q", "--ff-only", "origin/main"]);
    here.commit("work", "gone", "x");
    fs::remove_file(here.at("work/gone")).unwrap();
    here.git(&["push", "work"]);
    let gone = here.commit("work", "hello", "Hello!\n");
    here.git(&["push", "work"]);
    here.git(&["restore", "app", &gone]);
    assert_eq!(here.git(&["show", "app", "gone"]), "x");

    for (args, code) in [
        (&["git", "fly"][..], 2),
        (&["git", "pull", "merge", "app"], 2),
        (&["git", "create", "app"], 1),
        (&["git", "sync", "app"], 1),
        (&["git", "clone", "app", "home"], 1),
    ] {
        let out = here.command(args).output().unwrap();
        assert_eq!(out.status.code(), Some(code), "{args:?}");
    }
}

#[test]
#[ignore = "requires a disposable local PostgreSQL with database creation rights and Git"]
fn ordinary_git_clones_pulls_and_pushes_over_the_network() {
    let here = Computer::new("network");
    fs::create_dir(here.at("before")).unwrap();
    here.plain("before", &["init", "-q"]);
    here.commit("before", "a", "1");
    here.git(&["create", "app", "--from", "before"]);
    let all = here.git(&["pass", "jo"]);
    let one = here.git(&["pass", "bot", "--repo", "app", "--branch", "bot/work"]);
    let server = here.start(&["git", "serve", "--listen", "127.0.0.1:0"]);
    let address = |pass: &str| format!("http://git:{pass}@{}/git/app.git", server.1);

    here.plain(".", &["clone", "-q", &address(&all), "mine"]);
    here.plain(".", &["clone", "-q", &address(&one), "theirs"]);
    here.commit("mine", "a", "2");
    here.plain("mine", &["push", "-q"]);
    here.plain("theirs", &["pull", "-q"]);
    assert_eq!(fs::read_to_string(here.at("theirs/a")).unwrap(), "2");
    here.commit("theirs", "b", "3");
    here.plain("theirs", &["push", "-q", "origin", "HEAD:bot/work"]);
    let mut trunk = Command::new("git");
    here.ready(&mut trunk);
    trunk.current_dir(here.at("theirs")).args(["push", "-q"]);
    assert!(!trunk.output().unwrap().status.success());
    assert!(here.git(&["branches", "app"]).contains("bot/work"));
    assert!(here.git(&["passes"]).contains("bot  app  bot/work"));
    here.git(&["revoke", "bot"]);
    let mut late = Command::new("git");
    here.ready(&mut late);
    late.current_dir(here.at("theirs")).args(["fetch", "-q"]);
    assert!(!late.output().unwrap().status.success());
}

#[test]
#[ignore = "requires a disposable local PostgreSQL with database creation rights and Git"]
fn a_job_on_another_computer_works_on_a_repository_of_the_hub() {
    let here = Computer::new("fleet");
    here.git(&["create", "app"]);
    here.git(&["create", "other"]);
    let hub = here.start(&["fleet", "serve", "--no-local", "--listen", "127.0.0.1:0"]);
    let invited = here.psyche(&["fleet", "invite", "--name", "far"]);
    let far = |args: &[&str]| {
        let mut command = here.command(args);
        // It has neither the database nor the home of the hub.
        command
            .env("PSYCHE_HOME", here.at("far"))
            .env_remove("PSYCHE_SEAT_POSTGRES");
        command
    };
    let mut join = far(&["worker", "join", &format!("https://{}", hub.1)])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let token = invited.lines().last().unwrap();
    writeln!(join.stdin.take().unwrap(), "{token}").unwrap();
    assert!(join.wait().unwrap().success());
    let _worker = Running::start(&mut far(&["worker", "run"]));

    let work = here.at("far-work");
    let script = "git clone -q \"$PSYCHE_GIT_URL\" \"$1\" && cd \"$1\" && echo Hello > hello &&
        git add hello && git commit -qm Hello &&
        git push -q origin \"HEAD:$PSYCHE_GIT_BRANCH\" &&
        ! git push -q origin HEAD:main 2>/dev/null &&
        ! git ls-remote \"${PSYCHE_GIT_URL%app.git}other.git\" 2>/dev/null";
    let assign = ["fleet", "assign", "--id", "greet", "--repo", "app", "--"];
    let program = ["sh", "-c", script, "sh", work.to_str().unwrap()];
    here.psyche(&[&assign[..], &program].concat());
    let start = Instant::now();
    let job = loop {
        let job: Value = serde_json::from_str(&here.psyche(&["fleet", "job", "greet"])).unwrap();
        if ["succeeded", "failed"].contains(&job["state"].as_str().unwrap()) {
            break job;
        }
        assert!(start.elapsed() < Duration::from_secs(30), "{job}");
        std::thread::sleep(Duration::from_millis(100));
    };
    assert_eq!(job["state"], "succeeded", "{job}");
    // Nothing of the job shows the pass, and it opens nothing any more.
    assert!(!job.to_string().contains("Bearer"));
    here.git(&["pull", "open", "app", "job/greet", "Hello"]);
    let head = here.head("app", 1);
    here.git(&["pull", "review", "app", "1", &head, "--approve"]);
    here.git(&["pull", "merge", "app", "1", &head]);
    assert_eq!(here.git(&["show", "app", "hello"]), "Hello");
    let missing = here
        .command(&["fleet", "assign", "--repo", "none", "--", "true"])
        .output()
        .unwrap();
    assert_eq!(missing.status.code(), Some(1));
}

/// The text of the last tool result in a request.
fn answer(request: &[u8]) -> Value {
    let request: Value = serde_json::from_slice(request).unwrap();
    let input = request["input"].as_array().unwrap();
    let output = input
        .iter()
        .rfind(|item| item["type"] == "function_call_output");
    let text = output.map_or("", |item| item["output"].as_str().unwrap_or_default());
    // The model sees where the output begins and ends.
    let text = text.lines().filter(|line| !line.starts_with("<<<"));
    let text = text.collect::<Vec<_>>().join("\n");
    serde_json::from_str(&text).unwrap_or(Value::String(text))
}

#[test]
#[ignore = "requires a disposable local PostgreSQL with database creation rights and Git"]
fn an_agent_takes_an_issue_to_its_merge_without_a_question() {
    let here = Computer::new("agent");
    here.git(&["create", "app"]);
    here.git(&["issue", "open", "app", "Say hello"]);
    let forge = |args: Value| rpc::reply(Format::Responses, Some(("call", "forge", args)));
    let heard = Arc::new(Mutex::new(Vec::new()));
    let (seen, mut step) = (heard.clone(), 0);
    let gateway = Gateway::routed(9, move |bytes| {
        let last = answer(bytes);
        seen.lock().unwrap().push(last.clone());
        step += 1;
        Some(match step {
            1 => forge(json!({"do":"issue","repo":"app","number":1})),
            2 => forge(json!({"do":"clone","repo":"app","path":"copy","branch":null})),
            3 => rpc::reply(
                Format::Responses,
                Some((
                    "call",
                    "shell",
                    json!({"command":"cd copy && git switch -qc hello && echo Hello > hello && git add hello && git commit -qm Hello"}),
                )),
            ),
            4 => forge(json!({"do":"push","path":"copy"})),
            5 => forge(
                json!({"do":"open_pull","repo":"app","branch":"hello","title":"Hello","closes":[1]}),
            ),
            6 => forge(
                json!({"do":"review","repo":"app","number":2,"commit":last["head"],"approve":true}),
            ),
            7 => forge(json!({"do":"merge","repo":"app","number":2,"commit":last["head"]})),
            8 => forge(json!({"do":"issue","repo":"app","number":1})),
            _ => rpc::reply(Format::Responses, None),
        })
    });
    // The worker beside the program does the shell's work.
    drop(support::binary());
    let mut command = here.command(&["rpc", "--session", "work", "--model", "fixture"]);
    command
        .env("PSYCHE_ENGINES", "none")
        .env("PSYCHE_FORMAT", "openai-responses")
        .env("ICARUS_BASE_URL", gateway.base_url())
        .env("ICARUS_API_KEY", "fixture-only");
    let mut rpc = Rpc::spawn(&mut command);
    rpc.until("ready");
    rpc.prompt("Take issue 1 of app to its merge.");
    let mut asked = Vec::new();
    loop {
        let event = rpc.next_event(Instant::now() + Duration::from_secs(30));
        match event["type"].as_str().unwrap() {
            "permission" => asked.push(event),
            "done" => break,
            _ => {}
        }
    }
    assert!(asked.is_empty(), "{asked:?}");
    rpc.finish(0);
    let heard = heard.lock().unwrap();
    assert_eq!(heard.last().unwrap()["state"], "closed", "{heard:?}");
    assert_eq!(here.git(&["show", "app", "hello"]), "Hello");
    let pull = here.git(&["pull", "show", "app", "2"]);
    assert!(pull.contains("/work approved"), "{pull}");
}

#[test]
#[ignore = "requires a disposable local PostgreSQL with database creation rights and Git"]
fn a_backup_holds_the_repositories_that_were_there_before_it() {
    let mut here = Computer::new("live");
    here.psyche(&["migrate"]);
    here.git(&["create", "app"]);
    here.git(&["issue", "open", "app", "Kept"]);
    fs::write(here.at("note"), "one").unwrap();
    let write = |text: &str, expected: Option<&Value>| {
        here.ask(
            json!({"do":"write","repo":"research","path":"tides.md","text":text,
            "expected":expected}),
        )
    };
    let first = write("Ebb\n", None);
    write("Ebb and flow\n", Some(&first["version"]));
    let versions = here.ask(json!({"do":"versions"}));
    let revisions = versions.as_array().unwrap();
    assert_eq!(revisions.len(), 2, "{versions}");
    assert_eq!(revisions[0]["document"], "git:research/tides.md");
    assert_ne!(revisions[0]["source"], revisions[1]["source"]);
    assert_eq!(revisions[0]["version"]["commit"], first["commit"]);

    for folder in ["sets", "state", "ledger"] {
        fs::create_dir(here.at(folder)).unwrap();
    }
    let settings = json!({"backups":here.at("sets"),"state":here.at("state"),
        "ledger":here.at("ledger"),"data":here.at("data"),"interval_seconds":3600,"keep":2});
    fs::write(here.at("recovery.json"), settings.to_string()).unwrap();
    let file = here.at("recovery.json").to_str().unwrap().to_owned();
    here.set("PSYCHE_RECOVERY", file);
    // Written down before the first backup command, in either place.
    here.git(&["issue", "comment", "app", "1", "Before."]);
    assert!(here.at("data/git").is_dir() && here.at("home/git").is_symlink());
    // A program that was started without the settings finds them too.
    let mut plain = here.command(&["git", "issue", "show", "app", "1"]);
    let plain = plain.env_remove("PSYCHE_RECOVERY").output().unwrap();
    assert!(success(plain, &["issue"]).contains("Before."));
    here.psyche(&["backup", "init"]);
    let set = here.psyche(&["backup", "run"]);
    here.git(&["issue", "comment", "app", "1", "After."]);
    let now = here.ask(json!({"do":"read","repo":"research","path":"tides.md"}));
    here.ask(
        json!({"do":"write","repo":"research","path":"tides.md","text":"Later\n",
        "expected":now["version"]}),
    );

    let target = here.database("target");
    here.set("PSYCHE_TARGET_POSTGRES", target.clone());
    here.psyche(&["restore", &set, here.at("restored").to_str().unwrap()]);
    // The restored data on a computer of its own.
    let settings = json!({"backups":here.at("sets"),"state":here.at("state"),
        "ledger":here.at("ledger"),"data":here.at("restored"),"interval_seconds":3600,"keep":2});
    fs::write(here.at("recovery.json"), settings.to_string()).unwrap();
    here.set("PSYCHE_SEAT_POSTGRES", target);
    let issue = here.git(&["issue", "show", "app", "1"]);
    assert!(
        issue.contains("Before.") && !issue.contains("After."),
        "{issue}"
    );
    let text = here.git(&["show", "research", "tides.md"]);
    assert_eq!(text, "Ebb and flow");
    assert_eq!(here.ask(json!({"do":"versions"})), versions);
}

const MONDAY: &str = "The ferry to Lemnos leaves on Monday.";
const TUESDAY: &str = "The ferry to Lemnos leaves on Tuesday.";
const FRIDAY: &str = "The ferry to Lemnos leaves on Friday.";

/// Every request to the model by the name of its shape, and `chat` for the conversation.
type Seen = Arc<Mutex<Vec<(String, Value)>>>;

/// A model that points at each sentence about a ferry when it reads a document, and that saves
/// a correction when `correct` names the memory. It never says what a document says.
fn reader(correct: Arc<Mutex<Option<Value>>>) -> (MockGateway, Seen) {
    let seen = Seen::default();
    let log = seen.clone();
    let gateway = MockGateway::answering(move |request: &Request| {
        let body = &request.body;
        let name = body["text"]["format"]["name"].as_str().unwrap_or("chat");
        let call = (name == "chat").then(|| correct.lock().unwrap().take());
        let text = match name {
            "moirai_document" => {
                let input = body["input"].as_array().unwrap().last().unwrap();
                let input = input["content"][0]["text"].as_str().unwrap();
                let input: Value = serde_json::from_str(input).unwrap();
                let text = input["text"].as_str().unwrap();
                let old = &input["gone_from_it"][0]["number"];
                let sentences = text.split_inclusive('.').map(str::trim);
                let facts = sentences.filter(|one| one.contains("ferry"));
                let fact = |quote| json!({"quote":quote,"replaces":old});
                json!({"facts":facts.map(fact).collect::<Vec<_>>()}).to_string()
            }
            "chat" => "Good.".into(),
            _ => "{}".into(),
        };
        log.lock().unwrap().push((name.into(), body.clone()));
        let item = match call.flatten() {
            Some(args) => json!({"type":"function_call","call_id":"call","name":"correct",
                "arguments":args.to_string()}),
            None => json!({"type":"message","role":"assistant",
                "content":[{"type":"output_text","text":text}]}),
        };
        let event = json!({"type":"response.completed","response":{"output":[item]}});
        Reply::Raw(format!("data: {event}\n\n"))
    });
    (gateway, seen)
}

/// A claim in the memory: the record, its words and the sources that it names.
type Learned = (i64, String, Vec<String>);

impl Computer {
    /// What the memory holds in the database. This only looks.
    fn learned(&self) -> Vec<Learned> {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.block_on(async {
            let (_, url) = &self.settings[0];
            let (client, driver) = tokio_postgres::connect(url, NoTls).await.unwrap();
            tokio::spawn(driver);
            // A record outlives its withdrawal, and then has no words.
            let sql = "SELECT seq, body, parents FROM psyche_seat.records
                WHERE kind='mind_claim' AND body<>'' ORDER BY seq";
            let rows = client.query(sql, &[]).await.unwrap();
            let claim = |row: &tokio_postgres::Row| {
                let body: Value = serde_json::from_str(row.get(1)).unwrap();
                (
                    row.get(0),
                    body["text"].as_str().unwrap().into(),
                    row.get(2),
                )
            };
            rows.iter().map(claim).collect()
        })
    }

    fn until_learned(&self, words: &str) -> Learned {
        let end = Instant::now() + Duration::from_secs(30);
        loop {
            let found = self
                .learned()
                .into_iter()
                .find(|(_, text, _)| text == words);
            if let Some(found) = found {
                return found;
            }
            assert!(Instant::now() < end, "waited for {words}");
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    fn talk(&self, gateway: &MockGateway, session: &str) -> Rpc {
        let mut command = self.command(&["rpc", "--session", session, "--model", "fixture"]);
        command
            .env("PSYCHE_ENGINES", "moirai")
            .env("PSYCHE_FORMAT", "openai-responses")
            .env("ICARUS_BASE_URL", gateway.base_url())
            .env("ICARUS_API_KEY", "fixture-only");
        let rpc = Rpc::spawn(&mut command);
        let end = Instant::now() + Duration::from_secs(30);
        while rpc.next_event(end)["type"] != "ready" {}
        rpc
    }

    /// Say one thing in a conversation of its own, and return what the model was sent for it.
    fn asks(&self, gateway: &MockGateway, seen: &Seen, session: &str, text: &str) -> String {
        let mut rpc = self.talk(gateway, session);
        rpc.send(json!({"type":"prompt","id":1,"text":text}));
        let end = Instant::now() + Duration::from_secs(30);
        loop {
            let event = rpc.next_event(end);
            assert_ne!(event["type"], "error", "{event}");
            if event["type"] == "done" {
                break;
            }
        }
        rpc.finish(0);
        let seen = seen.lock().unwrap();
        let chat = seen.iter().rfind(|(name, _)| name == "chat");
        chat.unwrap().1["input"].to_string()
    }

    /// Everything Git and its list of versions say about the document.
    fn kept(&self) -> [Value; 3] {
        [
            json!({"do":"log","repo":"research"}),
            json!({"do":"read","repo":"research","path":"ferry.md"}),
            json!({"do":"versions"}),
        ]
        .map(|ask| self.ask(ask))
    }
}

#[test]
#[ignore = "requires a disposable local PostgreSQL with database creation rights and Git"]
fn what_is_learned_from_research_opens_the_exact_version_it_came_from() {
    let here = Computer::new("research");
    let write = |text: &str, expected: Option<&Value>| {
        here.ask(
            json!({"do":"write","repo":"research","path":"ferry.md","text":text,
            "expected":expected}),
        )
    };
    let report = |day: &str| format!("Ferries of the north.\n\n{day} Ropes are cheap.\n");
    let first = write(&report(MONDAY), None);
    let correct = Arc::new(Mutex::new(None));
    let (gateway, seen) = reader(correct.clone());
    drop(support::binary());

    // Opening a conversation is enough for what is there already. A version that comes while it
    // is open and silent rings by itself.
    let rpc = here.talk(&gateway, "reading");
    let old = here.until_learned(MONDAY);
    let second = write(&report(TUESDAY), Some(&first["version"]));
    let new = here.until_learned(TUESDAY);
    // A conversation opens with the newest memories. These push the day out, so that the
    // question has to find it.
    let sizes = (1..=8).map(|n| format!("Pier {n} holds a ferry of {n} tons."));
    let sizes = sizes.collect::<Vec<_>>();
    here.ask(json!({"do":"write","repo":"research","path":"piers.md","text":sizes.join(" ")}));
    here.until_learned(&sizes[7]);
    rpc.finish(0);
    let read = |seen: &Seen| {
        let seen = seen.lock().unwrap();
        seen.iter()
            .filter(|(name, _)| name == "moirai_document")
            .count()
    };
    assert_eq!(read(&seen), 3);

    // Each memory names the version that it was made from, and that opens it.
    let source = |(_, _, from): &Learned| {
        let named = from.iter().find(|id| id.contains('@'));
        named.unwrap_or_else(|| panic!("{from:?}")).clone()
    };
    for (memory, made, day) in [(&old, &first, MONDAY), (&new, &second, TUESDAY)] {
        let commit = made["commit"].as_str().unwrap();
        let source = source(memory);
        assert!(source.starts_with("git:research/ferry.md/"), "{source}");
        assert!(source.ends_with(commit), "{source}");
        assert_eq!(here.git(&["source", &source]), report(day).trim_end());
        let at = here.git(&["show", "research", "ferry.md", "--at", commit]);
        assert_eq!(at, report(day).trim_end());
    }

    // Another conversation finds the new day, and the old one when it asks about the past. Both
    // name the version that says so.
    let question = "When does the ferry to Lemnos leave?";
    let heard = here.asks(&gateway, &seen, "asking", question);
    assert!(
        heard.contains(TUESDAY) && heard.contains(&source(&new)),
        "{heard}"
    );
    assert!(!heard.contains(MONDAY), "{heard}");
    let past = "On which day did the ferry to Lemnos leave before that changed?";
    let heard = here.asks(&gateway, &seen, "history", past);
    for part in [MONDAY, TUESDAY, &source(&old), &source(&new)] {
        assert!(heard.contains(part), "{part} is not in {heard}");
    }
    assert!(
        !heard.contains("Ropes are cheap"),
        "the text stays in Git: {heard}"
    );

    // A correction changes the memory alone.
    let kept = here.kept();
    let (record, _, _) = &new;
    *correct.lock().unwrap() = Some(json!({"quote":FRIDAY,"old":{"record":record,
        "message":source(&new),"start":0,"end":TUESDAY.len()}}));
    here.asks(&gateway, &seen, "correcting", &format!("No. {FRIDAY}"));
    assert!(correct.lock().unwrap().is_none());
    assert_eq!(here.kept(), kept);
    let heard = here.asks(&gateway, &seen, "corrected", question);
    assert!(heard.contains(FRIDAY), "{heard}");

    // So does forgetting, of one version or of all.
    here.git(&["unlearn", &source(&old)]);
    let words = || here.learned().into_iter().map(|(_, text, _)| text);
    assert!(words().all(|text| text != MONDAY), "{:?}", here.learned());
    here.git(&["unlearn", &source(&new), "--all"]);
    assert!(words().all(|text| text != TUESDAY), "{:?}", here.learned());
    assert_eq!(here.kept(), kept);
    assert_eq!(
        here.git(&["source", &source(&old)]),
        report(MONDAY).trim_end()
    );

    // It is not learned again, and the document can still be written.
    write(&report(MONDAY), Some(&second["version"]));
    let heard = here.asks(&gateway, &seen, "later", question);
    assert!(
        !heard.contains(MONDAY) && !heard.contains(TUESDAY),
        "{heard}"
    );
    assert_eq!(read(&seen), 3);
}

/// A local stand-in that answers as GitHub documents, for one pull request.
/// `head` is the commit, and `build` what its first check found.
fn github(
    head: Arc<Mutex<String>>,
    build: Arc<Mutex<Value>>,
    asked: Arc<Mutex<Vec<String>>>,
) -> String {
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", server.local_addr().unwrap());
    std::thread::spawn(move || {
        let mut opened = false;
        for stream in server.incoming() {
            let mut stream = stream.unwrap();
            let mut input = BufReader::new(stream.try_clone().unwrap());
            let (mut lines, mut length) = (Vec::new(), 0);
            for line in input.by_ref().lines().map_while(Result::ok) {
                if line.is_empty() {
                    break;
                }
                if let Some(size) = line.to_ascii_lowercase().strip_prefix("content-length: ") {
                    length = size.parse().unwrap();
                }
                lines.push(line);
            }
            let Some(first) = lines.first() else { continue };
            input.read_exact(&mut vec![0; length]).unwrap();
            asked.lock().unwrap().push(first.clone());
            let head = head.lock().unwrap().clone();
            let run = |id: u64, name: &str, ended: Value| {
                json!({"id":id,"name":name,"head_sha":head,"conclusion":ended,
                    "app":{"slug":"github-actions"}})
            };
            let body = if first.starts_with("POST") {
                opened = true;
                json!({"number": 7})
            } else if first.contains("/check-runs") {
                json!({"total_count":2,"check_runs":[
                    run(1, "build", build.lock().unwrap().clone()), run(2, "slow", Value::Null)]})
            } else if first.contains("/statuses") {
                json!([])
            } else if opened {
                json!([{"number": 7}])
            } else {
                json!([])
            };
            let body = body.to_string();
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\n\
                 Content-Length: {}\r\n\r\n{body}",
                body.len()
            );
        }
    });
    url
}

#[test]
#[ignore = "requires a disposable local PostgreSQL with database creation rights and Git"]
fn a_counterpart_elsewhere_only_gets_more_commits() {
    let mut here = Computer::new("outside");
    fs::create_dir(here.at("there.git")).unwrap();
    here.plain("there.git", &["init", "-q", "--bare"]);
    here.git(&["create", "app"]);
    here.git(&["link", "app", "./there.git"]);
    assert!(here.git(&["sync", "app"]).starts_with("sent main"));
    here.plain(".", &["clone", "-q", "there.git", "someone"]);
    let theirs = here.commit("someone", "a", "1");
    here.plain("someone", &["push", "-q"]);
    assert!(here.git(&["sync", "app"]).starts_with("took in main"));

    // Both sides go on. Neither loses anything, and nobody is pushed over.
    here.ask(json!({"do":"write","repo":"app","path":"b","text":"2"}));
    here.commit("someone", "c", "3");
    here.plain("someone", &["push", "-q"]);
    let apart = here.refused(&["sync", "app"]);
    assert!(apart.contains("outside/main"), "{apart}");
    let there = here.plain("there.git", &["log", "--format=%H", "main"]);
    assert!(there.contains(&theirs) && there.lines().count() == 3);
    here.git(&["pull", "open", "app", "outside/main", "Take in"]);
    let head = here.head("app", 1);
    here.git(&["pull", "review", "app", "1", &head, "--approve"]);
    here.git(&["pull", "merge", "app", "1", &head]);
    assert!(here.git(&["sync", "app"]).starts_with("sent main"));
    for (name, text) in [("a", "1"), ("b", "2"), ("c", "3")] {
        let found = here.plain("there.git", &["show", &format!("main:{name}")]);
        assert_eq!(found, text);
    }

    // GitHub's address leads to the same folder here.
    let (commit, asked) = (Arc::new(Mutex::new(String::new())), Arc::default());
    let build = Arc::new(Mutex::new(Value::from("success")));
    let api = github(commit.clone(), build.clone(), Arc::clone(&asked));
    here.set("PSYCHE_GITHUB_API", api);
    here.set("PSYCHE_GITHUB_TOKEN", "fixture-only");
    let folder = here.at("there.git");
    let mut settings = fs::read_to_string(here.at("gitconfig")).unwrap();
    settings += &format!(
        "[url \"{}\"]\n\tinsteadOf = https://github.com/harbor/log.git\n",
        folder.display()
    );
    fs::write(here.at("gitconfig"), settings).unwrap();
    here.git(&["link", "app", "harbor/log"]);
    here.git(&["clone", "app", "work"]);
    here.plain("work", &["switch", "-qc", "more"]);
    *commit.lock().unwrap() = here.commit("work", "d", "4");
    here.git(&["push", "work"]);
    here.git(&["pull", "open", "app", "more", "More"]);
    let offered = here.git(&["publish", "app", "2"]);
    assert_eq!(offered, "https://github.com/harbor/log/pull/7");
    // Again finds the same one.
    assert_eq!(here.git(&["publish", "app", "2"]), offered);
    let posts = |line: &&String| line.starts_with("POST");
    assert_eq!(asked.lock().unwrap().iter().filter(posts).count(), 1);
    let checks = here.git(&["checks", "app", "2"]);
    assert_eq!(checks, "recorded 1\nstill running: slow");
    let pull = here.git(&["pull", "show", "app", "2"]);
    assert!(pull.contains("check github/build passed"), "{pull}");
    assert_eq!(pull.matches(&offered).count(), 1, "{pull}");
    // Someone runs it again on the same commit, so the old result counts no more.
    *build.lock().unwrap() = Value::Null;
    let checks = here.git(&["checks", "app", "2"]);
    assert_eq!(checks, "recorded 0\nstill running: build, slow");
    let pull = here.git(&["pull", "show", "app", "2"]);
    assert!(!pull.contains("github/build"), "{pull}");
}

#[test]
fn nothing_appears_before_somebody_asks_for_it() {
    let root = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_psyche"));
        command
            .env_clear()
            .env("PSYCHE_HOME", root.path().join("home"))
            .args(args);
        command.output().unwrap()
    };
    let help = run(&["git", "--help"]);
    assert!(
        String::from_utf8(help.stdout)
            .unwrap()
            .contains("psyche git create")
    );
    assert_eq!(run(&["git", "create"]).status.code(), Some(2));
    assert!(!Path::new(&root.path().join("home")).exists());
}
