// SPDX-License-Identifier: AGPL-3.0-only
//! `psyche fleet` and `psyche worker` as separate programs, each with a home of
//! its own as on separate computers.
#[path = "support/database.rs"]
mod database;
#[path = "stop_work/rpc.rs"]
#[expect(dead_code)]
mod rpc;
mod support;

use psys_types::Format;
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};
use support::Gateway;

fn psyche(home: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_psyche"));
    command
        .env("PSYCHE_HOME", home)
        .env("PSYCHE_POSTGRES_PROGRAMS", "")
        .env("ICARUS_API_KEY", "never-in-a-job")
        .env("ORDINARY", "kept");
    command
}

fn done(command: &mut Command) -> String {
    let output = command.output().unwrap();
    let said = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(output.status.success(), "{command:?}: {said}");
    String::from_utf8(output.stdout).unwrap()
}

/// A program that goes on until the test ends it.
struct Running(Child, String);

impl Running {
    /// Wait for its first line, which says that it is ready.
    fn start(command: &mut Command) -> Self {
        let mut child = command
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut line = String::new();
        let mut output = BufReader::new(child.stdout.take().unwrap());
        output.read_line(&mut line).unwrap();
        Self(child, line.trim().to_owned())
    }

    fn end(mut self) {
        let pid = rustix::process::Pid::from_child(&self.0);
        rustix::process::kill_process(pid, rustix::process::Signal::TERM).unwrap();
        assert!(self.0.wait().unwrap().success());
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct Site {
    root: tempfile::TempDir,
}

impl Site {
    fn hub(&self, args: &[&str]) -> String {
        done(
            psyche(&self.root.path().join("hub"))
                .arg("fleet")
                .args(args),
        )
    }

    fn job(&self, id: &str) -> Value {
        serde_json::from_str(&self.hub(&["job", id])).unwrap()
    }

    fn wait_for(&self, id: &str, state: &str) -> Value {
        let start = Instant::now();
        loop {
            let job = self.job(id);
            if job["state"] == state {
                return job;
            }
            assert!(start.elapsed() < Duration::from_secs(30), "{state}: {job}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn join(&self, name: &str, address: &str, options: &[&str]) -> std::path::PathBuf {
        let home = self.root.path().join(name);
        let invited = self.hub(&[&["invite", "--name", name], options].concat());
        let token = invited.lines().last().unwrap();
        let mut join = psyche(&home)
            .args(["worker", "join", address])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        writeln!(join.stdin.take().unwrap(), "{token}").unwrap();
        assert!(join.wait().unwrap().success());
        home
    }
}

#[test]
fn two_computers_join_a_hub_work_for_it_and_stop() {
    let site = Site {
        root: tempfile::tempdir().unwrap(),
    };
    let home = site.root.path().join("hub");
    let serve = ["fleet", "serve", "--no-local", "--listen", "127.0.0.1:0"];
    let hub = Running::start(psyche(&home).args(serve));
    let address = hub.1.strip_prefix("listening on ").unwrap();
    let address = format!("https://{address}");
    let plain = site.join("plain", &address, &[]);
    let builder = site.join("builder", &address, &["--label", "role=build"]);
    let workers =
        [&plain, &builder].map(|home| Running::start(psyche(home).args(["worker", "run"])));

    let script = "echo \"${ICARUS_API_KEY-hidden} $ORDINARY\"";
    let assign = ["assign", "--id", "build", "--label", "role=build", "--"];
    site.hub(&[&assign[..], &["sh", "-c", script]].concat());
    let job = site.wait_for("build", "succeeded");
    assert_eq!(job["result"]["stdout"], "hidden kept\n");
    let nodes = site.hub(&["nodes", "--jsonl"]);
    let nodes: Vec<Value> = nodes
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let named = |name| nodes.iter().find(|node| node["name"] == name).unwrap();
    assert_eq!(job["runs"]["1"]["node"], named("builder")["id"]);

    let pid = site.root.path().join("pid");
    let script = format!("echo $$ > {}; sleep 600", pid.display());
    site.hub(&[
        "assign", "--id", "long", "--node", "plain", "--", "sh", "-c", &script,
    ]);
    let start = Instant::now();
    while !fs::read_to_string(&pid).is_ok_and(|text| text.ends_with('\n')) {
        assert!(start.elapsed() < Duration::from_secs(30));
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(site.hub(&["stop", "long"]), "stopping\n");
    site.wait_for("long", "stopped");
    let pid = fs::read_to_string(&pid).unwrap().trim().parse().unwrap();
    let pid = rustix::process::Pid::from_raw(pid).unwrap();
    assert!(rustix::process::test_kill_process(pid).is_err());

    // A removed computer ends by itself and cannot come back with its key.
    site.hub(&["revoke", "plain"]);
    let [mut gone, stays] = workers;
    assert_eq!(gone.0.wait().unwrap().code(), Some(1));
    let again = psyche(&plain).args(["worker", "run"]).output().unwrap();
    let said = String::from_utf8(again.stderr).unwrap();
    assert!(said.contains("removed from the hub"), "{said}");
    stays.end();
    hub.end();
}

#[test]
fn a_person_moves_a_job_from_a_removed_computer_and_settles_one_that_nobody_can() {
    use psys_fleet::{records::Offer, spool::Spool};
    let site = Site {
        root: tempfile::tempdir().unwrap(),
    };
    let home = site.root.path().join("hub");
    let serve = ["fleet", "serve", "--no-local", "--listen", "127.0.0.1:0"];
    let hub = Running::start(psyche(&home).args(serve));
    let address = hub.1.strip_prefix("listening on ").unwrap();
    let address = format!("https://{address}");
    site.join("old", &address, &[]);
    let new = site.join("new", &address, &[]);
    site.hub(&[
        "assign", "--id", "build", "--node", "old", "--", "echo", "built",
    ]);
    site.hub(&["revoke", "old"]);
    assert_eq!(site.hub(&["jobs"]), "build  needs_node  -\n");
    assert_eq!(
        site.hub(&["reassign", "build", "--node", "new"]),
        "queued\n"
    );

    // What an earlier worker left there, as after a crash on a Mac.
    let worker = |args: &[&str]| {
        let output = psyche(&new).arg("worker").args(args).output().unwrap();
        let text = [output.stdout, output.stderr].concat();
        (output.status.success(), String::from_utf8(text).unwrap())
    };
    assert_eq!(worker(&["unconfirmed"]), (true, String::new()));
    let spool = Spool::open(&new.join("fleet/worker")).unwrap();
    let lost = Offer {
        job: "lost".into(),
        epoch: 1,
        payload: json!({"argv":["true"]}),
    };
    assert!(spool.take(&lost).unwrap());
    let left = &spool.held().unwrap()[0];
    spool.doubt(left, false, "no number").unwrap();
    // The commands work beside the program that uses the folder.
    assert_eq!(worker(&["unconfirmed"]), (true, "lost  no number\n".into()));
    assert_eq!(worker(&["ended", "lost"]), (true, "done\n".into()));
    assert_eq!(worker(&["unconfirmed"]), (true, String::new()));
    let (again, said) = worker(&["ended", "lost"]);
    assert!(!again && said.contains("no run of lost"), "{said}");
    assert!(spool.held().unwrap()[0].checked);
    drop(spool);

    let working = Running::start(psyche(&new).args(["worker", "run"]));
    let job = site.wait_for("build", "succeeded");
    assert_eq!(job["result"]["stdout"], "built\n");
    working.end();
    hub.end();
}

/// The same coding job with the approvals off, as installed, and on.
#[test]
fn remote_edits_and_commands_ask_nothing_until_approvals_are_on() {
    // Builds the program that runs the tools.
    support::binary();
    let site = Site {
        root: tempfile::tempdir().unwrap(),
    };
    let home = site.root.path().join("hub");
    let serve = ["fleet", "serve", "--no-local", "--listen", "127.0.0.1:0"];
    let hub = Running::start(psyche(&home).args(serve));
    let address = hub.1.strip_prefix("listening on ").unwrap();
    let far = site.join("far", &format!("https://{address}"), &[]);
    let worker = Running::start(psyche(&far).args(["worker", "run"]));

    let call = |id, tool, args| rpc::reply(Format::Responses, Some((id, tool, args)));
    let edit = json!({"path":"a.txt","edits":[{"oldText":"ebb","newText":"flood"}]});
    for (approvals, state, asked, outcomes, text, built) in [
        (
            None,
            "succeeded",
            0,
            ["done"; 4],
            "flood\n",
            Some("flood\nmore\n"),
        ),
        // Nobody answers the first question, so the file stays as it was.
        (
            Some("every"),
            "failed",
            1,
            ["done", "", "", ""],
            "ebb\n",
            None,
        ),
    ] {
        let gateway = Gateway::new(vec![
            call("read", "read", json!({"path":"a.txt"})),
            call("edit", "edit", edit.clone()),
            call("write", "write", json!({"path":"b.txt","content":"more\n"})),
            call(
                "build",
                "shell",
                json!({"command":"cat a.txt b.txt > out.txt"}),
            ),
            rpc::reply(Format::Responses, None),
        ]);
        let name = approvals.unwrap_or("off");
        let work = site.root.path().join(name);
        fs::create_dir(&work).unwrap();
        fs::write(work.join("a.txt"), "ebb\n").unwrap();
        // A program of the product drives the session where the job runs.
        let script = format!(
            "cd \"$1\" && printf '%s\\n' '{}' | \"$2\" rpc --session job",
            json!({"type":"prompt","id":1,"text":"Do it."})
        );
        let sessions = site.root.path().join(format!("{name}-home"));
        let mut set = vec![
            format!("PSYCHE_HOME={}", sessions.display()),
            format!("ICARUS_BASE_URL={}", gateway.base_url()),
            "ICARUS_API_KEY=fixture-only".into(),
            "PSYCHE_FORMAT=openai-responses".into(),
            "PSYCHE_MODEL=fixture".into(),
            "PSYCHE_ENGINES=none".into(),
        ];
        set.extend(approvals.map(|mode| format!("PSYCHE_APPROVALS={mode}")));
        let mut args = vec!["assign", "--id", name, "--node", "far", "--", "env"];
        args.extend(set.iter().map(String::as_str));
        let program = env!("CARGO_BIN_EXE_psyche");
        args.extend(["sh", "-c", &script, "sh", work.to_str().unwrap(), program]);
        site.hub(&args);

        let job = site.wait_for(name, state);
        let events: Vec<Value> = (job["result"]["stdout"].as_str().unwrap().lines())
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let of = |kind: &'static str| events.iter().filter(move |event| event["type"] == kind);
        assert_eq!(of("permission").count(), asked, "{name}: {job}");
        for (id, expected) in ["read", "edit", "write", "build"].into_iter().zip(outcomes) {
            let ended = of("tool_ended").find(|event| event["call"] == id);
            let outcome = ended.map_or("", |event| event["outcome"].as_str().unwrap());
            assert_eq!(outcome, expected, "{name} {id}: {job}");
        }
        assert_eq!(fs::read_to_string(work.join("a.txt")).unwrap(), text);
        let out = fs::read_to_string(work.join("out.txt")).ok();
        assert_eq!(out.as_deref(), built);
        let answered = outcomes.iter().filter(|outcome| **outcome == "done");
        assert_eq!(gateway.requests().len(), answered.count() + 1);
    }
    worker.end();
    hub.end();
}

#[test]
fn one_computer_needs_no_setup() {
    let site = Site {
        root: tempfile::tempdir().unwrap(),
    };
    // The job waits in the file until the hub starts.
    let id = site.hub(&["assign", "--", "echo", "alone"]);
    let home = site.root.path().join("hub");
    let hub = Running::start(psyche(&home).args(["fleet", "serve", "--listen", "127.0.0.1:0"]));
    let job = site.wait_for(id.trim(), "succeeded");
    assert_eq!(job["result"]["stdout"], "alone\n");
    let second = psyche(&home).args(["fleet", "serve"]).output().unwrap();
    assert!(!second.status.success());
    hub.end();
}

/// The same hub before and after `PSYCHE_SEAT_POSTGRES` names a server.
#[tokio::test]
#[ignore = "requires PSYCHE_RECOVERY_TEST_URL for disposable local PostgreSQL 18"]
async fn a_hub_keeps_its_jobs_in_postgresql_and_takes_those_of_its_file_along() {
    database::database("fleet", |url| async move {
        let site = Site {
            root: tempfile::tempdir().unwrap(),
        };
        let home = site.root.path().join("hub");
        let fleet = |args: &[&str]| {
            let mut command = psyche(&home);
            command
                .env("PSYCHE_SEAT_STORAGE", "")
                .env("PSYCHE_SEAT_POSTGRES", &url);
            command.arg("fleet").args(args);
            command
        };
        site.hub(&["assign", "--id", "early", "--", "echo", "moved"]);
        let film = site.root.path().join("film");
        fs::write(&film, "ebb").unwrap();
        let film = film.to_str().unwrap();
        let show = ["--", "sh", "-c", "cat \"$PSYCHE_INPUTS/film\""];
        let assign = ["assign", "--id", "late", "--file", film];
        done(&mut fleet(&[&assign[..], &show].concat()));

        // What a crash right before the job was written leaves behind, and a hold
        // that went although the job still waits.
        let db = database::connect(&url).await;
        let assign = ["assign", "--id", "lone", "--file", film];
        done(&mut fleet(&[&assign[..], &show].concat()));
        db.batch_execute(
            "DELETE FROM psyche_fleet.records WHERE id='lone';
             UPDATE psyche_files.objects SET released=now() WHERE holder=(
                SELECT body::jsonb#>>'{payload,files,holder}'
                FROM psyche_fleet.records WHERE id='late')",
        )
        .await
        .unwrap();
        let held = "SELECT count(*) FROM psyche_files.objects WHERE released IS NULL";
        assert_eq!(database::number(&db, held).await, 1);

        let hub = Running::start(&mut fleet(&["serve", "--listen", "127.0.0.1:0"]));
        let holds = "SELECT count(*) FROM psyche_files.objects o JOIN psyche_fleet.records r
            ON o.holder=r.body::jsonb#>>'{payload,files,holder}'
            WHERE r.id='late' AND o.released IS NULL";
        assert_eq!(database::number(&db, held).await, 1);
        assert_eq!(database::number(&db, holds).await, 1);
        for (id, said) in [("early", "moved\n"), ("late", "ebb")] {
            let start = Instant::now();
            loop {
                let job: Value = serde_json::from_str(&done(&mut fleet(&["job", id]))).unwrap();
                if job["state"] == "succeeded" {
                    assert_eq!(job["result"]["stdout"], said);
                    break;
                }
                assert!(start.elapsed() < Duration::from_secs(30), "{job}");
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
        done(&mut fleet(&["forget", "late"]));
        assert_eq!(database::number(&db, held).await, 0);
        hub.end();

        // Without the setting it says where the jobs are instead of losing them, also
        // if a crash left the file where it was.
        let (file, moved) = (home.join("fleet/hub.db"), home.join("fleet/hub.db.moved"));
        for left in [false, true] {
            if left {
                fs::copy(&moved, &file).unwrap();
            }
            let lost = psyche(&home).args(["fleet", "jobs"]).output().unwrap();
            assert_eq!(lost.status.code(), Some(3));
            let said = String::from_utf8(lost.stderr).unwrap();
            assert!(said.contains("PSYCHE_SEAT_POSTGRES"), "{said}");
        }
    })
    .await;
}

#[test]
fn a_wrong_command_changes_nothing() {
    let root = tempfile::tempdir().unwrap();
    for (args, code) in [
        (&["fleet", "fly"][..], 2),
        (&["fleet", "assign", "--outward"], 2),
        (&["fleet", "invite", "--minutes", "none"], 2),
        (&["fleet", "invite", "extra"], 2),
        (&["fleet", "revoke", "nobody"], 1),
        (&["fleet", "stop", "nothing"], 1),
        (&["worker", "join", "ftp://hub"], 2),
        (&["worker", "run"], 3),
    ] {
        let output = psyche(root.path()).args(args).output().unwrap();
        assert_eq!(output.status.code(), Some(code), "{args:?}");
    }
    let site = Site { root };
    fs::rename(
        site.root.path().join("fleet"),
        site.root.path().join("moved"),
    )
    .unwrap();
    assert_eq!(site.hub(&["nodes"]), "");
}
