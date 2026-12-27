// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use std::process::Command;

fn psyche() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_psyche"));
    command
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap());
    command
}

#[test]
fn no_implicit_backups() {
    let out = psyche().args(["backup", "due"]).output().unwrap();
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).contains("disabled"));
    assert!(
        !psyche()
            .args(["backup", "run"])
            .output()
            .unwrap()
            .status
            .success()
    );
}

use psyche_seat_pg::PostgresSeat;
use psyche_storage::{
    large_files::Sha256,
    recovery::{Ledger, forge::Forge},
};
use sha2::Digest;
use std::{fs, os::unix::fs::PermissionsExt, process::Output};
use tokio_postgres::{Client, Config, NoTls};

async fn connect(config: &Config) -> Client {
    let (client, driver) = config.connect(NoTls).await.unwrap();
    tokio::spawn(driver);
    client
}

fn success(out: Output) -> String {
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

fn failure(out: Output, part: &str) {
    let error = String::from_utf8_lossy(&out.stderr);
    assert!(
        !out.status.success() && error.contains(part),
        "expected {part}, received {error}"
    );
}

fn hash(bytes: &[u8]) -> String {
    Sha256(sha2::Sha256::digest(bytes).into()).to_string()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires a disposable local PostgreSQL with database creation rights and Git"]
async fn operator_round_trip() {
    let url = std::env::var("PSYCHE_RECOVERY_TEST_URL").unwrap();
    let admin = connect(&url.parse().unwrap()).await;
    let names =
        ["live", "trial", "target"].map(|kind| format!("operator_{}_{kind}", std::process::id()));
    let mut urls = Vec::new();
    for name in &names {
        admin
            .batch_execute(&format!("CREATE DATABASE {name}"))
            .await
            .unwrap();
        let address = format!("{}/{name}", url.rsplit_once('/').unwrap().0);
        let config: Config = address.parse().unwrap();
        PostgresSeat::prepare(config.clone()).await.unwrap();
        connect(&config)
            .await
            .batch_execute(
                "CREATE SCHEMA lab;
             CREATE TABLE lab.chat(seat bigint, source text, message text);
             CREATE TABLE lab.permissions(allowed boolean);
             CREATE TABLE lab.work(step int);
             CREATE TABLE lab.dates(due date);
             CREATE TABLE lab.files(seat bigint,source text,bucket text,sha256 text,size bigint);",
            )
            .await
            .unwrap();
        urls.push(address);
    }
    let result = tokio::spawn(exercise(urls)).await;
    for name in names {
        admin
            .batch_execute(&format!("DROP DATABASE {name} WITH (FORCE)"))
            .await
            .unwrap();
    }
    result.unwrap();
}

async fn exercise(urls: Vec<String>) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    for path in ["state", "ledger", "sets", "data", "data/files"] {
        fs::create_dir(root.join(path)).unwrap();
    }
    let config = root.join("recovery.json");
    fs::write(&config, serde_json::json!({
        "backups":root.join("sets"),"ledger":root.join("ledger"),"state":root.join("state"),
        "data":root.join("data"),"interval_seconds":3600,"keep":2,
        "tables":[["lab.chat","conversation"],["lab.permissions","permission"],["lab.work","unfinished"],
                  ["lab.dates","schedule"],["lab.files","files"]]
    }).to_string()).unwrap();
    let installed = root.join("psyche");
    fs::copy(env!("CARGO_BIN_EXE_psyche"), &installed).unwrap();
    let invoke = |args: &[&str]| {
        Command::new(&installed)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("PSYCHE_RECOVERY", &config)
            .env("PSYCHE_SEAT_POSTGRES", &urls[0])
            .env(
                "PSYCHE_TARGET_POSTGRES",
                if args[0] == "update" {
                    &urls[1]
                } else {
                    &urls[2]
                },
            )
            .env("ICARUS_API_KEY", "sentinel-never-archive")
            .args(args)
            .current_dir(root)
            .output()
            .unwrap()
    };
    success(invoke(&["backup", "init"]));
    let source: Config = urls[0].parse().unwrap();
    let (db, driver) = source.connect(NoTls).await.unwrap();
    let closed = tokio::spawn(driver);
    db.batch_execute(
        "INSERT INTO psyche_seat.seats(name) VALUES ('lab');
        INSERT INTO psyche_seat.sources VALUES (1,'gone',1,NULL),(1,'keep',1,NULL);
        INSERT INTO lab.chat VALUES (1,'gone','forgotten'),(1,'keep','intact');
        INSERT INTO lab.permissions VALUES (true); INSERT INTO lab.work VALUES (4);
        INSERT INTO lab.dates VALUES ('2030-01-01');",
    )
    .await
    .unwrap();
    for (id, bytes) in [("gone", "old attachment"), ("keep", "a letter")] {
        let key = hash(bytes.as_bytes());
        fs::write(root.join("data/files").join(&key), bytes).unwrap();
        db.execute(
            "INSERT INTO lab.files VALUES (1,$1,'files',$2,$3)",
            &[&id, &key, &(bytes.len() as i64)],
        )
        .await
        .unwrap();
    }
    let log = Ledger::open_tracked(&root.join("ledger"), &root.join("state/checkpoint")).unwrap();
    let git = Forge::new(root.join("data/git"), log.clone());
    git.create(&db, "lab").await.unwrap();
    let mut branch = git.checkout(&db, "lab", "main", None).await.unwrap();
    branch.write("keep", b"the original").unwrap();
    branch
        .write_from(&db, "secret", b"forgotten text", "lab", "gone")
        .await
        .unwrap();
    branch.commit().unwrap();
    branch.push(&db).await.unwrap();
    let first = success(invoke(&["backup", "due"]));
    assert_eq!(success(invoke(&["backup", "due"])), "not due");
    let set = success(invoke(&["backup", "run"]));
    let latest = success(invoke(&["backup", "run"]));
    assert_eq!(
        success(invoke(&["backup", "list"])),
        format!("{set}\n{latest}")
    );
    assert!(!root.join("sets").join(first).exists());
    let archive = root.join("sets").join(&set);
    success(invoke(&["verify", &set]));
    let dest = root.join("restored");
    let restore = ["restore", &set, dest.to_str().unwrap()];
    let chat = archive.join("lab.chat.copy");
    let bytes = fs::read(&chat).unwrap();
    fs::write(&chat, "broken").unwrap();
    failure(invoke(&restore), "lab.chat.copy");
    assert!(!dest.exists());
    fs::write(&chat, bytes).unwrap();

    let candidate = root.join("next");
    let bad = br#"#!/bin/sh
case "$0" in */new) echo 'psyche 2.0' ;; *) exit 1 ;; esac
"#;
    fs::write(&candidate, bad).unwrap();
    fs::set_permissions(&candidate, fs::Permissions::from_mode(0o755)).unwrap();
    let version = success(invoke(&["--version"]));
    let update = |checksum: &str| invoke(&["update", candidate.to_str().unwrap(), checksum]);
    failure(update(&hash(bad)), "database in use");
    drop(db);
    closed.await.unwrap().unwrap();
    failure(update(&"0".repeat(64)), "SHA-256");
    assert_eq!(success(invoke(&["--version"])), version);
    let file = root.join("data/files").join(hash(b"a letter"));
    fs::remove_file(&file).unwrap();
    failure(update(&hash(bad)), "files/");
    assert_eq!(success(invoke(&["--version"])), version);
    fs::write(file, b"a letter").unwrap();
    failure(update(&hash(bad)), "health");
    assert_eq!(success(invoke(&["--version"])), version);
    let ledger = root.join("ledger/recovery.log");
    let witness = root.join("ledger/recovery.head");
    let old = (fs::read(&ledger).unwrap(), fs::read(&witness).unwrap());
    let writer = PostgresSeat::open(source.clone(), "lab")
        .await
        .unwrap()
        .with_withdrawal_log(move |id, seat, root| log.withdraw(id, seat, root));
    writer.withdraw("gone").await.unwrap();
    drop(writer);
    let current = (fs::read(&ledger).unwrap(), fs::read(&witness).unwrap());
    fs::write(&ledger, old.0).unwrap();
    fs::write(&witness, old.1).unwrap();
    failure(invoke(&restore), "ledger");
    assert!(!dest.exists());
    fs::write(&ledger, current.0).unwrap();
    fs::write(&witness, current.1).unwrap();
    success(invoke(&restore));
    let db = connect(&urls[2].parse().unwrap()).await;
    let row = db
        .query_one("SELECT message FROM lab.chat", &[])
        .await
        .unwrap();
    assert_eq!(row.get::<_, String>(0), "intact");
    assert_eq!(
        fs::read(dest.join("files").join(hash(b"a letter"))).unwrap(),
        b"a letter"
    );
    assert!(!dest.join("files").join(hash(b"old attachment")).exists());
    let log = Ledger::open_tracked(&root.join("ledger"), &root.join("state/checkpoint")).unwrap();
    assert!(log.pending_review().unwrap().is_some());
    let restored = Forge::new(dest.join("git"), log);
    let branch = restored.checkout(&db, "lab", "main", None).await.unwrap();
    assert_eq!(branch.read("keep").unwrap(), b"the original");
    assert!(branch.read("secret").is_err());
    assert!(!invoke(&restore).status.success());
}
