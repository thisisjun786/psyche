// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use std::process::Command;

use psyche_seat_pg::PostgresSeat;
use psyche_storage::{
    large_files::Sha256,
    recovery::{Ledger, forge::Forge},
};
use sha2::Digest;
use std::{fs, os::unix::fs::PermissionsExt, process::Output};
use tokio_postgres::{Client, Config, NoTls};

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

fn check_no_key(path: &std::path::Path) {
    for entry in fs::read_dir(path).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            check_no_key(&path);
        } else {
            let key = b"sentinel-never-archive";
            assert!(!fs::read(path).unwrap().windows(key.len()).any(|w| w == key));
        }
    }
}

fn hash(bytes: &[u8]) -> String {
    Sha256(sha2::Sha256::digest(bytes).into()).to_string()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires a disposable local PostgreSQL with database creation rights and Git"]
async fn operator_round_trip() {
    let url = std::env::var("PSYCHE_RECOVERY_TEST_URL").unwrap();
    let admin = connect(&url.parse().unwrap()).await;
    let names = ["live", "target"].map(|kind| format!("operator_{}_{kind}", std::process::id()));
    let mut urls = Vec::new();
    for name in &names {
        admin
            .batch_execute(&format!("CREATE DATABASE {name}"))
            .await
            .unwrap();
        let address = format!("{}/{name}", url.rsplit_once('/').unwrap().0);
        let config: Config = address.parse().unwrap();
        PostgresSeat::prepare(config.clone()).await.unwrap();
        let mut db = connect(&config).await;
        psyche_storage::products::migrate(
            &mut db,
            "lab",
            &std::collections::BTreeMap::from([(
                "product_lab".into(),
                vec!["CREATE TABLE notes (body text)".into()],
            )]),
        )
        .await
        .unwrap();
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
    let command = |args: &[&str]| {
        let mut command = Command::new(&installed);
        command
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("PSYCHE_HOME", root.join("data"))
            .env("PSYCHE_RECOVERY", &config)
            .env("PSYCHE_SEAT_POSTGRES", &urls[0])
            .env("PSYCHE_TARGET_POSTGRES", &urls[1])
            .env("ICARUS_API_KEY", "sentinel-never-archive")
            .args(args)
            .current_dir(root);
        command
    };
    let invoke = |args: &[&str]| tokio::task::block_in_place(|| command(args).output().unwrap());
    success(invoke(&["backup", "init"]));
    let checkpoint = root.join("state/checkpoint");
    let saved = fs::read(&checkpoint).unwrap();
    fs::remove_file(&checkpoint).unwrap();
    failure(invoke(&["backup", "init"]), "ledger");
    assert!(!checkpoint.exists());
    fs::write(&checkpoint, saved).unwrap();
    let source: Config = urls[0].parse().unwrap();
    let (db, driver) = source.connect(NoTls).await.unwrap();
    let closed = tokio::spawn(driver);
    db.batch_execute(
        "INSERT INTO psyche_seat.seats(name) VALUES ('lab');
        INSERT INTO psyche_seat.sources VALUES (1,'gone',1,NULL),(1,'keep',1,NULL);
        INSERT INTO lab.chat VALUES (1,'gone','forgotten'),(1,'keep','intact');
        INSERT INTO psyche_product.access VALUES (0,'lab','lab');
        INSERT INTO product_lab.notes VALUES (1,'gone','forget this'),(1,'keep','a note');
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
    // The long-running schedule must fire again without a second invocation.
    let watch_config = root.join("watch.json");
    let mut watch: serde_json::Value = serde_json::from_slice(&fs::read(&config).unwrap()).unwrap();
    watch["interval_seconds"] = 1.into();
    fs::write(&watch_config, watch.to_string()).unwrap();
    let mut watcher = command(&["backup", "watch"])
        .env("PSYCHE_RECOVERY", watch_config)
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let pipe = watcher.stdout.take().unwrap();
    let (send, receive) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        use std::io::{BufRead, BufReader};
        for line in BufReader::new(pipe).lines().take(2) {
            if send.send(line).is_err() {
                break;
            }
        }
    });
    let ids = (0..2)
        .map(|_| receive.recv_timeout(std::time::Duration::from_secs(30)))
        .collect::<Result<Vec<_>, _>>();
    watcher.kill().unwrap();
    watcher.wait().unwrap();
    let mut ids = ids.unwrap().into_iter().map(Result::unwrap);
    let first = ids.next().unwrap();
    let second = ids.next().unwrap();
    assert_ne!(first, second);
    let latest_copy = root.join("sets").join(&second).join("lab.work.copy");
    let saved = fs::read(&latest_copy).unwrap();
    fs::write(&latest_copy, "wrong").unwrap();
    failure(invoke(&["backup", "due"]), "lab.work.copy");
    let again = invoke(&["backup", "due"]);
    assert!(!again.status.success() && again.stderr.is_empty());
    fs::write(&latest_copy, saved).unwrap();
    assert_eq!(success(invoke(&["backup", "due"])), "not due");
    let set = success(invoke(&["backup", "run"]));
    db.batch_execute(
        "UPDATE lab.chat SET message='later' WHERE source='keep';
        UPDATE lab.permissions SET allowed=false; UPDATE lab.dates SET due='2031-02-03'",
    )
    .await
    .unwrap();
    branch.write("keep", b"later").unwrap();
    branch.commit().unwrap();
    branch.push(&db).await.unwrap();
    let latest = success(invoke(&["backup", "run"]));
    assert_eq!(
        success(invoke(&["backup", "list"])),
        format!("{set}\n{latest}")
    );
    assert!(!root.join("sets").join(first).exists());
    let archive = root.join("sets").join(&set);
    success(invoke(&["verify", &set]));
    check_no_key(&archive);
    let dest = root.join("restored");
    let restore = ["restore", &set, dest.to_str().unwrap()];
    let sessions = archive.join("sessions");
    let original = fs::read(&sessions).unwrap();
    fs::write(&sessions, "changed").unwrap();
    failure(invoke(&restore), "sessions");
    assert!(!dest.exists());
    fs::write(&sessions, original).unwrap();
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
    failure(invoke(&restore), "database in use");
    assert!(!dest.exists());
    failure(
        command(&["update", candidate.to_str().unwrap(), &hash(bad)])
            .env("PSYCHE_HOME", root.join("elsewhere"))
            .output()
            .unwrap(),
        "data/sessions",
    );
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
    let preview = success(invoke(&["restore", "inspect"]));
    for change in [
        "lab.permissions",
        "false",
        "true",
        "lab.dates",
        "2031-02-03",
        "2030-01-01",
    ] {
        assert!(preview.contains(change), "{preview}");
    }
    let without_source = success(
        command(&["restore", "inspect"])
            .env_remove("PSYCHE_SEAT_POSTGRES")
            .output()
            .unwrap(),
    );
    assert!(without_source.contains("Original database unavailable"));
    assert!(without_source.contains("2030-01-01"));
    assert!(!without_source.contains("2031-02-03"));
    let token = preview.split_whitespace().last().unwrap();
    failure(invoke(&["restore", "confirm", "wrong"]), "review");
    let db = connect(&urls[1].parse().unwrap()).await;
    let row = db
        .query_one("SELECT message FROM lab.chat", &[])
        .await
        .unwrap();
    assert_eq!(row.get::<_, String>(0), "intact");
    let note = db
        .query_one("SELECT body FROM product_lab.notes", &[])
        .await
        .unwrap();
    assert_eq!(note.get::<_, String>(0), "a note");
    // Role bindings belong to the destination host.
    assert!(
        db.query("TABLE psyche_product.access", &[])
            .await
            .unwrap()
            .is_empty()
    );
    // A late producer cannot repopulate a withdrawn row after publication.
    let late = db
        .batch_execute("INSERT INTO lab.chat VALUES (1,'gone','late copy')")
        .await
        .unwrap_err();
    assert_eq!(
        late.as_db_error().unwrap().message(),
        "copy source unavailable"
    );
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
    failure(invoke(&restore), "new folder");
    drop(db);
    let changed = connect(&source).await;
    changed
        .batch_execute("UPDATE lab.dates SET due='2032-03-04'")
        .await
        .unwrap();
    drop(changed);
    failure(invoke(&["restore", "confirm", token]), "review");
    let preview = success(invoke(&["restore", "inspect"]));
    success(invoke(&[
        "restore",
        "confirm",
        preview.split_whitespace().last().unwrap(),
    ]));
    assert!(
        Ledger::open_tracked(&root.join("ledger"), &checkpoint)
            .unwrap()
            .pending_review()
            .unwrap()
            .is_none()
    );
    let acceptable = b"#!/bin/sh\necho 'psyche 2.0'\n";
    fs::write(&candidate, acceptable).unwrap();
    success(update(&hash(acceptable)));
    assert_eq!(success(invoke(&["--version"])), "psyche 2.0");
}
