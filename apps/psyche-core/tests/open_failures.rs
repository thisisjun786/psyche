// SPDX-License-Identifier: AGPL-3.0-only
//! Opening a conversation can fail at every stage. Whatever the earlier stages opened is
//! gone once the failure is reported: no lock, no child process, no thread, no temporary
//! file and nobody who still holds the events. The same conversation then opens.
#![cfg(unix)]

#[path = "stop_work/rpc.rs"]
#[expect(dead_code)]
mod rpc;
#[allow(dead_code)]
mod support;

use psys::cli::Options;
use psys::live::App;
use psys::program::{Backend, Connection, Failure, Folder, Start};
use psys_kit::forget::Requested;
use psys_types::{Format, Owner, SessionKey};
use serde_json::json;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc::{RecvTimeoutError, sync_channel};
use std::time::{Duration, Instant};

const ROOT: &str = "PSYCHE_TEST_ROOT";
const LIMIT: Duration = Duration::from_secs(20);
const SERVER: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../crates/tools/tests/fixtures/mcp_server.py"
);

/// A home with a tool server, and a copy of this program beside its own worker.
struct Scene(tempfile::TempDir);

impl Scene {
    fn new() -> Self {
        // Hard links need the file system of the build.
        let root = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
        for name in ["work", "home", "bin", "tmp"] {
            fs::create_dir(root.path().join(name)).unwrap();
        }
        // Builds the worker beside it.
        let psyche = PathBuf::from(support::binary().get_program());
        let scene = Self(root);
        let link = |from: &Path, to: &str| {
            let to = scene.path(to);
            if fs::hard_link(from, &to).is_err() {
                fs::copy(from, &to).unwrap();
            }
        };
        link(&std::env::current_exe().unwrap(), "bin/opens");
        link(&psyche.with_file_name("psyche-worker"), "bin/psyche-worker");
        let pier = json!({"command":"python3","args":[SERVER, scene.path("log")],
            "about":"Work at the pier","eager":true});
        let servers = json!({"servers":{"pier":pier}});
        scene.write("home/mcp.json", &servers.to_string());
        scene
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.path().join(name)
    }

    fn write(&self, name: &str, text: &str) {
        fs::write(self.path(name), text).unwrap();
    }

    /// Run [`opened_here`] with these settings and return what it says about the failure.
    fn open(&self, engines: &str, url: &str, settings: &[(&str, &str)]) -> String {
        let output = Command::new(self.path("bin/opens"))
            .args(["opened_here", "--exact", "--nocapture"])
            .current_dir(self.path("work"))
            .env_clear()
            .env(ROOT, self.0.path())
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("TMPDIR", self.path("tmp"))
            .env("PSYCHE_HOME", self.path("home"))
            .env("PSYCHE_POSTGRES_PROGRAMS", "")
            .env("PSYCHE_PRESET", "companion")
            .env("PSYCHE_ENGINES", engines)
            .env("PSYCHE_FORMAT", "openai-responses")
            .env("ICARUS_BASE_URL", url)
            .env("ICARUS_API_KEY", "fixture-only")
            .envs(settings.iter().copied())
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&output.stdout).into_owned();
        let errors = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{said}{errors}");
        said
    }

    /// Fails at one stage with `cause`, leaves nothing behind and opens once it is repaired.
    fn fails(&self, engines: &str, settings: &[(&str, &str)], cause: &str, repair: impl Fn()) {
        let url = "http://127.0.0.1:9/v1";
        let said = self.open(engines, url, settings);
        assert!(said.contains("FAILED "), "it opened: {said}");
        assert!(said.contains(cause), "{said}");
        repair();
        let said = self.open(engines, url, &[]);
        assert!(said.contains("OPENED"), "{said}");
    }

    /// Whether a tool server was started. Its end is what the failure has to bring about.
    fn served(&self) -> bool {
        self.path("log").exists()
    }
}

fn files(folder: &Path, found: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(folder).unwrap() {
        let entry = entry.unwrap();
        match entry.file_type().unwrap() {
            kind if kind.is_dir() => files(&entry.path(), found),
            kind if kind.is_file() => found.push(entry.path()),
            _ => {}
        }
    }
}

/// Everything that still runs because of this process, also in a session of its own.
fn children() -> Vec<String> {
    let listed = Command::new("ps")
        .args(["-A", "-o", "ppid=,pid=,args="])
        .output();
    let listed = listed.unwrap().stdout;
    let own = std::process::id().to_string();
    let listed = String::from_utf8_lossy(&listed).into_owned();
    let mine = |line: &&str| line.split_whitespace().next() == Some(own.as_str());
    let other = |line: &&str| !line.contains("ps -A -o");
    let listed = listed.lines().filter(mine).filter(other);
    listed.map(str::to_owned).collect()
}

fn nothing_is_left(root: &Path) {
    assert_eq!(children(), Vec::<String>::new());
    let mut all = Vec::new();
    files(&root.join("tmp"), &mut all);
    assert_eq!(all, Vec::<PathBuf>::new(), "temporary files");
    files(&root.join("home"), &mut all);
    for file in all {
        let name = file.file_name().unwrap().to_string_lossy();
        let temporary = [".writing", ".new", ".tmp"];
        assert!(!temporary.iter().any(|end| name.contains(end)), "{name}");
        File::open(&file)
            .unwrap()
            .try_lock()
            .unwrap_or_else(|error| panic!("{} is locked: {error}", file.display()));
    }
}

/// The part that runs in a process of its own, with the settings of the scene.
#[test]
fn opened_here() {
    let Some(root) = std::env::var_os(ROOT).map(PathBuf::from) else {
        return;
    };
    let words = std::env::var("PSYCHE_TEST_WORDS").ok();
    let options = Options {
        model: Some(std::env::var("PSYCHE_TEST_MODEL").unwrap_or("fixture".into())),
        session: Some("pier".into()),
        name: std::env::var("PSYCHE_TEST_NAME").ok(),
        ..Options::default()
    };
    let mut folder = Folder::at(&root.join("work"), Vec::new(), &options)
        .ok()
        .unwrap();
    let allow = std::env::var("PSYCHE_TEST_ALLOW").ok();
    folder.child_allow.extend(allow);
    let (sender, events) = sync_channel(512);
    let start = words.map_or(Start::Either, Start::Run);
    let sessions = root.join("home/sessions");
    match App::default().open(&sessions, options, start, folder, sender) {
        Ok(live) => {
            println!("OPENED");
            live.close().unwrap();
        }
        Err(Failure(_, cause)) => {
            println!("FAILED {cause}");
            // Whoever still holds the sender would also hold the journal.
            loop {
                match events.recv_timeout(Duration::from_secs(5)) {
                    Ok(_) => {}
                    Err(RecvTimeoutError::Disconnected) => break,
                    Err(RecvTimeoutError::Timeout) => panic!("something still sends events"),
                }
            }
        }
    }
    nothing_is_left(&root);
}

#[test]
fn a_wrong_setting_fails_before_anything_is_opened() {
    let scene = Scene::new();
    let wrong = [("PSYCHE_RECALL_CHARS", "many")];
    scene.fails("none", &wrong, "PSYCHE_RECALL_CHARS", || {
        assert!(!scene.path("home/sessions").exists());
        assert!(!scene.served());
    });
}

#[test]
fn a_failure_of_the_storage_releases_the_engine_records() {
    let scene = Scene::new();
    scene.write("home/connections.json", "{");
    scene.fails("moirai", &[], "connections.json", || {
        fs::remove_file(scene.path("home/connections.json")).unwrap();
    });
}

#[test]
fn a_failure_of_the_tool_settings_releases_the_storage() {
    let scene = Scene::new();
    let servers = fs::read_to_string(scene.path("home/mcp.json")).unwrap();
    scene.write("home/mcp.json", "{");
    scene.fails("moirai", &[], "mcp.json", || {
        scene.write("home/mcp.json", &servers);
    });
}

#[test]
fn a_failure_of_a_new_conversation_ends_the_tool_server_and_reserves_no_name() {
    let scene = Scene::new();
    let typo = [("PSYCHE_TEST_ALLOW", "shel")];
    scene.fails("none", &typo, "unknown tool", || {
        assert!(scene.served());
        let mut all = Vec::new();
        files(&scene.path("home/sessions"), &mut all);
        let journal = |file: &&PathBuf| file.extension().is_some_and(|end| end == "jsonl");
        assert_eq!(all.iter().find(journal), None);
    });
}

#[test]
fn a_failure_of_a_recorded_conversation_releases_its_journal() {
    let scene = Scene::new();
    assert!(
        scene
            .open("none", "http://127.0.0.1:9/v1", &[])
            .contains("OPENED")
    );
    let other = [("PSYCHE_TEST_MODEL", "another")];
    scene.fails("none", &other, "model differs", || {});
}

#[test]
fn a_failure_of_the_models_releases_the_journal_and_the_tool_server() {
    let scene = Scene::new();
    let wrong = [("PSYCHE_BACKGROUND_RETRIES", "some")];
    scene.fails("none", &wrong, "PSYCHE_BACKGROUND_RETRIES", || {
        assert!(scene.served());
    });
}

#[test]
fn a_failure_of_clotho_releases_the_journal_and_the_tool_server() {
    let scene = Scene::new();
    scene.write("home/cradle.json", "{");
    scene.fails("moirai,cradle", &[], "Clotho cannot start", || {
        assert!(scene.served());
        fs::remove_file(scene.path("home/cradle.json")).unwrap();
    });
}

#[test]
fn a_failure_of_the_tools_releases_the_journal_and_the_tool_server() {
    let scene = Scene::new();
    let worker = scene.path("bin/psyche-worker");
    fs::rename(&worker, scene.path("bin/away")).unwrap();
    scene.fails("none", &[], "install psyche-worker", || {
        assert!(scene.served());
        fs::rename(scene.path("bin/away"), &worker).unwrap();
    });
}

#[test]
fn a_failure_of_lachesis_releases_the_journal_and_the_tool_server() {
    let scene = Scene::new();
    let wrong = [("PSYCHE_TEMPER", "stormy")];
    scene.fails("pieria,moirai", &wrong, "PSYCHE_TEMPER", || {
        assert!(scene.served());
    });
}

#[test]
fn a_failure_of_the_memory_releases_everything_before_it() {
    for (name, value, cause) in [
        ("PSYCHE_MIND", "maybe", "PSYCHE_MIND must be on or off"),
        ("PSYCHE_PEER_POLICY", "{", "invalid peer observation policy"),
    ] {
        let scene = Scene::new();
        scene.fails("pieria,moirai", &[(name, value)], cause, || {
            assert!(scene.served());
        });
    }
}

/// The worst moment: the session is live, its first words are accepted and a command of the
/// model runs, in a session of its own that outlives this process.
#[test]
fn a_failure_after_the_start_ends_the_running_command_and_parks_the_run() {
    let scene = Scene::new();
    assert!(
        scene
            .open("none", "http://127.0.0.1:9/v1", &[])
            .contains("OPENED")
    );
    // Opening reads the list of withdrawals once the session is live. It waits there until
    // the command runs.
    let sessions = scene.path("home/sessions");
    let key = SessionKey {
        owner: Owner::new("psyche", "local", "core").unwrap(),
        name: "pier".into(),
    };
    Requested::at(&sessions, &key).begin(9999).unwrap();
    let mut all = Vec::new();
    files(&sessions, &mut all);
    let named = |file: &PathBuf, start: &str, end: &str| {
        let name = file.file_name().unwrap().to_string_lossy();
        name.starts_with(start) && name.ends_with(end)
    };
    let list = all.iter().find(|f| named(f, "withdrawals-", ".json"));
    let list = list.unwrap().clone();
    fs::remove_file(&list).unwrap();
    assert!(
        Command::new("mkfifo")
            .arg(&list)
            .status()
            .unwrap()
            .success()
    );
    let pid = scene.path("work/pid");
    let (started, waited) = (pid.clone(), list.clone());
    std::thread::spawn(move || {
        let start = Instant::now();
        while fs::read_to_string(&started).unwrap_or_default().is_empty() {
            assert!(start.elapsed() < LIMIT, "the command did not start");
            std::thread::sleep(Duration::from_millis(5));
        }
        // Later readers find a plain file. Only the one that waits needs the pipe, and one
        // write gives it both the text and the end of it.
        let pipe = waited.with_extension("pipe");
        fs::rename(&waited, &pipe).unwrap();
        fs::write(&waited, "[]").unwrap();
        fs::write(&pipe, "[]").unwrap();
    });
    // The name of the conversation cannot be kept, the last step of opening.
    let journal = all.iter().find(|f| named(f, "", ".jsonl")).unwrap();
    let title = journal.with_extension("title");
    fs::create_dir(&title).unwrap();
    let shell = json!({"command":"echo $$ > pid; exec sleep 300"});
    let gateway = support::Gateway::new(vec![
        rpc::reply(Format::Responses, Some(("long", "shell", shell))),
        rpc::reply(Format::Responses, None),
    ]);
    let settings = [
        ("PSYCHE_TEST_WORDS", "Wait at the pier"),
        ("PSYCHE_TEST_NAME", "Pier"),
        ("PSYCHE_TEST_ALLOW", "shell"),
    ];
    let said = scene.open("none", &gateway.base_url(), &settings);
    assert!(said.contains("FAILED "), "{said}");
    let pid = fs::read_to_string(pid).unwrap();
    let alive = Command::new("kill").args(["-0", pid.trim()]).output();
    assert!(!alive.unwrap().status.success(), "{pid} still runs");
    // The run is parked, not lost. It answers when the conversation opens again.
    fs::remove_dir(&title).unwrap();
    fs::remove_file(&list).unwrap();
    let text = fs::read_to_string(journal).unwrap();
    assert!(text.contains("parked"), "{text}");
    let said = scene.open("none", &gateway.base_url(), &[]);
    assert!(said.contains("OPENED"), "{said}");
}
