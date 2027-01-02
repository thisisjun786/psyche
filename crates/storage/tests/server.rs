// SPDX-License-Identifier: AGPL-3.0-only
//! Runs the shipped PostgreSQL programs. Set PSYCHE_POSTGRES_PROGRAMS to the
//! unpacked archive and run as an ordinary user.
#![cfg(unix)]
use psys_storage::server::{Error, Server};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};
use tokio_postgres::{Client, NoTls};

fn programs() -> PathBuf {
    std::env::var_os("PSYCHE_POSTGRES_PROGRAMS")
        .expect("set PSYCHE_POSTGRES_PROGRAMS to the unpacked PostgreSQL archive")
        .into()
}

struct Fixture {
    folder: tempfile::TempDir,
    server: Server,
}

impl Fixture {
    fn new() -> Self {
        let folder = tempfile::tempdir().unwrap();
        // The archive promises to work below a folder with a space.
        let server = Server::new(&programs(), &folder.path().join("a store")).unwrap();
        Self { folder, server }
    }

    fn root(&self) -> PathBuf {
        self.folder.path().join("a store")
    }

    fn pid_file(&self) -> PathBuf {
        self.root().join("data/postmaster.pid")
    }

    fn pid(&self) -> u32 {
        let text = fs::read_to_string(self.pid_file()).unwrap();
        text.lines().next().unwrap().parse().unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = self.server.stop();
    }
}

async fn connect(server: &Server, database: &str) -> Client {
    let (client, driver) = tokio_postgres::connect(&server.connection(database), NoTls)
        .await
        .unwrap();
    tokio::spawn(driver);
    client
}

fn signal(name: &str, pid: u32) {
    let done = Command::new("kill")
        .args([name, &pid.to_string()])
        .status()
        .unwrap();
    assert!(done.success());
}

fn gone(path: &Path) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while path.exists() {
        assert!(Instant::now() < deadline, "{} remains", path.display());
        thread::sleep(Duration::from_millis(20));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_first_start_needs_no_setup_and_a_clean_stop_keeps_the_data() {
    let f = Fixture::new();
    assert!(!f.server.exists() && !f.server.ready().unwrap());
    assert!(!f.server.stop().unwrap());
    assert!(
        !f.root().exists(),
        "asking about a server must not create one"
    );

    f.server.start().unwrap();
    assert!(f.server.ready().unwrap());
    f.server.create("notes").await.unwrap();
    f.server.create("notes").await.unwrap();
    let db = connect(&f.server, "notes").await;
    let row = db
        .query_one(
            "SELECT current_setting('listen_addresses'), current_setting('data_checksums'),
                    current_setting('server_encoding')",
            &[],
        )
        .await
        .unwrap();
    let settings: [&str; 3] = [row.get(0), row.get(1), row.get(2)];
    assert_eq!(settings, ["", "on", "UTF8"]);
    db.batch_execute("CREATE TABLE kept AS SELECT 'intact'::text AS body")
        .await
        .unwrap();
    // A failing statement carries private words. They must not reach the log.
    db.batch_execute("CREATE TABLE one(word text PRIMARY KEY); INSERT INTO one VALUES ('locker')")
        .await
        .unwrap();
    for failing in ["INSERT INTO one VALUES ('locker')", "SELECT 'locker'::int"] {
        db.batch_execute(failing).await.unwrap_err();
    }
    let log = fs::read_to_string(f.server.log()).unwrap();
    assert!(
        log.contains("ready to accept") && !log.contains("locker"),
        "{log}"
    );
    for private in [f.root(), f.root().join("data"), f.root().join("run")] {
        let mode = fs::metadata(&private).unwrap().permissions().mode();
        assert_eq!(mode & 0o077, 0, "{}", private.display());
    }

    // An idle connection must not hold up the stop.
    let pid = f.pid();
    assert!(f.server.stop().unwrap());
    assert!(!f.pid_file().exists() && !Path::new(&format!("/proc/{pid}")).exists());
    let log = fs::read_to_string(f.server.log()).unwrap();
    assert!(log.contains("database system is shut down"), "{log}");
    f.server.start().unwrap();
    let log = fs::read_to_string(f.server.log()).unwrap();
    assert!(!log.contains("not properly shut down"), "{log}");
    let db = connect(&f.server, "notes").await;
    let body: String = db.query_one("TABLE kept", &[]).await.unwrap().get(0);
    assert_eq!(body, "intact");
}

#[test]
fn the_last_lease_stops_the_server_unless_a_person_started_it() {
    let f = Fixture::new();
    let first = f.server.lease().unwrap();
    let pid = f.pid();
    let second = f.server.lease().unwrap();
    assert_eq!(f.pid(), pid);
    assert!(matches!(f.server.stop(), Err(Error::InUse)));
    drop(first);
    assert!(f.server.ready().unwrap());
    drop(second);
    assert!(!f.server.ready().unwrap());
    assert!(!f.pid_file().exists());

    f.server.start().unwrap();
    drop(f.server.lease().unwrap());
    assert!(f.server.ready().unwrap(), "start asked for it to stay");
    // That request ends with the server it was made for.
    signal("-KILL", f.pid());
    let lease = f.server.lease().unwrap();
    drop(lease);
    assert!(!f.server.ready().unwrap());
}

#[test]
fn a_path_with_other_letters_and_dashes_is_recognized() {
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().join("집 - 홈 -D x");
    let f = Fixture {
        server: Server::new(&programs(), &root).unwrap(),
        folder,
    };
    f.server.start().unwrap();
    assert!(f.server.ready().unwrap());
    let pid_file = root.join("data/postmaster.pid");
    let before = fs::read_to_string(&pid_file).unwrap();
    // Taken for stale, the file would be removed and a second server tried.
    drop(f.server.lease().unwrap());
    f.server.start().unwrap();
    assert_eq!(fs::read_to_string(&pid_file).unwrap(), before);
    assert!(f.server.stop().unwrap());
    assert!(!pid_file.exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn many_conversations_fit_and_a_full_server_says_so() {
    let f = Fixture::new();
    f.server.start().unwrap();
    let mut open = Vec::new();
    // Ten for each of thirteen conversations. PostgreSQL's own limit is 100.
    for _ in 0..130 {
        open.push(connect(&f.server, "postgres").await);
    }
    f.server.create("another").await.unwrap();
    drop(open);

    // A person's own server can have any limit.
    let db = connect(&f.server, "postgres").await;
    db.batch_execute("CREATE ROLE guest LOGIN CONNECTION LIMIT 0")
        .await
        .unwrap();
    let guest = f
        .server
        .connection("postgres")
        .replace("user=psyche", "user=guest");
    let refused = tokio_postgres::connect(&guest, NoTls).await.err().unwrap();
    assert!(psys_storage::server::is_full(&refused));
    let said = Error::from(refused).to_string();
    assert!(said.contains("close a conversation"), "{said}");
}

#[test]
fn many_first_starts_at_once_share_one_server() {
    let f = Fixture::new();
    let leases: Vec<_> = thread::scope(|scope| {
        let starts: Vec<_> = (0..8)
            .map(|_| scope.spawn(|| (f.server.lease().unwrap(), f.pid())))
            .collect();
        starts.into_iter().map(|s| s.join().unwrap()).collect()
    });
    assert!(leases.iter().all(|(_, pid)| *pid == leases[0].1));
    // Leaving and arriving at the same time never strands an arrival.
    thread::scope(|scope| {
        for (lease, _) in leases {
            scope.spawn(move || drop(lease));
            scope.spawn(|| {
                let lease = f.server.lease().unwrap();
                assert!(f.server.ready().unwrap());
                drop(lease);
            });
        }
    });
    assert!(!f.server.ready().unwrap());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_killed_server_recovers_its_commits_and_its_leftovers() {
    let f = Fixture::new();
    f.server.start().unwrap();
    let db = connect(&f.server, "postgres").await;
    db.batch_execute("CREATE TABLE kept AS SELECT 7 AS n")
        .await
        .unwrap();
    // A stopped helper outlives the main process and still maps the memory.
    let helper: i32 = db
        .query_one("SELECT pg_backend_pid()", &[])
        .await
        .unwrap()
        .get(0);
    let helper = u32::try_from(helper).unwrap();
    signal("-STOP", helper);
    signal("-KILL", f.pid());
    assert!(f.pid_file().exists());
    let resume = thread::spawn(move || {
        thread::sleep(Duration::from_secs(1));
        signal("-CONT", helper);
    });
    let started = Instant::now();
    f.server.start().unwrap();
    assert!(
        started.elapsed() > Duration::from_millis(900),
        "started beside a process of the killed server"
    );
    resume.join().unwrap();
    let db = connect(&f.server, "postgres").await;
    let n: i32 = db.query_one("TABLE kept", &[]).await.unwrap().get(0);
    assert_eq!(n, 7);
}

#[test]
fn a_reused_process_id_is_neither_trusted_nor_signalled() {
    let f = Fixture::new();
    f.server.start().unwrap();
    let text = fs::read_to_string(f.pid_file()).unwrap();
    signal("-KILL", f.pid());
    // The same file after a reboot, with its number given to another program
    // of this user, even one working in the data folder.
    let mut other = Command::new("sleep")
        .arg("60")
        .current_dir(f.root().join("data"))
        .stdin(Stdio::null())
        .spawn()
        .unwrap();
    let rest = text.split_once('\n').unwrap().1;
    fs::write(f.pid_file(), format!("{}\n{rest}", other.id())).unwrap();
    assert!(!f.server.ready().unwrap());
    assert!(!f.server.stop().unwrap());
    assert!(other.try_wait().unwrap().is_none(), "signalled a stranger");
    f.server.start().unwrap();
    assert_ne!(f.pid(), other.id());
    assert!(other.try_wait().unwrap().is_none());
    other.kill().unwrap();
    other.wait().unwrap();

    // A crash can also leave the file empty.
    signal("-KILL", f.pid());
    fs::write(f.pid_file(), "").unwrap();
    f.server.start().unwrap();
    assert!(f.server.ready().unwrap());
}

#[test]
fn a_server_that_is_still_stopping_is_replaced_not_reused() {
    let f = Fixture::new();
    f.server.start().unwrap();
    let pid = f.pid();
    signal("-INT", pid);
    // Until the server has heard the signal, its own file calls it ready.
    let heard = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while f.server.ready().unwrap() && std::time::Instant::now() < heard {
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    let lease = f.server.lease().unwrap();
    assert!(f.server.ready().unwrap());
    assert_ne!(f.pid(), pid);
    drop(lease);
    gone(&f.pid_file());
}

#[test]
fn an_interrupted_or_impossible_first_start_leaves_no_half_made_database() {
    let f = Fixture::new();
    fs::create_dir_all(f.root().join("data.new/base")).unwrap();
    f.server.start().unwrap();
    assert!(!f.root().join("data.new").exists());

    let programs = f.folder.path().join("broken");
    fs::create_dir_all(programs.join("bin")).unwrap();
    let root = f.folder.path().join("other");
    let server = Server::new(&programs, &root).unwrap();
    assert!(matches!(server.start(), Err(Error::Programs(_))));
    let initdb = programs.join("bin/initdb");
    fs::write(
        &initdb,
        "#!/bin/sh\nfor last; do :; done\nmkdir \"$last\"\necho 'No space left on device' >&2\nexit 1\n",
    )
    .unwrap();
    fs::set_permissions(&initdb, fs::Permissions::from_mode(0o755)).unwrap();
    let error = server.start().unwrap_err().to_string();
    assert!(error.contains("No space left on device"), "{error}");
    assert!(!server.exists() && !root.join("data.new").exists());
}

#[test]
fn damage_and_a_wrong_version_are_errors_and_change_nothing() {
    let f = Fixture::new();
    f.server.start().unwrap();
    f.server.stop().unwrap();
    let version = f.root().join("data/PG_VERSION");
    let current = fs::read_to_string(&version).unwrap();
    fs::write(&version, "9\n").unwrap();
    assert!(matches!(f.server.start(), Err(Error::Version { .. })));
    fs::remove_file(&version).unwrap();
    assert!(f.server.start().is_err());
    fs::write(&version, current).unwrap();
    let control = f.root().join("data/global/pg_control");
    let good = fs::read(&control).unwrap();
    fs::write(&control, vec![0; good.len()]).unwrap();
    let error = f.server.start().unwrap_err().to_string();
    assert!(error.contains("start failed"), "{error}");
    fs::write(&control, good).unwrap();
    f.server.start().unwrap();
}

#[test]
fn paths_that_postgres_cannot_take_are_refused_first() {
    let programs = Path::new("/programs");
    for root in [
        "relative", "/a$b", "/a`b", "/a\"b", "/a,b", "/a\\b", "/a\nb",
    ] {
        let made = Server::new(programs, Path::new(root));
        assert!(matches!(made, Err(Error::Folder(..))), "{root}");
    }
    let long = format!("/{}", "x".repeat(90));
    assert!(Server::new(programs, Path::new(&long)).is_err());
    assert!(Server::new(programs, Path::new("/a b/it's")).is_ok());
}
