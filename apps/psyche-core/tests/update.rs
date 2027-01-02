// SPDX-License-Identifier: AGPL-3.0-only
//! Two real builds of Psyche, one migration apart, on a managed PostgreSQL.
//! Run with tests/update.sh, which makes the later build.
use psys_ledger_pg::PostgresSeat;
use psys_storage::{
    forge::{Forge, Kind},
    large_files::Sha256,
    recovery::Ledger,
    server::Server,
};
use sha2::Digest;
use std::{
    env, fs, io,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Output},
    thread::sleep,
    time::{Duration, Instant},
};
use tokio_postgres::{Client, NoTls};

fn hash(bytes: &[u8]) -> String {
    Sha256(sha2::Sha256::digest(bytes).into()).to_string()
}

fn success(out: Output) -> String {
    let error = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{error}");
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

fn failure(out: Output, part: &str) {
    let error = String::from_utf8_lossy(&out.stderr);
    assert!(
        !out.status.success() && error.contains(part),
        "expected {part}, received {error}"
    );
}

fn script(path: &Path, body: &str) {
    fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

struct Installation {
    folder: tempfile::TempDir,
    server: Server,
}

impl Drop for Installation {
    fn drop(&mut self) {
        let _ = self.server.stop();
    }
}

impl Installation {
    fn new() -> Self {
        let programs = PathBuf::from(env::var_os("PSYCHE_POSTGRES_PROGRAMS").unwrap());
        Self::with(&programs, |root| {
            fs::create_dir(root.join("bin")).unwrap();
            fs::copy(
                env::var_os("PSYCHE_EARLIER").unwrap(),
                root.join("bin/psyche"),
            )
            .unwrap();
            // The default place, so nothing here names the folder.
            std::os::unix::fs::symlink(&programs, root.join("bin/postgres")).unwrap();
        })
    }

    /// An unpacked archive in the place of the folder `bin`.
    fn unpacked() -> Self {
        let archive = PathBuf::from(env::var_os("PSYCHE_EARLIER_ARCHIVE").unwrap());
        Self::with(&archive.join("postgres"), |root| {
            success(
                Command::new("cp")
                    .arg("-R")
                    .args([&archive, &root.join("bin")])
                    .output()
                    .unwrap(),
            );
        })
    }

    fn with(programs: &Path, install: impl FnOnce(&Path)) -> Self {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path();
        install(root);
        for path in ["state", "ledger", "sets", "live/data/files"] {
            fs::create_dir_all(root.join(path)).unwrap();
        }
        let settings = serde_json::json!({
            "backups":root.join("sets"),"ledger":root.join("ledger"),"state":root.join("state"),
            "data":root.join("live/data"),"sessions":root.join("live/data/sessions"),"interval_seconds":3600,"keep":2,
            "tables":[["lab.chat","conversation"],["lab.permissions","permission"],
                      ["lab.work","unfinished"],["lab.dates","schedule"],["lab.files","files"]]
        });
        fs::write(root.join("recovery.json"), settings.to_string()).unwrap();
        let server = Server::new(programs, &root.join("home/postgres")).unwrap();
        Self { folder, server }
    }

    fn root(&self) -> &Path {
        self.folder.path()
    }

    fn psyche(&self, args: &[&str]) -> Output {
        self.run("bin/psyche", args)
    }

    fn run(&self, program: &str, args: &[&str]) -> Output {
        let started = Instant::now();
        loop {
            match self.command(program, args).output() {
                // Another test's new process can briefly hold the copied program open.
                Err(error)
                    if error.kind() == io::ErrorKind::ExecutableFileBusy
                        && started.elapsed() < Duration::from_secs(10) =>
                {
                    sleep(Duration::from_millis(10));
                }
                output => break output.unwrap(),
            }
        }
    }

    fn command(&self, program: &str, args: &[&str]) -> Command {
        let mut command = Command::new(self.root().join(program));
        command.env_clear();
        let contract = self.root().join("bin/shop/contract");
        if contract.exists() {
            command.env("PSYCHE_PRODUCT", contract);
        }
        command
            .env("PATH", env::var_os("PATH").unwrap())
            .env("PSYCHE_HOME", self.root().join("home"))
            .env("PSYCHE_SEAT_STORAGE", "")
            .env("PSYCHE_SEAT_POSTGRES", "managed")
            .env("PSYCHE_RECOVERY", self.root().join("recovery.json"))
            .args(args);
        command
    }

    fn update(&self, candidate: &Path) -> Output {
        let sum = hash(&fs::read(candidate).unwrap());
        self.psyche(&["update", candidate.to_str().unwrap(), &sum])
    }

    fn mark(&self, name: &str) -> String {
        fs::read_to_string(self.root().join("bin").join(name))
            .unwrap()
            .trim()
            .to_owned()
    }

    /// When the running database server started.
    async fn started(&self) -> String {
        self.db("psyche")
            .await
            .query_one("SELECT pg_postmaster_start_time()::text", &[])
            .await
            .unwrap()
            .get(0)
    }

    async fn db(&self, name: &str) -> Client {
        let (client, driver) = tokio_postgres::connect(&self.server.connection(name), NoTls)
            .await
            .unwrap();
        tokio::spawn(driver);
        client
    }

    fn ledger(&self) -> Ledger {
        let root = self.root();
        Ledger::open_tracked(&root.join("ledger"), &root.join("state/checkpoint")).unwrap()
    }

    fn forge(&self) -> Forge {
        Forge::new(self.root().join("live/data/git"), self.ledger())
    }

    fn file(&self, bytes: &str) -> PathBuf {
        self.root()
            .join("live/data/files")
            .join(hash(bytes.as_bytes()))
    }

    async fn message(&self, source: &str) -> Option<String> {
        self.db("psyche")
            .await
            .query_opt("SELECT message FROM lab.chat WHERE source=$1", &[&source])
            .await
            .unwrap()
            .map(|row| row.get(0))
    }

    async fn schema(&self, database: &str) -> i32 {
        self.db(database)
            .await
            .query_one("SELECT max(version) FROM psyche_seat.migrations", &[])
            .await
            .unwrap()
            .get(0)
    }

    async fn databases(&self) -> Vec<String> {
        self.db("postgres")
            .await
            .query(
                "SELECT datname::text FROM pg_database WHERE datname LIKE 'psyche_%' ORDER BY 1",
                &[],
            )
            .await
            .unwrap()
            .iter()
            .map(|row| row.get(0))
            .collect()
    }

    /// Live data in every kind of store, with one source already withdrawn.
    async fn populate(&self) {
        let started = success(self.psyche(&["start"]));
        assert_eq!(started, "database ready\ncore ready");
        let mut db = self.db("psyche").await;
        db.batch_execute(
            "CREATE SCHEMA lab;
             CREATE TABLE lab.chat(seat bigint, source text, message text);
             CREATE TABLE lab.permissions(allowed boolean);
             CREATE TABLE lab.work(step int);
             CREATE TABLE lab.dates(due date);
             CREATE TABLE lab.files(seat bigint,source text,bucket text,sha256 text,size bigint);",
        )
        .await
        .unwrap();
        success(self.psyche(&["backup", "init"]));
        db.batch_execute(
            "INSERT INTO psyche_seat.seats(name) VALUES ('lab');
             INSERT INTO psyche_seat.sources VALUES (1,'gone',1,NULL),(1,'regret',1,NULL),(1,'keep',1,NULL);
             INSERT INTO lab.chat VALUES (1,'gone','forgotten early'),(1,'regret','forgotten later'),
                                         (1,'keep','intact');
             INSERT INTO psyche_product.access VALUES (4242,'lab','lab');
             INSERT INTO lab.permissions VALUES (true); INSERT INTO lab.work VALUES (4);
             INSERT INTO lab.dates VALUES ('2030-01-01');",
        )
        .await
        .unwrap();
        for (id, bytes) in [("regret", "a rash letter"), ("keep", "a letter")] {
            fs::write(self.file(bytes), bytes).unwrap();
            db.execute(
                "INSERT INTO lab.files VALUES (1,$1,'files',$2,$3)",
                &[&id, &hash(bytes.as_bytes()), &(bytes.len() as i64)],
            )
            .await
            .unwrap();
        }
        let git = self.forge();
        git.create(&mut db, "lab", Kind::Code, None).await.unwrap();
        let mut branch = git.checkout(&db, "lab", "main", None).await.unwrap();
        branch.write("keep", b"the original").unwrap();
        branch
            .write_from(&db, "secret", b"forgotten later in git", "lab", "regret")
            .await
            .unwrap();
        branch.commit().unwrap();
        branch.push(&mut db).await.unwrap();

        let log = self.ledger();
        let config = self.server.connection("psyche").parse().unwrap();
        let seat = PostgresSeat::open(config, "lab")
            .await
            .unwrap()
            .with_withdrawal_log(move |id, seat, root| log.withdraw(id, seat, root));
        seat.withdraw("gone").await.unwrap();
        db.execute("DELETE FROM lab.chat WHERE source='gone'", &[])
            .await
            .unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run tests/update.sh, which builds the later version"]
async fn a_later_version_migrates_the_data_and_a_rollback_brings_both_back() {
    let f = Installation::new();
    f.populate().await;
    let later = PathBuf::from(env::var_os("PSYCHE_LATER").unwrap());
    let version = success(f.psyche(&["--version"]));
    let before = f.schema("psyche").await;
    failure(f.psyche(&["rollback"]), "no update to take back");

    let reply = success(f.update(&later));
    let set = reply.strip_prefix("updated; recovery set ").unwrap();
    assert_eq!(success(f.psyche(&["--version"])), "psyche 99.0.0");
    assert_eq!(f.schema("psyche").await, before + 1);
    assert_eq!(f.message("keep").await.unwrap(), "intact");
    assert_eq!(f.message("gone").await, None);
    assert_eq!(
        success(f.psyche(&["verify", set])),
        format!("verified {set}")
    );
    assert_eq!(
        success(f.update(&later)),
        "this version is already installed"
    );

    // Life goes on: one more message, and a second thought about an older one.
    {
        let db = f.db("psyche").await;
        db.batch_execute(
            "INSERT INTO psyche_seat.sources(seat,id,revision) VALUES (1,'new',1);
             INSERT INTO lab.chat VALUES (1,'new','said after the update')",
        )
        .await
        .unwrap();
        let log = f.ledger();
        log.withdraw(&log.id().to_string(), "lab", "regret")
            .unwrap();
        db.execute(
            include_str!("../../../crates/storage/migrations/withdraw.sql"),
            &[&1_i64, &"regret"],
        )
        .await
        .unwrap();
        failure(f.psyche(&["rollback"]), "database in use");
    }
    assert_eq!(success(f.psyche(&["--version"])), "psyche 99.0.0");

    let reply = success(f.psyche(&["rollback"]));
    assert_eq!(success(f.psyche(&["--version"])), version);
    assert_eq!(f.schema("psyche").await, before);
    assert_eq!(f.message("keep").await.unwrap(), "intact");
    for withdrawn in ["gone", "regret", "new"] {
        assert_eq!(f.message(withdrawn).await, None, "{withdrawn}");
    }
    assert!(f.file("a letter").exists() && !f.file("a rash letter").exists());
    {
        let db = f.db("psyche").await;
        let branch = f.forge().checkout(&db, "lab", "main", None).await.unwrap();
        assert_eq!(branch.read("keep").await.unwrap(), b"the original");
        let quoted = branch.read("secret").await.unwrap();
        assert_eq!(quoted, b"forgotten later in git");
        let bound = db
            .query_one("SELECT principal FROM psyche_product.access", &[])
            .await
            .unwrap();
        assert_eq!(bound.get::<_, u32>(0), 4242, "local logins stay bound");
        let half: i64 = db
            .query_one(
                "SELECT count(*) FROM information_schema.columns WHERE column_name='moved'",
                &[],
            )
            .await
            .unwrap()
            .get(0);
        assert_eq!(half, 0);
    }
    let [undone] = f.databases().await.try_into().unwrap();
    assert!(undone.starts_with("psyche_undone_") && reply.contains(&undone));
    assert_eq!(f.schema(&undone).await, before + 1);
    failure(f.psyche(&["rollback"]), "no update to take back");
    assert!(f.ledger().pending_review().unwrap().is_some());

    // The earlier version works on, and can be updated again.
    success(f.psyche(&["backup", "run"]));
    success(f.update(&later));
    assert_eq!(f.schema("psyche").await, before + 1);
    assert_eq!(f.message("keep").await.unwrap(), "intact");

    // The later version updates in turn. Going back now means going back to it.
    let newest = f.root().join("newest");
    // The loader ignores what follows the program, but the checksum does not.
    let bytes = [&fs::read(&later).unwrap()[..], b"newest"].concat();
    fs::write(&newest, bytes).unwrap();
    fs::set_permissions(&newest, fs::Permissions::from_mode(0o755)).unwrap();
    success(f.update(&newest));
    // The saved program can do this alone, in case the newest does not start.
    success(f.psyche(&["stop"]));
    success(f.run("state/previous/psyche", &["rollback"]));
    success(f.psyche(&["start"]));
    let installed = fs::read(f.root().join("bin/psyche")).unwrap();
    assert!(installed == fs::read(&later).unwrap());
    assert_eq!(f.schema("psyche").await, before + 1);
    assert_eq!(f.message("keep").await.unwrap(), "intact");
    assert_eq!(success(f.psyche(&["stop"])), "database stopped");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run tests/update.sh, which builds the later version"]
async fn a_failed_migration_never_leaves_a_mixture() {
    let f = Installation::new();
    f.populate().await;
    let later = PathBuf::from(env::var_os("PSYCHE_LATER").unwrap());
    let version = success(f.psyche(&["--version"]));
    let before = f.schema("psyche").await;

    // The migration's second statement fails on this row.
    f.db("psyche")
        .await
        .execute(
            "INSERT INTO psyche_seat.seats(name) VALUES ('blocked')",
            &[],
        )
        .await
        .unwrap();
    failure(f.update(&later), "the earlier version is in place");
    assert_eq!(success(f.psyche(&["--version"])), version);
    assert_eq!(f.schema("psyche").await, before);
    assert_eq!(f.message("keep").await.unwrap(), "intact");
    assert!(f.databases().await.is_empty());
    failure(f.psyche(&["rollback"]), "no update to take back");
    f.db("psyche")
        .await
        .execute("DELETE FROM psyche_seat.seats WHERE name='blocked'", &[])
        .await
        .unwrap();

    // This version commits its migration and only then turns out not to work.
    let broken = f.root().join("broken");
    script(
        &broken,
        &format!(
            "[ \"$1\" = --version ] && echo 'psyche 98.0.0' && exit\n\
             '{}' \"$@\"\necho 'psyche: cannot continue' >&2\nexit 1",
            later.display()
        ),
    );
    failure(f.update(&broken), "its data are back: cannot continue");
    assert_eq!(success(f.psyche(&["--version"])), version);
    assert_eq!(f.schema("psyche").await, before);
    assert_eq!(f.message("keep").await.unwrap(), "intact");
    success(f.update(&later));
    assert_eq!(f.schema("psyche").await, before + 1);
}

/// Psyche's helper programs, the PostgreSQL programs and what a product added
/// belong to one version, so none of them may stay behind.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run tests/update.sh, which builds the later version"]
async fn a_whole_archive_with_a_products_parts_moves_forward_and_back() {
    const PARTS: [&str; 2] = ["postgres/share/mark", "shop/mark"];
    let f = Installation::unpacked();
    f.populate().await;
    let later = PathBuf::from(env::var_os("PSYCHE_LATER_ARCHIVE").unwrap());
    let list = "psyche-archive.json";
    let sum = hash(&fs::read(later.join(list)).unwrap());
    let earlier = fs::read(f.root().join("bin").join(list)).unwrap();
    let worker = fs::read(f.root().join("bin/psyche-worker")).unwrap();
    let version = success(f.psyche(&["--version"]));
    let before = f.schema("psyche").await;
    let started = f.started().await;
    // From inside the folder that is replaced, with every path relative to it.
    success(
        Command::new("cp")
            .arg("-R")
            .args([&later, &f.root().join("candidate")])
            .output()
            .unwrap(),
    );
    let inside = |args: &[&str]| {
        f.command("bin/psyche", args)
            .current_dir(f.root().join("bin"))
            .env("PSYCHE_HOME", "../home")
            .env("PSYCHE_RECOVERY", "../recovery.json")
            .env("PSYCHE_PRODUCT", "shop/contract")
            .output()
            .unwrap()
    };
    let update = || inside(&["update", "../candidate", &sum]);

    let reply = success(update());
    assert!(reply.starts_with("updated; recovery set "), "{reply}");
    assert_eq!(success(f.psyche(&["--version"])), "psyche 99.0.0");
    assert_eq!(f.schema("psyche").await, before + 1);
    assert_eq!(PARTS.map(|part| f.mark(part)), ["later", "later"]);
    assert_ne!(
        fs::read(f.root().join("bin/psyche-worker")).unwrap(),
        worker
    );
    // A person started the server, so it runs again, now with the new programs.
    assert_eq!(success(f.psyche(&["status"])), "database ready");
    let restarted = f.started().await;
    assert_ne!(restarted, started);
    assert_eq!(success(update()), "this version is already installed");
    assert_eq!(f.started().await, restarted, "nothing changed");

    let log = f.ledger();
    log.withdraw(&log.id().to_string(), "lab", "regret")
        .unwrap();
    // The saved archive goes back alone, in case the later one does not start.
    // Somebody using the server delays its restart, but does not lose it.
    let lease = f.server.lease().unwrap();
    failure(
        f.run("state/previous/psyche/psyche", &["rollback"]),
        "run the same command again",
    );
    assert_eq!(f.started().await, restarted);
    drop(lease);
    let reply = success(inside(&["rollback"]));
    assert!(
        reply.starts_with("no update is left to take back"),
        "{reply}"
    );
    failure(f.psyche(&["rollback"]), "no update to take back");
    assert_eq!(success(f.psyche(&["--version"])), version);
    assert_eq!(f.schema("psyche").await, before);
    assert_eq!(PARTS.map(|part| f.mark(part)), ["earlier", "earlier"]);
    assert_eq!(fs::read(f.root().join("bin").join(list)).unwrap(), earlier);
    assert_eq!(
        fs::read(f.root().join("bin/psyche-worker")).unwrap(),
        worker
    );
    assert_ne!(f.started().await, restarted);
    assert_eq!(f.message("keep").await.unwrap(), "intact");
    for withdrawn in ["gone", "regret"] {
        assert_eq!(f.message(withdrawn).await, None, "{withdrawn}");
    }
    assert_eq!(success(f.psyche(&["stop"])), "database stopped");
}
