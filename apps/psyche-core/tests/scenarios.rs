// SPDX-License-Identifier: AGPL-3.0-only
//! The installed program with a scenario: made, tried, turned on and agreed to in a conversation,
//! and run when it is due. The mail server is a real socket that takes letters.
#[path = "stop_work/rpc.rs"]
#[expect(dead_code)]
mod rpc;
#[expect(dead_code)]
mod support;

use psys_backend::{
    delivery::{Deliveries, Receipt, Sent},
    store::SharedStore,
};
use psys_outlets::rows::{Change, RowStore as _};
use psys_types::{At, Format};
use rpc::{Rpc, reply};
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead as _, BufReader, Write as _},
    net::TcpListener,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering::SeqCst},
    },
    time::{Duration, Instant},
};
use support::Gateway;

/// Letters that came. With `answers` off it never says whether it took one.
fn post(answers: Arc<AtomicBool>) -> (u16, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let came = Arc::new(Mutex::new(Vec::new()));
    let all = came.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming().map_while(Result::ok) {
            let mut out = stream.try_clone().unwrap();
            let mut lines = BufReader::new(stream).lines().map_while(Result::ok);
            let _ = out.write_all(b"220 test\r\n");
            while let Some(line) = lines.next() {
                let answer = match line.split_whitespace().next().unwrap_or_default() {
                    "DATA" => "354 go on",
                    "QUIT" => "221 bye",
                    _ => "250 fine",
                };
                let _ = out.write_all(format!("{answer}\r\n").as_bytes());
                if answer.starts_with("354") {
                    let letter: Vec<_> = lines.by_ref().take_while(|line| line != ".").collect();
                    all.lock().unwrap().push(letter.join("\n"));
                    if !answers.load(SeqCst) {
                        // Nobody hears more until the program is gone.
                        for _ in lines.by_ref() {}
                        break;
                    }
                    let _ = out.write_all(b"250 taken\r\n");
                }
            }
        }
    });
    (port, came)
}

struct Here {
    temp: tempfile::TempDir,
    came: Arc<Mutex<Vec<String>>>,
    answers: Arc<AtomicBool>,
}

fn answer(text: &str) -> String {
    reply(Format::Responses, None).replace("fresh-answer", text)
}

/// The conversation asks for `calls` in turn. The steps answer by what they are asked.
fn gateway(mut calls: Vec<Value>, requests: usize) -> Gateway {
    calls.reverse();
    let mut judged = 0;
    Gateway::routed(requests, move |bytes| {
        let text = String::from_utf8_lossy(bytes);
        if text.contains("Judge whether") {
            judged += 1;
            return Some(answer(if judged == 1 {
                "NO. One is missing."
            } else {
                "YES."
            }));
        }
        if text.contains("The step: Count") && !text.contains("function_call_output") {
            let args = json!({"command":"echo counted >> count; sleep 3"});
            return Some(reply(Format::Responses, Some(("count", "shell", args))));
        }
        if text.contains("You do one step of a scenario") {
            return Some(answer(if text.contains("The step: Shorten") {
                "Two ferries leave."
            } else {
                "08:00 ferry, 17:00 ferry"
            }));
        }
        Some(match calls.pop() {
            Some(mut call) => {
                if call["run"] == "THE LAST ONE" {
                    let from = text.rfind("weekly@now-").unwrap();
                    let run = text[from..].split(['\\', '"']).next().unwrap();
                    call["run"] = json!(run);
                }
                let id = format!("call-{}", calls.len());
                reply(Format::Responses, Some((&*id, "scenario", call)))
            }
            None => answer("Good."),
        })
    })
}

fn delivery() -> Value {
    json!({"to":["me@desk.example"],"content":{"from":["short"]}})
}

fn weekly(schedule: Option<Value>) -> Value {
    let mut scenario = json!({"id":"weekly","name":"Ferries of the week",
        "connections":["mail"],"tools":["read","mail.send"],
        "steps":[
            {"id":"send","task":"Send it.","uses":"mail.send","needs":["short"],"delivery":delivery()},
            {"id":"times","task":"Read ferries.txt.","uses":"read"},
            {"id":"short","task":"Shorten the list.","needs":["times"],"gives":["digest"]}
        ],
        "until":[{"artifact":"digest"}]});
    if let Some(schedule) = schedule {
        scenario["schedule"] = schedule;
    }
    json!({"do":"save","scenario":scenario})
}

impl Here {
    fn new(answers: bool) -> Self {
        let answers = Arc::new(AtomicBool::new(answers));
        let (port, came) = post(answers.clone());
        let here = Self {
            temp: tempfile::tempdir().unwrap(),
            came,
            answers,
        };
        fs::create_dir(here.root().join("work")).unwrap();
        fs::write(here.root().join("work/ferries.txt"), "08:00\n17:00\n").unwrap();
        let mail = json!({"mail":{"from":"agent@desk.example",
            "smtp":{"host":"127.0.0.1","port":port,"security":"plain"}}});
        fs::write(here.root().join("connections.json"), mail.to_string()).unwrap();
        here
    }

    fn root(&self) -> &Path {
        self.temp.path()
    }

    fn command(&self, gateway: &Gateway) -> Command {
        let mut command = support::binary();
        command
            .current_dir(self.root().join("work"))
            // What a new installation does, where ordinary work needs no question.
            .env_remove("PSYCHE_PRESET")
            .env("PSYCHE_HOME", self.root())
            .env("PSYCHE_APPROVALS", "workspace")
            .env("PSYCHE_FORMAT", Format::Responses.name())
            .env("ICARUS_BASE_URL", gateway.base_url())
            .env("ICARUS_API_KEY", "fixture-only");
        command
    }

    fn conversation(&self, gateway: &Gateway) -> Command {
        let mut command = self.command(gateway);
        command
            .env("PSYCHE_ENGINES", "none")
            .args(["rpc", "--model", "fixture"]);
        command
    }

    fn talk(&self, gateway: &Gateway) -> Rpc {
        let rpc = Rpc::spawn(&mut self.conversation(gateway));
        rpc.until("ready");
        rpc
    }

    fn scenario(&self, gateway: &Gateway, args: &[&str]) -> Command {
        let mut command = self.command(gateway);
        command
            .env("PSYCHE_MODEL", "fixture")
            .arg("scenario")
            .args(args);
        command
    }

    fn letters(&self) -> Vec<String> {
        self.came.lock().unwrap().clone()
    }

    fn until_letter(&self) {
        let end = Instant::now() + Duration::from_secs(20);
        while self.letters().is_empty() {
            assert!(Instant::now() < end, "no letter came");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn store(&self) -> PathBuf {
        self.folder("scenarios-")
    }

    fn folder(&self, start: &str) -> PathBuf {
        let sessions = fs::read_dir(self.root().join("sessions")).unwrap();
        let mut folders = sessions.map(|entry| entry.unwrap().path());
        let ours = |path: &PathBuf| {
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with(start)
        };
        folders.find(ours).unwrap()
    }

    /// A receipt for the letter that was cut off comes late.
    async fn arrived(&self) {
        let store = SharedStore::at(self.folder("reports-"));
        let ledger = Deliveries::new(&store);
        let [letter] = ledger.open().await.unwrap().try_into().unwrap();
        let receipt = Receipt {
            message: "late".into(),
            at_ms: 1,
        };
        let sent = Sent::Delivered(receipt);
        let ended = ledger.settle(&letter.id, letter.attempts, sent, At(1));
        ended.await.unwrap();
    }

    /// The run has used this much of its time.
    fn worked(&self, id: &str, ms: u64) {
        let store = SharedStore::at(self.store().join("runs"));
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let key = format!("studio/run/{id}");
            let row = store.get(&key).await.unwrap().unwrap();
            let mut progress: Value = serde_json::from_str(&row.body).unwrap();
            progress["worked_ms"] = json!(ms);
            let change = Change::put(key, row.version, &progress).unwrap();
            store.commit(vec![change]).await.unwrap();
        });
    }

    /// Let the clock come to the next slot without waiting for it.
    fn come_due(&self) {
        let store = SharedStore::at(self.store());
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let key = "clock/schedule/weekly";
            let row = store.get(key).await.unwrap().unwrap();
            let mut schedule: Value = serde_json::from_str(&row.body).unwrap();
            schedule["next_ms"] = json!(60_000);
            schedule["last_ms"] = Value::Null;
            let change = Change::put(key.into(), row.version, &schedule).unwrap();
            store.commit(vec![change]).await.unwrap();
        });
    }
}

/// What the model was told for each call.
fn told(gateway: &Gateway) -> Vec<Value> {
    let asked = gateway.requests();
    let last = asked.iter().rfind(|request| {
        !request
            .to_string()
            .contains("You do one step of a scenario")
    });
    let items = last.unwrap()["input"].as_array().unwrap().iter();
    items
        .filter(|item| item["type"] == "function_call_output")
        .map(|item| {
            let text = item["output"].as_str().unwrap();
            let text = text.lines().filter(|line| !line.starts_with("<<<"));
            let text = &*text.collect::<Vec<_>>().join("\n");
            serde_json::from_str(text).unwrap_or_else(|_| json!(text))
        })
        .collect()
}

fn agree() -> Value {
    json!({"do":"agree","id":"weekly","step":"send","delivery":delivery()})
}

fn allow(rpc: &mut Rpc) -> Value {
    let asked = rpc.until("permission");
    rpc.send(
        json!({"type":"decision","id":9,"run":asked["run"],"act":asked["act"],
        "revision":asked["revision"],"permission":asked["permission"],"allow":true}),
    );
    rpc.until("decision");
    asked
}

#[test]
fn a_scenario_is_tried_turned_on_and_delivers_only_what_the_person_agreed_to() {
    let here = Here::new(true);
    let calls = vec![
        json!({"do":"on","id":"weekly"}),
        weekly(None),
        json!({"do":"on","id":"weekly"}),
        json!({"do":"try","id":"weekly"}),
        json!({"do":"on","id":"weekly"}),
        json!({"do":"start","id":"weekly"}),
        agree(),
        json!({"do":"start","run":"THE LAST ONE"}),
        json!({"do":"show","id":"weekly"}),
    ];
    // Ten for the conversation, two for the try and two for the run.
    let gateway = gateway(calls, 14);
    let mut rpc = here.talk(&gateway);
    rpc.prompt("Send me the ferries every week.");
    let asked = allow(&mut rpc);
    // It waited for the person, and everything before ran without a question.
    assert!(here.letters().is_empty());
    assert_eq!(asked["tool"], "scenario");
    let shown = asked["arguments"].as_str().unwrap();
    assert!(shown.contains("me@desk.example"), "{shown}");
    rpc.until("done");

    let told: [Value; 9] = told(&gateway).try_into().unwrap();
    let [none, saved, untried, tried, on, waits, agreed, ran, all] = told;
    assert!(none.to_string().contains("no scenario"), "{none}");
    assert_eq!(saved["problems"], json!([]));
    assert!(untried.to_string().contains("never tried"), "{untried}");
    assert_eq!(tried["passed"], true, "{tried}");
    let steps = tried["steps"].as_array().unwrap();
    assert_eq!(steps[0]["result"]["found"], "08:00 ferry, 17:00 ferry");
    assert_eq!(steps[2]["result"]["withheld"]["tool"], "mail.send");
    assert_eq!(on["waits_for_the_person"], json!(["send"]));
    assert_eq!(waits["standing"]["waiting"]["step"], "send", "{waits}");
    assert_eq!(agreed["agreed"], "send");
    assert_eq!(ran["standing"], "finished", "{ran}");
    assert_eq!(all["runs"].as_array().unwrap().len(), 1);
    assert_eq!(all["waits_for_the_person"], json!([]));
    let [letter] = here.letters().try_into().unwrap();
    assert!(
        letter.contains("me@desk.example") && letter.contains("Two ferries leave."),
        "{letter}"
    );

    // A step gets the results before it, changes nothing and makes no scenarios of its own.
    let requests = gateway.requests();
    let steps = requests.iter().map(Value::to_string);
    let steps: Vec<_> = steps
        .filter(|text| text.contains("You do one step"))
        .collect();
    assert_eq!(steps.len(), 4);
    assert!(
        steps[1].contains("The result of the step times:\\n08:00 ferry"),
        "{}",
        steps[1]
    );
    assert!(
        steps
            .iter()
            .all(|text| !text.contains(r#""name":"scenario""#))
    );
}

#[test]
fn a_due_scenario_runs_once_and_an_open_conversation_tells_the_person() {
    let here = Here::new(true);
    let weekdays = json!({"expression":"0 7 * * 5","zone":"Asia/Seoul"});
    let calls = vec![
        weekly(Some(weekdays)),
        json!({"do":"try","id":"weekly"}),
        json!({"do":"on","id":"weekly"}),
        agree(),
    ];
    let first = gateway(calls, 7);
    let mut rpc = here.talk(&first);
    rpc.prompt("Every Friday.");
    allow(&mut rpc);
    rpc.until("done");
    rpc.finish(0);
    let told = told(&first);
    assert!(
        told[2]["next"].as_str().unwrap().ends_with("22:00:00Z"),
        "{}",
        told[2]
    );

    // Nothing is due yet.
    let quiet = gateway(vec![], 1);
    let none = here.scenario(&quiet, &["due"]).output().unwrap();
    assert!(none.status.success() && none.stdout.is_empty(), "{none:?}");

    here.come_due();
    let second = gateway(vec![], 2);
    let rpc = here.talk(&second);
    let report = rpc.until("report");
    let text = report["text"].as_str().unwrap();
    assert!(text.contains("Ferries of the week is done"), "{text}");
    assert_eq!(here.letters().len(), 1);
    rpc.finish(0);
    let none = here.scenario(&quiet, &["due"]).output().unwrap();
    assert!(none.status.success() && none.stdout.is_empty(), "{none:?}");
    assert_eq!(here.letters().len(), 1);
    assert!(quiet.requests().is_empty());

    // Off is off, also for a slot that was handed out before.
    let off = gateway(vec![json!({"do":"off","id":"weekly"})], 2);
    let mut rpc = here.talk(&off);
    here.come_due();
    rpc.prompt("No more.");
    rpc.until("done");
    rpc.finish(0);
    let none = here.scenario(&quiet, &["due"]).output().unwrap();
    assert!(none.status.success() && none.stdout.is_empty(), "{none:?}");
    assert_eq!(here.letters().len(), 1);
}

#[test]
fn a_letter_with_an_unknown_end_is_not_sent_again() {
    let here = Here::new(false);
    let calls = vec![
        weekly(None),
        json!({"do":"try","id":"weekly"}),
        json!({"do":"on","id":"weekly"}),
        agree(),
    ];
    let first = gateway(calls, 7);
    let mut rpc = here.talk(&first);
    rpc.prompt("Make it.");
    allow(&mut rpc);
    rpc.until("done");
    rpc.finish(0);

    let second = gateway(vec![], 2);
    let mut start = here.scenario(&second, &["start", "weekly"]);
    let mut start = start.stdout(Stdio::null()).spawn().unwrap();
    here.until_letter();
    start.kill().unwrap();
    start.wait().unwrap();

    let third = gateway(vec![json!({"do":"show","id":"weekly"})], 2);
    let mut rpc = here.talk(&third);
    rpc.prompt("How did it go?");
    rpc.until("done");
    rpc.finish(0);
    let [all] = told(&third).try_into().unwrap();
    let run = all["runs"][0]["run"].as_str().unwrap();
    assert_eq!(all["runs"][0]["standing"], "running", "{all}");
    let again = here
        .scenario(&third, &["start", "--run", run])
        .output()
        .unwrap();
    assert!(again.status.success(), "{again:?}");
    let run: Value = serde_json::from_slice(&again.stdout).unwrap();
    assert_eq!(run["standing"]["waiting"]["step"], "send", "{run}");
    assert_eq!(here.letters().len(), 1);

    // The person lets it go out once more.
    here.answers.store(true, SeqCst);
    let repeat = json!({"do":"agree","run":run["run"],"step":"send"});
    let fourth = gateway(vec![repeat], 2);
    let mut rpc = here.talk(&fourth);
    rpc.prompt("Send it again.");
    allow(&mut rpc);
    rpc.until("done");
    rpc.finish(0);
    assert_eq!(
        told(&fourth)[0]["standing"],
        "finished",
        "{:?}",
        told(&fourth)
    );
    assert_eq!(here.letters().len(), 2);
}

#[test]
fn a_run_that_goes_on_sends_no_letter_the_person_took_back_and_keeps_its_time_limit() {
    let here = Here::new(false);
    let to = json!({"to":["me@desk.example","you@desk.example"],"content":{"from":["short"]}});
    let agree = json!({"do":"agree","id":"weekly","step":"send","delivery":to});
    let mut scenario = weekly(None);
    scenario["scenario"]["steps"][0]["delivery"] = to;
    scenario["scenario"]["limits"] = json!({"minutes":1});
    let calls = vec![
        scenario,
        json!({"do":"try","id":"weekly"}),
        json!({"do":"on","id":"weekly"}),
        agree.clone(),
    ];
    let first = gateway(calls, 7);
    let mut rpc = here.talk(&first);
    rpc.prompt("Make it.");
    allow(&mut rpc);
    rpc.until("done");
    rpc.finish(0);
    let second = gateway(vec![], 2);
    let mut start = here.scenario(&second, &["start", "weekly"]);
    let mut start = start.stdout(Stdio::null()).spawn().unwrap();
    here.until_letter();
    start.kill().unwrap();
    start.wait().unwrap();

    // The first letter turns out to have arrived, and the person wants no more of them.
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(here.arrived());
    let back = json!({"do":"take_back","id":"weekly","step":"send"});
    let third = gateway(vec![back, json!({"do":"show","id":"weekly"})], 3);
    let mut rpc = here.talk(&third);
    rpc.prompt("No more letters.");
    rpc.until("done");
    rpc.finish(0);
    let id = told(&third)[1]["runs"][0]["run"]
        .as_str()
        .unwrap()
        .to_owned();
    let go_on = |gateway: &Gateway| -> Value {
        let ran = here.scenario(gateway, &["start", "--run", &id]).output();
        serde_json::from_slice(&ran.unwrap().stdout).unwrap()
    };
    let run = go_on(&third);
    let waiting = &run["standing"]["waiting"];
    assert_eq!(waiting["step"], "send", "{run}");
    assert!(waiting["why"].to_string().contains("not agreed"), "{run}");
    assert_eq!(here.letters().len(), 1);

    // With a new agreement the second one goes out. Its server never answers.
    let fourth = gateway(vec![agree], 2);
    let mut rpc = here.talk(&fourth);
    rpc.prompt("Send them after all.");
    allow(&mut rpc);
    rpc.until("done");
    rpc.finish(0);
    here.worked(&id, 59_000);
    let run = go_on(&fourth);
    let why = run["standing"]["ended"]["why"].as_str().unwrap();
    assert!(why.contains("limit"), "{run}");
    assert_eq!(here.letters().len(), 2);
}

fn made(here: &Here, scenario: Value, requests: usize) {
    let calls = vec![
        json!({"do":"save","scenario":scenario}),
        json!({"do":"try","id":"weekly"}),
        json!({"do":"on","id":"weekly"}),
    ];
    let gateway = gateway(calls, 4 + requests);
    let mut rpc = here.talk(&gateway);
    rpc.prompt("Make it.");
    rpc.until("done");
    rpc.finish(0);
    let told = told(&gateway);
    assert_eq!(told[2]["on"], "weekly", "{told:?}");
}

#[test]
fn a_result_that_does_not_hold_yet_is_made_again() {
    let here = Here::new(true);
    made(
        &here,
        json!({"id":"weekly","name":"Ferries",
            "steps":[{"id":"short","task":"Shorten the list.","gives":["digest"]}],
            "until":[{"judgment":"Every ferry is there."}]}),
        1,
    );
    let gateway = gateway(vec![], 4);
    let ran = here
        .scenario(&gateway, &["start", "weekly"])
        .output()
        .unwrap();
    let run: Value = serde_json::from_slice(&ran.stdout).unwrap();
    assert_eq!(run["standing"], "finished", "{run}");
    assert_eq!(gateway.requests().len(), 4);
}

#[test]
fn a_step_that_was_cut_off_while_it_changed_something_waits_for_a_look() {
    let here = Here::new(true);
    made(
        &here,
        json!({"id":"weekly","name":"Count","tools":["shell"],
            "steps":[{"id":"count","task":"Count the ferries.","uses":"shell","gives":["count"]}],
            "until":[{"artifact":"count"}]}),
        0,
    );
    let counted = || fs::read_to_string(here.root().join("work/count")).unwrap_or_default();
    let first = gateway(vec![], 2);
    let mut start = here.scenario(&first, &["start", "weekly"]);
    let mut start = start.stdout(Stdio::null()).spawn().unwrap();
    let end = Instant::now() + Duration::from_secs(20);
    while counted().is_empty() {
        assert!(Instant::now() < end, "the step did not start");
        std::thread::sleep(Duration::from_millis(10));
    }
    start.kill().unwrap();
    start.wait().unwrap();

    let show = gateway(vec![json!({"do":"show","id":"weekly"})], 2);
    let mut rpc = here.talk(&show);
    rpc.prompt("How far is it?");
    rpc.until("done");
    rpc.finish(0);
    let [all] = told(&show).try_into().unwrap();
    let id = all["runs"][0]["run"].as_str().unwrap();
    let second = gateway(vec![], 6);
    let again = || {
        let args = ["start", "--run", id];
        let ran = here.scenario(&second, &args).output().unwrap();
        serde_json::from_slice::<Value>(&ran.stdout).unwrap()
    };
    let waits = again();
    assert_eq!(waits["standing"]["waiting"]["step"], "count", "{waits}");
    assert_eq!(counted().lines().count(), 1);
    // Someone looked and asked for it again.
    assert_eq!(again()["standing"], "finished");
    assert_eq!(counted().lines().count(), 2);
}

#[test]
fn a_tool_of_a_connected_server_counts_as_an_act_while_the_scenario_runs() {
    let here = Here::new(true);
    let servers = json!({"servers":{"desk":{"command":"no-such-server"}}});
    fs::write(here.root().join("mcp.json"), servers.to_string()).unwrap();
    made(
        &here,
        json!({"id":"weekly","name":"Booking","connections":["desk"],"tools":["desk__book"],
            "steps":[{"id":"book","task":"Book it.","uses":"desk__book","gives":["booking"]}],
            "until":[{"artifact":"booking"}]}),
        0,
    );
    let gateway = gateway(vec![], 1);
    let mut start = here.scenario(&gateway, &["start", "weekly"]);
    let ran = start.env("PSYCHE_APPROVALS", "every").output().unwrap();
    let run: Value = serde_json::from_slice(&ran.stdout).unwrap();
    assert_eq!(run["standing"]["waiting"]["step"], "book", "{run}");
}

impl Here {
    /// Turn on a scenario whose one step takes a while.
    fn count(&self) {
        made(
            self,
            json!({"id":"weekly","name":"Count","tools":["shell"],
                "steps":[{"id":"count","task":"Count the ferries.","uses":"shell","gives":["count"]}],
                "until":[{"artifact":"count"}]}),
            0,
        );
    }

    fn until_counted(&self) {
        let end = Instant::now() + Duration::from_secs(20);
        while !self.root().join("work/count").exists() {
            assert!(Instant::now() < end, "the step did not start");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Whether the program of a step is there.
    fn steps(&self) -> bool {
        let all = Command::new("ps").args(["-eo", "args"]).output().unwrap();
        let steps = self.store().join("steps").display().to_string();
        String::from_utf8_lossy(&all.stdout).contains(&steps)
    }
}

#[test]
fn a_signal_ends_the_step_of_a_run_without_a_conversation_first() {
    let here = Here::new(true);
    here.count();
    for (signal, code) in [("-TERM", 143), ("-INT", 130)] {
        let _ = fs::remove_file(here.root().join("work/count"));
        let gateway = gateway(vec![], 2);
        let mut start = here.scenario(&gateway, &["start", "weekly"]);
        let mut start = start.stdout(Stdio::null()).spawn().unwrap();
        here.until_counted();
        assert!(here.steps());
        let id = start.id().to_string();
        let sent = Command::new("kill").args([signal, &id]).status().unwrap();
        assert!(sent.success());
        assert_eq!(start.wait().unwrap().code(), Some(code));
        assert!(!here.steps());
    }
}

#[test]
fn a_stop_is_told_only_after_the_step_and_its_tools_are_gone() {
    let here = Here::new(true);
    here.count();
    let gateway = gateway(vec![json!({"do":"start","id":"weekly"})], 3);
    let mut rpc = here.talk(&gateway);
    let run = rpc.prompt("Start it.");
    here.until_counted();
    assert!(here.steps());
    rpc.send(json!({"type":"stop","id":3,"run":run}));
    rpc.until("stopped");
    assert!(!here.steps());
    rpc.finish(130);
}

#[test]
fn the_time_limit_of_a_scenario_covers_the_judgment_of_its_result() {
    let here = Here::new(true);
    made(
        &here,
        json!({"id":"weekly","name":"Ferries","limits":{"rounds":1,"minutes":1},
            "steps":[{"id":"short","task":"Shorten the list.","gives":["digest"]}],
            "until":[{"judgment":"Every ferry is there."}]}),
        1,
    );
    let first = gateway(vec![], 2);
    let ran = here
        .scenario(&first, &["start", "weekly"])
        .output()
        .unwrap();
    let run: Value = serde_json::from_slice(&ran.stdout).unwrap();
    let id = run["run"].as_str().unwrap();

    // Most of the minute is gone, and the next judgment hangs.
    here.worked(id, 59_000);
    let second = Gateway::routed(1, |_| {
        std::thread::sleep(Duration::from_secs(5));
        Some(answer("YES."))
    });
    let args = ["start", "--run", id];
    let ran = here.scenario(&second, &args).output().unwrap();
    let run: Value = serde_json::from_slice(&ran.stdout).unwrap();
    let why = run["standing"]["ended"]["why"].as_str().unwrap();
    assert!(why.contains("limit"), "{run}");
}

#[test]
fn a_step_that_failed_after_it_acted_is_not_simply_repeated() {
    let here = Here::new(true);
    here.count();
    let gateway = Gateway::routed(2, |bytes| {
        let text = String::from_utf8_lossy(bytes);
        if text.contains("function_call_output") {
            let error = json!({"type":"response.failed","response":{"status":"failed",
                "error":{"code":"invalid_prompt","message":"no"}}});
            return Some(format!("event: response.failed\ndata: {error}\n\n"));
        }
        let args = json!({"command":"echo counted >> count"});
        Some(reply(Format::Responses, Some(("count", "shell", args))))
    });
    let ran = here.scenario(&gateway, &["start", "weekly"]).output();
    let run: Value = serde_json::from_slice(&ran.unwrap().stdout).unwrap();
    let waiting = &run["standing"]["waiting"];
    assert_eq!(waiting["step"], "count", "{run}");
    assert!(waiting["why"].to_string().contains("nobody knows"), "{run}");
}

#[test]
fn a_relative_folder_for_sessions_is_the_one_of_the_caller() {
    let here = Here::new(true);
    made(
        &here,
        json!({"id":"weekly","name":"Ferries",
            "steps":[{"id":"short","task":"Shorten the list.","gives":["digest"]}],
            "until":[{"artifact":"digest"}]}),
        1,
    );
    let gateway = gateway(vec![], 1);
    let args = ["start", "weekly", "--sessions", "sessions"];
    let mut start = here.scenario(&gateway, &args);
    let ran = start.current_dir(here.root()).output().unwrap();
    let run: Value = serde_json::from_slice(&ran.stdout).unwrap();
    assert_eq!(run["standing"], "finished", "{run}");
    assert!(!here.root().join("work/sessions").exists());
}

#[test]
fn a_new_version_from_another_folder_does_not_move_the_one_that_is_on() {
    let here = Here::new(true);
    here.count();
    fs::create_dir(here.root().join("other")).unwrap();
    let revision = json!({"id":"weekly","name":"Count","tools":["shell"],
        "steps":[{"id":"count","task":"Count them all.","uses":"shell","gives":["count"]}],
        "until":[{"artifact":"count"}]});
    let save = gateway(vec![json!({"do":"save","scenario":revision})], 2);
    let mut command = here.conversation(&save);
    let mut rpc = Rpc::spawn(command.current_dir(here.root().join("other")));
    rpc.until("ready");
    rpc.prompt("Count them all.");
    rpc.until("done");
    rpc.finish(0);
    assert_eq!(told(&save)[0]["version"], 2);

    let first = gateway(vec![], 4);
    let ran = here.scenario(&first, &["start", "weekly"]).output();
    let run: Value = serde_json::from_slice(&ran.unwrap().stdout).unwrap();
    assert_eq!(run["standing"], "finished", "{run}");
    assert!(here.root().join("work/count").exists());
    assert!(!here.root().join("other/count").exists());
}

#[test]
fn a_try_does_not_count_for_a_folder_that_was_chosen_meanwhile() {
    let here = Here::new(true);
    let scenario = json!({"id":"weekly","name":"Ferries",
        "steps":[{"id":"short","task":"Shorten the list.","gives":["digest"]}],
        "until":[{"artifact":"digest"}]});
    made(&here, scenario.clone(), 1);
    fs::create_dir(here.root().join("other")).unwrap();

    // The step of the try answers only after the other conversation has saved.
    let (begun, saved) = (
        Arc::new(AtomicBool::new(false)),
        Arc::new(AtomicBool::new(false)),
    );
    let (begins, waits) = (begun.clone(), saved.clone());
    let wait = |flag: &AtomicBool| {
        let end = Instant::now() + Duration::from_secs(20);
        while !flag.load(SeqCst) {
            assert!(Instant::now() < end);
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    let mut calls = vec![
        json!({"do":"on","id":"weekly"}),
        json!({"do":"try","id":"weekly"}),
    ];
    let trying = Gateway::routed(4, move |bytes| {
        if String::from_utf8_lossy(bytes).contains("You do one step of a scenario") {
            begins.store(true, SeqCst);
            wait(&waits);
            return Some(answer("Two ferries leave."));
        }
        Some(match calls.pop() {
            Some(call) => {
                let id = format!("call-{}", calls.len());
                reply(Format::Responses, Some((&*id, "scenario", call)))
            }
            None => answer("Good."),
        })
    });
    let mut rpc = here.talk(&trying);
    rpc.prompt("Try it again and turn it on.");
    wait(&begun);

    let save = gateway(vec![json!({"do":"save","scenario":scenario})], 2);
    let mut command = here.conversation(&save);
    let mut other = Rpc::spawn(command.current_dir(here.root().join("other")));
    other.until("ready");
    other.prompt("Do it in this folder.");
    other.until("done");
    other.finish(0);
    saved.store(true, SeqCst);

    rpc.until("done");
    rpc.finish(0);
    let told = told(&trying);
    assert_eq!(told[0]["passed"], true, "{told:?}");
    assert!(told[1].to_string().contains("tried"), "{told:?}");
    assert_ne!(told[1]["on"], "weekly", "{told:?}");
}
