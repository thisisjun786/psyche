// SPDX-License-Identifier: AGPL-3.0-only
//! Long tool output, earlier turns and paths with an OMP Pass, in the installed
//! program against a local server. Whatever the pass answers, the session goes
//! on, the journal keeps every byte and no sent byte changes.
#[path = "stop_work/rpc.rs"]
#[expect(dead_code)]
mod rpc;
mod support;

use psys_mock_gateway::{MockGateway, Reply, Request, lanes};
use psys_outlets::capability::Lane;
use psys_outlets::receipt::{LaneReceipt, Outcome, Saving};
use psys_runtime::drive::receipts::{FileLanes, FileSavings};
use psys_types::{Entry, Format, Item, Owner, SessionKey};
use rpc::Rpc;
use serde_json::{Value, json};
use std::{
    fs,
    path::Path,
    time::{Duration, Instant},
};
use support::Gateway;

const NEEDLE: &str = "listener bound to port 48713 포트";

fn call(tool: &str, args: Value) -> String {
    rpc::reply(Format::Responses, Some(("call", tool, args)))
}

fn text(words: &str) -> String {
    let event = json!({"type":"response.completed","response":{"output":[{
        "type":"message","role":"assistant","content":[{"type":"output_text","text":words}]
    }]}});
    format!("data: {event}\n\n")
}

struct Scene {
    root: tempfile::TempDir,
    pass: Option<MockGateway>,
}

impl Scene {
    fn new(pass: Option<MockGateway>) -> Self {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join("work")).unwrap();
        Self { root, pass }
    }

    fn work(&self) -> std::path::PathBuf {
        self.root.path().join("work")
    }

    fn open(&self, gateway: &Gateway) -> Rpc {
        self.open_with(gateway, &[])
    }

    fn open_with(&self, gateway: &Gateway, settings: &[(&str, &str)]) -> Rpc {
        let mut command = support::binary();
        command
            .env_remove("PSYCHE_PRESET")
            .env_remove("PSYCHE_APPROVALS")
            .current_dir(self.work())
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("PSYCHE_HOME", self.root.path().join("home"))
            .env("PSYCHE_ENGINES", "none")
            .env("PSYCHE_FORMAT", "openai-responses")
            .env("ICARUS_BASE_URL", gateway.base_url())
            .env("ICARUS_API_KEY", "fixture-only")
            .env("PSYCHE_STENCIL_JUDGMENT", "0")
            .args(["rpc", "--session", "work", "--model", "fixture"])
            .envs(settings.iter().copied());
        if let Some(pass) = &self.pass {
            command
                .env("STENCIL_API_KEY", "stencil-pass-0001")
                .env("STENCIL_CLOUD_URL", pass.base_url());
        }
        let rpc = Rpc::spawn(&mut command);
        rpc.until("ready");
        rpc
    }

    fn turn(&self, compact: bool, words: &str, replies: &[String]) -> Vec<Value> {
        let gateway = Gateway::new(replies.to_vec());
        let mut rpc = self.open(&gateway);
        if compact {
            rpc.send(json!({"type":"compact","id":2}));
            rpc.until("compact_planned");
        }
        rpc.prompt(words);
        loop {
            let event = rpc.next_event(Instant::now() + Duration::from_secs(20));
            match event["type"].as_str() {
                Some("done") => break,
                Some("error" | "failure") => panic!("{event}"),
                _ => {}
            }
        }
        rpc.finish(0);
        let sent = gateway.requests();
        assert_eq!(sent.len(), replies.len());
        sent
    }

    fn items(&self) -> Vec<Item> {
        let sessions = psys_session_journal::Sessions::at(self.root.path().join("home/sessions"));
        let owner = Owner::new("psyche", "local", "core").unwrap();
        let name = "work".into();
        sessions.entries(&SessionKey { owner, name }).unwrap().items
    }

    fn receipts(&self) -> Vec<LaneReceipt> {
        let owner = Owner::new("psyche", "local", "core").unwrap();
        let files = FileLanes::at(self.root.path().join("home/sessions"));
        files.read(&owner).unwrap().sends
    }

    fn savings(&self) -> Vec<Saving> {
        let owner = Owner::new("psyche", "local", "core").unwrap();
        let files = FileSavings::at(self.root.path().join("home/sessions"));
        let report = files.read(&owner).unwrap();
        assert_eq!(report.damaged, 0);
        let all = report.savings.into_iter();
        all.map(|receipt| {
            assert_eq!(receipt.session, "work");
            receipt.saving
        })
        .collect()
    }

    /// The bodies that Spotlight got.
    fn asked(&self) -> Vec<Value> {
        let requests = self.pass.iter().flat_map(MockGateway::requests);
        requests
            .filter(|request| request.path == "/v1/spotlight")
            .map(|request| request.body)
            .collect()
    }
}

/// Everything but Spotlight fails here, which the session must survive too.
fn pass(score: fn(&str) -> f64) -> MockGateway {
    MockGateway::answering(move |request: &Request| lanes::stencil(request, |_, _| None, score))
}

fn report(folder: &Path) -> String {
    let mut lines: Vec<String> = (0..500)
        .map(|n| format!("step {n}: copied one more ordinary asset"))
        .collect();
    lines.insert(250, NEEDLE.into());
    let text = lines.join("\n") + "\n";
    fs::write(folder.join("report.txt"), &text).unwrap();
    fs::write(
        folder.join("report.sh"),
        "while read -r l; do echo \"$l\"; done < report.txt\n",
    )
    .unwrap();
    text
}

/// What the last tool call of a request answered.
fn result(request: &Value) -> String {
    let input = request["input"].as_array().unwrap().iter().rev();
    let mut outputs = input.filter(|item| item["type"] == "function_call_output");
    let output = outputs.next().unwrap()["output"].as_str().unwrap();
    let (_, rest) = output.split_once(">>>\n").unwrap();
    rest.rsplit_once("\n<<<").unwrap().0.into()
}

fn extends(before: &Value, after: &Value) {
    let input = |request: &Value| {
        let items = request["input"].as_array().unwrap().iter();
        items.map(Value::to_string).collect::<Vec<_>>()
    };
    let (before, after) = (input(before), input(after));
    assert!(after.len() > before.len() && after.starts_with(&before));
}

fn kept(items: &[Item]) -> (u64, String, Vec<std::ops::Range<usize>>) {
    let mut found = items.iter().filter_map(|item| match &item.event {
        Entry::ToolResult { text, gaps, .. } => Some((item.seq, text.clone(), gaps.clone())),
        _ => None,
    });
    found.next().unwrap()
}

#[test]
fn a_long_result_keeps_its_scored_lines_and_the_rest_reads_back_exactly() {
    let scene = Scene::new(Some(pass(|line| f64::from(line.contains("port")))));
    let whole = report(&scene.work());
    let sent = scene.turn(
        false,
        "Which port does it use?",
        &[
            call("shell", json!({"command":"sh report.sh"})),
            text("48713."),
        ],
    );
    let shown = result(&sent[1]);
    assert!(shown.contains(NEEDLE), "{shown}");
    assert!(shown.starts_with("step 0:") && shown.contains("step 499:"));
    assert!(shown.len() < whole.len() / 2, "{}", shown.len());
    let asked = scene.asked();
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0]["state"]["task"], "Which port does it use?");
    let sends = scene.receipts();
    assert_eq!(sends.len(), 1);
    assert_eq!(sends[0].lane, psys_outlets::capability::Lane::Rerank);
    assert_eq!(sends[0].outcome, Outcome::Completed);
    assert_eq!(sends[0].account, "stencil");

    let (seq, saved, gaps) = kept(&scene.items());
    assert!(saved.contains(whole.trim_end()) && !gaps.is_empty());
    let gap = gaps.iter().max_by_key(|gap| gap.len()).unwrap();
    assert!(shown.contains(&format!("offset {}.]", gap.start)));
    // The tool is named once, however many parts are left out.
    assert!(gaps.len() > 1 && shown.contains(&format!("with seq {seq} and offset")));
    assert_eq!(shown.matches("look_back").count(), 1, "{shown}");
    let limit = gap.len().min(8000);
    let read = json!({"seq":seq,"offset":gap.start,"limit":limit});
    let again = scene.turn(
        false,
        "Show what was left out.",
        &[call("look_back", read), text("Here.")],
    );
    // Reopened and asked again, the shortened result has the same bytes.
    extends(&sent[1], &again[0]);
    extends(&again[0], &again[1]);
    let page = result(&again[1]);
    let (_, part) = page.split_once("]\n").unwrap();
    assert_eq!(part, &saved[gap.start..gap.start + limit]);
    // What was read back is never scored or shortened again.
    assert_eq!(scene.asked().len(), 1);

    // One receipt says what was spared and another what came back.
    let savings = scene.savings();
    let [Saving::Fold(fold), Saving::LookBack { bytes }] = &savings[..] else {
        panic!("{savings:?}")
    };
    assert_eq!((&*fold.tool, fold.control), ("shell", false));
    assert_eq!(fold.before_bytes, saved.len() as u64);
    assert!(fold.after_bytes * 2 < fold.before_bytes);
    assert!(fold.after_tokens * 2 < fold.before_tokens);
    assert!(*bytes >= limit as u64);
    let listed = |more: &[&str]| {
        let mut command = support::binary();
        command.env("PSYCHE_HOME", scene.root.path().join("home"));
        let out = command.arg("cache").args(more).output().unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    let table = listed(&[]);
    assert!(table.contains("shell\tshortened\t1\t"), "{table}");
    assert!(table.contains("read again\tresults=1\tbytes="), "{table}");
    let rows = listed(&["--jsonl"]);
    let rows = rows
        .lines()
        .map(|row| serde_json::from_str::<Value>(row).unwrap());
    assert_eq!(rows.filter(|row| row["type"] == "saving").count(), 2);
}

/// Lines that the model still has stand in their place. This asks nobody.
#[test]
fn a_file_read_again_shows_only_what_is_new_until_it_changes() {
    let scene = Scene::new(None);
    let file = |n: usize| format!("fn part_{n}() {{}}\n");
    let text_of: String = (0..400).map(file).collect();
    fs::write(scene.work().join("parts.rs"), &text_of).unwrap();
    let read = || call("read", json!({"path":"parts.rs"}));
    let change = json!({"path":"parts.rs","edits":[
        {"oldText":"fn part_200() {}","newText":"fn part_200() { new() }"}
    ]});
    let replies = [read(), read(), call("edit", change), read(), text("Read.")];
    let sent = scene.turn(false, "Read the parts.", &replies);
    let [first, second, _, changed] = [1, 2, 3, 4].map(|at| result(&sent[at]));
    assert_eq!(first, text_of);
    assert!(second.len() < text_of.len() / 10, "{second}");
    assert!(second.starts_with(&file(0)) && second.ends_with(&file(399)));
    assert!(
        second.contains("word for word as in the earlier output"),
        "{second}"
    );
    // Right after the edit every line stands there as it is now.
    let new = text_of.replace("fn part_200() {}", "fn part_200() { new() }");
    assert_eq!(changed, new);
    for two in sent.windows(2) {
        extends(&two[0], &two[1]);
    }
    // The journal has every byte of all of them, and nobody was asked.
    let saved: Vec<_> = scene
        .items()
        .into_iter()
        .filter_map(|item| match item.event {
            Entry::ToolResult { text, .. } if text.len() > 1000 => Some(text),
            _ => None,
        })
        .collect();
    assert_eq!(saved, [text_of.clone(), text_of.clone(), new.clone()]);
    assert!(scene.receipts().is_empty());

    // The same session opened again sends the same bytes.
    let again = scene.turn(false, "And now?", &[text("Nothing new.")]);
    extends(sent.last().unwrap(), &again[0]);

    // After a summary the first look is gone, so the next shows every line.
    let replies = [text("A short handoff."), read(), text("All of it.")];
    let sent = scene.turn(true, "Read it once more.", &replies);
    assert_eq!(result(&sent[2]), new);
}

#[test]
fn a_find_sends_how_files_begin_only_if_its_call_describes_them() {
    let files = |pass| {
        let scene = Scene::new(pass);
        for n in 0..60 {
            let text = format!("Notes about day {n}.\n");
            fs::write(scene.work().join(format!("day_{n:02}.txt")), text).unwrap();
        }
        fs::write(scene.work().join("zz.txt"), "The harbour gate.\n").unwrap();
        scene
    };
    let score = |line: &str| f64::from(line.contains("harbour"));
    let scene = files(Some(pass(score)));
    let about = json!({"about":"when the harbour opens"});
    let named = json!({"pattern":"day"});
    let replies = [
        call("find", about.clone()),
        call("find", named),
        text("Found."),
    ];
    let sent = scene.turn(false, "Look for it.", &replies);
    let shown = result(&sent[1]);
    let mut lines = shown.lines();
    assert!(
        lines.next().unwrap().starts_with("[Files by how well"),
        "{shown}"
    );
    assert!(lines.next().unwrap().ends_with("zz.txt"), "{shown}");
    assert!(!shown.contains("harbour gate"), "{shown}");
    let asked = scene.asked();
    assert_eq!(asked.len(), 2);
    assert!(asked[0].to_string().contains("The harbour gate."));
    assert_eq!(asked[0]["state"]["intent"], "when the harbour opens");
    // A search by name sends names and no word of a file, as it always did.
    assert!(!asked[1].to_string().contains("Notes about"));

    // Without the pass the words in the files decide, on this computer.
    let scene = files(None);
    let sent = scene.turn(
        false,
        "Look for it.",
        &[call("find", about), text("Found.")],
    );
    let shown = result(&sent[1]);
    assert!(shown.lines().nth(1).unwrap().ends_with("zz.txt"), "{shown}");
    assert!(!shown.contains("harbour gate"), "{shown}");
}

#[test]
fn a_refused_pass_is_told_once_in_each_session() {
    let refused = MockGateway::answering(|_: &Request| Reply::Status(403, "{}".into()));
    let scene = Scene::new(Some(refused));
    report(&scene.work());
    let run = || call("shell", json!({"command":"sh report.sh"}));
    let sent = scene.turn(false, "Read it.", &[run(), run(), text("Read.")]);
    assert!(result(&sent[1]).contains(NEEDLE));
    let refusals = scene.savings().into_iter().filter(
        |saving| matches!(saving, Saving::Refused { service, status: 403 } if service == "stencil"),
    );
    assert_eq!(refusals.count(), 1);
    assert_eq!(scene.asked().len(), 1);
}

/// Stencil answers the first search and turns the second down, and then a
/// service of the host's own answers without a pass.
#[test]
fn every_web_search_leaves_a_receipt_without_its_words() {
    let search = || call("web_search", json!({"query":"quiet harbour"}));
    let answering = MockGateway::answering(|_: &Request| {
        let found = json!({"results":[{"url":"https://a.example/","title":"A","excerpts":["b"]}]});
        Reply::Status(200, found.to_string())
    });
    let scene = Scene::new(Some(answering));
    let sent = scene.turn(false, "Look it up.", &[search(), text("Found.")]);
    let shown = result(&sent[1]);
    assert!(
        shown.contains("https://a.example/") && !shown.contains("[psyche:"),
        "{shown}"
    );
    let sends = scene.receipts();
    let sends: Vec<_> = sends.iter().filter(|s| s.lane == Lane::Search).collect();
    let [send] = &sends[..] else {
        panic!("{sends:?}")
    };
    assert_eq!(
        (&*send.account, send.outcome),
        ("stencil", Outcome::Completed)
    );
    assert!(send.sent_ms > 0 && send.ended_ms >= send.sent_ms);
    assert!(!serde_json::to_string(send).unwrap().contains("harbour"));

    // Nobody listens there. The request still counts, and no pass is needed.
    let scene = Scene::new(None);
    let gateway = Gateway::new(vec![search(), text("Nothing.")]);
    let mut rpc = scene.open_with(
        &gateway,
        &[("PSYCHE_WEB_SEARCH_URL", "http://127.0.0.1:9/")],
    );
    rpc.prompt("Look it up.");
    rpc.until("done");
    rpc.finish(0);
    let sends = scene.receipts();
    let sends: Vec<_> = sends.iter().map(|s| (&*s.account, s.outcome)).collect();
    assert_eq!(sends, [("own", Outcome::Failed)]);
}

/// What the real model did in three of four runs: it read gap after gap until
/// the run sent more than the whole log would have been.
#[test]
fn a_model_that_reads_every_gap_gets_three_and_still_sends_less_than_without() {
    const TURNS: usize = 12;
    let size = |pass: Option<MockGateway>, eager: bool| {
        let scene = Scene::new(pass);
        let mut lines: Vec<String> = (0..1000)
            .map(|n| format!("step {n}: copied asset {} of the set", n * 37 % 997))
            .collect();
        for at in (60..1000).step_by(90) {
            lines[at] = format!("step {at}: port {at} opened");
        }
        fs::write(scene.work().join("report.txt"), lines.join("\n") + "\n").unwrap();
        fs::write(
            scene.work().join("report.sh"),
            "while read -r l; do echo \"$l\"; done < report.txt\n",
        )
        .unwrap();
        let run = call("shell", json!({"command":"sh report.sh"}));
        let first = scene.turn(false, "Which ports?", &[run, text("Many.")]);
        let (seq, _, gaps) = kept(&scene.items());
        let mut replies = Vec::new();
        if eager {
            assert!(gaps.len() > 5, "{}", gaps.len());
            for gap in gaps.iter().cycle().take(TURNS) {
                replies.push(call("look_back", json!({"seq":seq,"offset":gap.start})));
            }
        }
        replies.push(text("These."));
        let sent = scene.turn(false, "All of them?", &replies);
        (result(&first[1]), sent)
    };
    let (whole, without) = size(None, false);
    let (shown, with) = size(port(), true);
    assert!(shown.len() < whole.len() / 2);
    for at in (60..1000).step_by(90) {
        assert!(shown.contains(&format!("port {at} opened")), "{at}");
    }
    let pages: Vec<String> = with[1..].iter().map(result).collect();
    assert_eq!(pages.len(), TURNS);
    let read = pages
        .iter()
        .filter(|page| page.starts_with("[seq "))
        .count();
    assert_eq!(read, 3, "{pages:#?}");
    assert!(pages[3..].iter().all(|page| page.len() < 300));
    // Every gap the model asked for, and still less than the log in one request.
    let bytes = |request: &Value| request["input"].to_string().len();
    let (last, usual) = (bytes(with.last().unwrap()), bytes(&without[0]));
    assert!(last < usual, "{last} is not less than {usual}");
}

/// What `read` shows of a log of `lines` lines with the needle in line 2500.
fn read_log(pass: Option<MockGateway>, lines: usize, args: Value) -> (Scene, String, String) {
    let scene = Scene::new(pass);
    let mut log: Vec<String> = (1..=lines)
        .map(|n| format!("step {n}: copied one more ordinary asset"))
        .collect();
    log[2499] = NEEDLE.into();
    let log = log.join("\n") + "\n";
    fs::write(scene.work().join("app.log"), &log).unwrap();
    let replies = [call("read", args), text("Read.")];
    let shown = result(&scene.turn(false, "Which port does it use?", &replies)[1]);
    (scene, log, shown)
}

fn port() -> Option<MockGateway> {
    Some(pass(|line| f64::from(line.contains("port"))))
}

#[test]
fn a_read_about_something_shows_its_lines_and_the_rest_reads_back() {
    // This goes through the file tools, which have their own way to the pass.
    let about = json!({"path":"app.log","about":"the listening port"});
    let (scene, log, shown) = read_log(port(), 4000, about.clone());
    assert!(shown.contains(NEEDLE), "{shown}");
    assert!(shown.starts_with("step 1:") && shown.contains("step 4000:"));
    assert!(shown.len() < 16 * 1024, "{}", shown.len());
    let asked = scene.asked();
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0]["state"]["intent"], "the listening port");
    assert_eq!(scene.receipts().len(), 1);

    let (seq, saved, gaps) = kept(&scene.items());
    assert!(saved == log && !gaps.is_empty());
    let gap = gaps[0].clone();
    assert!(shown.contains(&format!("with seq {seq} and offset {}.]", gap.start)));
    let limit = gap.len().min(8000);
    let read = json!({"seq":seq,"offset":gap.start,"limit":limit});
    let replies = [call("look_back", read), text("Here.")];
    let page = result(&scene.turn(false, "Show the rest.", &replies)[1]);
    let (_, part) = page.split_once("]\n").unwrap();
    assert_eq!(part, &log[gap.start..gap.start + limit]);

    // A longer file says where to go on, and the next part is about the same.
    let (scene, log, shown) = read_log(port(), 9000, about);
    let (_, saved, _) = kept(&scene.items());
    let (part, next) = saved.rsplit_once("[next offset: ").unwrap();
    assert!(log.starts_with(part) && saved.len() <= 256 * 1024);
    assert!(shown.contains(NEEDLE) && shown.ends_with(&format!("[next offset: {next}")));
    let next: usize = next.strip_suffix(']').unwrap().parse().unwrap();
    assert_eq!(part.lines().count() + 1, next);
}

#[test]
fn a_read_without_about_or_without_an_answer_is_the_ordinary_one() {
    let about = json!({"path":"app.log","about":"the listening port"});
    let plain = json!({"path":"app.log"});
    let saved = |scene: &Scene| {
        let (_, text, gaps) = kept(&scene.items());
        (text, gaps.len())
    };
    let (scene, log, usual) = read_log(None, 4000, plain.clone());
    let recorded = saved(&scene);
    let (page, next) = recorded.0.rsplit_once('\n').unwrap();
    assert!(log.starts_with(page) && next == "[next offset: 2001]");

    let (scene, _, shown) = read_log(port(), 4000, plain);
    assert_eq!((saved(&scene), shown), (recorded.clone(), usual.clone()));
    assert!(scene.asked().is_empty());

    let broken = || MockGateway::answering(|_: &Request| Reply::Status(503, "{}".into()));
    let silent = || MockGateway::answering(|_: &Request| Reply::Hold(vec![]));
    for (pass, asks) in [(None, 0), (Some(broken()), 1), (Some(silent()), 1)] {
        let (scene, _, shown) = read_log(pass, 4000, about.clone());
        assert_eq!(scene.asked().len(), asks);
        assert_eq!((saved(&scene), shown), (recorded.clone(), usual.clone()));
    }
}

#[test]
fn every_failure_of_the_pass_shows_the_result_as_without_it() {
    let show = |pass: Option<MockGateway>| {
        let scene = Scene::new(pass);
        report(&scene.work());
        let replies = [
            call("shell", json!({"command":"sh report.sh"})),
            text("Read."),
        ];
        let shown = result(&scene.turn(false, "Read it.", &replies)[1]);
        let asked = scene.asked().len();
        (shown, kept(&scene.items()).2, asked)
    };
    let (usual, none, _) = show(None);
    assert!(usual.contains(NEEDLE) && none.is_empty());
    std::thread::scope(|scope| {
        for status in [401, 402, 403, 429, 500, 503, 200] {
            let usual = &usual;
            let show = &show;
            scope.spawn(move || {
                let reply = move |_: &Request| match status {
                    429 => Reply::Limited(30),
                    _ => Reply::Status(status, "{}".into()),
                };
                let (shown, gaps, asked) = show(Some(MockGateway::answering(reply)));
                assert_eq!(&shown, usual, "{status}");
                assert_eq!((gaps.len(), asked), (0, 1), "{status}");
            });
        }
        scope.spawn(|| {
            let silent = MockGateway::answering(|_| Reply::Hold(vec![]));
            assert_eq!(show(Some(silent)), (usual.clone(), vec![], 1));
        });
    });
}

#[test]
fn paths_and_earlier_turns_come_by_what_the_work_needs() {
    const SAID: &str = "Remember this: the harbour gate opens at nine, never earlier.";
    let score = |line: &str| f64::from(line.contains("harbour"));
    let scene = Scene::new(Some(pass(score)));
    for n in 0..80 {
        fs::write(scene.work().join(format!("note_{n:02}.txt")), "").unwrap();
    }
    fs::write(scene.work().join("zz_harbour.txt"), "").unwrap();
    let sent = scene.turn(
        false,
        SAID,
        &[call("find", json!({"pattern":".txt"})), text("Found.")],
    );
    let shown = result(&sent[1]);
    let mut lines = shown.lines();
    assert!(lines.next().unwrap().starts_with("[All paths found"));
    assert!(lines.next().unwrap().ends_with("zz_harbour.txt"));
    assert_eq!(lines.count(), 80);

    let sent = scene.turn(true, "Go on.", &[text("A short handoff."), text("Fine.")]);
    let request = sent[1].to_string();
    assert!(
        request.contains("A short handoff.") && request.contains(SAID),
        "{request}"
    );

    // Without its words, no copy stays in a request or on the disk.
    let items = scene.items();
    let words = |item: &&Item| matches!(&item.event, Entry::Words(m) if m.text == SAID);
    let seq = items.iter().find(words).unwrap().seq;
    let gateway = Gateway::new(vec![]);
    let mut rpc = scene.open(&gateway);
    rpc.send(json!({"type":"forget","id":9,"seq":seq}));
    rpc.until("forgotten");
    rpc.finish(0);
    assert!(!format!("{:?}", scene.items()).contains("opens at nine"));
    let sent = scene.turn(false, "And now?", &[text("Paths found."), text("Fine.")]);
    assert!(!format!("{sent:?}").contains("opens at nine"));
    assert!(sent[1].to_string().contains("Paths found."));
}

/// Four facts far apart in a log of ordinary lines.
const FACTS: [(usize, &str, &str); 4] = [
    (
        211,
        "listener for the admin page bound to port 48713",
        "48713",
    ),
    (
        398,
        "upload of intro.mp4 gave up after 7 attempts",
        "intro.mp4",
    ),
    (
        655,
        "release signed by key owner Marta Lindqvist",
        "Marta Lindqvist",
    ),
    (
        802,
        "cache directory moved to /srv/blue/cache",
        "/srv/blue/cache",
    ),
];

/// Whether the answer gives exactly this fact, in a line that denies nothing and offers no other
/// one of its kind. `intro.mp4.bak` is another file, and `Port 8000 (not 48713)` another port.
fn tells(answer: &str, fact: &str) -> bool {
    const DENIALS: [&str; 9] = [
        "not", "no", "never", "without", "instead", "unknown", "isn't", "wasn't", "cannot",
    ];
    let kind = |word: &str| match word {
        _ if word.starts_with('/') => "path",
        _ if word.bytes().all(|b| b.is_ascii_digit()) => "number",
        _ if word.contains('.') => "file",
        _ => "word",
    };
    let fact: Vec<_> = fact.split_whitespace().collect();
    answer.split(['\n', ';']).any(|line| {
        // The number of a list and the sign of an item say nothing.
        let line = line.trim_start_matches(|c: char| c.is_whitespace() || "-*".contains(c));
        let line = match line.split_once(['.', ')']) {
            Some((number, rest)) if kind(number) == "number" && rest.starts_with(' ') => rest,
            _ => line,
        };
        let edge = |c: char| !c.is_alphanumeric() && c != '/' && c != '_';
        let words = line.split_whitespace();
        let words = words.map(|word| word.trim_matches(edge).trim_end_matches('/'));
        let words: Vec<_> = words.filter(|word| !word.is_empty()).collect();
        let denied =
            |word: &&str| DENIALS.contains(&&*word.to_lowercase().replace('\u{2019}', "'"));
        let rival = |word: &&str| {
            kind(fact[0]) != "word" && kind(word) == kind(fact[0]) && *word != fact[0]
        };
        words.windows(fact.len()).any(|found| found == fact)
            && !words.iter().any(|word| denied(word) || rival(word))
    })
}

#[test]
fn only_the_fact_itself_counts_as_an_answer() {
    let right = "1. The admin page listens on port **48713**.\n\
        2. `intro.mp4` gave up after 7 attempts\n\
        - Marta Lindqvist's key? It is owned by Marta Lindqvist.\n\
        The cache directory is now /srv/blue/cache/.";
    for (_, _, fact) in FACTS {
        assert!(tells(right, fact), "{fact}");
        assert!(tells(fact, fact), "{fact}");
    }
    for (wrong, fact) in [
        ("Port 8000 (not 48713)", "48713"),
        ("Port 8000, 48713 was the old one", "48713"),
        ("Port 148713", "48713"),
        ("Port 48713-1", "48713"),
        ("The port isn\u{2019}t 48713", "48713"),
        ("intro.mp4.bak gave up", "intro.mp4"),
        ("old-intro.mp4 gave up", "intro.mp4"),
        ("Not Marta Lindqvist", "Marta Lindqvist"),
        ("Marta Lindqvistova", "Marta Lindqvist"),
        ("It is /srv/blue/cache-old", "/srv/blue/cache"),
        ("It is /mnt/srv/blue/cache", "/srv/blue/cache"),
        (
            "It moved from /srv/blue/cache to /srv/red",
            "/srv/blue/cache",
        ),
    ] {
        assert!(!tells(wrong, fact), "{wrong}");
    }
}

/// One session on the real model.
struct Run {
    input: u64,
    output: u64,
    requests: usize,
    /// A model may still look back. What that costs counts as well.
    tools: Vec<String>,
    /// Whether the command's result showed each fact before any `look_back`.
    shown: Vec<bool>,
    /// Whether the answer has each fact.
    found: Vec<bool>,
}

fn measured(spotlight: bool) -> Run {
    let scene = Scene::new(None);
    let mut lines: Vec<String> = (0..1000)
        .map(|n| {
            format!(
                "step {n}: copied asset {} of the ordinary set",
                n * 37 % 997
            )
        })
        .collect();
    for (at, fact, _) in FACTS {
        lines[at] = format!("step {at}: {fact}");
    }
    fs::write(scene.work().join("report.txt"), lines.join("\n") + "\n").unwrap();
    let script = "while read -r l; do echo \"$l\"; done < report.txt\n";
    fs::write(scene.work().join("report.sh"), script).unwrap();

    let mut command = support::binary();
    command
        .env_remove("PSYCHE_PRESET")
        .env_remove("PSYCHE_APPROVALS")
        .current_dir(scene.work())
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("PSYCHE_HOME", scene.root.path().join("home"))
        .env("PSYCHE_ENGINES", "none")
        .env("PSYCHE_GATEWAY", "RIYA")
        .env("PSYCHE_FORMAT", "openai-responses")
        .env("PSYCHE_MAX_OUTPUT", "8192")
        .env("ICARUS_BASE_URL", "https://api.experientiallabs.ai/v1")
        .env("RIYA_ACCOUNT", "evaluation")
        .env(
            "ICARUS_API_KEY",
            std::env::var_os("EXPERIENTIAL_API_KEY").unwrap(),
        )
        .env(
            "STENCIL_API_KEY",
            std::env::var_os("STENCIL_API_KEY").unwrap(),
        )
        .env("PSYCHE_STENCIL_JUDGMENT", "0")
        .env("PSYCHE_STENCIL_SEARCH", "0")
        .env("PSYCHE_STENCIL_CHAT", "0")
        .env(
            "PSYCHE_STENCIL_SPOTLIGHT",
            if spotlight { "1" } else { "0" },
        )
        .args(["rpc", "--session", "work"])
        .args(["--model", "deepseek-flash-latest", "--effort", "high"]);
    let mut rpc = Rpc::spawn(&mut command);
    rpc.until("ready");
    rpc.prompt(
        "Run `sh report.sh` once with the shell tool. Then tell me from its output: the port of \
         the admin page, the file whose upload gave up, who owns the key that signed the release, \
         and where the cache directory is now. Answer in four short lines.",
    );
    let (mut input, mut output, mut requests, mut tools) = (0, 0, 0, vec![]);
    let answer = loop {
        let event = rpc.next_event(Instant::now() + Duration::from_secs(120));
        match event["type"].as_str() {
            Some("usage") => {
                let count = |name: &str| event[name].as_u64().unwrap_or(0);
                input += count("plain") + count("read") + count("written");
                output += count("output");
                requests += 1;
            }
            Some("tool_started") => {
                tools.push(event["tool"].as_str().unwrap().to_owned());
                // Dropping the program here keeps the run within its limit.
                assert!(requests < 8, "asks for more after {input}: {tools:?}");
            }
            Some("done") => break event["answer"].as_str().unwrap().to_owned(),
            Some("error" | "failure") => panic!("{event}"),
            _ => {}
        }
    };
    rpc.finish(0);
    let (_, whole, gaps) = kept(&scene.items());
    let shown = FACTS.map(|(_, line, _)| {
        let at = whole.find(line).unwrap();
        !gaps.iter().any(|gap| gap.contains(&at))
    });
    Run {
        input,
        output,
        requests,
        tools,
        shown: shown.into(),
        found: FACTS.map(|(_, _, fact)| tells(&answer, fact)).into(),
    }
}

#[test]
#[ignore = "sends about five and at most seventeen requests, and needs STENCIL_API_KEY and a RIYA_FILE: reference in EXPERIENTIAL_API_KEY"]
fn the_real_model_reads_less_with_spotlight_and_answers_as_well() {
    let [without, with] = [false, true].map(measured);
    for (name, run) in [("without", &without), ("with", &with)] {
        println!(
            "{name}: input {}, output {}, requests {}, tools {:?}, shown {:?}, found {:?}",
            run.input, run.output, run.requests, run.tools, run.shown, run.found
        );
    }
    let right = |run: &Run| run.found.iter().filter(|found| **found).count();
    assert!(with.input < without.input, "no input was saved");
    assert!(right(&with) >= right(&without), "an answer got worse");
}
