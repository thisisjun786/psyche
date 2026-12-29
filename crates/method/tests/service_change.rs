//! The service-change workflow against real local processes. Each test starts
//! its own HTTP services on 127.0.0.1 and nothing leaves this machine.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use chrono::{SecondsFormat, Utc};
use psyche_method::service_change::{
    Action, Authorization, Config, Error, Host, Needs, Observed, Outcome, Phase, Plan, Probe,
    Record, Request, Run, Service, State, Task, WORKFLOW, revision,
};

const CONFIG: &str = include_str!("../workflows/service-change/config.sample.yaml");
const ROLE: &str = "PSYCHE_DISPOSABLE_SERVICE";

/// The disposable service itself: this test binary, started again with ROLE
/// set. In an ordinary test run it returns at once.
///
/// `/config` answers with the text the process loaded. `/health` depends on
/// that text: `ok`, `slow` (healthy after 300 ms), `hang` (never answers),
/// `exit` (dies at start) or `migrate` (unhealthy, and leaves data that an
/// `ok` process can no longer read).
#[test]
fn disposable_service() {
    let Some(dir) = std::env::var_os(ROLE).map(PathBuf::from) else {
        return;
    };
    let config = fs::read_to_string(dir.join("demo.conf")).unwrap();
    let started = Instant::now();
    if config == "exit" {
        std::process::exit(3);
    }
    if config == "migrate" {
        fs::write(dir.join("migrated"), "").unwrap();
    }
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    fs::write(dir.join("port.new"), port.to_string()).unwrap();
    fs::rename(dir.join("port.new"), dir.join("port")).unwrap();
    for stream in listener.incoming() {
        let (mut stream, config, dir) = (stream.unwrap(), config.clone(), dir.clone());
        thread::spawn(move || {
            let mut line = String::new();
            BufReader::new(&stream).read_line(&mut line).unwrap();
            let healthy = match &*config {
                "hang" if line.contains("/health") => loop {
                    thread::park();
                },
                "slow" => started.elapsed() > Duration::from_millis(300),
                "ok" => !dir.join("migrated").exists(),
                _ => false,
            };
            let (status, body) = match (line.contains("/config"), healthy) {
                (true, _) => (200, &*config),
                (_, true) => (200, "up"),
                _ => (503, "down"),
            };
            let _ = write!(
                stream,
                "HTTP/1.1 {status} X\r\nConnection: close\r\n\r\n{body}"
            );
        });
    }
}

struct Process {
    dir: PathBuf,
    child: Option<Child>,
}

impl Process {
    fn start(dir: &Path, config: &str) -> Self {
        fs::create_dir_all(dir).unwrap();
        fs::write(dir.join("demo.conf"), config).unwrap();
        let mut process = Self {
            dir: dir.into(),
            child: None,
        };
        process.restart().unwrap();
        process
    }

    fn stop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            child.wait().unwrap();
        }
        let _ = fs::remove_file(self.dir.join("port"));
    }

    fn restart(&mut self) -> Result<(), String> {
        self.stop();
        let child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "disposable_service", "--nocapture"])
            .env(ROLE, &self.dir)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let child = self.child.insert(child);
        let deadline = Instant::now() + Duration::from_secs(20);
        while !self.dir.join("port").exists() {
            if let Some(status) = child.try_wait().unwrap() {
                return Err(format!("the service exited: {status}"));
            }
            assert!(Instant::now() < deadline, "the service did not start");
            thread::sleep(Duration::from_millis(5));
        }
        Ok(())
    }

    fn get(&self, path: &str, timeout: Duration) -> io::Result<(bool, String)> {
        let port = fs::read_to_string(self.dir.join("port"))?;
        let address = format!("127.0.0.1:{port}").parse().unwrap();
        let mut stream = TcpStream::connect_timeout(&address, timeout)?;
        stream.set_read_timeout(Some(timeout))?;
        write!(stream, "GET {path} HTTP/1.1\r\nHost: localhost\r\n\r\n")?;
        let mut answer = String::new();
        stream.read_to_string(&mut answer)?;
        let (head, body) = answer
            .split_once("\r\n\r\n")
            .ok_or(io::ErrorKind::InvalidData)?;
        Ok((head.starts_with("HTTP/1.1 200"), body.into()))
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        self.stop();
    }
}

type Hook = Box<dyn FnMut(&Task<'_>)>;

/// A host that owns two services and the files of one run.
struct Machine {
    demo: Process,
    worker: Process,
    results: PathBuf,
    candidate: String,
    denied: Vec<(Phase, Action)>,
    /// Joins `denied` once the change has restarted the service.
    withdrawn_later: Vec<(Phase, Action)>,
    approvals: Vec<(Phase, Action)>,
    applied: Vec<(Phase, Action)>,
    /// Runs after each applied step, before the host answers.
    after_apply: Hook,
    lose_receipts: bool,
    may_overspend: bool,
    saves_left: usize,
    _root: tempfile::TempDir,
}

impl Machine {
    fn new(candidate: &str) -> Self {
        let root = tempfile::tempdir().unwrap();
        let results = root.path().join("results");
        fs::create_dir(&results).unwrap();
        Self {
            demo: Process::start(&root.path().join("demo"), "ok"),
            worker: Process::start(&root.path().join("worker"), "ok"),
            results,
            candidate: candidate.into(),
            denied: Vec::new(),
            withdrawn_later: Vec::new(),
            approvals: Vec::new(),
            applied: Vec::new(),
            after_apply: Box::new(|_| {}),
            lose_receipts: false,
            may_overspend: false,
            saves_left: usize::MAX,
            _root: root,
        }
    }

    fn execute(&mut self, run: &mut Run) -> Outcome {
        let outcome = run.execute(self).unwrap();
        for (name, bytes) in run.evidence().unwrap() {
            fs::write(self.results.join(name), bytes).unwrap();
        }
        outcome
    }

    fn saved(&self) -> Vec<u8> {
        fs::read(self.results.join("record.json")).unwrap()
    }

    fn running(&self) -> String {
        self.demo.get("/config", Duration::from_secs(5)).unwrap().1
    }

    fn wanted(&self, task: &Task<'_>) -> String {
        match task.phase {
            Phase::Change => self.candidate.clone(),
            Phase::Rollback => task.baseline.into(),
        }
    }

    /// The same check the core reruns, on the files alone.
    fn verified(&self) -> (Option<i32>, serde_json::Value) {
        let script = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("skills/operations-health/scripts/check.mjs");
        let output = Command::new("node")
            .arg(script)
            .current_dir(&self.results)
            .output()
            .expect("node runs the operations-health check");
        let result = serde_json::from_slice(&output.stdout).unwrap();
        (output.status.code(), result)
    }
}

impl Host for Machine {
    fn now(&mut self) -> String {
        Utc::now().to_rfc3339_opts(SecondsFormat::Nanos, true)
    }

    fn baseline(&mut self, _: &Config) -> Result<String, String> {
        fs::read_to_string(self.demo.dir.join("demo.conf")).map_err(|e| e.to_string())
    }

    fn check(&mut self, service: &Service, timeout: Duration) -> Probe {
        let process = if service.name == "demo" {
            &self.demo
        } else {
            &self.worker
        };
        match process.get("/health", timeout) {
            Ok((healthy, detail)) => Probe { healthy, detail },
            Err(e) => Probe {
                healthy: false,
                detail: format!("no answer: {:?}", e.kind()),
            },
        }
    }

    fn observe(&mut self, task: &Task<'_>) -> Observed {
        let seen = match task.step.action {
            Action::Write => fs::read_to_string(self.demo.dir.join("demo.conf")),
            Action::Restart => self
                .demo
                .get("/config", Duration::from_secs(5))
                .map(|(_, loaded)| loaded),
        };
        match seen {
            Ok(text) if text == self.wanted(task) => Observed::InPlace,
            _ => Observed::NotInPlace,
        }
    }

    fn authorize(&mut self, task: &Task<'_>, needs: Needs) -> Authorization {
        let point = (task.phase, task.step.action);
        if needs.approval {
            self.approvals.push(point);
        }
        if self.denied.contains(&point) {
            return Authorization::Denied {
                reason: "the grant was withdrawn".into(),
            };
        }
        if needs.over_budget && !self.may_overspend {
            return Authorization::Denied {
                reason: "more spending needs an answer".into(),
            };
        }
        Authorization::Granted { by: "owner".into() }
    }

    fn apply(&mut self, task: &Task<'_>) -> Result<(), String> {
        self.applied.push((task.phase, task.step.action));
        let wanted = self.wanted(task);
        let result = match task.step.action {
            Action::Write => {
                fs::write(self.demo.dir.join("demo.conf"), wanted).map_err(|e| e.to_string())
            }
            Action::Restart => self.demo.restart(),
        };
        (self.after_apply)(task);
        if (task.phase, task.step.action) == CHANGE[1] {
            self.denied.append(&mut self.withdrawn_later);
        }
        if self.lose_receipts {
            return Err("the connection closed before the answer".into());
        }
        result
    }

    fn save(&mut self, record: &Record) -> io::Result<()> {
        if self.saves_left == 0 {
            return Err(io::Error::other("the store went away"));
        }
        self.saves_left -= 1;
        let bytes = serde_json::to_vec(record).unwrap();
        fs::write(self.results.join("record.json"), bytes)
    }
}

fn pin(config: &str) -> Plan {
    Plan::pin(WORKFLOW, config, revision(WORKFLOW, config)).unwrap()
}

fn start(config: &str) -> Run {
    let request = Request {
        id: "run-1".into(),
        requested_by: "owner".into(),
        reason: "use the new config".into(),
    };
    Run::new(pin(config), request).unwrap()
}

const CHANGE: [(Phase, Action); 2] = [
    (Phase::Change, Action::Write),
    (Phase::Change, Action::Restart),
];
const ROLLBACK: [(Phase, Action); 2] = [
    (Phase::Rollback, Action::Write),
    (Phase::Rollback, Action::Restart),
];

#[test]
fn a_change_that_recovers_within_the_limit_passes_the_independent_check() {
    let mut machine = Machine::new("slow");
    let mut run = start(CONFIG);
    assert_eq!(machine.execute(&mut run), Outcome::Changed);
    assert_eq!(machine.running(), "slow");
    assert_eq!(machine.applied, CHANGE);
    assert_eq!(machine.approvals, [(Phase::Change, Action::Write)]);

    let record = run.record();
    assert_eq!(record.baseline.as_deref(), Some("ok"));
    let restart = &record.attempts[1];
    assert_eq!(restart.step.action, Action::Restart);
    assert_eq!(restart.requested_by, "owner");
    assert_eq!(restart.reason, "use the new config");
    assert_eq!(restart.authorized_by.as_deref(), Some("owner"));

    let (code, result) = machine.verified();
    assert_eq!((code, &result["result"]), (Some(0), &"passed".into()));
    let checked = result["checks"].as_array().unwrap();
    let services: Vec<_> = checked.iter().map(|c| &c["service"]).collect();
    assert_eq!(services, ["demo", "worker"]);

    // Repeating a finished run, also in a later process, touches nothing.
    assert_eq!(machine.execute(&mut run), Outcome::Changed);
    let mut again = Run::resume(&machine.saved()).unwrap();
    assert_eq!(machine.execute(&mut again), Outcome::Changed);
    assert_eq!(machine.applied, CHANGE);
}

#[test]
fn a_service_that_times_out_is_rolled_back_and_verified_again() {
    let mut machine = Machine::new("hang");
    let mut run = start(CONFIG);
    let started = Instant::now();
    let outcome = machine.execute(&mut run);
    let Outcome::RolledBack { cause } = outcome else {
        panic!("{outcome:?}");
    };
    assert!(cause.starts_with("no recovery within the limit: demo/http"));
    assert!(started.elapsed() >= Duration::from_secs(2));
    assert_eq!(machine.running(), "ok");
    assert_eq!(machine.applied, [CHANGE, ROLLBACK].concat());

    let record = run.record();
    assert!(record.before.as_ref().unwrap().healthy());
    assert!(!record.after_change.as_ref().unwrap().healthy());
    assert!(record.after_rollback.as_ref().unwrap().healthy());
    let restart = record.attempts.last().unwrap();
    assert_eq!(restart.requested_by, "run run-1");
    assert_eq!(restart.reason, cause);

    // The service is healthy again, but the change did not hold.
    let (code, result) = machine.verified();
    assert_eq!((code, &result["rolled_back"]), (Some(1), &true.into()));
    assert_eq!(result["checks"][0]["after"], true);
}

#[test]
fn a_service_that_dies_at_start_is_restored_without_waiting() {
    let mut machine = Machine::new("exit");
    let mut run = start(CONFIG);
    let outcome = machine.execute(&mut run);
    let Outcome::RolledBack { cause } = outcome else {
        panic!("{outcome:?}");
    };
    assert!(cause.contains("restart-service did not take effect: the service exited"));
    assert!(run.record().after_change.is_none());
    assert_eq!(machine.running(), "ok");
}

#[test]
fn a_rollback_that_does_not_restore_health_is_reported_as_failed() {
    let mut machine = Machine::new("migrate");
    let mut run = start(CONFIG);
    let outcome = machine.execute(&mut run);
    let Outcome::RollbackFailed { cause, reason } = outcome else {
        panic!("{outcome:?}");
    };
    assert!(cause.contains("no recovery"));
    assert_eq!(reason, "the restored service is unhealthy: demo/http: down");
    assert_eq!(machine.running(), "ok");
    assert_eq!(machine.verified().0, Some(1));
}

#[test]
fn a_withdrawn_grant_blocks_the_rollback_until_it_is_given_again() {
    for refused in ROLLBACK {
        let mut machine = Machine::new("hang");
        machine.withdrawn_later = vec![refused];
        let mut run = start(CONFIG);
        let outcome = machine.execute(&mut run);
        let Outcome::RollbackBlocked { reason, .. } = outcome else {
            panic!("{outcome:?}");
        };
        assert!(reason.ends_with("the grant was withdrawn"), "{reason}");
        assert!(!machine.applied.contains(&refused));
        assert_eq!(machine.running(), "hang");
        let (code, result) = machine.verified();
        assert_eq!((code, &result["rolled_back"]), (Some(1), &true.into()));

        machine.denied.clear();
        let mut later = Run::resume(&machine.saved()).unwrap();
        let outcome = machine.execute(&mut later);
        assert!(matches!(outcome, Outcome::RolledBack { .. }), "{outcome:?}");
        assert_eq!(machine.running(), "ok");
        assert_eq!(machine.applied, [CHANGE, ROLLBACK].concat());
    }
}

#[test]
fn permission_is_read_again_before_every_change() {
    let mut machine = Machine::new("slow");
    machine.denied = vec![CHANGE[0]];
    let outcome = machine.execute(&mut start(CONFIG));
    assert!(matches!(outcome, Outcome::Blocked { .. }), "{outcome:?}");
    assert_eq!(machine.applied, []);

    // The file is already written when the restart is refused. The old
    // process still runs, so undoing the file is enough.
    machine.denied = vec![CHANGE[1]];
    let outcome = machine.execute(&mut start(CONFIG));
    assert!(matches!(outcome, Outcome::RolledBack { .. }), "{outcome:?}");
    assert_eq!(machine.applied, [CHANGE[0], ROLLBACK[0]]);
    assert_eq!(machine.running(), "ok");
}

#[test]
fn an_unhealthy_dependency_blocks_the_change() {
    let mut machine = Machine::new("slow");
    machine.worker.stop();
    let mut run = start(CONFIG);
    let outcome = machine.execute(&mut run);
    let Outcome::Blocked { reason } = outcome else {
        panic!("{outcome:?}");
    };
    assert!(reason.starts_with("dependency worker is unhealthy"));
    assert_eq!(machine.applied, []);
    assert!(!run.evidence().unwrap().contains_key("health-after.json"));
}

#[test]
fn a_lost_receipt_is_settled_by_reading_the_target() {
    let mut machine = Machine::new("slow");
    machine.lose_receipts = true;
    let mut run = start(CONFIG);
    assert_eq!(machine.execute(&mut run), Outcome::Changed);
    assert_eq!(machine.applied, CHANGE);
    let detail = run.record().attempts[1].detail.as_deref();
    assert_eq!(detail, Some("the connection closed before the answer"));
}

#[test]
fn an_interrupted_run_resumes_without_repeating_an_action() {
    // Stop at every save in turn, as if the process had died there.
    let mut interrupted = 0;
    for saves in 0.. {
        let mut machine = Machine::new("slow");
        machine.saves_left = saves;
        let mut run = start(CONFIG);
        let first = run.execute(&mut machine);
        machine.saves_left = usize::MAX;
        if first.is_ok() {
            break;
        }
        assert!(matches!(first, Err(Error::Save(_))));
        interrupted += 1;
        let mut run = match fs::read(machine.results.join("record.json")) {
            Ok(saved) => Run::resume(&saved).unwrap(),
            Err(_) => start(CONFIG),
        };
        assert_eq!(machine.execute(&mut run), Outcome::Changed);
        assert_eq!(machine.applied, CHANGE, "after {saves} saves");
        assert_eq!(run.record().baseline.as_deref(), Some("ok"));
        assert_eq!(machine.verified().0, Some(0));
    }
    assert!(interrupted >= 6, "{interrupted}");
}

#[test]
fn a_workflow_edited_during_a_run_reaches_only_a_later_run() {
    let mut machine = Machine::new("hang");
    let files = machine.results.join("library");
    fs::create_dir(&files).unwrap();
    let paths = [files.join("workflow.yaml"), files.join("config.yaml")];
    fs::write(&paths[0], WORKFLOW).unwrap();
    fs::write(&paths[1], CONFIG).unwrap();
    let read = {
        let paths = paths.clone();
        move || paths.clone().map(|p| fs::read_to_string(p).unwrap())
    };
    let [workflow, config] = read();
    let reviewed = revision(&workflow, &config);

    let edited = paths.clone();
    machine.after_apply = Box::new(move |_| {
        let workflow = WORKFLOW
            .replace("version: 1", "version: 2")
            .replace("[change.write]", "[change.write, rollback.write]");
        fs::write(&edited[0], workflow).unwrap();
        let config = CONFIG.replace("recover_within_ms: 2000", "recover_within_ms: 60000");
        fs::write(&edited[1], config).unwrap();
    });
    let plan = Plan::pin(&workflow, &config, reviewed).unwrap();
    let request = start(CONFIG).record().request.clone();
    let mut run = Run::new(plan, request.clone()).unwrap();
    let started = Instant::now();
    let outcome = machine.execute(&mut run);
    assert!(matches!(outcome, Outcome::RolledBack { .. }), "{outcome:?}");
    // Neither the longer wait nor the new approval point applied.
    assert!(started.elapsed() < Duration::from_secs(60));
    assert_eq!(machine.approvals, [(Phase::Change, Action::Write)]);
    let resumed = Run::resume(&machine.saved()).unwrap();
    assert_eq!(resumed.plan().version(), 1);
    assert_eq!(resumed.record().pinned.revision, reviewed);

    // The edit is not reviewed by the old digest.
    let [workflow, config] = read();
    assert!(matches!(
        Plan::pin(&workflow, &config, reviewed),
        Err(Error::Unreviewed)
    ));
    let plan = Plan::pin(&workflow, &config, revision(&workflow, &config)).unwrap();
    assert_eq!(plan.version(), 2);
    machine.approvals.clear();
    machine.candidate = "exit".into();
    let outcome = machine.execute(&mut Run::new(plan, request).unwrap());
    assert!(matches!(outcome, Outcome::RolledBack { .. }), "{outcome:?}");
    assert_eq!(machine.approvals, [CHANGE[0], ROLLBACK[0]]);
}

#[test]
fn spending_counts_every_attempt_and_keeps_enough_for_the_rollback() {
    let priced = CONFIG
        .replace("cost: 0", "cost: 2")
        .replace("spend_limit: 0", "spend_limit: 8");
    let mut machine = Machine::new("hang");
    let mut run = start(&priced);
    let outcome = machine.execute(&mut run);
    assert!(matches!(outcome, Outcome::RolledBack { .. }), "{outcome:?}");
    assert_eq!(run.record().spent, 8);

    // An earlier attempt whose action never ran still counts, so the change
    // stops in time and the reserved rollback runs.
    let mut machine = Machine::new("slow");
    let mut run = start(&priced);
    machine.saves_left = 3;
    assert!(run.execute(&mut machine).is_err());
    machine.saves_left = usize::MAX;
    fs::write(machine.demo.dir.join("demo.conf"), "ok").unwrap();
    machine.applied.clear();
    let mut run = Run::resume(&machine.saved()).unwrap();
    let outcome = machine.execute(&mut run);
    let Outcome::RolledBack { cause } = outcome else {
        panic!("{outcome:?}");
    };
    assert!(cause.contains("spending limit"), "{cause}");
    assert_eq!(machine.applied, [CHANGE[0], ROLLBACK[0]]);
    assert!(run.record().spent <= 8);
}

#[test]
fn an_interrupted_rollback_passes_the_spending_limit_only_with_an_answer() {
    let priced = CONFIG
        .replace("cost: 0", "cost: 2")
        .replace("spend_limit: 0", "spend_limit: 8");
    let mut machine = Machine::new("hang");
    // Stop after the first rollback action, then lose its effect.
    machine.saves_left = 7;
    assert!(start(&priced).execute(&mut machine).is_err());
    assert_eq!(machine.applied.last(), Some(&ROLLBACK[0]));
    machine.saves_left = usize::MAX;
    fs::write(machine.demo.dir.join("demo.conf"), "hang").unwrap();

    let mut run = Run::resume(&machine.saved()).unwrap();
    let outcome = machine.execute(&mut run);
    let Outcome::RollbackBlocked { reason, .. } = outcome else {
        panic!("{outcome:?}");
    };
    assert!(
        reason.ends_with("more spending needs an answer"),
        "{reason}"
    );
    assert_eq!(run.record().spent, 8);

    machine.may_overspend = true;
    let mut run = Run::resume(&machine.saved()).unwrap();
    let outcome = machine.execute(&mut run);
    assert!(matches!(outcome, Outcome::RolledBack { .. }), "{outcome:?}");
    assert_eq!(run.record().spent, 10);
}

#[test]
fn a_refusal_after_an_interruption_is_not_a_rollback() {
    let mut machine = Machine::new("slow");
    // The process dies after the grant was read and before the action.
    machine.saves_left = 1;
    assert!(start(CONFIG).execute(&mut machine).is_err());
    machine.saves_left = usize::MAX;
    machine.denied = vec![CHANGE[0]];
    let mut run = Run::resume(&machine.saved()).unwrap();
    let outcome = machine.execute(&mut run);
    assert!(matches!(outcome, Outcome::Blocked { .. }), "{outcome:?}");
    assert_eq!(machine.applied, []);
    assert!(run.record().rollback_cause.is_none());
}

#[test]
fn a_recovery_after_the_last_full_interval_still_counts() {
    let config = CONFIG
        .replace("recover_within_ms: 2000", "recover_within_ms: 450")
        .replace("poll_every_ms: 50", "poll_every_ms: 250");
    let mut machine = Machine::new("slow");
    assert_eq!(machine.execute(&mut start(&config)), Outcome::Changed);
}

#[test]
fn an_undeclared_or_unsafe_declaration_is_refused() {
    let edits = [
        (
            "writes: [demo.conf]",
            "writes: []",
            "undeclared step target",
        ),
        ("target: demo,", "target: other,", "undeclared step target"),
        ("secrets: []", "secrets: ['TOKEN=value']", "secret name"),
        ("secrets: []", "secrets: [{TOKEN: value}]", "invalid YAML"),
        ("spend_limit: 0", "spend_limit: 0\nextra: 1", "invalid YAML"),
        ("change:\n", "change: []\nskipped:\n", "invalid YAML"),
        (
            "target: demo.conf, cost: 0",
            "target: demo.conf, cost: 1",
            "spending limit",
        ),
        ("poll_every_ms: 50", "poll_every_ms: 2000", "thresholds"),
        ("id: restore-config", "id: write-config", "step id"),
        ("name: worker", "name: demo", "service or dependency"),
        (
            "  - {id: restart-restored, action: restart, target: demo, cost: 0}\n",
            "",
            "rollback plan",
        ),
    ];
    for (from, to, expected) in edits {
        let config = CONFIG.replace(from, to);
        assert_ne!(config, CONFIG, "{from}");
        let error = Plan::pin(WORKFLOW, &config, revision(WORKFLOW, &config)).unwrap_err();
        assert!(error.to_string().contains(expected), "{to}: {error}");
    }
    let edits: BTreeMap<_, _> = [
        (", service.restart]", "undeclared step target or tool"),
        ("record.json, ", "expected evidence"),
    ]
    .into();
    for (from, expected) in edits {
        let to = if from.ends_with(']') { "]" } else { "" };
        let workflow = WORKFLOW.replace(from, to);
        assert_ne!(workflow, WORKFLOW, "{from}");
        let error = Plan::pin(&workflow, CONFIG, revision(&workflow, CONFIG)).unwrap_err();
        assert!(error.to_string().contains(expected), "{from}: {error}");
    }
}

#[test]
fn a_repeated_step_is_recorded_as_already_in_place() {
    let mut machine = Machine::new("slow");
    assert_eq!(machine.execute(&mut start(CONFIG)), Outcome::Changed);
    let mut run = start(CONFIG);
    assert_eq!(machine.execute(&mut run), Outcome::Changed);
    assert_eq!(machine.applied, CHANGE);
    let states: Vec<_> = run.record().attempts.iter().map(|a| a.state).collect();
    assert_eq!(states, [State::AlreadyInPlace; 2]);
}
