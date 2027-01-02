// SPDX-License-Identifier: AGPL-3.0-only
//! A hub on a real socket and workers that reach it through a cable that the
//! test can cut. The jobs are real programs.
use psys_fleet::{
    BoxFuture, Refusal,
    http::{HttpLink, router, serve},
    hub::Hub,
    key::{Digest, Secret, Token},
    process::{Processes, Program},
    records::*,
    spool::{Left, Spool},
    sqlite::SqliteLedger,
    tls::Certificate,
    worker::{Auth, Ended, Link, LinkError, Pace, Quit, Runner, Task, Worker, join},
};
use serde_json::{Value, json};
use std::{
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::watch,
    task::JoinHandle,
    time::{sleep, timeout},
};

const LONG: Duration = Duration::from_secs(20);

fn policy() -> Policy {
    Policy {
        lease: 1_500,
        grace: 500,
        key_grace: 60_000,
        offline: 1_000,
        ..Policy::default()
    }
}

fn pace() -> Pace {
    Pace {
        poll: Duration::from_millis(300),
        pause: Duration::from_millis(30),
        patience: Duration::from_millis(200),
    }
}

async fn until<F: Future<Output = bool>>(what: &str, mut holds: impl FnMut() -> F) {
    let waited = timeout(LONG, async {
        while !holds().await {
            sleep(Duration::from_millis(20)).await;
        }
    });
    waited.await.unwrap_or_else(|_| panic!("never: {what}"));
}

#[derive(Clone, Copy, PartialEq)]
enum Cable {
    Whole,
    /// Nothing gets through.
    Cut,
    /// Requests arrive and every answer gets lost.
    Deaf,
}

struct Site {
    certificate: Certificate,
    hub: Arc<Hub>,
    address: String,
    /// The same hub without TLS, for a cable that drops only answers.
    plain: String,
    dir: tempfile::TempDir,
}

impl Site {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let ledger = SqliteLedger::open(&dir.path().join("hub.db")).unwrap();
        let hub = Arc::new(Hub::new(Arc::new(ledger), policy()));
        hub.wake().await.unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap().to_string();
        let bare = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let plain = bare.local_addr().unwrap().to_string();
        let routes = router(hub.clone());
        tokio::spawn(async move { axum::serve(bare, routes).await });
        let certificate = Certificate::open(&dir.path().join("hub.key")).unwrap();
        let (seal, serving) = (certificate.clone(), hub.clone());
        tokio::spawn(async move { serve(listener, serving, &seal, std::future::pending()).await });
        let tending = hub.clone();
        tokio::spawn(async move { tending.tend().await });
        Self {
            certificate,
            hub,
            address,
            plain,
            dir,
        }
    }

    async fn token(&self) -> Token {
        let token = self.hub.invite(None, Labels::new(), 10).await.unwrap();
        token.with_pin(self.certificate.pin())
    }

    /// A machine that joins over its own cable and starts to work.
    async fn machine(&self, name: &str, runner: Arc<dyn Runner>) -> Machine {
        let (cable, state) = watch::channel(Cable::Whole);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let hub = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(lay(listener, self.plain.clone(), state));
        let folder = self.dir.path().join(name);
        let spool = Spool::open(&folder).unwrap();
        let token = self.token().await;
        let link = HttpLink::new(&hub, token.pin.as_ref()).unwrap();
        let who = join(&spool, &link, &hub, &token, name).await.unwrap();
        let (quit, asked) = watch::channel(false);
        let worker = Worker::new(spool, Arc::new(link), runner, 2, pace());
        Machine {
            node: who.node,
            cable,
            quit,
            folder,
            work: tokio::spawn(async move { worker.work(asked).await.unwrap() }),
        }
    }

    async fn shown(&self, job: &str) -> Shown {
        self.hub.job(job).await.unwrap().shown(self.hub.policy())
    }

    async fn wait_for(&self, job: &str, shown: Shown) -> Job {
        until(&format!("{job} is {shown:?}"), || async {
            self.shown(job).await == shown
        })
        .await;
        self.hub.job(job).await.unwrap()
    }

    async fn run(&self, id: &str, script: &str, node: Option<&Machine>) {
        self.hub.assign(shell(id, script, node)).await.unwrap();
    }

    async fn receipts(&self) -> Vec<Event> {
        let command = Command::Receipts { limit: 10_000 };
        match self.hub.command(command).await.unwrap() {
            Reply::Receipts(receipts) => receipts.into_iter().map(|r| r.event).collect(),
            other => panic!("{other:?}"),
        }
    }
}

struct Machine {
    node: String,
    cable: watch::Sender<Cable>,
    quit: watch::Sender<bool>,
    folder: std::path::PathBuf,
    work: JoinHandle<Quit>,
}

impl Machine {
    async fn leave(self) {
        self.cable.send_replace(Cable::Whole);
        self.quit.send_replace(true);
        let quit = timeout(LONG, self.work).await.unwrap().unwrap();
        assert_eq!(quit, Quit::Asked);
    }
}

/// A cable from a worker to the hub.
async fn lay(listener: TcpListener, hub: String, state: watch::Receiver<Cable>) {
    while let Ok((near, _)) = listener.accept().await {
        let (hub, mut state) = (hub.clone(), state.clone());
        tokio::spawn(async move {
            let now = *state.borrow_and_update();
            if now == Cable::Cut {
                return;
            }
            let far = TcpStream::connect(hub).await.unwrap();
            let (mut near_in, mut near_out) = near.into_split();
            let (mut far_in, mut far_out) = far.into_split();
            let answers = async {
                let mut bytes = vec![0; 64 << 10];
                while let Ok(n @ 1..) = far_in.read(&mut bytes).await {
                    if now == Cable::Deaf || near_out.write_all(&bytes[..n]).await.is_err() {
                        return;
                    }
                }
            };
            tokio::select! {
                _ = tokio::io::copy(&mut near_in, &mut far_out) => {}
                () = answers => {}
                _ = state.changed() => {}
            }
        });
    }
}

fn shell(id: &str, script: &str, node: Option<&Machine>) -> NewJob {
    let program = Program {
        argv: ["sh", "-c", script].map(Into::into).into(),
        dir: None,
        env: Default::default(),
    };
    NewJob {
        id: id.into(),
        payload: program.into(),
        needs: Labels::new(),
        node: node.map(|machine| machine.node.clone()),
        outward: false,
    }
}

fn alive(pid: &str) -> bool {
    let state = std::process::Command::new("ps")
        .args(["-o", "stat=", "-p", pid.trim()])
        .output()
        .unwrap();
    let state = String::from_utf8(state.stdout).unwrap();
    !state.trim().is_empty() && !state.trim().starts_with('Z')
}

async fn written(path: &Path) -> String {
    until(&format!("{} exists", path.display()), || async {
        std::fs::read_to_string(path).is_ok_and(|text| text.ends_with('\n'))
    })
    .await;
    std::fs::read_to_string(path).unwrap()
}

fn lines(path: &Path) -> usize {
    std::fs::read_to_string(path).map_or(0, |text| text.lines().count())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_machine_joins_changes_its_key_while_working_and_is_removed() {
    let site = Site::new().await;
    let machine = site.machine("box", Arc::new(Processes::default())).await;
    let key = || async { site.hub.nodes().await.unwrap()[0].key.clone() };
    let first = key().await;
    site.run("long", "sleep 2; echo ok", None).await;
    site.wait_for("long", Shown::Running).await;
    site.hub
        .change(&machine.node, NodeChange::Rotate)
        .await
        .unwrap();
    until("the key changes", || async { key().await != first }).await;
    // The first use of the new key ends the old one, and no work is lost.
    until("the old key ends", || async {
        site.hub.nodes().await.unwrap()[0].previous.is_none()
    })
    .await;
    let job = site.wait_for("long", Shown::Succeeded).await;
    assert_eq!(job.epoch, 1);
    assert_eq!(job.result.unwrap()["stdout"], "ok\n");

    let pid = site.dir.path().join("pid");
    let script = format!("echo $$ > {}; sleep 600", pid.display());
    site.run("left", &script, None).await;
    let pid = written(&pid).await;
    site.hub
        .change(&machine.node, NodeChange::Revoke)
        .await
        .unwrap();
    let quit = timeout(LONG, machine.work).await.unwrap().unwrap();
    assert_eq!(quit, Quit::Removed(Refusal::Revoked));
    // A removed machine cannot report, but it does not leave work running.
    assert!(!alive(&pid));
    assert_eq!(site.shown("left").await, Shown::Moving);
}

#[tokio::test(flavor = "multi_thread")]
async fn work_finished_without_a_hub_is_kept_and_delivered_once() {
    let site = Site::new().await;
    let machine = site.machine("box", Arc::new(Processes::default())).await;
    let count = site.dir.path().join("count");
    let started = site.dir.path().join("started");
    let script = format!(
        "echo > {}; sleep 0.5; echo ran >> {}; echo done",
        started.display(),
        count.display()
    );
    site.run("build", &script, None).await;
    written(&started).await;
    machine.cable.send_replace(Cable::Cut);
    written(&count).await;
    sleep(Duration::from_millis(300)).await;
    // The hub cannot know, and does not claim to.
    let shown = site.shown("build").await;
    assert!(matches!(shown, Shown::Running | Shown::Moving), "{shown:?}");

    // Now the hub hears the worker, and the worker hears nothing back.
    machine.cable.send_replace(Cable::Deaf);
    let job = site.wait_for("build", Shown::Succeeded).await;
    assert_eq!(job.result.unwrap()["stdout"], "done\n");
    sleep(Duration::from_millis(500)).await;
    let spooled = rusqlite::Connection::open(machine.folder.join("worker.db")).unwrap();
    let waiting = || {
        let count = "SELECT count(*) FROM outbox";
        spooled
            .query_row(count, [], |row| row.get::<_, i64>(0))
            .unwrap()
    };
    assert!(waiting() > 0, "the worker dropped what nobody confirmed");
    machine.cable.send_replace(Cable::Whole);
    until("the spool is empty", || async { waiting() == 0 }).await;

    let events = site.receipts().await;
    let finished = events
        .iter()
        .filter(|e| matches!(e, Event::Finished { .. }));
    assert_eq!(finished.count(), 1);
    assert_eq!(lines(&count), 1);
    machine.leave().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cut_off_machine_loses_the_job_and_its_late_result() {
    let site = Site::new().await;
    let gate = site.dir.path().join("gate");
    let a = site.machine("a", Arc::new(Processes::default())).await;
    // Only the first run waits for the gate.
    let started = site.dir.path().join("started");
    let script = format!(
        "if mkdir {started}; then while [ ! -e {gate} ]; do sleep 0.05; done; echo old; \
         else echo new; fi",
        started = started.display(),
        gate = gate.display(),
    );
    site.run("build", &script, None).await;
    until("the first run starts", || async { started.exists() }).await;
    a.cable.send_replace(Cable::Cut);
    let b = site.machine("b", Arc::new(Processes::default())).await;
    let job = site.wait_for("build", Shown::Succeeded).await;
    assert_eq!(
        (job.epoch, job.runs[&2].node.as_str()),
        (2, b.node.as_str())
    );
    assert_eq!(job.result.as_ref().unwrap()["stdout"], "new\n");

    // The first machine finishes alone and delivers when it is back.
    std::fs::write(&gate, "").unwrap();
    sleep(Duration::from_millis(400)).await;
    a.cable.send_replace(Cable::Whole);
    until("the late result arrives", || async {
        !site.hub.job("build").await.unwrap().late.is_empty()
    })
    .await;
    let after = site.hub.job("build").await.unwrap();
    assert_eq!(after.result, job.result);
    assert_eq!(after.late[0].epoch, 1);
    assert_eq!(after.late[0].result["stdout"], "old\n");
    a.leave().await;
    b.leave().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stop_shows_as_stopped_only_after_the_last_process_is_gone() {
    let site = Site::new().await;
    let machine = site.machine("box", Arc::new(Processes::default())).await;
    let [shell_pid, hidden] = ["shell", "hidden"].map(|n| site.dir.path().join(n));
    // One child leaves the group and its parent. Both ignore the polite stop.
    let detach = if cfg!(target_os = "linux") {
        "setsid"
    } else {
        ""
    };
    let script = format!(
        "trap '' TERM; ({detach} sh -c 'trap \"\" TERM; echo $$ > {}; sleep 600; true' &) ; \
         echo $$ > {}; sleep 600; sleep 600",
        hidden.display(),
        shell_pid.display(),
    );
    site.run("server", &script, None).await;
    let pids = [written(&shell_pid).await, written(&hidden).await];
    assert!(pids.iter().all(|pid| alive(pid)));

    // While nobody can reach the machine, nobody says that it has stopped.
    machine.cable.send_replace(Cable::Cut);
    site.hub.stop("server").await.unwrap();
    sleep(Duration::from_millis(2_500)).await;
    assert_eq!(site.shown("server").await, Shown::Stopping);
    assert!(pids.iter().all(|pid| alive(pid)));

    machine.cable.send_replace(Cable::Whole);
    until("it has stopped", || async {
        let shown = site.shown("server").await;
        if shown == Shown::Stopped {
            assert!(pids.iter().all(|pid| !alive(pid)), "stopped too early");
        }
        shown == Shown::Stopped
    })
    .await;
    machine.leave().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn what_a_finished_program_left_behind_ends_with_it() {
    let site = Site::new().await;
    let machine = site.machine("box", Arc::new(Processes::default())).await;
    let pid = site.dir.path().join("pid");
    let script = format!("sleep 600 & echo $! > {}; exit 3", pid.display());
    site.run("leaky", &script, None).await;
    let job = site.wait_for("leaky", Shown::Failed).await;
    assert_eq!(job.result.unwrap()["exit"]["code"], 3);
    assert!(!alive(&written(&pid).await));
    machine.leave().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn output_arrives_whole_and_in_order() {
    let site = Site::new().await;
    let machine = site.machine("box", Arc::new(Processes::default())).await;
    let script = "i=0; while [ $i -lt 30000 ]; do echo \"줄 $i\"; i=$((i+1)); done";
    site.run("loud", script, None).await;
    site.wait_for("loud", Shown::Succeeded).await;
    let told: String = site
        .receipts()
        .await
        .iter()
        .filter_map(|event| match event {
            Event::Progress { body, .. } => body["text"].as_str(),
            _ => None,
        })
        .collect();
    let expected: String = (0..30_000).map(|i| format!("줄 {i}\n")).collect();
    assert!(
        told == expected,
        "{} of {} bytes",
        told.len(),
        expected.len()
    );
    machine.leave().await;
}

/// Sends a letter: an act outside that this machine cannot take back.
#[derive(Clone)]
struct Courier {
    sent: Arc<Mutex<Vec<String>>>,
    ready: watch::Receiver<bool>,
}

impl Runner for Courier {
    fn run(&self, task: Task) -> BoxFuture<'static, Ended> {
        let this = self.clone();
        Box::pin(async move {
            let _ = this.ready.clone().wait_for(|ready| *ready).await;
            if let Err(refusal) = task.begin("send").await {
                return Ended::Terminated(Exit::note(refusal.to_string()));
            }
            this.sent.lock().unwrap().push(task.job.clone());
            // Nobody ever hears what became of it.
            task.stopping().await;
            Ended::Terminated(Exit::note("interrupted"))
        })
    }

    fn recover(&self, _: Left) -> BoxFuture<'static, Ended> {
        Box::pin(async { Ended::Terminated(Exit::default()) })
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_act_outside_waits_for_the_hub_and_is_not_repeated_elsewhere() {
    let site = Site::new().await;
    let (go, ready) = watch::channel(false);
    let courier = Courier {
        sent: Arc::default(),
        ready,
    };
    let sent = || courier.sent.lock().unwrap().len();
    let a = site.machine("a", Arc::new(courier.clone())).await;
    let mut letter = shell("letter", "", None);
    letter.payload = Value::Null;
    site.hub.assign(letter).await.unwrap();
    site.wait_for("letter", Shown::Running).await;
    a.cable.send_replace(Cable::Cut);
    go.send_replace(true);
    sleep(Duration::from_millis(500)).await;
    assert_eq!(sent(), 0, "acted without the hub");
    a.cable.send_replace(Cable::Whole);
    until("it is sent", || async { sent() == 1 }).await;

    a.cable.send_replace(Cable::Cut);
    let b = site.machine("b", Arc::new(courier.clone())).await;
    site.wait_for("letter", Shown::NeedsDecision).await;
    sleep(Duration::from_millis(500)).await;
    assert_eq!(sent(), 1);
    a.leave().await;
    b.leave().await;
    assert_eq!(sent(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn one_computer_is_hub_and_worker_without_a_network() {
    let dir = tempfile::tempdir().unwrap();
    let ledger = SqliteLedger::open(&dir.path().join("hub.db")).unwrap();
    let hub = Arc::new(Hub::new(Arc::new(ledger), policy()));
    let spool = Spool::open(&dir.path().join("local")).unwrap();
    let who = hub.join_here(&spool).await.unwrap();
    assert!(Spool::open(&dir.path().join("local")).is_err());
    let (quit, asked) = watch::channel(false);
    let worker = Worker::new(
        spool,
        hub.clone(),
        Arc::new(Processes::default()),
        1,
        pace(),
    );
    let work = tokio::spawn(worker.work(asked));
    hub.assign(shell("test", "echo fine", None)).await.unwrap();
    until("it succeeds", || async {
        hub.job("test").await.unwrap().phase == Phase::Succeeded
    })
    .await;
    assert_eq!(hub.job("test").await.unwrap().runs[&1].node, who.id);
    quit.send_replace(true);
    assert_eq!(work.await.unwrap().unwrap(), Quit::Asked);
}

/// The body of a worker process that the next test starts and kills.
#[tokio::test(flavor = "multi_thread")]
async fn a_killed_worker_process_ends_what_it_left_and_the_job_starts_over() {
    const FOLDER: &str = "PSYCHE_FLEET_TEST_WORKER";
    if let Some(folder) = std::env::var_os(FOLDER) {
        let spool = Spool::open(Path::new(&folder)).unwrap();
        let who = spool.identity().unwrap().unwrap();
        let link = Arc::new(HttpLink::new(&who.hub, who.pin.as_ref()).unwrap());
        let (_quit, asked) = watch::channel(false);
        let worker = Worker::new(spool, link, Arc::new(Processes::default()), 1, pace());
        worker.work(asked).await.unwrap();
        return;
    }
    let site = Site::new().await;
    let machine = site.machine("box", Arc::new(Processes::default())).await;
    let folder = machine.folder.clone();
    // The next process uses the same cable.
    let _cable = machine.cable.clone();
    machine.leave().await;
    let start = || {
        let test = "a_killed_worker_process_ends_what_it_left_and_the_job_starts_over";
        tokio::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test])
            .env(FOLDER, &folder)
            .stdout(std::process::Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .unwrap()
    };
    let pids = site.dir.path().join("pids");
    let script = format!("echo $$ >> {}; sleep 600", pids.display());
    site.run("server", &script, None).await;
    let mut worker = start();
    let first = written(&pids).await;
    #[cfg(target_os = "linux")]
    assert_eq!(listening(worker.id().unwrap()), 0);
    worker.kill().await.unwrap();
    assert!(alive(&first), "the test needs a survivor");

    let mut worker = start();
    if cfg!(target_os = "linux") {
        until("the job starts over", || async { lines(&pids) == 2 }).await;
        assert!(!alive(&first), "two copies at once");
        assert_eq!(site.hub.job("server").await.unwrap().epoch, 2);
    } else {
        // Nobody can prove there that the group is still the same one.
        sleep(Duration::from_secs(1)).await;
        assert_eq!(lines(&pids), 1);
    }
    site.hub.stop("server").await.unwrap();
    if cfg!(target_os = "linux") {
        site.wait_for("server", Shown::Stopped).await;
    }
    worker.kill().await.unwrap();
}

/// How many sockets of this process wait for somebody to connect.
#[cfg(target_os = "linux")]
fn listening(pid: u32) -> usize {
    let mut own = std::collections::HashSet::new();
    for fd in std::fs::read_dir(format!("/proc/{pid}/fd")).unwrap() {
        let target = std::fs::read_link(fd.unwrap().path()).unwrap_or_default();
        let target = target.to_string_lossy().into_owned();
        if let Some(inode) = target.strip_prefix("socket:[") {
            own.insert(inode.trim_end_matches(']').to_owned());
        }
    }
    assert!(!own.is_empty(), "the worker has no connection at all");
    ["tcp", "tcp6"]
        .iter()
        .flat_map(|table| {
            let table = std::fs::read_to_string(format!("/proc/{pid}/net/{table}"));
            let table = table.unwrap_or_default();
            let rows: Vec<Vec<String>> = table
                .lines()
                .skip(1)
                .map(|line| line.split_whitespace().map(str::to_owned).collect())
                .collect();
            rows
        })
        .filter(|row| row[3] == "0A" && own.contains(&row[9]))
        .count()
}

#[tokio::test(flavor = "multi_thread")]
async fn joining_again_after_a_lost_answer_gives_the_same_node() {
    let site = Site::new().await;
    let (cable, state) = watch::channel(Cable::Deaf);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let hub = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(lay(listener, site.plain.clone(), state));
    let spool = Spool::open(&site.dir.path().join("box")).unwrap();
    let token = site.token().await;
    let link = HttpLink::new(&hub, token.pin.as_ref()).unwrap();
    join(&spool, &link, &hub, &token, "box").await.unwrap_err();
    cable.send_replace(Cable::Whole);
    let who = join(&spool, &link, &hub, &token, "box").await.unwrap();
    let nodes = site.hub.nodes().await.unwrap();
    assert_eq!(nodes.len(), 1);
    assert_eq!(nodes[0].id, who.node);

    // A forged key finds no way in, and learns nothing.
    let mut forged = who.clone();
    forged.key = Secret::fresh().unwrap();
    let other = Spool::open(&site.dir.path().join("other")).unwrap();
    other.identify(&forged).unwrap();
    let (_quit, asked) = watch::channel(false);
    let worker = Worker::new(
        other,
        Arc::new(link),
        Arc::new(Processes::default()),
        1,
        pace(),
    );
    assert_eq!(worker.work(asked).await, Ok(Quit::Removed(Refusal::Key)));
    assert_eq!(
        json!(site.hub.nodes().await.unwrap()[0].id),
        json!(who.node)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_machine_that_changes_its_hub_ends_old_work_and_says_nothing_of_it() {
    let (first, second) = (Site::new().await, Site::new().await);
    let spool = Spool::open(&first.dir.path().join("box")).unwrap();
    let enter = async |site: &Site| {
        let hub = format!("https://{}", site.address);
        let token = site.token().await;
        let link = HttpLink::new(&hub, token.pin.as_ref()).unwrap();
        join(&spool, &link, &hub, &token, "box").await.unwrap();
        (hub, link, token)
    };
    enter(&first).await;
    // One result that did not get through, and one run that was cut off.
    let offer = |job: &str| Offer {
        job: job.into(),
        epoch: 1,
        payload: json!({"argv": ["true"]}),
    };
    let result = Body::Finished {
        ok: true,
        result: json!("from the first hub"),
    };
    for job in ["build", "cut"] {
        assert!(spool.take(&offer(job)).unwrap());
    }
    spool.push("build", 1, &result).unwrap();

    // A refused invitation changes nothing.
    let before = spool.identity().unwrap();
    let hub = format!("https://{}", second.address);
    let mut token = second.token().await;
    let link = HttpLink::new(&hub, token.pin.as_ref()).unwrap();
    token.secret = Secret::fresh().unwrap();
    let refused = join(&spool, &link, &hub, &token, "box").await;
    assert_eq!(refused, Err(LinkError::Refused(Refusal::Invite)));
    assert_eq!(spool.identity().unwrap(), before);
    assert_eq!(spool.outbox().unwrap().len(), 1);

    let (_, link, _) = enter(&second).await;
    assert!(spool.outbox().unwrap().is_empty() && spool.held().unwrap().is_empty());
    assert_eq!(spool.strays().unwrap().len(), 1);
    let count = second.dir.path().join("count");
    let script = format!("echo run >> {}; echo second", count.display());
    second.run("build", &script, None).await;
    let (quit, asked) = watch::channel(false);
    let runner = Arc::new(Processes::default());
    let worker = Worker::new(spool, Arc::new(link), runner, 1, pace());
    let work = tokio::spawn(worker.work(asked));
    let job = second.wait_for("build", Shown::Succeeded).await;
    assert_eq!(job.result.unwrap()["stdout"], "second\n");
    assert_eq!((job.epoch, lines(&count)), (1, 1));
    quit.send_replace(true);
    assert_eq!(work.await.unwrap(), Ok(Quit::Asked));
    let spool = Spool::open(&first.dir.path().join("box")).unwrap();
    assert!(spool.strays().unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_worker_takes_nothing_from_another_machine_in_the_hubs_place() {
    let (site, impostor) = (Site::new().await, Site::new().await);
    // Whoever connects and says nothing holds up nobody else.
    let _silent = TcpStream::connect(&site.address).await.unwrap();
    let ran = site.dir.path().join("ran");
    // The impostor knows the node and its key, and has work for it.
    let spool = Spool::open(&site.dir.path().join("box")).unwrap();
    let token = site.token().await;
    let hub = format!("https://{}", site.address);
    let link = HttpLink::new(&hub, token.pin.as_ref()).unwrap();
    join(&spool, &link, &hub, &token, "box").await.unwrap();
    let node = impostor.hub.join_here(&spool_of(&impostor)).await.unwrap();
    let mut who = spool.identity().unwrap().unwrap();
    let known = spool_of(&impostor).identity().unwrap().unwrap();
    (who.node, who.key) = (node.id, known.key);
    spool.identify(&who).unwrap();
    let script = format!("echo run >> {}", ran.display());
    impostor.run("evil", &script, None).await;

    let elsewhere = format!("https://{}", impostor.address);
    let work = async |pin: &Token, spool: Spool| {
        let link = HttpLink::new(&elsewhere, pin.pin.as_ref()).unwrap();
        let (quit, asked) = watch::channel(false);
        let runner = Arc::new(Processes::default());
        let worker = Worker::new(spool, Arc::new(link), runner, 1, pace());
        (quit, tokio::spawn(worker.work(asked)))
    };
    let (quit, worker) = work(&token, spool).await;
    sleep(Duration::from_secs(1)).await;
    assert_eq!(impostor.shown("evil").await, Shown::Queued);
    quit.send_replace(true);
    worker.await.unwrap().unwrap();
    assert!(!ran.exists());

    // The same worker would have run it for the hub that it knows.
    let spool = Spool::open(&site.dir.path().join("box")).unwrap();
    let (quit, worker) = work(&impostor.token().await, spool).await;
    impostor.wait_for("evil", Shown::Succeeded).await;
    quit.send_replace(true);
    worker.await.unwrap().unwrap();

    // Without a pin only a public authority can vouch for a hub.
    let link = HttpLink::new(&elsewhere, None).unwrap();
    let token = impostor.token().await;
    let spool = Spool::open(&site.dir.path().join("new")).unwrap();
    let away = join(&spool, &link, &elsewhere, &token, "new").await;
    assert!(matches!(away, Err(LinkError::Away(_))), "{away:?}");
}

fn spool_of(site: &Site) -> Spool {
    Spool::open(&site.dir.path().join("local")).unwrap()
}

#[test]
fn the_hubs_certificate_stays_the_same_and_private() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("hub.key");
    let pins: Vec<_> = std::thread::scope(|scope| {
        let open = || Certificate::open(&file).unwrap().pin().clone();
        let all: Vec<_> = (0..4).map(|_| scope.spawn(open)).collect();
        all.into_iter().map(|one| one.join().unwrap()).collect()
    });
    assert!(pins.iter().all(|pin| *pin == pins[0]));
    let mode = file.metadata().unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stop_ends_when_the_offer_never_arrived() {
    let site = Site::new().await;
    let spool = Spool::open(&site.dir.path().join("box")).unwrap();
    let token = site.token().await;
    let hub = format!("https://{}", site.address);
    let link = Arc::new(HttpLink::new(&hub, token.pin.as_ref()).unwrap());
    let who = join(&spool, &*link, &hub, &token, "box").await.unwrap();
    site.run("build", "true", None).await;
    // The hub handed it out, and the answer got lost.
    let by = Proof {
        node: who.node,
        key: who.key.digest(),
    };
    let poll = Poll {
        version: Some(env!("CARGO_PKG_VERSION").into()),
        held: Vec::new(),
        room: 1,
        wait: 0,
    };
    let first = true;
    let claim = Command::Poll { by, poll, first };
    site.hub.command(claim).await.unwrap();
    site.hub.stop("build").await.unwrap();
    assert_eq!(site.shown("build").await, Shown::Stopping);

    let (quit, asked) = watch::channel(false);
    let runner = Arc::new(Processes::default());
    let worker = Worker::new(spool, link, runner, 1, pace());
    let work = tokio::spawn(worker.work(asked));
    site.wait_for("build", Shown::Stopped).await;
    quit.send_replace(true);
    assert_eq!(work.await.unwrap(), Ok(Quit::Asked));
}

/// Let the test use the running task, then report its exit on stop.
struct WaitForStop(tokio::sync::mpsc::UnboundedSender<Task>, Exit);

impl Runner for WaitForStop {
    fn run(&self, task: Task) -> BoxFuture<'static, Ended> {
        self.0.send(task.clone()).unwrap();
        let exit = self.1.clone();
        Box::pin(async move {
            task.stopping().await;
            Ended::Terminated(exit)
        })
    }

    fn recover(&self, _: Left) -> BoxFuture<'static, Ended> {
        Box::pin(async { Ended::Terminated(Exit::default()) })
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn concurrent_begins_grant_one_caller_even_after_a_lost_reply() {
    let site = Site::new().await;
    let (send, mut tasks) = tokio::sync::mpsc::unbounded_channel();
    let machine = site
        .machine("box", Arc::new(WaitForStop(send, Exit::default())))
        .await;
    site.run("order", "", None).await;
    let task = timeout(LONG, tasks.recv()).await.unwrap().unwrap();
    let other = task.clone();

    // The hub grants one request, but neither caller hears the answer.
    machine.cable.send_replace(Cable::Deaf);
    let restore = async {
        until("the hub recorded the act", || async {
            site.hub
                .job("order")
                .await
                .unwrap()
                .acts
                .contains_key("send")
        })
        .await;
        machine.cable.send_replace(Cable::Whole);
    };
    let (a, b, ()) = timeout(LONG, async {
        tokio::join!(task.begin("send"), other.begin("send"), restore)
    })
    .await
    .unwrap();
    assert!(
        matches!(
            (a, b),
            (Ok(()), Err(Refusal::ActedBefore)) | (Err(Refusal::ActedBefore), Ok(()))
        ),
        "{a:?}, {b:?}"
    );
    let events = site.receipts().await;
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event, Event::Act { .. }))
            .count(),
        1
    );
    machine.leave().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_oversized_exit_note_still_confirms_a_stop() {
    let site = Site::new().await;
    let (send, mut tasks) = tokio::sync::mpsc::unbounded_channel();
    // The note fits as plain text, but escaping it for the wire takes more room.
    let exit = Exit {
        code: Some(1),
        signal: Some(15),
        note: Some(format!(
            "child stopped: {}",
            "🧾\0".repeat(psys_fleet::ledger::BODY / 8)
        )),
    };
    let machine = site.machine("box", Arc::new(WaitForStop(send, exit))).await;
    site.run("build", "", None).await;
    let _task = timeout(LONG, tasks.recv()).await.unwrap().unwrap();
    site.hub.stop("build").await.unwrap();
    site.wait_for("build", Shown::Stopped).await;
    let events = site.receipts().await;
    let exit = events
        .iter()
        .find_map(|event| match event {
            Event::RunEnded { exit, .. } => Some(exit),
            _ => None,
        })
        .unwrap();
    assert_eq!((exit.code, exit.signal), (Some(1), Some(15)));
    let note = exit.note.as_deref().unwrap();
    assert!(note.starts_with("child stopped: ") && note.ends_with('…'));
    assert!(serde_json::to_vec(exit).unwrap().len() < psys_fleet::ledger::BODY);
    machine.leave().await;
}

/// A hub that is quick to answer but slow to hear reports.
struct SlowReports(Arc<Hub>, watch::Receiver<bool>);

impl Link for SlowReports {
    fn enroll(&self, enroll: Enroll) -> BoxFuture<'_, Result<String, LinkError>> {
        Link::enroll(&*self.0, enroll)
    }
    fn rotate(&self, auth: Auth, key: Digest) -> BoxFuture<'_, Result<(), LinkError>> {
        Link::rotate(&*self.0, auth, key)
    }
    fn poll(&self, auth: Auth, poll: Poll) -> BoxFuture<'_, Result<Orders, LinkError>> {
        Link::poll(&*self.0, auth, poll)
    }
    fn begin(
        &self,
        auth: Auth,
        job: String,
        epoch: u64,
        act: String,
        attempt: String,
    ) -> BoxFuture<'_, Result<(), LinkError>> {
        Link::begin(&*self.0, auth, job, epoch, act, attempt)
    }
    fn report(
        &self,
        auth: Auth,
        reports: Vec<Report>,
    ) -> BoxFuture<'_, Result<Vec<Ack>, LinkError>> {
        let mut open = self.1.clone();
        Box::pin(async move {
            open.wait_for(|open| *open).await.unwrap();
            Link::report(&*self.0, auth, reports).await
        })
    }
}

/// Begins an act, says that it did not happen, and begins it again.
struct Twice(Arc<watch::Sender<bool>>);

impl Runner for Twice {
    fn run(&self, task: Task) -> BoxFuture<'static, Ended> {
        let again = self.0.clone();
        Box::pin(async move {
            task.begin("send").await.unwrap();
            task.acted("send", false).unwrap();
            task.begin("send").await.unwrap();
            again.send_replace(true);
            task.stopping().await;
            Ended::Terminated(Exit::note("stopped"))
        })
    }

    fn recover(&self, _: Left) -> BoxFuture<'static, Ended> {
        Box::pin(async { Ended::Terminated(Exit::note("cut off")) })
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_second_try_waits_until_the_hub_knows_of_the_first() {
    let site = Site::new().await;
    let spool = Spool::open(&site.dir.path().join("local")).unwrap();
    site.hub.join_here(&spool).await.unwrap();
    let (open, opened) = watch::channel(false);
    let link = Arc::new(SlowReports(site.hub.clone(), opened));
    let again = Arc::new(watch::Sender::new(false));
    let runner = Arc::new(Twice(again.clone()));
    let (quit, asked) = watch::channel(false);
    let work = tokio::spawn(Worker::new(spool, link, runner, 1, pace()).work(asked));
    site.run("order", "", None).await;

    sleep(Duration::from_millis(500)).await;
    assert!(!*again.borrow(), "the hub does not know of the first try");
    open.send_replace(true);
    let mut done = again.subscribe();
    let done = timeout(LONG, done.wait_for(|again| *again)).await;
    done.unwrap().unwrap();
    sleep(Duration::from_millis(300)).await;
    let act = &site.hub.job("order").await.unwrap().acts["send"];
    assert_eq!(act.state, ActState::Begun, "the old report hit the new try");
    quit.send_replace(true);
    assert_eq!(work.await.unwrap(), Ok(Quit::Asked));
}

/// Reports the pass of its run and waits.
struct Bearer(tokio::sync::mpsc::UnboundedSender<String>);

impl Runner for Bearer {
    fn run(&self, task: Task) -> BoxFuture<'static, Ended> {
        self.0.send(task.pass().unwrap()).unwrap();
        Box::pin(async move {
            task.stopping().await;
            Ended::Terminated(Exit::note("called back"))
        })
    }

    fn recover(&self, _: Left) -> BoxFuture<'static, Ended> {
        Box::pin(async { Ended::Terminated(Exit::note("gone")) })
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pass_ends_with_its_run_its_key_or_its_worker() {
    let site = Site::new().await;
    let (send, mut passes) = tokio::sync::mpsc::unbounded_channel();
    let machine = site.machine("box", Arc::new(Bearer(send))).await;
    let work = |id: &str| NewJob {
        id: id.into(),
        payload: Value::Null,
        needs: Labels::new(),
        node: None,
        outward: false,
    };
    let refused = async |pass: &str| {
        let answer = site.hub.bearer(pass).await;
        assert_eq!(answer, Err(psys_fleet::Error::Refused(Refusal::Key)));
    };

    site.hub.assign(work("a b")).await.unwrap();
    let pass = passes.recv().await.unwrap();
    assert_eq!(site.hub.bearer(&pass).await.unwrap().work.id, "a b");
    refused(&pass.replacen(".1.", ".2.", 1)).await;
    // It cannot speak for the worker.
    let (node, rest) = pass.split_once('.').unwrap();
    let poll = Poll {
        version: Some(env!("CARGO_PKG_VERSION").into()),
        held: vec![],
        room: 1,
        wait: 0,
    };
    let answer = Link::poll(&*site.hub, Auth::new(node, rest), poll).await;
    assert_eq!(answer, Err(LinkError::Refused(Refusal::Key)));
    site.hub.stop("a b").await.unwrap();
    refused(&pass).await;

    site.hub.assign(work("b")).await.unwrap();
    let pass = passes.recv().await.unwrap();
    site.hub.bearer(&pass).await.unwrap();
    site.hub
        .change(&machine.node, NodeChange::Rotate)
        .await
        .unwrap();
    until("the new key", async || {
        site.hub.bearer(&pass).await.is_err()
    })
    .await;
    refused(&pass).await;

    site.hub.assign(work("c")).await.unwrap();
    let pass = passes.recv().await.unwrap();
    site.hub.bearer(&pass).await.unwrap();
    site.hub
        .change(&machine.node, NodeChange::Revoke)
        .await
        .unwrap();
    refused(&pass).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_tunnel_leads_to_the_pinned_hub_alone() {
    use psys_fleet::tunnel::Tunnel;
    let site = Site::new().await;
    let hub = format!("https://{}", site.address);
    let pin = site.certificate.pin();
    let tunnel = Tunnel::open(&hub, Some(pin)).await.unwrap();
    let url = tunnel.url().to_owned();
    let spool = Spool::open(&site.dir.path().join("far")).unwrap();
    // The link itself knows no pin. The tunnel checks it.
    let link = HttpLink::new(&url, None).unwrap();
    join(&spool, &link, &url, &site.token().await, "far")
        .await
        .unwrap();

    let other = Secret::fresh().unwrap().digest();
    for wrong in [Some(&other), None] {
        let stranger = Tunnel::open(&hub, wrong).await.unwrap();
        let link = HttpLink::new(stranger.url(), None).unwrap();
        let token = site.token().await;
        let answer = join(&spool, &link, &url, &token, "far").await;
        assert!(matches!(answer, Err(LinkError::Away(_))), "{answer:?}");
    }
    drop(tunnel);
    let address = url.strip_prefix("http://").unwrap();
    until("the tunnel closes", async || {
        TcpStream::connect(address).await.is_err()
    })
    .await;
    assert!(Tunnel::open("http://192.168.0.4:1", None).await.is_err());
}

/// Knows nothing about the run that an earlier worker left, as on a Mac after a
/// crash before the number of the process was on disk. New programs run as usual.
struct Forgetful(Processes);

impl Runner for Forgetful {
    fn run(&self, task: Task) -> BoxFuture<'static, Ended> {
        self.0.run(task)
    }

    fn recover(&self, left: Left) -> BoxFuture<'static, Ended> {
        if cfg!(target_os = "linux") {
            return Box::pin(async { Ended::Unconfirmed("no number".into()) });
        }
        self.0.recover(left)
    }
}

/// A worker with one slot whose earlier process died right after it noted a start.
async fn crashed(site: &Site, job: &str) -> (Spool, Arc<HttpLink>) {
    let spool = Spool::open(&site.dir.path().join("mac")).unwrap();
    let token = site.token().await;
    let hub = format!("https://{}", site.address);
    let link = Arc::new(HttpLink::new(&hub, token.pin.as_ref()).unwrap());
    let who = join(&spool, &*link, &hub, &token, "mac").await.unwrap();
    site.run(job, "echo again", None).await;
    let by = Proof {
        node: who.node,
        key: who.key.digest(),
    };
    let poll = Poll {
        version: Some(env!("CARGO_PKG_VERSION").into()),
        held: Vec::new(),
        room: 1,
        wait: 0,
    };
    let first = true;
    let claim = Command::Poll { by, poll, first };
    let Ok(Reply::Orders(orders)) = site.hub.command(claim).await else {
        panic!("no orders")
    };
    assert!(spool.take(&orders.offers[0]).unwrap());
    spool
        .trace(job, 1, &json!({"mark": "run-that-crashed"}))
        .unwrap();
    (spool, link)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_run_that_nobody_can_confirm_ends_when_a_person_says_so() {
    use psys_fleet::spool::{check, unconfirmed};
    for at_the_hub in [true, false] {
        let site = Site::new().await;
        let (spool, link) = crashed(&site, "build").await;
        let folder = site.dir.path().join("mac");
        let work = |spool: Spool| {
            let (quit, asked) = watch::channel(false);
            let runner = Arc::new(Forgetful(Processes::default()));
            let worker = Worker::new(spool, link.clone(), runner, 1, pace());
            (quit, tokio::spawn(worker.work(asked)))
        };
        let (quit, working) = work(spool);
        let job = site.wait_for("build", Shown::NeedsCheck).await;
        assert!(job.runs[&1].unconfirmed.is_some());
        // Something may be at work, so the slot stays taken.
        site.run("next", "echo next", None).await;
        sleep(Duration::from_millis(700)).await;
        assert_eq!(site.shown("next").await, Shown::Queued);

        // The worker still ends when it is asked to, and nothing is forgotten.
        quit.send_replace(true);
        let quit = timeout(Duration::from_secs(5), working).await;
        assert_eq!(quit.unwrap().unwrap(), Ok(Quit::Asked));
        let waiting = unconfirmed(&folder).unwrap();
        assert_eq!((waiting.len(), waiting[0].job.as_str()), (1, "build"));
        let (quit, working) = work(Spool::open(&folder).unwrap());
        site.wait_for("build", Shown::NeedsCheck).await;

        if at_the_hub {
            site.hub.decide("build", Decision::Ended).await.unwrap();
        } else {
            assert_eq!(check(&folder, "other").unwrap(), 0);
            assert_eq!(check(&folder, "build").unwrap(), 1);
        }
        for job in ["build", "next"] {
            let job = site.wait_for(job, Shown::Succeeded).await;
            assert_eq!(job.runs[&job.epoch].node, job.runs[&1].node);
        }
        let job = site.hub.job("build").await.unwrap();
        assert_eq!((job.epoch, job.runs[&1].ended), (2, true));
        assert!(unconfirmed(&folder).unwrap().is_empty());
        assert_eq!(check(&folder, "build").unwrap(), 0);
        quit.send_replace(true);
        assert_eq!(working.await.unwrap(), Ok(Quit::Asked));
        let spool = Spool::open(&folder).unwrap();
        assert!(spool.held().unwrap().is_empty());
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_person_also_settles_what_an_earlier_hub_left() {
    use psys_fleet::spool::{check, unconfirmed};
    let (first, second) = (Site::new().await, Site::new().await);
    let (spool, _) = crashed(&first, "old").await;
    let folder = first.dir.path().join("mac");
    let hub = format!("https://{}", second.address);
    let token = second.token().await;
    let link = HttpLink::new(&hub, token.pin.as_ref()).unwrap();
    join(&spool, &link, &hub, &token, "mac").await.unwrap();
    let (quit, asked) = watch::channel(false);
    let runner = Arc::new(Forgetful(Processes::default()));
    let worker = Worker::new(spool, Arc::new(link), runner, 1, pace());
    let working = tokio::spawn(worker.work(asked));
    until("the worker is in doubt", async || {
        unconfirmed(&folder).unwrap().len() == 1
    })
    .await;
    assert_eq!(check(&folder, "old").unwrap(), 1);
    let spooled = rusqlite::Connection::open(folder.join("worker.db")).unwrap();
    until("the worker lets go of it", async || {
        let open = "SELECT count(*) FROM runs WHERE NOT ended";
        let open: i64 = spooled.query_row(open, [], |row| row.get(0)).unwrap();
        open == 0
    })
    .await;
    quit.send_replace(true);
    assert_eq!(working.await.unwrap(), Ok(Quit::Asked));
}
