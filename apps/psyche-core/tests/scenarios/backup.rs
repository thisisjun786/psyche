// SPDX-License-Identifier: AGPL-3.0-only
//! One backup of a home in PostgreSQL holds the usual conversations, those over T3, those in a
//! folder of the person's choice and the scenarios with their steps, and brings all of them back.
use super::*;
use sha2::Digest as _;
use std::os::unix::fs::PermissionsExt as _;

/// The home of the person is also their data folder.
struct Home {
    here: Here,
    set: PathBuf,
}

fn packet(out: &mut impl std::io::Write, id: u64, method: &str, params: &Value) {
    let packet = json!({"jsonrpc":"2.0","id":id,"method":method,"params":params});
    writeln!(out, "{packet}").unwrap();
}

/// What the editor got back, by the number of each call.
fn t3(here: &Here, gateway: &Gateway, calls: &[(&str, Value)]) -> Vec<Value> {
    let mut child = here
        .command(gateway)
        .env("PSYCHE_ENGINES", "none")
        .env("PSYCHE_MODEL", "fixture")
        .args(["t3", "acp"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let mut packets = lines.map(|line| serde_json::from_str::<Value>(&line.unwrap()).unwrap());
    let hello = json!({"protocolVersion":1,"capabilities":{},
        "clientInfo":{"name":"fixture","version":"1"}});
    let mut session = Value::Null;
    let mut came = vec![];
    let hello = ("initialize", hello);
    for (id, (method, params)) in [&hello].into_iter().chain(calls).enumerate() {
        let mut params = params.clone();
        if params["sessionId"] == "THE LAST ONE" {
            params["sessionId"] = session.clone();
        }
        let id = id as u64 + 1;
        packet(&mut stdin, id, method, &params);
        loop {
            let packet = packets.next().expect("an answer");
            let over = packet["id"] == id;
            if over && packet["result"]["sessionId"].is_string() {
                session = packet["result"]["sessionId"].clone();
            }
            came.push(packet);
            if over {
                break;
            }
        }
    }
    drop(stdin);
    assert!(child.wait().unwrap().success());
    came
}

fn success(mut command: Command) -> String {
    let out = command.output().unwrap();
    let cause = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{cause}");
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

fn folders(home: &Path) -> Vec<PathBuf> {
    let list = |path: PathBuf| {
        let entries = fs::read_dir(path).into_iter().flatten();
        entries.map(|entry| entry.unwrap().path())
    };
    let scenarios = list(home.join("sessions")).map(|path| path.join("steps"));
    let all = list(home.join("t3")).chain(scenarios);
    let all = all.chain([home.join("sessions")]);
    all.filter(|path| path.join("engines.postgres").exists())
        .collect()
}

impl Home {
    fn new(url: &str) -> Self {
        let mut here = Here::new(true);
        let set = tempfile::tempdir().unwrap().keep();
        for folder in ["sets", "state", "ledger"] {
            fs::create_dir(set.join(folder)).unwrap();
        }
        here.settings = vec![
            ("PSYCHE_SEAT_POSTGRES", url.into()),
            ("PSYCHE_SEAT_STORAGE", String::new()),
            (
                "PSYCHE_RECOVERY",
                set.join("recovery.json").display().to_string(),
            ),
            ("PATH", std::env::var("PATH").unwrap()),
        ];
        let home = Self { here, set };
        home.recovery(home.here.root());
        home
    }

    fn recovery(&self, data: &Path) {
        let settings = json!({"backups":self.set.join("sets"),"state":self.set.join("state"),
            "ledger":self.set.join("ledger"),"data":data,"sessions":data.join("sessions"),
            "interval_seconds":3600,"keep":3});
        fs::write(self.set.join("recovery.json"), settings.to_string()).unwrap();
    }

    fn operator(&self, args: &[&str]) -> Command {
        let mut command = support::binary();
        command
            .env("PSYCHE_HOME", self.here.root())
            .envs(self.here.settings.iter().cloned())
            .args(args);
        command
    }

    /// Without `PSYCHE_RECOVERY`, as in an ordinary shell.
    fn mail(&self, name: &str) -> Value {
        let mut command = support::binary();
        let mut child = command
            .env("PSYCHE_HOME", self.here.root())
            .envs(self.here.settings.iter().cloned())
            .env_remove("PSYCHE_RECOVERY")
            .args(["mail", "send", "bo@x.example", "Trip", "--id", name])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(b"See you.").unwrap();
        let out = child.wait_with_output().unwrap();
        serde_json::from_slice(&out.stdout).unwrap()
    }

    fn listed(&self) -> Value {
        let gateway = gateway(vec![], 1);
        let list = self.here.scenario(&gateway, &["list"]);
        serde_json::from_str(&success(list)).unwrap()
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.set);
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires PSYCHE_RECOVERY_TEST_URL for disposable local PostgreSQL 18"]
async fn one_backup_holds_t3_scenarios_and_what_was_sent_and_an_update_goes_through() {
    database::database("folders_live", |live| async move {
        database::database("folders_empty", |empty| async move {
            let work = move || used_saved_and_restored(&live, &empty);
            tokio::task::spawn_blocking(work).await.unwrap();
        })
        .await;
    })
    .await;
}

fn used_saved_and_restored(live: &str, empty: &str) {
    let mut home = Home::new(live);
    let here = &home.here;
    success(home.operator(&["backup", "init"]));

    // A scenario that the person agreed to, from a conversation in the usual folder.
    let calls = vec![
        weekly(Some(json!({"expression":"0 7 * * 5","zone":"Asia/Seoul"}))),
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
    let kept = ["log.jsonl", "runs/log.jsonl"];
    assert!(kept.iter().all(|log| !here.store().join(log).exists()));
    let run = gateway(vec![], 2);
    success(here.scenario(&run, &["start", "weekly"]));
    assert_eq!(here.letters().len(), 1);

    // Then work over T3, and a folder of the person's own.
    let cwd = here.root().join("work");
    let open = json!({"cwd":cwd,"mcpServers":[]});
    let say = json!({"sessionId":"THE LAST ONE","prompt":[{"type":"text","text":"remember blue"}]});
    let editor = Gateway::routed(1, |_| Some(answer("Blue it is.")));
    let came = t3(
        here,
        &editor,
        &[("session/new", open), ("session/prompt", say)],
    );
    let session = came[1]["result"]["sessionId"].clone();
    assert!(session.is_string(), "{came:?}");
    let other = tempfile::tempdir().unwrap();
    let apart = Gateway::routed(1, |_| Some(answer("Kept apart.")));
    let mut command = here.command(&apart);
    command
        .env("PSYCHE_ENGINES", "none")
        .args([
            "run",
            "--model",
            "fixture",
            "--session",
            "apart",
            "--sessions",
        ])
        .arg(other.path().join("chats"))
        .arg("Hello.");
    success(command);
    assert_eq!(folders(here.root()).len(), 3);

    let backup = home.operator(&["backup", "run"]).output().unwrap();
    let said = String::from_utf8_lossy(&backup.stderr);
    assert!(backup.status.success() && said.is_empty(), "{said}");
    let set = String::from_utf8(backup.stdout).unwrap().trim().to_owned();
    success(home.operator(&["verify", &set]));

    // This goes out after the backup, from a shell that knows nothing of backups.
    assert_eq!(home.mail("trip")["state"], "delivered");
    assert_eq!(here.letters().len(), 2);

    // An update makes and rehearses a set of its own.
    let installed = tempfile::tempdir().unwrap();
    let (program, next) = (
        installed.path().join("psyche"),
        installed.path().join("next"),
    );
    fs::copy(env!("CARGO_BIN_EXE_psyche"), &program).unwrap();
    fs::write(&next, "#!/bin/sh\necho 'psyche 2.0'\n").unwrap();
    fs::set_permissions(&next, fs::Permissions::from_mode(0o755)).unwrap();
    let sum = sha2::Sha256::digest(fs::read(&next).unwrap());
    let sum: String = sum.iter().map(|byte| format!("{byte:02x}")).collect();
    let mut update = Command::new(&program);
    update
        .env_clear()
        .env("PSYCHE_POSTGRES_PROGRAMS", "")
        .env("PSYCHE_HOME", here.root())
        .envs(here.settings.iter().cloned())
        .arg("update")
        .arg(&next)
        .arg(sum);
    let said = success(update);
    assert!(said.contains("updated"), "{said}");

    let dest = other.path().join("restored");
    let mut restore = home.operator(&["restore", &set, dest.to_str().unwrap()]);
    restore.env("PSYCHE_TARGET_POSTGRES", empty);
    success(restore);
    assert_eq!(folders(&dest).len(), 3);
    let notes = fs::read_dir(dest.join("folders")).unwrap();
    let mut notes = notes.map(|note| note.unwrap().path().join("engines.postgres"));
    assert!(notes.next().unwrap().is_file());

    // The same person goes on in the restored home.
    let before = home.listed();
    home.recovery(&dest);
    for file in ["connections.json", "work"] {
        let moved = Command::new("cp")
            .arg("-a")
            .arg(here.root().join(file))
            .arg(&dest)
            .status();
        assert!(moved.unwrap().success());
    }
    let recovery = home.set.join("recovery.json").display().to_string();
    home.here.settings = vec![
        ("PSYCHE_SEAT_POSTGRES", empty.into()),
        ("PSYCHE_SEAT_STORAGE", String::new()),
        ("PSYCHE_RECOVERY", recovery),
        ("PATH", std::env::var("PATH").unwrap()),
        ("PSYCHE_HOME", dest.display().to_string()),
    ];
    let here = &home.here;
    // The ledger outside knows of the mail that the backup does not, before anything else ran here.
    assert_eq!(home.mail("trip")["state"], "delivered");
    assert_eq!(here.letters().len(), 2);
    assert_eq!(home.listed(), before);
    assert!(before["next"].is_string(), "{before}");

    // What the person agreed to still holds, and the earlier run is there.
    let again = gateway(vec![json!({"do":"show","id":"weekly"})], 4);
    success(here.scenario(&again, &["start", "weekly"]));
    assert_eq!(here.letters().len(), 3);
    let mut rpc = here.talk(&again);
    rpc.prompt("How did it go?");
    rpc.until("done");
    rpc.finish(0);
    let [all] = told(&again).try_into().unwrap();
    let runs = all["runs"].as_array().unwrap();
    assert!(
        runs.iter().all(|run| run["standing"] == "finished"),
        "{all}"
    );
    assert_eq!(runs.len(), 2, "{all}");

    // The conversation over T3 is there under its name.
    let load = json!({"sessionId":session,"cwd":cwd,"mcpServers":[]});
    let came = t3(here, &editor, &[("session/load", load)]);
    assert!(
        json!(came).to_string().contains("remember blue"),
        "{came:?}"
    );

    // The next backup finds every folder again.
    let backup = home.operator(&["backup", "run"]).output().unwrap();
    let said = String::from_utf8_lossy(&backup.stderr);
    assert!(backup.status.success() && said.is_empty(), "{said}");
}
