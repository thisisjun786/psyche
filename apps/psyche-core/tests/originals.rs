// SPDX-License-Identifier: AGPL-3.0-only
//! The installed program with its three stores of originals: what was said, what was read in and
//! what was on a screen. Memories lead back to all of them, also after a restore.
#[path = "support/computer.rs"]
#[expect(dead_code)]
mod computer;
#[path = "stop_work/rpc.rs"]
#[expect(dead_code)]
mod rpc;
#[expect(dead_code)]
mod support;

use computer::{Computer, Learned, Seen};
use psys_mock_gateway::{MockGateway, Reply, Request};
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    fs,
    io::{BufRead, BufReader, Write},
    net::TcpListener,
    path::Path,
    process::Stdio,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

const MONDAY: &str = "The ferry to Lemnos leaves on Monday.";
const BLUE: &str = "The harbour boat is blue.";
const GREEN: &str = "The harbour boat is green.";
const PRICE: &str = "The ferry to the museum costs nine euros.";

/// Tools and their arguments for the next answers in a conversation.
type Next = Arc<Mutex<VecDeque<(&'static str, Value)>>>;

/// A model that points at each sentence about a ferry in what arrived.
fn model() -> (MockGateway, Seen, Next) {
    let (seen, next) = (Seen::default(), Next::default());
    let (log, call) = (seen.clone(), next.clone());
    let gateway = MockGateway::answering(move |request: &Request| {
        let body = &request.body;
        let name = body["text"]["format"]["name"].as_str().unwrap_or("chat");
        let call = (name == "chat").then(|| call.lock().unwrap().pop_front());
        let text =
            match name {
                "moirai_arrival" => {
                    let input = body["input"].as_array().unwrap().last().unwrap();
                    let input = input["content"][0]["text"].as_str().unwrap();
                    let input: Value = serde_json::from_str(input).unwrap();
                    let mut facts = vec![];
                    for item in input["items"].as_array().unwrap() {
                        let text = item["text"].as_str().unwrap();
                        let lines = text.lines().filter(|line| line.contains("ferry"));
                        facts.extend(lines.map(
                            |quote| json!({"item":item["number"],"quote":quote,"replaces":null}),
                        ));
                    }
                    json!({ "facts": facts }).to_string()
                }
                "chat" => "Good.".into(),
                _ => "{}".into(),
            };
        log.lock().unwrap().push((name.into(), body.clone()));
        let item = match call.flatten() {
            Some((tool, args)) => json!({"type":"function_call","call_id":"call","name":tool,
                "arguments":args.to_string()}),
            None => json!({"type":"message","role":"assistant",
                "content":[{"type":"output_text","text":text}]}),
        };
        let event = json!({"type":"response.completed","response":{"output":[item]}});
        Reply::Raw(format!("data: {event}\n\n"))
    });
    (gateway, seen, next)
}

/// A mail server that takes everything, and what came to it.
fn post() -> (u16, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let came = Arc::new(Mutex::new(vec![]));
    let all = came.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let stream = stream.unwrap();
            let (mut out, mut lines) = (stream.try_clone().unwrap(), BufReader::new(stream));
            let _ = out.write_all(b"220 test\r\n");
            let mut line = String::new();
            while lines.read_line(&mut line).is_ok_and(|size| size > 0) {
                let answer = match line.split_whitespace().next() {
                    Some("DATA") => {
                        out.write_all(b"354 go on\r\n").unwrap();
                        let mut mail = String::new();
                        while !mail.ends_with("\r\n.\r\n") {
                            assert!(lines.read_line(&mut mail).unwrap() > 0);
                        }
                        all.lock().unwrap().push(mail);
                        "taken"
                    }
                    _ => "fine",
                };
                let _ = out.write_all(format!("250 {answer}\r\n").as_bytes());
                line.clear();
            }
        }
    });
    (port, came)
}

fn letter(folder: &Path, id: &str, text: &str) {
    fs::create_dir_all(folder.join("new")).unwrap();
    fs::create_dir_all(folder.join("cur")).unwrap();
    let mail = format!(
        "From: Ann Lee <ann@x.example>\nMessage-ID: <{id}@x>\n\
         Date: Fri, 1 Jan 2027 09:00:00 +0000\nSubject: Trip\n\n{text}\n"
    );
    fs::write(folder.join("new").join(id), mail).unwrap();
}

/// A recorder that has one picture of a screen to give.
fn recorder() -> Value {
    let item = json!({"v":1,"item":{"kind":"original","capture":"window","id":"shot-1",
        "from_ms":1_798_800_000_000_u64,"app":"Maps","title":"Lemnos","text":PRICE,
        "files":[{"name":"shot.png","media_type":"image/png","path":"shot"}]}});
    let script = format!(
        r#"read -r line
        case "$line" in *'"cursor":null'*) printf picture > shot; echo '{item}' ;; esac
        echo '{{"v":1,"done":{{"cursor":"1"}}}}'"#
    );
    json!({"path":"/bin/sh","args":["-c",script]})
}

impl Computer {
    fn connect(&self, home: &str, settings: &Value) {
        fs::create_dir_all(self.at(home)).unwrap();
        let file = self.at(home).join("connections.json");
        fs::write(file, settings.to_string()).unwrap();
    }

    fn opened(&self, name: &str) -> Vec<Value> {
        let out = self.psyche(&["originals", "open", name]);
        let lines = out.lines().map(|line| serde_json::from_str(line).unwrap());
        lines.collect()
    }

    fn tables(&self, schema: &str) -> i64 {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.block_on(async {
            let url = &self.settings[0].1;
            let (client, driver) = tokio_postgres::connect(url, tokio_postgres::NoTls)
                .await
                .unwrap();
            tokio::spawn(driver);
            let sql = "SELECT count(*) FROM pg_tables WHERE schemaname=$1";
            client.query_one(sql, &[&schema]).await.unwrap().get(0)
        })
    }

    /// The memories that the person had written down, oldest first, and their lines.
    fn kept(&self) -> Vec<(i64, String)> {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.block_on(async {
            let url = &self.settings[0].1;
            let (client, driver) = tokio_postgres::connect(url, tokio_postgres::NoTls)
                .await
                .unwrap();
            tokio::spawn(driver);
            let sql = "SELECT seq, parents[1] FROM psyche_seat.records WHERE kind='memory'
                ORDER BY seq";
            let rows = client.query(sql, &[]).await.unwrap();
            rows.iter().map(|row| (row.get(0), row.get(1))).collect()
        })
    }

    fn run_sql(&self, text: &str) {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.block_on(async {
            let url = &self.settings[0].1;
            let (client, driver) = tokio_postgres::connect(url, tokio_postgres::NoTls)
                .await
                .unwrap();
            tokio::spawn(driver);
            client.batch_execute(text).await.unwrap();
        });
    }

    fn send(&self, id: &str) -> Result<Value, String> {
        let words = ["mail", "send", "bo@x.example", "Trip", "--id", id];
        let mut child = self
            .command(&words)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(b"See you.").unwrap();
        let out = child.wait_with_output().unwrap();
        match out.status.success() {
            true => Ok(serde_json::from_slice(&out.stdout).unwrap()),
            false => Err(String::from_utf8_lossy(&out.stderr).into_owned()),
        }
    }
}

#[test]
#[ignore = "requires a disposable local PostgreSQL with database creation rights"]
fn a_memory_leads_to_its_original_in_each_store_and_one_backup_brings_all_back() {
    drop(support::binary());
    let mut here = Computer::new("three");
    here.psyche(&["migrate"]);
    let (port, came) = post();
    let mail = here.at("Mail");
    letter(&mail, "1", MONDAY);
    letter(&mail.join(".Spam"), "9", "The ferry to Spam is free.");
    let settings = json!({
        "ingest":{"accounts":[{"account":"jo@x.example","maildir":mail,"leave_out":["Spam"],
            "every_seconds":1}]},
        "capture":{"device":"laptop","program":recorder(),"every_seconds":1},
        "mail":{"from":"jo@x.example",
            "smtp":{"host":"127.0.0.1","port":port,"security":"plain"}}});
    here.connect("home", &settings);
    for folder in ["sets", "state", "ledger"] {
        fs::create_dir(here.at(folder)).unwrap();
    }
    let recovery = |data: &str| {
        json!({"backups":here.at("sets"),"state":here.at("state"),"ledger":here.at("ledger"),
            "data":here.at(data),"interval_seconds":3600,"keep":2})
        .to_string()
    };
    let (before, after) = (recovery("data"), recovery("restored"));
    let file = here.at("recovery.json");
    fs::write(&file, before).unwrap();
    here.set("PSYCHE_RECOVERY", file.to_str().unwrap());
    here.psyche(&["backup", "init"]);

    // An open conversation reads the account and the device, and the memory learns from both.
    let (gateway, seen, next) = model();
    let rpc = here.talk(&gateway, "reading");
    let mailed = here.until_learned(MONDAY);
    let saw = here.until_learned(PRICE);
    rpc.finish(0);

    // The agent opens what stands behind a memory.
    let of = |(_, _, from): &Learned, store: &str| {
        let named = from
            .iter()
            .find(|id| id.starts_with(store) && id.contains('/'));
        named.unwrap_or_else(|| panic!("{from:?}")).clone()
    };
    let source = of(&mailed, "ingest:");
    next.lock()
        .unwrap()
        .push_back(("originals", json!({"do":"open","source":source})));
    let heard = here.asks(&gateway, &seen, "asking", "What did Ann write?");
    assert!(
        heard.contains("Ann Lee") && heard.contains("Subject: Trip"),
        "{heard}"
    );

    // What the person had remembered and then corrected by hand comes from a conversation.
    next.lock()
        .unwrap()
        .push_back(("remember", json!({"quote":BLUE})));
    here.asks(&gateway, &seen, "telling", BLUE);
    let (record, line) = here.kept().pop().unwrap();
    let old = json!({"record":record,"message":line,"start":0,"end":BLUE.len()});
    next.lock()
        .unwrap()
        .push_back(("correct", json!({"quote":GREEN,"old":old})));
    here.asks(&gateway, &seen, "telling", &format!("No. {GREEN}"));
    let (said, _) = here.kept().pop().unwrap();
    assert!(said > record);

    let names = [mailed.0, saw.0, said].map(|record| format!("record:{record}"));
    let trace = |here: &Computer| names.clone().map(|name| here.opened(&name));
    let [mailed, saw, said] = trace(&here);
    let only = |all: &[Value], store: &str| {
        let mut of = all.iter().filter(|one| one["store"] == store);
        of.next().unwrap_or_else(|| panic!("{all:?}")).clone()
    };
    let mailed = only(&mailed, "ingest");
    assert_eq!(mailed["from"], "Ann Lee <ann@x.example>");
    assert!(mailed["text"].as_str().unwrap().contains(MONDAY));
    let saw = only(&saw, "capture");
    assert_eq!(
        (&saw["source"], &saw["from"]),
        (&json!("capture:shot-1"), &json!("Maps"))
    );
    assert_eq!(
        (&saw["text"], &saw["files"][0]["size"]),
        (&json!(PRICE), &json!(7))
    );
    let said = only(&said, "session");
    assert_eq!(
        (&said["from"], &said["text"]),
        (&json!("the person"), &json!(format!("No. {GREEN}")))
    );

    // Nothing of a room that was left out is there, and nobody else has any of it.
    let spam = |(_, text, _): &Learned| text.contains("Spam");
    assert!(!here.learned().iter().any(spam));
    let other = here.at("other");
    fs::create_dir_all(other.join("agents")).unwrap();
    let head = format!(
        "format: unstable-1\nname: harbor\nmade_for: {}\n",
        env!("CARGO_PKG_VERSION")
    );
    fs::write(other.join("product.yaml"), head).unwrap();
    fs::write(
        other.join("agents/mara.yaml"),
        "name: Mara\npersonality: Calm\n",
    )
    .unwrap();
    for name in names.iter().chain([&source, &"capture:shot-1".into()]) {
        let mut theirs = here.command(&["originals", "open", name]);
        let out = theirs.env("PSYCHE_PRODUCT", &other).output().unwrap();
        let out = (out.status.success(), String::from_utf8(out.stdout).unwrap());
        assert!(!out.0 && !out.1.contains("ferry"), "{name}: {out:?}");
    }

    // The views hold nothing that is only there.
    here.psyche(&["directory", "add", "person", "Ann", "mail:ann@x.example"]);
    let people = here.psyche(&["directory"]);
    assert!(people.contains("ann@x.example"));
    let (learned, traced) = (here.learned(), trace(&here));
    for view in ["psyche_atropos", "psyche_lachesis", "psyche_clotho"] {
        here.run_sql(&format!("DROP SCHEMA IF EXISTS {view} CASCADE"));
    }
    let question = "Which colour has the harbour boat?";
    let heard = here.asks(&gateway, &seen, "rebuilt", question);
    assert!(heard.contains(GREEN), "{heard}");
    assert!(here.tables("psyche_atropos") > 0);
    assert_eq!(here.psyche(&["directory"]), people);
    assert_eq!(
        (here.learned(), trace(&here)),
        (learned.clone(), traced.clone())
    );

    // One set holds the three stores and the memories of one moment.
    let set = here.psyche(&["backup", "run"]);
    here.psyche(&["verify", &set]);
    assert_eq!(here.send("trip").unwrap()["state"], "delivered");
    assert_eq!(came.lock().unwrap().len(), 1);
    letter(&mail, "2", "The ferry to Chios is new.");
    std::thread::sleep(Duration::from_millis(1_100));
    let collected = here.psyche(&["originals", "collect"]);
    assert!(collected.contains(r#""added":1"#), "{collected}");
    here.asks(
        &gateway,
        &seen,
        "telling",
        "And this comes after the backup.",
    );

    let target = here.database("target");
    here.set("PSYCHE_TARGET_POSTGRES", target.clone());
    here.psyche(&["restore", &set, here.at("restored").to_str().unwrap()]);
    fs::write(&file, after).unwrap();
    // A computer that has only the database and the folder that was restored.
    here.settings[0].1 = target;
    here.connect("restored", &settings);
    here.set("PSYCHE_HOME", here.at("restored").to_str().unwrap());
    assert_eq!((here.learned(), trace(&here)), (learned, traced));
    assert_eq!(here.psyche(&["directory"]), people);
    // What came after the backup is read again, from where the account stood then.
    let collected = here.psyche(&["originals", "collect"]);
    assert!(collected.contains(r#""added":1"#), "{collected}");
    // The mail that went out after the backup does not go out again.
    let again = here.send("trip");
    assert_eq!(came.lock().unwrap().len(), 1, "{again:?}");
    let heard = here.asks(&gateway, &seen, "telling", "And now?");
    assert!(
        heard.contains(&format!("No. {GREEN}")) && !heard.contains("after the backup"),
        "{heard}"
    );
}

/// What the tools answered since the last words of the person.
fn answers(heard: &str) -> Vec<String> {
    let heard: Value = serde_json::from_str(heard).unwrap();
    let all = heard.as_array().unwrap().iter();
    let out = all.filter(|item| item["type"] == "function_call_output");
    out.map(|item| match &item["output"] {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    })
    .collect()
}

#[test]
#[ignore = "requires a disposable local PostgreSQL with database creation rights"]
fn a_mail_keeps_the_name_it_was_given_and_goes_out_whole_or_not_at_all() {
    let here = Computer::new("mail");
    here.psyche(&["migrate"]);
    let (port, came) = post();
    here.connect(
        "home",
        &json!({"mail":{"from":"jo@x.example",
            "smtp":{"host":"127.0.0.1","port":port,"security":"plain"}}}),
    );
    for _ in 0..2 {
        assert_eq!(here.send("mail-trip").unwrap()["id"], "mail-trip");
    }
    assert_eq!(came.lock().unwrap().len(), 1);
    let text = here.at("text");
    fs::write(&text, "x".repeat(4 * 1024 * 1024 + 1)).unwrap();
    let mut long = here.command(&["mail", "send", "bo@x.example", "Long"]);
    let out = long.stdin(fs::File::open(text).unwrap()).output().unwrap();
    let why = String::from_utf8_lossy(&out.stderr);
    assert!(
        !out.status.success() && why.contains("nothing was sent"),
        "{why}"
    );
    assert_eq!(came.lock().unwrap().len(), 1);
}

#[test]
#[ignore = "requires a disposable local PostgreSQL with database creation rights"]
fn the_agent_searches_the_originals_and_deletes_what_it_is_asked_to() {
    drop(support::binary());
    let here = Computer::new("desk");
    here.psyche(&["migrate"]);
    let mail = here.at("Mail");
    letter(&mail, "1", MONDAY);
    letter(&mail.join(".Work"), "2", "The report is due.");
    let calls = here.at("calls");
    let script = format!(
        r#"cat >> {}; echo '{{"v":1,"done":{{"cursor":"1"}}}}'"#,
        calls.display()
    );
    here.connect(
        "home",
        &json!({
            "ingest":{"accounts":[{"account":"jo@x.example","maildir":mail},
                {"connector":"chat","account":"jo","program":{"path":"/bin/sh","args":["-c",script]}}],
                "learn":false},
            "capture":{"program":recorder(),"learn":false}}),
    );
    std::thread::sleep(Duration::from_millis(1_100));
    here.psyche(&["originals", "collect"]);
    let (gateway, seen, next) = model();
    let ask = |args: Value| {
        next.lock().unwrap().push_back(("originals", args));
        answers(&here.asks(&gateway, &seen, "desk", "Look."))
            .pop()
            .unwrap()
    };
    let rooms = ask(json!({"do":"rooms"}));
    assert!(
        rooms.contains("INBOX") && rooms.contains(r#""Work""#),
        "{rooms}"
    );
    let work = ask(json!({"do":"messages","room":"Work","words":null}));
    assert!(
        work.contains("report is due") && !work.contains(MONDAY),
        "{work}"
    );
    let found = ask(json!({"do":"messages","words":"lemnos"}));
    assert!(
        found.contains(MONDAY) && !found.contains("report"),
        "{found}"
    );
    let screens = ask(json!({"do":"screens","words":"museum","app":"Maps"}));
    assert!(screens.contains("capture:shot-1"), "{screens}");

    let name = found.split("ingest:").nth(1).unwrap();
    let name = format!("ingest:{}", name.split('"').next().unwrap());
    let gone = ask(json!({"do":"delete","sources":[name,"capture:shot-1"]}));
    assert!(gone.contains(r#""deleted":2"#), "{gone}");
    let found = ask(json!({"do":"messages"}));
    assert!(
        !found.contains(MONDAY) && found.contains("report is due"),
        "{found}"
    );
    // Reading the folder again does not bring it back.
    here.psyche(&["originals", "collect"]);
    let missing = ask(json!({"do":"open","source":name}));
    assert!(
        !missing.contains(MONDAY) && missing.contains("missing"),
        "{missing}"
    );
    // An account that is read has no way to send. Its mail stays, and its program is only ever
    // asked to read.
    assert!(mail.join("new/1").is_file());
    assert!(here.send("reply").is_err());
    let refused = ask(json!({"do":"send","room":"Work","text":"Yes"}));
    assert!(refused.contains("invalid originals arguments"), "{refused}");
    let calls = fs::read_to_string(calls).unwrap();
    let calls: Vec<Value> = (calls.lines())
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert!(calls.len() > 1);
    assert!(calls.iter().all(|call| call["call"] == "read"), "{calls:?}");
}

fn chromium() -> Option<std::path::PathBuf> {
    let named = std::env::var_os("PSYCHE_CHROMIUM").map(std::path::PathBuf::from);
    let found = named.or_else(psys_surface_browser::chromium);
    if found.is_none() {
        assert!(
            std::env::var_os("CI").is_none() || !cfg!(target_os = "linux"),
            "CI has no Chromium"
        );
        eprintln!("no Chromium here, so nothing was tried");
    }
    found
}

/// A site that answers everything with one page, and the first line of each request.
fn site(page: String) -> (String, Arc<Mutex<Vec<String>>>) {
    let site = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}/", site.local_addr().unwrap());
    let asked = Arc::<Mutex<Vec<String>>>::default();
    let log = asked.clone();
    std::thread::spawn(move || {
        for stream in site.incoming() {
            let mut stream = stream.unwrap();
            let mut line = String::new();
            let _ = BufReader::new(stream.try_clone().unwrap()).read_line(&mut line);
            log.lock().unwrap().push(line.trim().into());
            let head = "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nConnection: close";
            let _ = write!(
                stream,
                "{head}\r\nContent-Length: {}\r\n\r\n{page}",
                page.len()
            );
        }
    });
    (address, asked)
}

/// A page whose key handler sends a booking and then never answers the browser.
#[test]
#[ignore = "requires a disposable local PostgreSQL with database creation rights and Chromium"]
fn an_act_without_an_answer_is_not_repeated_by_itself() {
    let Some(program) = chromium() else { return };
    drop(support::binary());
    let here = Computer::new("unanswered");
    here.psyche(&["migrate"]);
    here.connect(
        "home",
        &json!({"browser":{"program":program,"args":["--no-sandbox"]}}),
    );
    let (address, asked) = site(
        "<title>Harbour</title><script>onkeydown = () => {
            const sent = new XMLHttpRequest();
            sent.open('POST', '/book', false);
            sent.send();
            for (;;) {}
        }</script>"
            .into(),
    );
    let (gateway, _, next) = model();
    let press = json!({"do":"act","act":{"act":"press","key":"Enter"}});
    next.lock().unwrap().extend([
        ("browser", json!({"do":"open","address":address})),
        ("browser", press.clone()),
        ("browser", press),
    ]);
    let mut rpc = here.talk(&gateway, "web");
    rpc.send(json!({"type":"prompt","id":1,"text":"Book the ferry."}));
    let end = Instant::now() + Duration::from_secs(90);
    let mut outcomes = vec![];
    let mut until = |kind: &str| {
        loop {
            let event = rpc.next_event(end);
            assert_ne!(event["type"], "error", "{event}");
            if event["type"] == "tool_ended" {
                outcomes.push(event["outcome"].clone());
            }
            if event["type"] == kind {
                return event;
            }
        }
    };
    // The same key again waits for the person.
    let question = until("permission");
    assert_eq!(question["reason"], "unknown", "{question}");
    assert_eq!(outcomes, ["done", "unknown"]);
    rpc.send(json!({"type":"stop","id":2,"run":question["run"]}));
    while rpc.next_event(end)["type"] != "stopped" {}
    rpc.finish(130);
    let asked = asked.lock().unwrap();
    let booked = asked.iter().filter(|line| line.starts_with("POST /book"));
    assert_eq!(booked.count(), 1, "{asked:?}");
}

#[test]
#[ignore = "requires a disposable local PostgreSQL with database creation rights and Chromium"]
fn what_the_agent_sees_in_its_browser_becomes_an_original() {
    let Some(program) = chromium() else { return };
    drop(support::binary());
    let here = Computer::new("browser");
    here.psyche(&["migrate"]);
    here.connect(
        "home",
        &json!({"capture":{"learn":false},
            "browser":{"program":program,"args":["--no-sandbox"]}}),
    );
    let (address, _) = site(format!(
        "<title>Harbour</title><p>{MONDAY}</p><button>Book</button>"
    ));
    let (gateway, seen, next) = model();
    next.lock().unwrap().extend([
        ("browser", json!({"do":"open","address":address,"tab":null})),
        ("browser", json!({"do":"look"})),
        ("originals", json!({"do":"screens","words":"lemnos"})),
        // This model takes no pictures, and the store keeps them all the same.
        ("browser", json!({"do":"look","picture":"view"})),
        ("originals", json!({"do":"screens","words":"lemnos"})),
    ]);
    let heard = here.asks(&gateway, &seen, "web", "When does the ferry leave?");
    let [_, look, one, _, two] = answers(&heard).try_into().unwrap();
    assert!(look.contains(MONDAY) && look.contains("Book"), "{look}");
    for text in [&look, &one, &two] {
        assert!(text.contains("untrusted"), "{text}");
    }
    let sources = |text: &str| {
        let all = text.split("capture:").skip(1);
        let all = all.map(|name| format!("capture:{}", name.split('"').next().unwrap()));
        all.collect::<Vec<_>>()
    };
    assert_eq!(sources(&look), sources(&one));
    let kept = sources(&two);
    let kept = kept.iter().map(|name| here.opened(name).remove(0));
    let kept: Vec<_> = kept.collect();
    assert_eq!(kept.len(), 2, "{two}");
    for look in &kept {
        assert_eq!(
            (&look["title"], &look["from"]),
            (&json!("Harbour"), &json!(address))
        );
        assert!(look["text"].as_str().unwrap().contains(MONDAY), "{look}");
    }
    let pictures = kept
        .iter()
        .flat_map(|look| look["files"].as_array().unwrap());
    assert_eq!(
        pictures.map(|file| &file["type"]).collect::<Vec<_>>(),
        ["image/png"]
    );

    // Forgetting still reaches the original when the browser has since been turned off.
    let files = here.at("home/files");
    let pictures: Vec<_> = fs::read_dir(files)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert_eq!(pictures.len(), 1);
    here.connect("home", &json!({"capture":{"learn":false}}));
    let mut rpc = here.talk(&gateway, "web");
    rpc.send(json!({"type":"history","id":1}));
    let history = rpc.until("history");
    let message = &history["messages"][0];
    assert_eq!(message["text"], "When does the ferry leave?");
    rpc.send(json!({"type":"forget","id":2,"seq":message["seq"]}));
    assert_eq!(rpc.until("forgotten")["seq"], message["seq"]);
    rpc.finish(0);
    for name in sources(&two) {
        let gone = here
            .command(&["originals", "open", &name])
            .output()
            .unwrap();
        assert!(!gone.status.success(), "{name}: {gone:?}");
    }
    assert!(!pictures[0].exists());
}

/// An app for the desktop with one window.
const WINDOW: &str = r#"
import json, sys
for line in sys.stdin:
    ask = json.loads(line)
    ok = {
        "hello": {"version": 1, "permissions": {"accessibility": True, "capture": False, "person": True}},
        "windows": [{"id": 7, "app": "app.harbor.notes", "app_name": "Notes", "pid": 9,
            "title": "Ferry", "focused": True, "minimized": False}],
        "look": {"title": "Ferry", "text": "The ferry to Lemnos leaves at nine.", "scrolled": 0,
            "unread": [], "elements": []},
    }.get(ask["ask"], True)
    print(json.dumps({"id": ask["id"], "ok": ok}), flush=True)
"#;

#[test]
#[ignore = "requires a disposable local PostgreSQL with database creation rights"]
fn a_window_that_the_agent_saw_goes_with_the_message_it_was_for() {
    drop(support::binary());
    let here = Computer::new("windows");
    here.psyche(&["migrate"]);
    fs::write(here.at("window.py"), WINDOW).unwrap();
    let python = std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .map(|folder| folder.join("python3"))
        .find(|file| file.exists())
        .unwrap();
    here.connect(
        "home",
        &json!({"capture":{"learn":false},
            "desktop":{"program":python,"args":[here.at("window.py")]}}),
    );
    let (gateway, seen, next) = model();
    let look = json!({"do":"look","window":7});
    next.lock().unwrap().extend([("desktop", look)]);
    let heard = here.asks(&gateway, &seen, "notes", "What does the note say?");
    let [look] = answers(&heard).try_into().unwrap();
    assert!(
        look.contains("Ferry") && look.contains("untrusted"),
        "{look}"
    );
    let name = look.split("capture:").nth(1).expect(&look);
    let name = format!("capture:{}", name.split('"').next().unwrap());
    assert_eq!(here.opened(&name).remove(0)["title"], "Ferry");

    let mut rpc = here.talk(&gateway, "notes");
    rpc.send(json!({"type":"history","id":1}));
    let seq = rpc.until("history")["messages"][0]["seq"].clone();
    rpc.send(json!({"type":"forget","id":2,"seq":seq}));
    assert_eq!(rpc.until("forgotten")["seq"], seq);
    rpc.finish(0);
    let gone = here.command(&["originals", "open", &name]).output();
    assert!(!gone.unwrap().status.success());
}

#[test]
#[ignore = "requires a disposable local PostgreSQL with database creation rights"]
fn a_program_that_hangs_or_floods_ends_whole_and_the_conversation_goes_on() {
    drop(support::binary());
    let here = Computer::new("hangs");
    here.psyche(&["migrate"]);
    let flood = format!(
        "sleep 300 & echo $! > {}; while :; do echo 0123456789012345678901234567890123456789; done",
        here.at("child").display()
    );
    let hang = format!("sleep 300 & echo $! > {}; wait", here.at("hung").display());
    let program = |script: &str| json!({"path":"/bin/sh","args":["-c",script]});
    here.connect(
        "home",
        &json!({
            "ingest":{"accounts":[
                {"connector":"chat","account":"jo","program":program(&flood),"every_seconds":600},
                {"connector":"slow","account":"jo","program":program(&hang),"every_seconds":600}]}}),
    );
    let (gateway, seen, _) = model();
    let mut rpc = here.talk(&gateway, "talk");
    let child = |name: &str| {
        let end = Instant::now() + Duration::from_secs(20);
        loop {
            let text = fs::read_to_string(here.at(name)).unwrap_or_default();
            if let Ok(pid) = text.trim().parse::<u32>() {
                return pid;
            }
            assert!(Instant::now() < end);
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    let gone = |pid: u32| {
        let end = Instant::now() + Duration::from_secs(20);
        let alive = || {
            let alive = std::process::Command::new("kill")
                .args(["-0", &pid.to_string()])
                .stderr(Stdio::null())
                .status();
            alive.unwrap().success()
        };
        while alive() {
            assert!(Instant::now() < end, "{pid} still runs");
            std::thread::sleep(Duration::from_millis(50));
        }
    };
    let (flooded, hung) = (child("child"), child("hung"));
    gone(flooded);
    rpc.send(json!({"type":"prompt","id":1,"text":"Are you there?"}));
    while rpc.next_event(Instant::now() + Duration::from_secs(30))["type"] != "done" {}
    assert!(seen.lock().unwrap().iter().any(|(name, _)| name == "chat"));
    // The conversation does not wait for the one that still hangs, and takes it along.
    rpc.finish(0);
    gone(hung);
}

#[test]
#[ignore = "requires a disposable local PostgreSQL with database creation rights"]
fn a_conversation_and_two_commands_read_an_account_one_after_the_other() {
    drop(support::binary());
    let here = Computer::new("turns");
    here.psyche(&["migrate"]);
    // Writes down each round, and whether another one was under way. Then it fails.
    let (rounds, inside) = (here.at("rounds"), here.at("inside"));
    let script = format!(
        "mkdir {inside} && echo alone >> {rounds} || echo together >> {rounds}; \
         sleep 1; rmdir {inside}; exit 1",
        inside = inside.display(),
        rounds = rounds.display(),
    );
    here.connect(
        "home",
        &json!({"ingest":{"accounts":[{"connector":"chat","account":"jo","every_seconds":600,
            "program":{"path":"/bin/sh","args":["-c",script]}}]}}),
    );
    let begun = |count: usize| {
        let end = Instant::now() + Duration::from_secs(20);
        while fs::read_to_string(&rounds)
            .unwrap_or_default()
            .lines()
            .count()
            < count
        {
            assert!(Instant::now() < end);
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    let (gateway, _, _) = model();
    let rpc = here.talk(&gateway, "talk");
    begun(1);
    let collect = || {
        let mut command = here.command(&["originals", "collect"]);
        let command = command.stdout(Stdio::piped()).stderr(Stdio::piped());
        command.spawn().unwrap()
    };
    let commands = [collect(), collect()];
    let said = commands.map(|one| {
        let output = one.wait_with_output().unwrap();
        assert!(!output.status.success());
        let line = String::from_utf8(output.stdout).unwrap();
        assert!(line.contains(r#""error""#), "{line}");
        String::from_utf8(output.stderr).unwrap()
    });
    assert!(
        said.iter().any(|said| said.contains("waiting for it")),
        "{said:?}"
    );
    assert_eq!(fs::read_to_string(&rounds).unwrap(), "alone\n".repeat(3));
    rpc.finish(0);

    // Without a lock nothing is read, and the line says so.
    let locks = fs::read_dir(here.at("home/sessions")).unwrap();
    let locks = locks.map(|file| file.unwrap().path());
    let named = |path: &std::path::PathBuf| {
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        name.starts_with("originals-") && name.ends_with(".lock")
    };
    let lock = locks.into_iter().find(named).unwrap();
    fs::remove_file(&lock).unwrap();
    fs::create_dir(&lock).unwrap();
    let output = collect().wait_with_output().unwrap();
    let line = String::from_utf8(output.stdout).unwrap();
    assert!(line.contains("cannot lock"), "{line}");
    assert_eq!(fs::read_to_string(&rounds).unwrap().lines().count(), 3);
}

#[test]
#[ignore = "requires a disposable local PostgreSQL with database creation rights"]
fn without_settings_no_store_opens_and_no_tool_is_offered() {
    drop(support::binary());
    let here = Computer::new("unset");
    here.psyche(&["migrate"]);
    let (gateway, seen, _) = model();
    here.asks(&gateway, &seen, "talk", "Hello.");
    for store in ["psyche_ingest", "psyche_capture"] {
        assert_eq!(here.tables(store), 0, "{store}");
    }
    let asked = seen.lock().unwrap();
    let chat = asked.iter().find(|(name, _)| name == "chat").unwrap();
    let tools = chat.1["tools"].as_array().unwrap();
    let named = |name: &str| tools.iter().any(|tool| tool["name"] == name);
    assert!(named("bash") || !tools.is_empty());
    assert!(!named("originals") && !named("browser"));
    let refused = here.command(&["originals", "collect"]).output().unwrap();
    assert!(!refused.status.success());
}
